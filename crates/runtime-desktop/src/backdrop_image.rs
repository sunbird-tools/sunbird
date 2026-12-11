//! Theme background image drawing on Windows.
//!
//! Discord's Windows renderer clears its window backbuffer through
//! `ID3D11DeviceContext::ClearRenderTargetView` each frame. Hooking that one
//! method lets a decoded theme background (from `--background-image`) draw
//! as a fullscreen textured triangle right after the clear, under GPUI's own
//! draws, mirroring how the shader-background plugin draws `@shader`
//! backgrounds there. Linux draws through the `sunbird-backdrop-layer`
//! Vulkan layer instead. macOS has no drawing yet: its surfaces stay opaque
//! through the fallback in `mana_theme`, and diagnostics name the image.

#[cfg(not(any(windows, target_os = "linux")))]
pub fn set_theme_image(_url: Option<String>) {}

#[cfg(not(any(windows, target_os = "linux")))]
pub const fn active() -> bool {
   false
}

#[cfg(not(any(windows, target_os = "linux")))]
pub const fn install(_image: &phoenix_hook::image::Image<'static>, _home: &std::path::Path) {}

#[cfg(windows)]
mod imp {
   use std::{
      ffi::c_void,
      sync::{
         Arc,
         Condvar,
         Mutex,
         OnceLock,
         PoisonError,
         atomic::{
            AtomicBool,
            Ordering,
         },
      },
   };

   use phoenix_hook::image::Image;

   type Obj = *mut c_void;
   type ClearFn = unsafe extern "system" fn(Obj, Obj, *const f32);

   // ID3D11DeviceContext vtable slots (base IUnknown/DeviceChild = 7 slots,
   // then declaration order from the D3D11 headers).
   const CTX_GET_DEVICE: usize = 3;
   const CTX_PS_SET_SHADER_RESOURCES: usize = 8;
   const CTX_PS_SET_SHADER: usize = 9;
   const CTX_PS_SET_SAMPLERS: usize = 10;
   const CTX_VS_SET_SHADER: usize = 11;
   const CTX_DRAW: usize = 13;
   const CTX_MAP: usize = 14;
   const CTX_UNMAP: usize = 15;
   const CTX_PS_SET_CONSTANT_BUFFERS: usize = 16;
   const CTX_IA_SET_INPUT_LAYOUT: usize = 17;
   const CTX_OM_SET_RENDER_TARGETS: usize = 33;
   const CTX_OM_SET_BLEND_STATE: usize = 35;
   const CTX_OM_SET_DEPTH_STENCIL_STATE: usize = 36;
   const CTX_RS_SET_STATE: usize = 43;
   const CTX_RS_SET_VIEWPORTS: usize = 44;
   const CTX_CLEAR_RENDER_TARGET_VIEW: usize = 50;
   const CTX_PS_GET_SHADER_RESOURCES: usize = 73;
   const CTX_PS_GET_SHADER: usize = 74;
   const CTX_PS_GET_SAMPLERS: usize = 75;
   const CTX_VS_GET_SHADER: usize = 76;
   const CTX_PS_GET_CONSTANT_BUFFERS: usize = 77;
   const CTX_IA_GET_INPUT_LAYOUT: usize = 78;
   const CTX_OM_GET_RENDER_TARGETS: usize = 89;
   const CTX_OM_GET_BLEND_STATE: usize = 91;
   const CTX_OM_GET_DEPTH_STENCIL_STATE: usize = 92;
   const CTX_RS_GET_STATE: usize = 94;
   const CTX_RS_GET_VIEWPORTS: usize = 95;
   // ID3D11Device vtable slots (IUnknown base = 3 slots).
   const DEV_CREATE_BUFFER: usize = 3;
   const DEV_CREATE_TEXTURE2D: usize = 5;
   const DEV_CREATE_SHADER_RESOURCE_VIEW: usize = 7;
   const DEV_CREATE_VERTEX_SHADER: usize = 12;
   const DEV_CREATE_PIXEL_SHADER: usize = 15;
   const DEV_CREATE_BLEND_STATE: usize = 20;
   const DEV_CREATE_DEPTH_STENCIL_STATE: usize = 21;
   const DEV_CREATE_RASTERIZER_STATE: usize = 22;
   const DEV_CREATE_SAMPLER_STATE: usize = 23;
   const RELEASE: usize = 2;
   // ID3D11View::GetResource; ID3D11Texture2D::GetDesc (7 base slots, then
   // 3 ID3D11Resource methods, then ID3D11Texture2D::GetDesc).
   const RTV_GET_RESOURCE: usize = 7;
   const RESOURCE_GET_DESC: usize = 10;

   struct Decoded {
      url:    String,
      width:  u32,
      height: u32,
      rgba:   Vec<u8>,
   }

   struct ImageState {
      generation: u64,
      pending:    Option<String>,
      loaded_url: Option<String>,
      failed_url: Option<String>,
      image:      Option<Arc<Decoded>>,
   }

   static IMAGE_STATE: Mutex<ImageState> = Mutex::new(ImageState {
      generation: 0,
      pending:    None,
      loaded_url: None,
      failed_url: None,
      image:      None,
   });
   static WORKER_NOTIFY: Condvar = Condvar::new();
   static WORKER_STARTED: OnceLock<()> = OnceLock::new();
   /// Set only after a frame actually draws the image, so a decoded but
   /// undrawn picture never counts as a backdrop for the opaque fallback.
   static DRAWN: AtomicBool = AtomicBool::new(false);
   static GPU_FAILED: Mutex<Option<(usize, String)>> = Mutex::new(None);
   static GPU: Mutex<Option<Box<GpuImage>>> = Mutex::new(None);
   static ORIG_CLEAR: OnceLock<usize> = OnceLock::new();

   struct GpuImage {
      device:  Obj,
      url:     String,
      texture: Obj,
      srv:     Obj,
      vs:      Obj,
      ps:      Obj,
      sampler: Obj,
      blend:   Obj,
      dss:     Obj,
      rs:      Obj,
      cb:      Obj,
      width:   u32,
      height:  u32,
   }

   // SAFETY: GpuImage is only accessed under the GPU mutex on the render
   // thread; its raw pointers are D3D11 objects this struct owns.
   unsafe impl Send for GpuImage {}

   impl Drop for GpuImage {
      fn drop(&mut self) {
         for obj in [
            self.texture,
            self.srv,
            self.vs,
            self.ps,
            self.sampler,
            self.blend,
            self.dss,
            self.rs,
            self.cb,
         ] {
            // SAFETY: each pointer is a live D3D11 object this struct created
            // (or null, which release skips).
            unsafe { release(obj) };
         }
      }
   }

   #[repr(C)]
   struct Texture2DDesc {
      width:            u32,
      height:           u32,
      mip_levels:       u32,
      array_size:       u32,
      format:           u32,
      sample_count:     u32,
      sample_quality:   u32,
      usage:            u32,
      bind_flags:       u32,
      cpu_access_flags: u32,
      misc_flags:       u32,
   }

   #[repr(C)]
   struct SubresourceData {
      p_sys_mem:           *const c_void,
      sys_mem_pitch:       u32,
      sys_mem_slice_pitch: u32,
   }

   #[repr(C)]
   struct BufferDesc {
      byte_width:            u32,
      usage:                 u32,
      bind_flags:            u32,
      cpu_access_flags:      u32,
      misc_flags:            u32,
      structure_byte_stride: u32,
   }

   #[repr(C)]
   #[derive(Clone, Copy)]
   struct Viewport {
      top_left_x: f32,
      top_left_y: f32,
      width:      f32,
      height:     f32,
      min_depth:  f32,
      max_depth:  f32,
   }

   #[repr(C)]
   struct MappedSubresource {
      p_data:      *mut c_void,
      row_pitch:   u32,
      depth_pitch: u32,
   }

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn LoadLibraryW(name: *const u16) -> Obj;
      fn GetProcAddress(module: Obj, name: *const std::ffi::c_char) -> usize;
   }

   type CreateDeviceFn = unsafe extern "system" fn(
      *mut c_void,
      i32,
      usize,
      u32,
      *const u32,
      u32,
      u32,
      *mut Obj,
      *mut u32,
      *mut Obj,
   ) -> i32;
   type D3DCompileFn = unsafe extern "system" fn(
      *const c_void,
      usize,
      *const std::ffi::c_char,
      *const c_void,
      *const c_void,
      *const std::ffi::c_char,
      *const std::ffi::c_char,
      u32,
      u32,
      *mut Obj,
      *mut Obj,
   ) -> i32;

   unsafe fn vtable(obj: Obj) -> *const usize {
      unsafe { *(obj as *const *const usize) }
   }

   unsafe fn slot_fn<T: Copy>(obj: Obj, slot: usize) -> T {
      let addr = unsafe { *vtable(obj).add(slot) };
      unsafe { std::mem::transmute_copy(&addr) }
   }

   unsafe fn release(obj: Obj) {
      if obj.is_null() {
         return;
      }
      let f: unsafe extern "system" fn(Obj) -> u32 = unsafe { slot_fn(obj, RELEASE) };
      unsafe { f(obj) };
   }

   fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
      mutex.lock().unwrap_or_else(PoisonError::into_inner)
   }

   fn fetch_decode(url: &str) -> Option<Decoded> {
      let bytes = phoenix_runtime::fetch::get(url).ok()?;
      let dims_reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
         .with_guessed_format()
         .ok()?;
      let (width, height) = dims_reader.into_dimensions().ok()?;
      if width == 0 || height == 0 || width > 8192 || height > 8192 {
         return None;
      }
      let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
         .with_guessed_format()
         .ok()?;
      let img = reader.decode().ok()?.to_rgba8();
      Some(Decoded {
         url:    url.to_owned(),
         width:  img.width(),
         height: img.height(),
         rgba:   img.into_raw(),
      })
   }

   fn worker_loop() {
      loop {
         let (url, generation) = {
            let mut state = lock(&IMAGE_STATE);
            loop {
               if let Some(pending) = &state.pending
                  && state.loaded_url.as_deref() != Some(pending.as_str())
                  && state.failed_url.as_deref() != Some(pending.as_str())
               {
                  break (pending.clone(), state.generation);
               }
               state = WORKER_NOTIFY
                  .wait(state)
                  .unwrap_or_else(PoisonError::into_inner);
            }
         };
         let decoded = fetch_decode(&url);
         let published = {
            let mut state = lock(&IMAGE_STATE);
            if state.generation == generation && state.pending.as_deref() == Some(url.as_str()) {
               match decoded {
                  Some(decoded) => {
                     state.loaded_url = Some(url.clone());
                     state.failed_url = None;
                     state.image = Some(Arc::new(decoded));
                  },
                  None => {
                     state.failed_url = Some(url.clone());
                     state.loaded_url = None;
                     state.image = None;
                  },
               }
               true
            } else {
               false
            }
         };
         if published {
            crate::backdrop::changed();
         }
      }
   }

   /// Records the showing theme's background image; one worker fetches and
   /// decodes it, and the previous picture clears until the new one is
   /// ready. A failed fetch clears its loaded marker so re-selecting the
   /// same theme retries it.
   pub fn set_theme_image(url: Option<String>) {
      {
         let mut state = lock(&IMAGE_STATE);
         let same = state.pending == url && (state.loaded_url == url || state.failed_url != url);
         if same {
            return;
         }
         state.generation = state.generation.wrapping_add(1);
         state.pending = url;
         state.loaded_url = None;
         state.failed_url = None;
         state.image = None;
      }
      DRAWN.store(false, Ordering::Release);
      WORKER_STARTED.get_or_init(|| {
         let _ = std::thread::Builder::new()
            .name("sunbird-backdrop-image".to_owned())
            .spawn(worker_loop);
      });
      WORKER_NOTIFY.notify_all();
      crate::backdrop::changed();
   }

   #[must_use]
   pub fn active() -> bool {
      DRAWN.load(Ordering::Acquire) && lock(&IMAGE_STATE).image.is_some()
   }

   /// Hooks `ID3D11DeviceContext::ClearRenderTargetView` (the method Discord's
   /// Windows renderer clears its window backbuffer with every frame).
   pub fn install(_image: &Image<'static>, _home: &std::path::Path) {
      let Some(addr) = clear_render_target_view_addr() else {
         log::warn!("backdrop image: D3D11 device unavailable, backgrounds draw nothing");
         return;
      };
      use phoenix_hook::Hook as _;
      // SAFETY: `addr` is the live vtable entry for
      // `ID3D11DeviceContext::ClearRenderTargetView` in d3d11.dll, and
      // `detour` matches its signature. It lives outside Discord's image
      // segments, so attach directly instead of validating it against
      // Discord's image. Installed during `prepare`, before Discord's
      // render thread draws.
      let target = std::ptr::NonNull::new(addr as *mut std::ffi::c_void)
         .expect("D3D11 entry point is nonzero");
      let detour_ptr =
         std::ptr::NonNull::new(detour as *mut std::ffi::c_void).expect("detour is nonzero");
      match unsafe { phoenix_hook::Inline::attach(target, detour_ptr) } {
         Ok(hook) => {
            let _ = ORIG_CLEAR.set(hook.original().addr().get());
            log::info!("backdrop image: hooked ClearRenderTargetView @ {addr:#x}");
         },
         Err(err) => log::warn!("backdrop image: ClearRenderTargetView hook failed: {err}"),
      }
   }

   fn clear_render_target_view_addr() -> Option<usize> {
      let name: Vec<u16> = "d3d11.dll\0".encode_utf16().collect();
      let module = unsafe { LoadLibraryW(name.as_ptr()) };
      if module.is_null() {
         return None;
      }
      let create: CreateDeviceFn = unsafe {
         std::mem::transmute_copy(&GetProcAddress(
            module,
            b"D3D11CreateDevice\0".as_ptr().cast(),
         ))
      };
      let levels = [0xB000_u32];
      let (mut device, mut context, mut feature) =
         (std::ptr::null_mut(), std::ptr::null_mut(), 0_u32);
      let hr = unsafe {
         create(
            std::ptr::null_mut(),
            1,
            0,
            0,
            levels.as_ptr(),
            1,
            7,
            &mut device,
            &mut feature,
            &mut context,
         )
      };
      if hr < 0 || context.is_null() {
         return None;
      }
      let addr = unsafe { *vtable(context).add(CTX_CLEAR_RENDER_TARGET_VIEW) };
      // SAFETY: context and device are the live objects just created above.
      unsafe { release(context) };
      // SAFETY: device is the live object just created above.
      unsafe { release(device) };
      (addr != 0).then_some(addr)
   }

   unsafe extern "system" fn detour(ctx: Obj, rtv: Obj, color: *const f32) {
      if let Some(orig) = ORIG_CLEAR.get() {
         let f: ClearFn = unsafe { std::mem::transmute_copy(orig) };
         unsafe { f(ctx, rtv, color) };
      }
      let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
         try_draw(ctx, rtv);
      }));
   }

   unsafe fn try_draw(ctx: Obj, rtv: Obj) {
      if ctx.is_null() || rtv.is_null() {
         return;
      }
      let Some(img) = lock(&IMAGE_STATE).image.clone() else {
         *lock(&GPU) = None;
         DRAWN.store(false, Ordering::Release);
         return;
      };
      let mut resource: Obj = std::ptr::null_mut();
      let get_res: unsafe extern "system" fn(Obj, *mut Obj) =
         unsafe { slot_fn(rtv, RTV_GET_RESOURCE) };
      unsafe { get_res(rtv, &mut resource) };
      if resource.is_null() {
         return;
      }
      // GetDesc lives on ID3D11Texture2D; confirm the resource is one
      // before calling slot 10 through it.
      let mut texture: Obj = std::ptr::null_mut();
      let iid_texture2d: [u8; 16] = [
         0x9B, 0x8B, 0x9D, 0x6F, 0xB1, 0xDD, 0x9D, 0x4F, 0x88, 0xBC, 0x7E, 0x33, 0xDB, 0x79, 0x09,
         0x11,
      ];
      // SAFETY: resource is a live AddRef'ed ID3D11Resource from GetResource;
      // IUnknown::QueryInterface (slot 0) with the ID3D11Texture2D IID either
      // returns a live AddRef'ed texture interface or fails without writing
      // `texture`.
      let qi: unsafe extern "system" fn(Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(resource, 0) };
      if unsafe { qi(resource, iid_texture2d.as_ptr(), &mut texture) } < 0 || texture.is_null() {
         // SAFETY: resource is the live texture GetResource returned.
         unsafe { release(resource) };
         return;
      }
      let mut tex_desc = [0_u8; 48];
      let get_desc: unsafe extern "system" fn(Obj, *mut u8) =
         unsafe { slot_fn(texture, RESOURCE_GET_DESC) };
      // SAFETY: texture is the validated ID3D11Texture2D above, and tex_desc
      // is the 48-byte D3D11_TEXTURE2D_DESC layout it fills.
      unsafe { get_desc(texture, tex_desc.as_mut_ptr()) };
      // SAFETY: texture and resource are live AddRef'ed objects from the
      // QueryInterface and GetResource calls above.
      unsafe { release(texture) };
      unsafe { release(resource) };
      let width = u32::from_ne_bytes(tex_desc[0..4].try_into().expect("desc width"));
      let height = u32::from_ne_bytes(tex_desc[4..8].try_into().expect("desc height"));
      if width < 256 || height < 256 {
         return;
      }
      let mut device: Obj = std::ptr::null_mut();
      let get_device: unsafe extern "system" fn(Obj, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_GET_DEVICE) };
      unsafe { get_device(ctx, &mut device) };
      if device.is_null() {
         return;
      }
      let mut slot = lock(&GPU);
      if slot
         .as_deref()
         .is_some_and(|gpu| gpu.device != device || gpu.url != img.url)
      {
         *slot = None;
      }
      if slot.is_none() {
         let failed = lock(&GPU_FAILED)
            .as_ref()
            .is_some_and(|(dev, url)| *dev == device as usize && *url == img.url);
         if !failed {
            match create_gpu(device, &img) {
               Some(gpu) => *slot = Some(Box::new(gpu)),
               None => {
                  *lock(&GPU_FAILED) = Some((device as usize, img.url.clone()));
               },
            }
         }
      }
      let Some(gpu) = slot.as_deref_mut() else {
         // SAFETY: device is the live object GetDevice returned (AddRef'ed).
         unsafe { release(device) };
         return;
      };
      let drawn_now = unsafe { draw_fullscreen(ctx, rtv, gpu as *mut GpuImage, width, height) };
      // SAFETY: device is the live object GetDevice returned (AddRef'ed).
      unsafe { release(device) };
      drop(slot);
      if drawn_now && !DRAWN.swap(true, Ordering::AcqRel) {
         crate::backdrop::changed();
      }
   }

   fn compile_shader(entry_target: &str, source: &str) -> Option<Vec<u8>> {
      static COMPILER: OnceLock<usize> = OnceLock::new();
      let module = *COMPILER.get_or_init(|| {
         let compiler_name: Vec<u16> = "d3dcompiler_47.dll\0".encode_utf16().collect();
         // SAFETY: compiler_name is a NUL-terminated UTF-16 string built
         // above; the module reference is intentionally held for the
         // process lifetime so it is loaded only once.
         unsafe { LoadLibraryW(compiler_name.as_ptr()) as usize }
      });
      if module == 0 {
         return None;
      }
      let module = module as Obj;
      let compile: D3DCompileFn = unsafe {
         std::mem::transmute_copy(&GetProcAddress(module, b"D3DCompile\0".as_ptr().cast()))
      };
      let mut blob: Obj = std::ptr::null_mut();
      let target = std::ffi::CString::new(entry_target).ok()?;
      let entry = std::ffi::CString::new("main").ok()?;
      let hr = unsafe {
         compile(
            source.as_ptr().cast(),
            source.len(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            entry.as_ptr(),
            target.as_ptr(),
            0,
            0,
            &mut blob,
            std::ptr::null_mut(),
         )
      };
      if hr < 0 || blob.is_null() {
         return None;
      }
      let get_ptr: unsafe extern "system" fn(Obj) -> *const c_void = unsafe { slot_fn(blob, 3) };
      let get_size: unsafe extern "system" fn(Obj) -> usize = unsafe { slot_fn(blob, 4) };
      let (ptr, size) = unsafe { (get_ptr(blob), get_size(blob)) };
      let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) }.to_vec();
      // SAFETY: blob is the live D3DCompile result (AddRef'ed by the call).
      unsafe { release(blob) };
      Some(bytes)
   }

   fn create_gpu(device: Obj, img: &Decoded) -> Option<GpuImage> {
      let mut gpu = GpuImage {
         device,
         url: img.url.clone(),
         texture: std::ptr::null_mut(),
         srv: std::ptr::null_mut(),
         vs: std::ptr::null_mut(),
         ps: std::ptr::null_mut(),
         sampler: std::ptr::null_mut(),
         blend: std::ptr::null_mut(),
         dss: std::ptr::null_mut(),
         rs: std::ptr::null_mut(),
         cb: std::ptr::null_mut(),
         width: img.width,
         height: img.height,
      };
      let desc = Texture2DDesc {
         width:            img.width,
         height:           img.height,
         mip_levels:       1,
         array_size:       1,
         format:           28,
         sample_count:     1,
         sample_quality:   0,
         usage:            0,
         bind_flags:       0x8,
         cpu_access_flags: 0,
         misc_flags:       0,
      };
      let data = SubresourceData {
         p_sys_mem:           img.rgba.as_ptr().cast(),
         sys_mem_pitch:       img.width * 4,
         sys_mem_slice_pitch: 0,
      };
      let create_tex: unsafe extern "system" fn(
         Obj,
         *const Texture2DDesc,
         *const SubresourceData,
         *mut Obj,
      ) -> i32 = unsafe { slot_fn(device, DEV_CREATE_TEXTURE2D) };
      if unsafe { create_tex(device, &desc, &data, &mut gpu.texture) } < 0 {
         return None;
      }
      let mut srv_desc = [0_u8; 40];
      srv_desc[0..4].copy_from_slice(&28_u32.to_ne_bytes());
      srv_desc[4..8].copy_from_slice(&3_u32.to_ne_bytes());
      srv_desc[12..16].copy_from_slice(&1_u32.to_ne_bytes());
      let create_srv: unsafe extern "system" fn(Obj, Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_SHADER_RESOURCE_VIEW) };
      if unsafe { create_srv(device, gpu.texture, srv_desc.as_ptr(), &mut gpu.srv) } < 0 {
         return None;
      }
      let vs_src = "struct Out { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; }; Out \
                    main(uint id : SV_VertexID) { Out o; float2 uv = float2((id << 1) & 2, id & \
                    2); o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0); \
                    o.uv = uv; return o; }";
      let ps_src = "cbuffer Cover : register(b0) { float4 cover; }; Texture2D tex : register(t0); \
                    SamplerState samp : register(s0); float4 main(float2 uv : TEXCOORD0) : \
                    SV_TARGET { return tex.Sample(samp, uv * cover.xy + cover.zw); }";
      let vs_bytes = compile_shader("vs_5_0", vs_src)?;
      let ps_bytes = compile_shader("ps_5_0", ps_src)?;
      let create_vs: unsafe extern "system" fn(Obj, *const c_void, usize, Obj, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_VERTEX_SHADER) };
      let create_ps: unsafe extern "system" fn(Obj, *const c_void, usize, Obj, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_PIXEL_SHADER) };
      if unsafe {
         create_vs(
            device,
            vs_bytes.as_ptr().cast(),
            vs_bytes.len(),
            std::ptr::null_mut(),
            &mut gpu.vs,
         )
      } < 0
      {
         return None;
      }
      if unsafe {
         create_ps(
            device,
            ps_bytes.as_ptr().cast(),
            ps_bytes.len(),
            std::ptr::null_mut(),
            &mut gpu.ps,
         )
      } < 0
      {
         return None;
      }
      let mut samp_desc = [0_u8; 56];
      samp_desc[0..4].copy_from_slice(&1_u32.to_ne_bytes());
      for at in [4, 8, 12] {
         samp_desc[at..at + 4].copy_from_slice(&3_u32.to_ne_bytes());
      }
      samp_desc[20..24].copy_from_slice(&1_u32.to_ne_bytes());
      samp_desc[48..52].copy_from_slice(&f32::MAX.to_ne_bytes());
      let create_samp: unsafe extern "system" fn(Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_SAMPLER_STATE) };
      if unsafe { create_samp(device, samp_desc.as_ptr(), &mut gpu.sampler) } < 0 {
         return None;
      }
      // D3D11_BLEND_DESC: two BOOLs, then eight 32-byte render-target
      // records; blending off everywhere, target 0 writes all channels
      // (its WriteMask byte sits at offset 8 + 28).
      let mut blend_desc = [0_u8; 264];
      blend_desc[8 + 28] = 0xF;
      let create_blend: unsafe extern "system" fn(Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_BLEND_STATE) };
      if unsafe { create_blend(device, blend_desc.as_ptr(), &mut gpu.blend) } < 0 {
         return None;
      }
      // D3D11_DEPTH_STENCIL_DESC (52 bytes): depth and stencil disabled,
      // with valid enum defaults for the ignored comparison/op fields.
      let mut dss_desc = [0_u8; 52];
      dss_desc[8..12].copy_from_slice(&7_u32.to_ne_bytes());
      for at in [20, 24, 28, 36, 40, 44] {
         dss_desc[at..at + 4].copy_from_slice(&1_u32.to_ne_bytes());
      }
      dss_desc[32..36].copy_from_slice(&8_u32.to_ne_bytes());
      dss_desc[48..52].copy_from_slice(&8_u32.to_ne_bytes());
      let create_dss: unsafe extern "system" fn(Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_DEPTH_STENCIL_STATE) };
      if unsafe { create_dss(device, dss_desc.as_ptr(), &mut gpu.dss) } < 0 {
         return None;
      }
      let mut rs_desc = [0_u8; 40];
      rs_desc[0..4].copy_from_slice(&3_u32.to_ne_bytes());
      rs_desc[4..8].copy_from_slice(&1_u32.to_ne_bytes());
      rs_desc[24] = 1;
      let create_rs: unsafe extern "system" fn(Obj, *const u8, *mut Obj) -> i32 =
         unsafe { slot_fn(device, DEV_CREATE_RASTERIZER_STATE) };
      if unsafe { create_rs(device, rs_desc.as_ptr(), &mut gpu.rs) } < 0 {
         return None;
      }
      let cb_desc = BufferDesc {
         byte_width:            16,
         usage:                 2,
         bind_flags:            8,
         cpu_access_flags:      0x10_0000,
         misc_flags:            0,
         structure_byte_stride: 0,
      };
      let create_buf: unsafe extern "system" fn(
         Obj,
         *const BufferDesc,
         *const SubresourceData,
         *mut Obj,
      ) -> i32 = unsafe { slot_fn(device, DEV_CREATE_BUFFER) };
      if unsafe { create_buf(device, &cb_desc, std::ptr::null(), &mut gpu.cb) } < 0 {
         return None;
      }
      Some(gpu)
   }

   #[allow(clippy::too_many_lines)]
   unsafe fn draw_fullscreen(
      ctx: Obj,
      rtv: Obj,
      gpu: *mut GpuImage,
      width: u32,
      height: u32,
   ) -> bool {
      // Save the state we are about to replace; GPUI rebinds most of it per
      // draw, but restore it all so nothing of ours leaks into its passes.
      let mut saved_rtv: Obj = std::ptr::null_mut();
      let mut saved_dsv: Obj = std::ptr::null_mut();
      let om_get_rt: unsafe extern "system" fn(Obj, u32, *mut Obj, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_OM_GET_RENDER_TARGETS) };
      unsafe { om_get_rt(ctx, 1, &mut saved_rtv, &mut saved_dsv) };
      let mut saved_srv: Obj = std::ptr::null_mut();
      let ps_get_srvs: unsafe extern "system" fn(Obj, u32, u32, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_PS_GET_SHADER_RESOURCES) };
      unsafe { ps_get_srvs(ctx, 0, 1, &mut saved_srv) };
      let mut saved_ps: Obj = std::ptr::null_mut();
      let mut ps_instances: Obj = std::ptr::null_mut();
      let mut ps_count: u32 = 0;
      let ps_get: unsafe extern "system" fn(Obj, *mut Obj, *mut Obj, *mut u32) =
         unsafe { slot_fn(ctx, CTX_PS_GET_SHADER) };
      unsafe { ps_get(ctx, &mut saved_ps, &mut ps_instances, &mut ps_count) };
      let mut saved_vs: Obj = std::ptr::null_mut();
      let mut vs_instances: Obj = std::ptr::null_mut();
      let mut vs_count: u32 = 0;
      let vs_get: unsafe extern "system" fn(Obj, *mut Obj, *mut Obj, *mut u32) =
         unsafe { slot_fn(ctx, CTX_VS_GET_SHADER) };
      unsafe { vs_get(ctx, &mut saved_vs, &mut vs_instances, &mut vs_count) };
      let mut saved_samp: Obj = std::ptr::null_mut();
      let ps_get_samps: unsafe extern "system" fn(Obj, u32, u32, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_PS_GET_SAMPLERS) };
      unsafe { ps_get_samps(ctx, 0, 1, &mut saved_samp) };
      let mut saved_cb: Obj = std::ptr::null_mut();
      let ps_get_cbs: unsafe extern "system" fn(Obj, u32, u32, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_PS_GET_CONSTANT_BUFFERS) };
      unsafe { ps_get_cbs(ctx, 0, 1, &mut saved_cb) };
      let mut saved_layout: Obj = std::ptr::null_mut();
      let ia_get_layout: unsafe extern "system" fn(Obj, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_IA_GET_INPUT_LAYOUT) };
      unsafe { ia_get_layout(ctx, &mut saved_layout) };
      let mut saved_blend: Obj = std::ptr::null_mut();
      let mut saved_blend_factor = [0.0_f32; 4];
      let mut saved_mask: u32 = 0;
      let om_get_blend: unsafe extern "system" fn(Obj, *mut Obj, *mut f32, *mut u32) =
         unsafe { slot_fn(ctx, CTX_OM_GET_BLEND_STATE) };
      unsafe {
         om_get_blend(
            ctx,
            &mut saved_blend,
            saved_blend_factor.as_mut_ptr(),
            &mut saved_mask,
         )
      };
      let mut saved_dss: Obj = std::ptr::null_mut();
      let mut saved_ref: u32 = 0;
      let om_get_dss: unsafe extern "system" fn(Obj, *mut Obj, *mut u32) =
         unsafe { slot_fn(ctx, CTX_OM_GET_DEPTH_STENCIL_STATE) };
      unsafe { om_get_dss(ctx, &mut saved_dss, &mut saved_ref) };
      let mut saved_rs: Obj = std::ptr::null_mut();
      let rs_get: unsafe extern "system" fn(Obj, *mut Obj) =
         unsafe { slot_fn(ctx, CTX_RS_GET_STATE) };
      unsafe { rs_get(ctx, &mut saved_rs) };
      let mut vp_count: u32 = 1;
      let mut saved_vp = Viewport {
         top_left_x: 0.0,
         top_left_y: 0.0,
         width:      0.0,
         height:     0.0,
         min_depth:  0.0,
         max_depth:  1.0,
      };
      let rs_get_vp: unsafe extern "system" fn(Obj, *mut u32, *mut Viewport) =
         unsafe { slot_fn(ctx, CTX_RS_GET_VIEWPORTS) };
      unsafe { rs_get_vp(ctx, &mut vp_count, &mut saved_vp) };

      let gpu_ref = unsafe { &mut *gpu };
      let om_set_rt: unsafe extern "system" fn(Obj, u32, *const Obj, Obj) =
         unsafe { slot_fn(ctx, CTX_OM_SET_RENDER_TARGETS) };
      unsafe { om_set_rt(ctx, 1, &rtv, std::ptr::null_mut()) };
      let set_srvs: unsafe extern "system" fn(Obj, u32, u32, *const Obj) =
         unsafe { slot_fn(ctx, CTX_PS_SET_SHADER_RESOURCES) };
      unsafe { set_srvs(ctx, 0, 1, &gpu_ref.srv) };
      let set_cbs: unsafe extern "system" fn(Obj, u32, u32, *const Obj) =
         unsafe { slot_fn(ctx, CTX_PS_SET_CONSTANT_BUFFERS) };
      unsafe { set_cbs(ctx, 0, 1, &gpu_ref.cb) };
      let set_samps: unsafe extern "system" fn(Obj, u32, u32, *const Obj) =
         unsafe { slot_fn(ctx, CTX_PS_SET_SAMPLERS) };
      unsafe { set_samps(ctx, 0, 1, &gpu_ref.sampler) };
      let set_ps: unsafe extern "system" fn(Obj, Obj, *const Obj, u32) =
         unsafe { slot_fn(ctx, CTX_PS_SET_SHADER) };
      unsafe { set_ps(ctx, gpu_ref.ps, std::ptr::null(), 0) };
      let set_vs: unsafe extern "system" fn(Obj, Obj, *const Obj, u32) =
         unsafe { slot_fn(ctx, CTX_VS_SET_SHADER) };
      unsafe { set_vs(ctx, gpu_ref.vs, std::ptr::null(), 0) };
      let set_layout: unsafe extern "system" fn(Obj, Obj) =
         unsafe { slot_fn(ctx, CTX_IA_SET_INPUT_LAYOUT) };
      unsafe { set_layout(ctx, std::ptr::null_mut()) };
      let set_blend: unsafe extern "system" fn(Obj, Obj, *const f32, u32) =
         unsafe { slot_fn(ctx, CTX_OM_SET_BLEND_STATE) };
      unsafe {
         set_blend(
            ctx,
            gpu_ref.blend,
            [0.0, 0.0, 0.0, 0.0].as_ptr(),
            0xFFFF_FFFF,
         )
      };
      let set_dss: unsafe extern "system" fn(Obj, Obj, u32) =
         unsafe { slot_fn(ctx, CTX_OM_SET_DEPTH_STENCIL_STATE) };
      unsafe { set_dss(ctx, gpu_ref.dss, 0) };
      let set_rs: unsafe extern "system" fn(Obj, Obj) = unsafe { slot_fn(ctx, CTX_RS_SET_STATE) };
      unsafe { set_rs(ctx, gpu_ref.rs) };
      let vp = Viewport {
         top_left_x: 0.0,
         top_left_y: 0.0,
         width:      width as f32,
         height:     height as f32,
         min_depth:  0.0,
         max_depth:  1.0,
      };
      let set_vp: unsafe extern "system" fn(Obj, u32, *const Viewport) =
         unsafe { slot_fn(ctx, CTX_RS_SET_VIEWPORTS) };
      unsafe { set_vp(ctx, 1, &vp) };

      // Cover-fit the image into the viewport.
      let (iw, ih) = (gpu_ref.width, gpu_ref.height);
      let ia = iw as f32 / ih.max(1) as f32;
      let va = width as f32 / height.max(1) as f32;
      let cover = if ia > va {
         let su = va / ia;
         [su, 1.0, (1.0 - su) / 2.0, 0.0]
      } else {
         let sv = ia / va;
         [1.0, sv, 0.0, (1.0 - sv) / 2.0]
      };
      let map: unsafe extern "system" fn(Obj, Obj, u32, u32, u32, *mut MappedSubresource) -> i32 =
         unsafe { slot_fn(ctx, CTX_MAP) };
      let mut mapped = MappedSubresource {
         p_data:      std::ptr::null_mut(),
         row_pitch:   0,
         depth_pitch: 0,
      };
      let mut uploaded = false;
      if unsafe { map(ctx, gpu_ref.cb, 0, 3, 0, &mut mapped) } >= 0 && !mapped.p_data.is_null() {
         unsafe { std::ptr::copy_nonoverlapping(cover.as_ptr(), mapped.p_data.cast::<f32>(), 4) };
         let unmap: unsafe extern "system" fn(Obj, Obj, u32) = unsafe { slot_fn(ctx, CTX_UNMAP) };
         unsafe { unmap(ctx, gpu_ref.cb, 0) };
         uploaded = true;
      }
      if uploaded {
         let draw: unsafe extern "system" fn(Obj, u32, u32) = unsafe { slot_fn(ctx, CTX_DRAW) };
         unsafe { draw(ctx, 3, 0) };
      }

      // Restore everything saved above.
      if saved_rtv.is_null() {
         unsafe { om_set_rt(ctx, 0, std::ptr::null(), std::ptr::null_mut()) };
      } else {
         unsafe { om_set_rt(ctx, 1, &saved_rtv, saved_dsv) };
      }
      unsafe { set_srvs(ctx, 0, 1, &saved_srv) };
      unsafe { set_cbs(ctx, 0, 1, &saved_cb) };
      unsafe { set_samps(ctx, 0, 1, &saved_samp) };
      unsafe { set_ps(ctx, saved_ps, std::ptr::null(), 0) };
      unsafe { set_vs(ctx, saved_vs, std::ptr::null(), 0) };
      unsafe { set_layout(ctx, saved_layout) };
      unsafe { set_blend(ctx, saved_blend, saved_blend_factor.as_ptr(), saved_mask) };
      unsafe { set_dss(ctx, saved_dss, saved_ref) };
      unsafe { set_rs(ctx, saved_rs) };
      if vp_count > 0 {
         unsafe { set_vp(ctx, 1, &saved_vp) };
      } else {
         unsafe { set_vp(ctx, 0, std::ptr::null()) };
      }
      for obj in [
         saved_rtv,
         saved_dsv,
         saved_srv,
         saved_ps,
         ps_instances,
         saved_vs,
         vs_instances,
         saved_samp,
         saved_cb,
         saved_layout,
         saved_blend,
         saved_dss,
         saved_rs,
      ] {
         // SAFETY: each saved pointer is a live AddRef'ed object from the
         // Get* state calls above (or null, which release skips).
         unsafe { release(obj) };
      }
      uploaded
   }
}

#[cfg(windows)]
pub use imp::{
   active,
   install,
   set_theme_image,
};

#[cfg(target_os = "linux")]
mod imp {
   use std::{
      path::{
         Path,
         PathBuf,
      },
      sync::{
         Mutex,
         OnceLock,
         PoisonError,
         atomic::{
            AtomicU64,
            Ordering,
         },
      },
   };

   static PENDING: Mutex<Option<String>> = Mutex::new(None);
   static GENERATION: AtomicU64 = AtomicU64::new(0);
   static HOME_DIR: OnceLock<PathBuf> = OnceLock::new();
   static MARKER: OnceLock<PathBuf> = OnceLock::new();

   fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
      mutex.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// Records the showing theme's background image and, on a thread, fetches
   /// and decodes it into the layer's file (`backdrop-image.rgba`, layout in
   /// sunbird-backdrop-layer). The layer reloads it when the file changes.
   pub fn set_theme_image(url: Option<String>) {
      let generation = {
         let mut pending = lock(&PENDING);
         if *pending == url {
            return;
         }
         pending.clone_from(&url);
         drop(pending);
         GENERATION.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
      };
      let Some(home) = HOME_DIR.get().cloned() else {
         return;
      };
      let _ = std::fs::remove_file(home.join("backdrop-image.rgba"));
      if let Some(url) = url {
         std::thread::spawn(move || {
            let decoded = phoenix_runtime::fetch::get(&url).ok().and_then(|bytes| {
               let dims_reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
                  .with_guessed_format()
                  .ok()?;
               let (width, height) = dims_reader.into_dimensions().ok()?;
               if width == 0 || height == 0 || width > 8192 || height > 8192 {
                  return None;
               }
               let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
                  .with_guessed_format()
                  .ok()?;
               let img = reader.decode().ok()?.to_rgba8();
               Some((img.width(), img.height(), img.into_raw()))
            });
            let Some((width, height, rgba)) = decoded else {
               let clear = {
                  let pending = lock(&PENDING);
                  GENERATION.load(Ordering::SeqCst) == generation
                     && pending.as_deref() == Some(url.as_str())
               };
               if clear {
                  *lock(&PENDING) = None;
               }
               return;
            };
            let stale = {
               let pending = lock(&PENDING);
               GENERATION.load(Ordering::SeqCst) != generation
                  || pending.as_deref() != Some(url.as_str())
            };
            if stale {
               return;
            }
            let mut out = Vec::with_capacity(12 + rgba.len());
            out.extend_from_slice(b"SBIM");
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&rgba);
            let tmp = home.join("backdrop-image.rgba.tmp");
            if std::fs::write(&tmp, &out).is_ok() && GENERATION.load(Ordering::SeqCst) == generation
            {
               let _ = std::fs::rename(&tmp, home.join("backdrop-image.rgba"));
               crate::modal::force_redraw();
               crate::backdrop::changed();
            }
         });
      }
   }

   /// True only after the layer has actually drawn once (its ready marker),
   /// so surfaces stay opaque until a background really is behind them.
   #[must_use]
   pub fn active() -> bool {
      MARKER.get().is_some_and(|path| path.exists())
   }

   /// Arms the Vulkan layer: writes its manifest into the Sunbird home and
   /// points the loader at it. Runs during `prepare`, before Discord
   /// creates its Vulkan instance, so the layer joins its dispatch.
   pub fn install(_image: &phoenix_hook::image::Image<'static>, home: &Path) {
      let _ = HOME_DIR.set(home.to_path_buf());
      let marker = home.join("backdrop-layer.ready");
      let _ = MARKER.set(marker.clone());
      let _ = std::fs::remove_file(&marker);
      let Some(lib) = locate_layer_lib(home) else {
         log::warn!(
            "backdrop image: Vulkan layer library not found next to the loader, Linux backgrounds \
             draw nothing (opaque fallback applies)"
         );
         return;
      };
      let dir = home.join("vulkan-layers");
      if std::fs::create_dir_all(&dir).is_err() {
         log::warn!("backdrop image: cannot create {}", dir.display());
         return;
      }
      let manifest = format!(
         "{{\"file_format_version\":\"1.0.0\",\"layer\":{{\"name\":\"VK_LAYER_SUNBIRD_background\"\
          ,\"type\":\"GLOBAL\",\"library_path\":{},\"api_version\":\"1.0.0\",\"\
          implementation_version\":\"1\",\"description\":\"Sunbird theme background \
          images\",\"disable_environment\":{{\"SUNBIRD_BACKDROP_LAYER_DISABLE\":\"1\"}},\"\
          enable_environment\":{{\"SUNBIRD_LAYER_ENABLE\":\"1\"}}}}}}",
         json_string(&lib.to_string_lossy())
      );
      write_atomic(&dir.join("SunbirdBackground.json"), manifest.as_bytes());
      set_env("SUNBIRD_LAYER_ENABLE", "1");
      let dir_s = dir.to_string_lossy();
      let existing = std::env::var("VK_IMPLICIT_LAYER_PATH").unwrap_or_default();
      let joined = if existing.is_empty() {
         dir_s.into_owned()
      } else if existing.split(':').any(|p| p == dir_s) {
         existing
      } else {
         format!("{dir_s}:{existing}")
      };
      set_env("VK_IMPLICIT_LAYER_PATH", &joined);
      set_env(
         "SUNBIRD_BACKDROP_IMAGE",
         &home.join("backdrop-image.rgba").to_string_lossy(),
      );
      set_env("SUNBIRD_BACKDROP_READY_MARKER", &marker.to_string_lossy());
      if std::env::var_os("SUNBIRD_BACKDROP_LAYER_LOG").is_none() {
         set_env(
            "SUNBIRD_BACKDROP_LAYER_LOG",
            &home.join("backdrop-layer.log").to_string_lossy(),
         );
      }
      log::info!("backdrop image: Vulkan layer armed ({})", lib.display());
   }

   fn json_string(s: &str) -> String {
      format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
   }

   fn write_atomic(path: &Path, bytes: &[u8]) {
      if std::fs::read(path).is_ok_and(|cur| cur == bytes) {
         return;
      }
      let tmp = path.with_extension("json.tmp");
      if std::fs::write(&tmp, bytes).is_ok() {
         let _ = std::fs::rename(&tmp, path);
      }
   }

   fn set_env(key: &str, value: &str) {
      let (Ok(key), Ok(value)) = (std::ffi::CString::new(key), std::ffi::CString::new(value))
      else {
         return;
      };
      // SAFETY: called during prepare, before Discord spawns reader threads.
      unsafe { libc::setenv(key.as_ptr(), value.as_ptr(), 1) };
   }

   fn locate_layer_lib(home: &Path) -> Option<PathBuf> {
      if let Ok(path) = std::env::var("SUNBIRD_BACKDROP_LAYER_LIB") {
         let path = PathBuf::from(path);
         if path.exists() {
            return Some(path);
         }
      }
      if let Some(dir) = dladdr_dir() {
         let sibling = dir.join("libsunbird_background.so");
         if sibling.exists() {
            return Some(sibling);
         }
      }
      [
         home.join("backdrop-layer").join("libsunbird_background.so"),
         home.join("libsunbird_background.so"),
      ]
      .into_iter()
      .find(|cand| cand.exists())
   }

   fn dladdr_dir() -> Option<PathBuf> {
      let mut info: libc::Dl_info = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
      // SAFETY: `install` is a live function in this library; dladdr only
      // reads `info`, which outlives the call.
      let rc = unsafe {
         libc::dladdr(
            install as *const std::ffi::c_void,
            std::ptr::addr_of_mut!(info),
         )
      };
      if rc == 0 || info.dli_fname.is_null() {
         return None;
      }
      let path = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }
         .to_string_lossy()
         .into_owned();
      PathBuf::from(path).parent().map(Path::to_path_buf)
   }
}

#[cfg(target_os = "linux")]
pub use imp::{
   active,
   install,
   set_theme_image,
};

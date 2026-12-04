//! D3D11 side of theme background shaders: a hook on
//! `ID3D11DeviceContext::ClearRenderTargetView` that, inside GPUI's renderer
//! draw only, draws a fullscreen triangle with the theme's shader right after
//! the clear of the window's target.
//!
//! The hook goes on the methods the vtable of GPUI's context points to, read
//! as renderers draw: d3d11 keeps a copy of the vtable in each context and
//! rewrites it, sometimes with another clear method, so a patched slot
//! doesn't last. Calls from anywhere but a marked GPUI draw go straight to
//! d3d11.

use std::{
   cell::Cell,
   ffi::c_void,
   panic::AssertUnwindSafe,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicPtr,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_sigs::locate::mana_theme::ThemeBackground;

use crate::gpui_theme::{
   background::imp::{
      Job,
      Program,
      fail,
      job,
   },
   shader::{
      Bytecode,
      Uniforms,
   },
   window,
};

type Obj = *mut c_void;

/// `ID3D11DeviceContext` vtable slots (`d3d11.h` order).
mod ctx {
   pub const GET_DEVICE: usize = 3;
   pub const PS_SET_SHADER: usize = 9;
   pub const VS_SET_SHADER: usize = 11;
   pub const DRAW: usize = 13;
   #[cfg(test)]
   pub const MAP: usize = 14;
   #[cfg(test)]
   pub const UNMAP: usize = 15;
   pub const PS_SET_CONSTANT_BUFFERS: usize = 16;
   pub const IA_SET_INPUT_LAYOUT: usize = 17;
   pub const IA_SET_PRIMITIVE_TOPOLOGY: usize = 24;
   pub const OM_SET_RENDER_TARGETS: usize = 33;
   pub const OM_SET_BLEND_STATE: usize = 35;
   pub const RS_SET_STATE: usize = 43;
   pub const RS_SET_VIEWPORTS: usize = 44;
   pub const UPDATE_SUBRESOURCE: usize = 48;
   pub const CLEAR_RENDER_TARGET_VIEW: usize = 50;
   pub const PS_GET_SHADER: usize = 74;
   pub const VS_GET_SHADER: usize = 76;
   pub const PS_GET_CONSTANT_BUFFERS: usize = 77;
   pub const IA_GET_INPUT_LAYOUT: usize = 78;
   pub const IA_GET_PRIMITIVE_TOPOLOGY: usize = 83;
   pub const OM_GET_RENDER_TARGETS: usize = 89;
   pub const OM_GET_BLEND_STATE: usize = 91;
   pub const RS_GET_STATE: usize = 94;
   pub const RS_GET_VIEWPORTS: usize = 95;
}

/// `ID3D11Device` vtable slots.
mod dev {
   pub const CREATE_BUFFER: usize = 3;
   pub const CREATE_VERTEX_SHADER: usize = 12;
   pub const CREATE_PIXEL_SHADER: usize = 15;
   pub const CREATE_BLEND_STATE: usize = 20;
}

const RELEASE: usize = 2;
/// `ID3D11View::GetResource`.
const VIEW_GET_RESOURCE: usize = 7;
/// `ID3D11Resource::GetType`.
const RESOURCE_GET_TYPE: usize = 7;
/// `ID3D11Texture2D::GetDesc`.
const TEXTURE2D_GET_DESC: usize = 10;
const RESOURCE_DIMENSION_TEXTURE2D: u32 = 3;
const TOPOLOGY_TRIANGLELIST: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Viewport {
   x:         f32,
   y:         f32,
   width:     f32,
   height:    f32,
   min_depth: f32,
   max_depth: f32,
}

#[repr(C)]
struct BufferDesc {
   byte_width:      u32,
   usage:           u32,
   bind_flags:      u32,
   cpu_access:      u32,
   misc_flags:      u32,
   structure_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TargetBlend {
   enable:     i32,
   src:        u32,
   dest:       u32,
   op:         u32,
   src_alpha:  u32,
   dest_alpha: u32,
   op_alpha:   u32,
   write_mask: u8,
}

#[repr(C)]
struct BlendDesc {
   alpha_to_coverage: i32,
   independent:       i32,
   targets:           [TargetBlend; 8],
}

#[repr(C)]
#[derive(Default)]
struct Texture2dDesc {
   width:      u32,
   height:     u32,
   mip_levels: u32,
   array_size: u32,
   format:     u32,
   samples:    [u32; 2],
   usage:      u32,
   bind_flags: u32,
   cpu_access: u32,
   misc_flags: u32,
}

/// Reads vtable slot `index` of the COM object `obj` as `F`.
///
/// # Safety
///
/// `obj` is a live COM object whose vtable has `index` and whose method there
/// has the signature `F`.
unsafe fn method<F: Copy>(obj: Obj, index: usize) -> F {
   const { assert!(size_of::<F>() == size_of::<usize>()) };
   // SAFETY: forwarded from the caller.
   unsafe {
      let vtbl = *obj.cast::<*const usize>();
      std::mem::transmute_copy(&*vtbl.add(index))
   }
}

/// Releases `obj` when it isn't null.
///
/// # Safety
///
/// `obj` is null or a COM object this code holds one reference to.
unsafe fn release(obj: Obj) {
   if !obj.is_null() {
      // SAFETY: forwarded from the caller.
      unsafe { method::<unsafe extern "system" fn(Obj) -> u32>(obj, RELEASE)(obj) };
   }
}

type ClearFn = unsafe extern "system" fn(Obj, Obj, *const [f32; 4]);

/// How many distinct d3d11 clear methods can be hooked.
const CLEARS: usize = 4;
/// d3d11's clear methods seen in GPUI's context, each hooked into the slot
/// of the same index, or why it couldn't be.
static CLEAR_HOOKS: Mutex<Vec<(usize, Result<(), String>)>> = Mutex::new(Vec::new());
/// The entries that run d3d11's clear methods, filled by sunhook before its
/// jump.
static ORIG_CLEARS: [AtomicPtr<c_void>; CLEARS] =
   [const { AtomicPtr::new(std::ptr::null_mut()) }; CLEARS];
/// The detour hooking each slot.
const CLEAR_DETOURS: [ClearFn; CLEARS] = [
   clear_detour::<0>,
   clear_detour::<1>,
   clear_detour::<2>,
   clear_detour::<3>,
];
/// Armed draws in a row whose clear missed the hook before that is logged.
const MISSED_LIMIT: usize = 120;
static MISSED: AtomicUsize = AtomicUsize::new(0);
static TOLD_MISSED: AtomicBool = AtomicBool::new(false);

/// A GPUI renderer draw waiting for the clear of its target.
#[derive(Clone, Copy)]
struct Armed {
   renderer: usize,
   /// The view the draw clears for its window.
   view:     usize,
}

thread_local! {
   /// The GPUI renderer drawing on this thread, until it clears its target.
   static FRAME: Cell<Option<Armed>> = const { Cell::new(None) };
   /// Whether a background was drawn on this thread since last asked.
   static DRAWN: Cell<bool> = const { Cell::new(false) };
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
}

/// The word at `addr`, read without trusting that it is mapped.
pub fn read_word(addr: usize) -> Option<usize> {
   let bytes = phoenix_hook::x86::read_memory(addr, size_of::<usize>())?;
   Some(usize::from_le_bytes(bytes.try_into().ok()?))
}

/// d3d11.dll, when it is loaded.
fn d3d11_module() -> Option<usize> {
   let name = "d3d11.dll".encode_utf16().chain([0]).collect::<Vec<u16>>();
   // SAFETY: NUL-terminated UTF-16 name, looked up without loading.
   let module = unsafe { GetModuleHandleW(name.as_ptr()) }.addr();
   (module != 0).then_some(module)
}

/// The module `addr` lies in.
fn module_at(addr: usize) -> Option<usize> {
   const FROM_ADDRESS: u32 = 4;
   const UNCHANGED_REFCOUNT: u32 = 2;
   let mut module = std::ptr::null_mut();
   // SAFETY: with FROM_ADDRESS the name is only an address to look up, and
   // the module's reference count stays as it is.
   let found = unsafe {
      GetModuleHandleExW(
         FROM_ADDRESS | UNCHANGED_REFCOUNT,
         std::ptr::without_provenance(addr),
         &raw mut module,
      )
   };
   (found != 0 && !module.is_null()).then(|| module.addr())
}

/// Hooks d3d11's `ClearRenderTargetView` at `method` into slot `index`.
/// The hook goes on the method rather than the vtable because d3d11 keeps a
/// copy of the vtable in each context and rewrites it while drawing.
fn attach(method: usize, index: usize) -> Result<(), String> {
   if d3d11_module().is_none() || module_at(method) != d3d11_module() {
      return Err(format!(
         "the context clears through {method:#x}, outside d3d11.dll"
      ));
   }
   let target = std::ptr::NonNull::new(method as *mut c_void).ok_or("no clear method")?;
   let detour = std::ptr::NonNull::new((CLEAR_DETOURS[index] as *const ()).cast_mut().cast())
      .ok_or("no detour")?;
   // SAFETY: `method` is d3d11's `ClearRenderTargetView`, whose signature
   // the detour has, and the detour reads the original from the slot sunhook
   // fills before the jump.
   unsafe { phoenix_hook::Inline::attach_into(target, detour, &ORIG_CLEARS[index]) }
      .map_err(|err| format!("hooking ClearRenderTargetView: {err}"))?;
   log::info!("theme shader: hooked d3d11's ClearRenderTargetView @ {method:#x}");
   Ok(())
}

/// Hooks the clear method `context` calls, the first time it shows up.
/// False when that method couldn't be hooked.
fn hook(context: usize) -> bool {
   let slot = ctx::CLEAR_RENDER_TARGET_VIEW * size_of::<usize>();
   let Some(method) = read_word(context).and_then(|vtable| read_word(vtable + slot)) else {
      return false;
   };
   let mut hooks = CLEAR_HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((_, hooked)) = hooks.iter().find(|(seen, _)| *seen == method) {
      return hooked.is_ok();
   }
   let hooked = if hooks.len() < CLEARS {
      attach(method, hooks.len())
   } else {
      Err(format!(
         "GPUI's context clears through a {}th method, {method:#x}",
         CLEARS + 1
      ))
   };
   if let Err(err) = &hooked {
      log::warn!("theme shader: {err}, no background drawn through it");
   }
   let ok = hooked.is_ok();
   hooks.push((method, hooked));
   ok
}

/// Marks a draw of `renderer` on this thread, hooking d3d11's clear when it
/// is new. Returns false when it draws a popup or there is nothing to hook.
/// A damage rectangle left from before damage tracking was turned off would
/// have GPUI redraw only that rectangle and leave the rest of an animated
/// background behind, so an armed draw drops it and redraws everything.
///
/// # Safety
///
/// `renderer` is the `DirectXRenderer` about to draw on this thread.
pub unsafe fn arm(renderer: usize, found: &ThemeBackground) -> bool {
   let Some(clear) = found.directx else {
      return false;
   };
   if !window::takes_background(renderer) {
      return false;
   }
   let word = |offset: usize| read_word(renderer + offset).filter(|&word| word != 0);
   let (Some(view), Some(context)) = (word(clear.target), word(clear.context)) else {
      return false;
   };
   if !hook(context) {
      return false;
   }
   FRAME.set(Some(Armed { renderer, view }));
   // SAFETY: the tag is an aligned `u32` of the renderer this thread has
   // exclusive use of during its draw, at the offset the locator read from
   // `draw`'s own test; 0 is `None`.
   unsafe { std::ptr::with_exposed_provenance_mut::<u32>(renderer + clear.damage).write(0) };
   true
}

/// Ends the draw [`arm`] marked, noting when no clear went through the hook.
pub fn disarm() {
   if FRAME.take().is_some()
      && MISSED.fetch_add(1, Ordering::Relaxed) == MISSED_LIMIT
      && !TOLD_MISSED.swap(true, Ordering::Relaxed)
   {
      log::warn!(
         "theme shader: GPUI's draws stopped clearing through the hook, no background drawn"
      );
   }
}

/// Whether a background was drawn on this thread since the last call.
pub fn take_drawn() -> bool {
   DRAWN.take()
}

/// Releases the shaders of a theme that is gone. Called by renderer draws
/// while no theme has a background shader.
pub fn drop_pipeline() {
   let old = PIPELINE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
   if let Some(old) = old {
      old.release();
   }
}

/// The hook in slot `N`. It draws the background under the clear of an armed
/// draw's target only: a draw can first clear smaller textures, such as
/// what a hovered element is drawn into.
unsafe extern "system" fn clear_detour<const N: usize>(
   context: Obj,
   view: Obj,
   color: *const [f32; 4],
) {
   let entry = ORIG_CLEARS[N].load(Ordering::Acquire);
   // SAFETY: sunhook stores the original's entry before the jump goes in.
   let orig = unsafe { std::mem::transmute::<*mut c_void, ClearFn>(entry) };
   let armed = FRAME.get().filter(|armed| armed.view == view.addr());
   let Some(Armed { renderer, .. }) = armed else {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { orig(context, view, color) };
      return;
   };
   FRAME.set(None);
   MISSED.store(0, Ordering::Relaxed);
   let Some(job) = job() else {
      // SAFETY: as above.
      unsafe { orig(context, view, color) };
      return;
   };
   // An opaque clear in the theme's base color: all that shows when the
   // shader can't draw, and what it replaces when it can.
   // SAFETY: `job.fallback` outlives the call.
   unsafe { orig(context, view, &raw const job.fallback) };
   let Program::Ready(bytecode) = &job.program else {
      return;
   };
   let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| {
      // SAFETY: `context` and `view` are the live objects GPUI is clearing
      // with, on its render thread.
      unsafe { draw(context, view, renderer, &job, bytecode) }
   }));
   match drawn {
      Ok(Ok(())) => DRAWN.set(true),
      Ok(Err(err)) => fail(job.generation, &err),
      Err(_) => fail(job.generation, "drawing panicked"),
   }
}

/// Shaders and constant buffer for one device and shader generation.
struct Pipeline {
   /// Held so a new device can't reuse its address while these live.
   device:     usize,
   generation: u64,
   vertex:     usize,
   pixel:      usize,
   uniforms:   usize,
   /// Replaces the clear with the shader's color premultiplied by its alpha,
   /// and that alpha: GPUI presents through `DirectComposition` with
   /// premultiplied alpha, so a shader returning less than 1 lets the
   /// desktop show through the window.
   blend:      usize,
}

impl Pipeline {
   fn release(self) {
      // SAFETY: each is null or holds the reference this pipeline took.
      unsafe {
         release(self.blend as Obj);
         release(self.uniforms as Obj);
         release(self.pixel as Obj);
         release(self.vertex as Obj);
         release(self.device as Obj);
      }
   }
}

static PIPELINE: Mutex<Option<Pipeline>> = Mutex::new(None);

/// Builds the shaders for `device`, which this takes the reference of.
///
/// # Safety
///
/// `device` is a live `ID3D11Device`.
unsafe fn build(device: Obj, generation: u64, bytecode: &Bytecode) -> Result<Pipeline, String> {
   type CreateShaderFn = unsafe extern "system" fn(Obj, *const u8, usize, Obj, *mut Obj) -> i32;
   type CreateBufferFn =
      unsafe extern "system" fn(Obj, *const BufferDesc, *const c_void, *mut Obj) -> i32;
   const USAGE_DEFAULT: u32 = 0;
   const BIND_CONSTANT_BUFFER: u32 = 4;
   type CreateBlendFn = unsafe extern "system" fn(Obj, *const BlendDesc, *mut Obj) -> i32;
   const BLEND_ZERO: u32 = 1;
   const BLEND_ONE: u32 = 2;
   const BLEND_SRC_ALPHA: u32 = 5;
   const BLEND_OP_ADD: u32 = 1;
   const WRITE_ALL: u8 = 0b1111;
   let mut pipeline = Pipeline {
      device: device.addr(),
      generation,
      vertex: 0,
      pixel: 0,
      uniforms: 0,
      blend: 0,
   };
   let mut out = std::ptr::null_mut();
   // SAFETY: `device` is live, the bytecode slices are valid, and `out` is
   // writable. Each created object's reference moves into `pipeline`.
   unsafe {
      let hr = method::<CreateShaderFn>(device, dev::CREATE_VERTEX_SHADER)(
         device,
         bytecode.vertex.as_ptr(),
         bytecode.vertex.len(),
         std::ptr::null_mut(),
         &raw mut out,
      );
      pipeline.vertex = out.addr();
      if hr < 0 {
         pipeline.release();
         return Err(format!("CreateVertexShader failed ({hr:#x})"));
      }
      out = std::ptr::null_mut();
      let hr = method::<CreateShaderFn>(device, dev::CREATE_PIXEL_SHADER)(
         device,
         bytecode.pixel.as_ptr(),
         bytecode.pixel.len(),
         std::ptr::null_mut(),
         &raw mut out,
      );
      pipeline.pixel = out.addr();
      if hr < 0 {
         pipeline.release();
         return Err(format!("CreatePixelShader failed ({hr:#x})"));
      }
      out = std::ptr::null_mut();
      let desc = BufferDesc {
         byte_width:      u32::try_from(size_of::<Uniforms>()).unwrap_or(32),
         usage:           USAGE_DEFAULT,
         bind_flags:      BIND_CONSTANT_BUFFER,
         cpu_access:      0,
         misc_flags:      0,
         structure_bytes: 0,
      };
      let hr = method::<CreateBufferFn>(device, dev::CREATE_BUFFER)(
         device,
         &raw const desc,
         std::ptr::null(),
         &raw mut out,
      );
      pipeline.uniforms = out.addr();
      if hr < 0 {
         pipeline.release();
         return Err(format!("CreateBuffer failed ({hr:#x})"));
      }
      out = std::ptr::null_mut();
      let target = TargetBlend {
         enable:     1,
         src:        BLEND_SRC_ALPHA,
         dest:       BLEND_ZERO,
         op:         BLEND_OP_ADD,
         src_alpha:  BLEND_ONE,
         dest_alpha: BLEND_ZERO,
         op_alpha:   BLEND_OP_ADD,
         write_mask: WRITE_ALL,
      };
      let desc = BlendDesc {
         alpha_to_coverage: 0,
         independent:       0,
         targets:           [target; 8],
      };
      let hr = method::<CreateBlendFn>(device, dev::CREATE_BLEND_STATE)(
         device,
         &raw const desc,
         &raw mut out,
      );
      pipeline.blend = out.addr();
      if hr < 0 {
         pipeline.release();
         return Err(format!("CreateBlendState failed ({hr:#x})"));
      }
   }
   Ok(pipeline)
}

/// Size of the texture behind a render target view.
///
/// # Safety
///
/// `view` is a live `ID3D11RenderTargetView`.
unsafe fn view_size(view: Obj) -> Option<(u32, u32)> {
   type GetResourceFn = unsafe extern "system" fn(Obj, *mut Obj);
   type GetTypeFn = unsafe extern "system" fn(Obj, *mut u32);
   type GetDescFn = unsafe extern "system" fn(Obj, *mut Texture2dDesc);
   let mut resource = std::ptr::null_mut();
   // SAFETY: `view` is live; `GetResource` adds a reference released below,
   // and `GetDesc` is only called once the resource says it's a 2D texture,
   // whose interface extends `ID3D11Resource`'s vtable.
   unsafe {
      method::<GetResourceFn>(view, VIEW_GET_RESOURCE)(view, &raw mut resource);
      if resource.is_null() {
         return None;
      }
      let mut kind = 0;
      method::<GetTypeFn>(resource, RESOURCE_GET_TYPE)(resource, &raw mut kind);
      let mut desc = Texture2dDesc::default();
      if kind == RESOURCE_DIMENSION_TEXTURE2D {
         method::<GetDescFn>(resource, TEXTURE2D_GET_DESC)(resource, &raw mut desc);
      }
      release(resource);
      (desc.width > 0 && desc.height > 0).then_some((desc.width, desc.height))
   }
}

/// Pipeline state this draw changes, put back afterwards so GPUI's own
/// draws see exactly what they set.
struct Saved {
   targets:   [Obj; 2],
   blend:     Obj,
   factor:    [f32; 4],
   mask:      u32,
   raster:    Obj,
   viewport:  Viewport,
   viewports: u32,
   topology:  u32,
   layout:    Obj,
   vertex:    Obj,
   pixel:     Obj,
   constant:  Obj,
}

impl Saved {
   /// # Safety
   ///
   /// `c` is a live device context.
   unsafe fn take(c: Obj) -> Self {
      type GetTargetsFn = unsafe extern "system" fn(Obj, u32, *mut Obj, *mut Obj);
      type GetBlendFn = unsafe extern "system" fn(Obj, *mut Obj, *mut [f32; 4], *mut u32);
      type GetObjFn = unsafe extern "system" fn(Obj, *mut Obj);
      type GetViewportsFn = unsafe extern "system" fn(Obj, *mut u32, *mut Viewport);
      type GetTopologyFn = unsafe extern "system" fn(Obj, *mut u32);
      type GetShaderFn = unsafe extern "system" fn(Obj, *mut Obj, *mut Obj, *mut u32);
      type GetBuffersFn = unsafe extern "system" fn(Obj, u32, u32, *mut Obj);
      let mut saved = Self {
         targets:   [std::ptr::null_mut(); 2],
         blend:     std::ptr::null_mut(),
         factor:    [0.0; 4],
         mask:      0,
         raster:    std::ptr::null_mut(),
         viewport:  Viewport::default(),
         viewports: 1,
         topology:  0,
         layout:    std::ptr::null_mut(),
         vertex:    std::ptr::null_mut(),
         pixel:     std::ptr::null_mut(),
         constant:  std::ptr::null_mut(),
      };
      // SAFETY: every out pointer is valid for the count passed; each getter
      // adds a reference that `restore` gives back.
      unsafe {
         method::<GetTargetsFn>(c, ctx::OM_GET_RENDER_TARGETS)(
            c,
            1,
            &raw mut saved.targets[0],
            &raw mut saved.targets[1],
         );
         method::<GetBlendFn>(c, ctx::OM_GET_BLEND_STATE)(
            c,
            &raw mut saved.blend,
            &raw mut saved.factor,
            &raw mut saved.mask,
         );
         method::<GetObjFn>(c, ctx::RS_GET_STATE)(c, &raw mut saved.raster);
         method::<GetViewportsFn>(c, ctx::RS_GET_VIEWPORTS)(
            c,
            &raw mut saved.viewports,
            &raw mut saved.viewport,
         );
         method::<GetTopologyFn>(c, ctx::IA_GET_PRIMITIVE_TOPOLOGY)(c, &raw mut saved.topology);
         method::<GetObjFn>(c, ctx::IA_GET_INPUT_LAYOUT)(c, &raw mut saved.layout);
         method::<GetShaderFn>(c, ctx::VS_GET_SHADER)(
            c,
            &raw mut saved.vertex,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
         );
         method::<GetShaderFn>(c, ctx::PS_GET_SHADER)(
            c,
            &raw mut saved.pixel,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
         );
         method::<GetBuffersFn>(c, ctx::PS_GET_CONSTANT_BUFFERS)(c, 0, 1, &raw mut saved.constant);
      }
      saved
   }

   /// # Safety
   ///
   /// `c` is the live device context `take` read.
   unsafe fn restore(self, c: Obj) {
      // SAFETY: puts back the objects `take` read, then drops the references
      // the getters added.
      unsafe {
         set_targets(c, self.targets[0], self.targets[1]);
         method::<unsafe extern "system" fn(Obj, Obj, *const [f32; 4], u32)>(
            c,
            ctx::OM_SET_BLEND_STATE,
         )(c, self.blend, &raw const self.factor, self.mask);
         method::<unsafe extern "system" fn(Obj, Obj)>(c, ctx::RS_SET_STATE)(c, self.raster);
         method::<unsafe extern "system" fn(Obj, u32, *const Viewport)>(c, ctx::RS_SET_VIEWPORTS)(
            c,
            self.viewports.min(1),
            &raw const self.viewport,
         );
         method::<unsafe extern "system" fn(Obj, u32)>(c, ctx::IA_SET_PRIMITIVE_TOPOLOGY)(
            c,
            self.topology,
         );
         method::<unsafe extern "system" fn(Obj, Obj)>(c, ctx::IA_SET_INPUT_LAYOUT)(c, self.layout);
         set_shader(c, ctx::VS_SET_SHADER, self.vertex);
         set_shader(c, ctx::PS_SET_SHADER, self.pixel);
         set_constants(c, self.constant);
         for obj in [
            self.targets[0],
            self.targets[1],
            self.blend,
            self.raster,
            self.layout,
            self.vertex,
            self.pixel,
            self.constant,
         ] {
            release(obj);
         }
      }
   }
}

/// # Safety
///
/// `c` is a live context and `target`/`depth` are null or live views.
unsafe fn set_targets(c: Obj, target: Obj, depth: Obj) {
   let count = u32::from(!target.is_null());
   // SAFETY: forwarded from the caller; `target` is read for `count` views.
   unsafe {
      method::<unsafe extern "system" fn(Obj, u32, *const Obj, Obj)>(c, ctx::OM_SET_RENDER_TARGETS)(
         c,
         count,
         &raw const target,
         depth,
      );
   }
}

/// # Safety
///
/// `c` is a live context and `shader` is null or a live shader of the kind
/// `slot` sets.
unsafe fn set_shader(c: Obj, slot: usize, shader: Obj) {
   // SAFETY: forwarded from the caller.
   unsafe {
      method::<unsafe extern "system" fn(Obj, Obj, *const Obj, u32)>(c, slot)(
         c,
         shader,
         std::ptr::null(),
         0,
      );
   }
}

/// # Safety
///
/// `c` is a live context and `buffer` is null or a live buffer.
unsafe fn set_constants(c: Obj, buffer: Obj) {
   // SAFETY: forwarded from the caller.
   unsafe {
      method::<unsafe extern "system" fn(Obj, u32, u32, *const Obj)>(
         c,
         ctx::PS_SET_CONSTANT_BUFFERS,
      )(c, 0, 1, &raw const buffer);
   }
}

/// Draws the background into `view`.
///
/// # Safety
///
/// `c` is GPUI's live device context and `view` the render target it just
/// cleared, on the render thread.
#[expect(clippy::cast_precision_loss, reason = "render targets are far below 2^24 pixels wide")]
unsafe fn draw(
   c: Obj,
   view: Obj,
   renderer: usize,
   job: &Job,
   bytecode: &Bytecode,
) -> Result<(), String> {
   // SAFETY: `view` is live.
   let (width, height) = unsafe { view_size(view) }.ok_or("the cleared target has no 2D size")?;
   let mut slot = PIPELINE.lock().unwrap_or_else(PoisonError::into_inner);
   let mut device = std::ptr::null_mut();
   // SAFETY: `c` is live; `GetDevice` adds a reference that either moves into
   // a new pipeline or is released here.
   unsafe {
      method::<unsafe extern "system" fn(Obj, *mut Obj)>(c, ctx::GET_DEVICE)(c, &raw mut device);
   }
   if device.is_null() {
      return Err("the context has no device".to_owned());
   }
   let current = slot
      .as_ref()
      .is_some_and(|p| p.device == device.addr() && p.generation == job.generation);
   if current {
      // SAFETY: the pipeline already holds its own reference to `device`.
      unsafe { release(device) };
   } else {
      if let Some(old) = slot.take() {
         old.release();
      }
      // SAFETY: `device` is live and its reference moves into the pipeline.
      *slot = Some(unsafe { build(device, job.generation, bytecode) }?);
   }
   let (vertex, pixel, constants, blend) = slot
      .as_ref()
      .map(|p| (p.vertex as Obj, p.pixel as Obj, p.uniforms as Obj, p.blend as Obj))
      .ok_or("no pipeline")?;
   // Only this render thread replaces the pipeline, so its objects outlive
   // the draw below.
   drop(slot);
   let uniforms = window::uniforms(renderer, width, height, job.time);
   let viewport = Viewport {
      width: width as f32,
      height: height as f32,
      max_depth: 1.0,
      ..Viewport::default()
   };
   // SAFETY: `c` is live, the pipeline's objects belong to its device, and
   // every pointer passed outlives the call. State is put back afterwards.
   unsafe {
      method::<unsafe extern "system" fn(Obj, Obj, u32, *const c_void, *const c_void, u32, u32)>(
         c,
         ctx::UPDATE_SUBRESOURCE,
      )(
         c,
         constants,
         0,
         std::ptr::null(),
         (&raw const uniforms).cast(),
         0,
         0,
      );
      let saved = Saved::take(c);
      set_targets(c, view, std::ptr::null_mut());
      method::<unsafe extern "system" fn(Obj, u32, *const Viewport)>(c, ctx::RS_SET_VIEWPORTS)(
         c,
         1,
         &raw const viewport,
      );
      method::<unsafe extern "system" fn(Obj, Obj)>(c, ctx::RS_SET_STATE)(c, std::ptr::null_mut());
      method::<unsafe extern "system" fn(Obj, Obj, *const [f32; 4], u32)>(
         c,
         ctx::OM_SET_BLEND_STATE,
      )(c, blend, std::ptr::null(), u32::MAX);
      method::<unsafe extern "system" fn(Obj, Obj)>(c, ctx::IA_SET_INPUT_LAYOUT)(
         c,
         std::ptr::null_mut(),
      );
      method::<unsafe extern "system" fn(Obj, u32)>(c, ctx::IA_SET_PRIMITIVE_TOPOLOGY)(
         c,
         TOPOLOGY_TRIANGLELIST,
      );
      set_shader(c, ctx::VS_SET_SHADER, vertex);
      set_shader(c, ctx::PS_SET_SHADER, pixel);
      set_constants(c, constants);
      method::<unsafe extern "system" fn(Obj, u32, u32)>(c, ctx::DRAW)(c, 3, 0);
      saved.restore(c);
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use std::sync::Arc;

   use super::*;
   use crate::gpui_theme::shader;

   #[link(name = "d3d11")]
   unsafe extern "system" {
      fn D3D11CreateDevice(
         adapter: Obj,
         driver: u32,
         software: *mut c_void,
         flags: u32,
         levels: *const u32,
         level_count: u32,
         sdk: u32,
         device: *mut Obj,
         level: *mut u32,
         context: *mut Obj,
      ) -> i32;
   }

   type CreateTextureFn =
      unsafe extern "system" fn(Obj, *const Texture2dDesc, *const c_void, *mut Obj) -> i32;
   type CreateViewFn = unsafe extern "system" fn(Obj, Obj, *const c_void, *mut Obj) -> i32;
   type CopyFn = unsafe extern "system" fn(Obj, Obj, Obj);
   type MapFn = unsafe extern "system" fn(Obj, Obj, u32, u32, u32, *mut Mapped) -> i32;
   type UnmapFn = unsafe extern "system" fn(Obj, Obj, u32);

   /// `ID3D11Device` and `ID3D11DeviceContext` slots only the test uses.
   const CREATE_TEXTURE2D: usize = 5;
   const CREATE_RENDER_TARGET_VIEW: usize = 9;
   const COPY_RESOURCE: usize = 47;

   #[repr(C)]
   struct Mapped {
      data:        *mut u8,
      row_pitch:   u32,
      depth_pitch: u32,
   }

   /// Clears a 64x32 BGRA target on a WARP device the way the clear hook
   /// does, draws `wgsl` over it, and returns its pixel at (x, y) as BGRA.
   fn render(wgsl: &str, x: u32, y: u32) -> [u8; 4] {
      const DRIVER_WARP: u32 = 5;
      const SDK_VERSION: u32 = 7;
      const FORMAT_B8G8R8A8: u32 = 87;
      const BIND_RENDER_TARGET: u32 = 0x20;
      const USAGE_STAGING: u32 = 3;
      const CPU_READ: u32 = 0x2_0000;
      const MAP_READ: u32 = 1;
      let source = phoenix_themes::ShaderSource {
         code: wgsl.to_owned(),
         line: 1,
      };
      let hlsl = shader::translate(&source).expect("valid WGSL");
      let bytecode = shader::compile(&hlsl).expect("D3DCompile");
      let job = Job {
         generation: 1,
         program:    Program::Ready(Arc::new(bytecode)),
         fallback:   [0.0, 0.0, 0.0, 1.0],
         time:       0.0,
      };
      let Program::Ready(bytecode) = &job.program else {
         unreachable!()
      };
      let mut device = std::ptr::null_mut();
      let mut context = std::ptr::null_mut();
      let mut level = 0;
      // SAFETY: test-only D3D11 calls on objects created here, with valid
      // out pointers; every object is released at the end.
      unsafe {
         let hr = D3D11CreateDevice(
            std::ptr::null_mut(),
            DRIVER_WARP,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            SDK_VERSION,
            &raw mut device,
            &raw mut level,
            &raw mut context,
         );
         assert!(hr >= 0, "WARP device: {hr:#x}");
         let mut desc = Texture2dDesc {
            width: 64,
            height: 32,
            mip_levels: 1,
            array_size: 1,
            format: FORMAT_B8G8R8A8,
            samples: [1, 0],
            bind_flags: BIND_RENDER_TARGET,
            ..Texture2dDesc::default()
         };
         let create_texture = method::<CreateTextureFn>(device, CREATE_TEXTURE2D);
         let mut texture = std::ptr::null_mut();
         assert!(create_texture(device, &raw const desc, std::ptr::null(), &raw mut texture) >= 0);
         let mut view = std::ptr::null_mut();
         let create_view = method::<CreateViewFn>(device, CREATE_RENDER_TARGET_VIEW);
         assert!(create_view(device, texture, std::ptr::null(), &raw mut view) >= 0);
         desc.usage = USAGE_STAGING;
         desc.bind_flags = 0;
         desc.cpu_access = CPU_READ;
         let mut staging = std::ptr::null_mut();
         assert!(create_texture(device, &raw const desc, std::ptr::null(), &raw mut staging) >= 0);

         let clear = method::<ClearFn>(context, ctx::CLEAR_RENDER_TARGET_VIEW);
         clear(context, view, &raw const job.fallback);
         draw(context, view, 0, &job, bytecode).expect("draw");

         method::<CopyFn>(context, COPY_RESOURCE)(context, staging, texture);
         let mut mapped = Mapped {
            data:        std::ptr::null_mut(),
            row_pitch:   0,
            depth_pitch: 0,
         };
         let map = method::<MapFn>(context, ctx::MAP);
         assert!(map(context, staging, 0, MAP_READ, 0, &raw mut mapped) >= 0);
         let at = mapped.data.add((y * mapped.row_pitch + x * 4) as usize);
         let pixel = [*at, *at.add(1), *at.add(2), *at.add(3)];
         method::<UnmapFn>(context, ctx::UNMAP)(context, staging, 0);
         let pipeline = PIPELINE.lock().unwrap_or_else(PoisonError::into_inner).take();
         if let Some(old) = pipeline {
            old.release();
         }
         for obj in [staging, view, texture, context, device] {
            release(obj);
         }
         pixel
      }
   }

   #[test]
   fn draws_the_shader_color_premultiplied_by_its_alpha() {
      let pixel = render(
         "@fragment fn main(@builtin(position) pos: vec4f) -> @location(0) vec4f { return \
          vec4f(1.0, 0.5, 0.0, 0.25); }",
         10,
         20,
      );
      // BGRA: the shader's blue 0, green 0.5 and red 1 times its alpha 0.25,
      // then that alpha, in place of the opaque clear.
      assert_eq!(pixel, [0, 32, 64, 64]);
   }
}

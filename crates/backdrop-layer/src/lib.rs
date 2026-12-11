//! Sunbird Vulkan implicit layer: draws a theme's background image behind
//! Discord's window on Linux.
//!
//! The loader chains this layer into every Vulkan dispatch Discord creates.
//! When Discord begins a render pass (or dynamic rendering) into its
//! swapchain, the layer first lets the original begin through, then records
//! a fullscreen textured triangle into the same command buffer, under all
//! of Discord's own draws. The picture comes from the decode file the
//! runtime writes (`SUNBIRD_BACKDROP_IMAGE`: "SBIM", width, height, RGBA),
//! reloaded whenever it changes. Everything else passes through untouched.
//!
//! Registration is the runtime's job: it writes the layer manifest into the
//! Sunbird home and sets `VK_IMPLICIT_LAYER_PATH` before Discord creates
//! its Vulkan instance (see `backdrop_image` in phoenix-runtime-desktop).

#![allow(clippy::too_many_lines)]

use std::{
   collections::{
      HashMap,
      HashSet,
   },
   ffi::{
      CStr,
      c_char,
      c_void,
   },
   sync::{
      Arc,
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
   time::SystemTime,
};

type Handle = usize;
type VoidFn = unsafe extern "C" fn();
type Pfn = Option<VoidFn>;
type GetInstanceProcAddr = Option<unsafe extern "C" fn(Handle, *const c_char) -> Pfn>;
type GetDeviceProcAddr = Option<unsafe extern "C" fn(Handle, *const c_char) -> Pfn>;

const VK_SUCCESS: i32 = 0;
const VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO: u32 = 47;
const VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO: u32 = 48;
const VK_STRUCTURE_TYPE_RENDERING_INFO: u32 = 1_000_044_000;

static NEXT_GET_INSTANCE: AtomicUsize = AtomicUsize::new(0);
static INSTANCE_HANDLE: AtomicUsize = AtomicUsize::new(0);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn log_line(msg: &str) {
   static DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
   if !*DEBUG.get_or_init(|| std::env::var("SUNBIRD_BACKDROP_LAYER_DEBUG").is_ok_and(|v| v == "1"))
   {
      return;
   }
   if let Ok(path) = std::env::var("SUNBIRD_BACKDROP_LAYER_LOG")
      && let Ok(mut f) = std::fs::OpenOptions::new()
         .create(true)
         .append(true)
         .open(path)
   {
      use std::io::Write;
      let _ = writeln!(f, "{msg}");
   }
}

macro_rules! fn_addr {
   ($f:expr) => {{
      let p: *const () = $f as *const ();
      p as usize
   }};
}

fn data_addr<T>(v: &T) -> usize {
   std::ptr::addr_of!(*v) as usize
}

const unsafe fn cast<T>(addr: usize) -> T {
   unsafe { std::mem::transmute_copy(&addr) }
}

const unsafe fn read_u32(base: *const u8, off: usize) -> u32 {
   unsafe { base.add(off).cast::<u32>().read_unaligned() }
}

const unsafe fn read_handle(base: *const u8, off: usize) -> Handle {
   unsafe { base.add(off).cast::<Handle>().read_unaligned() }
}

#[repr(C)]
pub struct NegotiateVersion {
   s_type:                            u32,
   _pad0:                             u32,
   p_next:                            *mut c_void,
   loader_interface_version:          u32,
   _pad1:                             u32,
   pfn_get_instance_proc_addr:        GetInstanceProcAddr,
   pfn_get_device_proc_addr:          GetDeviceProcAddr,
   pfn_get_physical_device_proc_addr: Pfn,
}

/// Fills the loader's negotiate struct with this layer's entry points.
///
/// # Safety
/// `version` must be null or point to a live negotiate struct the loader
/// owns for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vkNegotiateLoaderLayerInterfaceVersion(
   version: *mut NegotiateVersion,
) -> i32 {
   if version.is_null() {
      return -3;
   }
   unsafe {
      if (*version).loader_interface_version > 5 {
         (*version).loader_interface_version = 5;
      }
      (*version).pfn_get_instance_proc_addr = Some(layer_get_instance_proc_addr);
      (*version).pfn_get_device_proc_addr = Some(layer_get_device_proc_addr);
      (*version).pfn_get_physical_device_proc_addr = None;
   }
   log_line(&format!(
      "negotiate pid={} version={}",
      std::process::id(),
      unsafe { (*version).loader_interface_version }
   ));
   VK_SUCCESS
}

/// Resolves instance-level entry points, handing this layer's hooks to the
/// loader.
///
/// # Safety
/// `name` must be null or a NUL-terminated string that outlives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vkGetInstanceProcAddr(instance: Handle, name: *const c_char) -> Pfn {
   unsafe { layer_get_instance_proc_addr(instance, name) }
}

/// Resolves device-level entry points, handing this layer's hooks to the
/// loader.
///
/// # Safety
/// `name` must be null or a NUL-terminated string that outlives the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vkGetDeviceProcAddr(device: Handle, name: *const c_char) -> Pfn {
   unsafe { layer_get_device_proc_addr(device, name) }
}

// ---------------------------------------------------------------------------
// Device state

#[derive(Default)]
struct Dispatch {
   create_image:                          usize,
   get_image_memory_requirements:         usize,
   allocate_memory:                       usize,
   bind_image_memory:                     usize,
   create_image_view:                     usize,
   create_sampler:                        usize,
   create_buffer:                         usize,
   get_buffer_memory_requirements:        usize,
   map_memory:                            usize,
   get_memory_fd_khr:                     usize,
   unmap_memory:                          usize,
   bind_buffer_memory:                    usize,
   create_descriptor_set_layout:          usize,
   create_descriptor_pool:                usize,
   allocate_descriptor_sets:              usize,
   update_descriptor_sets:                usize,
   create_pipeline_layout:                usize,
   create_shader_module:                  usize,
   create_graphics_pipelines:             usize,
   create_command_pool:                   usize,
   allocate_command_buffers:              usize,
   free_command_buffers:                  usize,
   destroy_command_pool:                  usize,
   begin_command_buffer:                  usize,
   end_command_buffer:                    usize,
   queue_submit:                          usize,
   queue_wait_idle:                       usize,
   device_wait_idle:                      usize,
   cmd_copy_buffer_to_image:              usize,
   cmd_pipeline_barrier:                  usize,
   cmd_bind_pipeline:                     usize,
   cmd_bind_descriptor_sets:              usize,
   cmd_set_viewport:                      usize,
   cmd_set_scissor:                       usize,
   cmd_push_constants:                    usize,
   cmd_draw:                              usize,
   destroy_image:                         usize,
   free_memory:                           usize,
   destroy_image_view:                    usize,
   destroy_sampler:                       usize,
   destroy_buffer:                        usize,
   destroy_descriptor_set_layout:         usize,
   destroy_descriptor_pool:               usize,
   destroy_pipeline_layout:               usize,
   destroy_shader_module:                 usize,
   destroy_pipeline:                      usize,
   get_physical_device_memory_properties: usize,
}

#[derive(Default)]
struct Orig {
   begin_render_pass:        usize,
   begin_render_pass2:       usize,
   begin_rendering:          usize,
   create_swapchain_khr:     usize,
   get_swapchain_images_khr: usize,
   create_framebuffer:       usize,
   destroy_framebuffer:      usize,
   destroy_swapchain_khr:    usize,
   create_image_view:        usize,
   destroy_image_view:       usize,
   get_device_queue:         usize,
   get_device_queue2:        usize,
   destroy_device:           usize,
}

struct ImgData {
   width:  u32,
   height: u32,
   rgba:   Vec<u8>,
   mtime:  (u64, u32),
}

struct GpuImage {
   image:           Handle,
   memory:          Handle,
   view:            Handle,
   sampler:         Handle,
   layout:          Handle,
   pool:            Handle,
   set:             Handle,
   pipeline_layout: Handle,
   mtime:           (u64, u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PipeKey {
   Dynamic(u32),
   Classic(Handle),
}

struct DeviceState {
   device:            Handle,
   dispatch_table:    Handle,
   physical_device:   Handle,
   next_get_device:   usize,
   next_get_instance: usize,
   filled:            bool,
   loader_resolved:   bool,
   gpu_failed_mtime:  (u64, u32),
   queue:             Handle,
   queue_family:      u32,
   d:                 Dispatch,
   orig:              Orig,
   swapchain_format:  u32,
   swapchain_extent:  (u32, u32),
   swapchain_images:  HashMap<Handle, Vec<Handle>>,
   view_image:        HashMap<Handle, Handle>,
   fb_first_view:     HashMap<Handle, Handle>,
   img:               Option<Arc<ImgData>>,
   gpu:               Option<GpuImage>,
   pipelines:         HashMap<PipeKey, Handle>,
   marker_written:    bool,
}

static DEVICES: LazyLock<Mutex<HashMap<Handle, Box<DeviceState>>>> =
   LazyLock::new(|| Mutex::new(HashMap::new()));

fn next_get_instance() -> usize {
   NEXT_GET_INSTANCE.load(Ordering::Relaxed)
}

unsafe fn next_proc_instance(instance: Handle, name: *const c_char) -> Pfn {
   let addr = next_get_instance();
   if addr == 0 {
      return None;
   }
   let get: GetInstanceProcAddr = unsafe { cast(addr) };
   get.and_then(|f| unsafe { f(instance, name) })
}

fn with_state<R>(device: Handle, f: impl FnOnce(&mut DeviceState) -> R) -> Option<R> {
   let mut map = lock(&DEVICES);
   map.get_mut(&device).map(|s| f(s))
}

fn state_has_swap_image(s: &DeviceState, image: Handle) -> bool {
   s.swapchain_images.values().any(|v| v.contains(&image))
}

fn state_is_swap_view(s: &DeviceState, view: Handle) -> bool {
   s.view_image
      .get(&view)
      .is_some_and(|img| state_has_swap_image(s, *img))
}

fn state_is_swap_fb(s: &DeviceState, fb: Handle) -> bool {
   s.fb_first_view
      .get(&fb)
      .is_some_and(|v| state_is_swap_view(s, *v))
}

// ---------------------------------------------------------------------------
// Loader chaining

type CreateInstanceFn = unsafe extern "C" fn(*const c_void, *const c_void, *mut Handle) -> i32;
type CreateDeviceFn =
   unsafe extern "C" fn(Handle, *const c_void, *const c_void, *mut Handle) -> i32;

#[expect(
   clippy::cast_ptr_alignment,
   reason = "chain nodes are read unaligned by design"
)]
const unsafe fn find_chain_info(mut info: *const u8, want: u32) -> *const u8 {
   loop {
      if info.is_null()
         || (unsafe { read_u32(info, 0) } == want && unsafe { read_u32(info, 16) } == 0)
      {
         return info;
      }
      info = unsafe { info.cast::<*const u8>().add(1).read_unaligned() };
   }
}

#[expect(
   clippy::cast_ptr_alignment,
   reason = "loader structs are unaligned by design"
)]
unsafe extern "C" fn hooked_create_instance(
   create_info: *const c_void,
   allocator: *const c_void,
   instance: *mut Handle,
) -> i32 {
   log_line("vkCreateInstance");
   let info = unsafe {
      find_chain_info(
         create_info.cast::<u8>(),
         VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
      )
   };
   if info.is_null() {
      log_line("createInstance: no loader chain info");
      return -3;
   }
   let mut walk = create_info.cast::<u8>();
   for _ in 0..6 {
      if walk.is_null() {
         break;
      }
      log_line(&format!(
         "chain node sType={} at={walk:p} w16={:#x} w24={:#x} w32={:#x}",
         unsafe { read_u32(walk, 0) },
         unsafe { read_handle(walk, 16) },
         unsafe { read_handle(walk, 24) },
         unsafe { read_handle(walk, 32) },
      ));
      walk = unsafe { walk.cast::<*const u8>().add(1).read_unaligned() };
   }
   let link = unsafe { read_handle(info, 24) as *const u8 };
   if link.is_null() {
      log_line("createInstance: null layer link");
      return -3;
   }
   let next_get = unsafe { read_handle(link, 8) };
   NEXT_GET_INSTANCE.store(next_get, Ordering::Relaxed);
   let next_create_opt = unsafe { next_proc_instance(0, c"vkCreateInstance".as_ptr()) };
   log_line(&format!(
      "createInstance: next_get={next_get:#x} next_create={next_create_opt:?}"
   ));
   let Some(next_create) = next_create_opt else {
      return -3;
   };
   let create: CreateInstanceFn = unsafe { cast(fn_addr!(next_create)) };
   // SAFETY: the chain struct is live for this call; replacing its next-get
   // with ours routes later lookups through the layer.
   unsafe {
      link
         .cast_mut()
         .cast::<Handle>()
         .add(1)
         .write_unaligned(fn_addr!(layer_get_instance_proc_addr));
   }
   let result = unsafe { create(create_info, allocator, instance) };
   if result == VK_SUCCESS && !instance.is_null() {
      INSTANCE_HANDLE.store(unsafe { *instance }, Ordering::Relaxed);
   }
   log_line(&format!("createInstance: result={result}"));
   result
}

#[expect(
   clippy::cast_ptr_alignment,
   reason = "loader structs are unaligned by design"
)]
unsafe extern "C" fn hooked_create_device(
   physical_device: Handle,
   create_info: *const c_void,
   allocator: *const c_void,
   device: *mut Handle,
) -> i32 {
   log_line("vkCreateDevice");
   let info = unsafe {
      find_chain_info(
         create_info.cast::<u8>(),
         VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
      )
   };
   if info.is_null() {
      return -3;
   }
   let link = unsafe { read_handle(info, 24) as *const u8 };
   if link.is_null() {
      return -3;
   }
   let next_get_inst = unsafe { read_handle(link, 8) };
   let next_get_dev = unsafe { read_handle(link, 16) };
   let Some(next_create) = (unsafe { next_proc_instance(0, c"vkCreateDevice".as_ptr()) }) else {
      return -3;
   };
   let create: CreateDeviceFn = unsafe { cast(fn_addr!(next_create)) };
   // SAFETY: same chain-struct contract as vkCreateInstance.
   unsafe {
      link
         .cast_mut()
         .cast::<Handle>()
         .add(1)
         .write_unaligned(fn_addr!(layer_get_instance_proc_addr));
      link
         .cast_mut()
         .cast::<Handle>()
         .add(2)
         .write_unaligned(fn_addr!(layer_get_device_proc_addr));
   }
   let result = unsafe { create(physical_device, create_info, allocator, device) };
   log_line(&format!(
      "createDevice: result={result} phys_word8={:#x} instance_global={:#x}",
      unsafe { read_handle(physical_device as *const u8, 8) },
      INSTANCE_HANDLE.load(Ordering::Relaxed)
   ));
   if result == VK_SUCCESS && !device.is_null() && unsafe { *device } != 0 {
      let dev = unsafe { *device };
      let mut state = Box::new(DeviceState {
         device: dev,
         dispatch_table: unsafe { *(dev as *const Handle) },
         physical_device,
         next_get_device: next_get_dev,
         next_get_instance: next_get_inst,
         filled: false,
         loader_resolved: false,
         gpu_failed_mtime: (0, 0),
         queue: 0,
         queue_family: 0,
         d: Dispatch::default(),
         orig: Orig::default(),
         swapchain_format: 0,
         swapchain_extent: (0, 0),
         swapchain_images: HashMap::new(),
         view_image: HashMap::new(),
         fb_first_view: HashMap::new(),
         img: None,
         gpu: None,
         pipelines: HashMap::new(),
         marker_written: false,
      });
      fill_dispatch(&mut state, next_get_dev, next_get_inst, false);
      lock(&DEVICES).insert(dev, state);
      {
         let table = unsafe { read_handle(dev as *const u8, 0) as *const u8 };
         let (slot0, slot7) = if table.is_null() {
            (0, 0)
         } else {
            (unsafe { read_handle(table, 0) }, unsafe {
               read_handle(table, 7 * 8)
            })
         };
         log_line(&format!(
            "device state ready dev={dev:#x} table={table:p} slot0={slot0:#x}({}) \
             slot7={slot7:#x}({})",
            sym_name(slot0),
            sym_name(slot7)
         ));
      }
   }
   result
}

fn sym_name(addr: usize) -> String {
   #[repr(C)]
   struct DlInfo {
      fname: *const c_char,
      fbase: *mut c_void,
      sname: *const c_char,
      saddr: *mut c_void,
   }
   unsafe extern "C" {
      fn dladdr(addr: *const c_void, info: *mut DlInfo) -> i32;
   }
   let mut info = DlInfo {
      fname: std::ptr::null(),
      fbase: std::ptr::null_mut(),
      sname: std::ptr::null(),
      saddr: std::ptr::null_mut(),
   };
   let rc = unsafe { dladdr(addr as *const c_void, &raw mut info) };
   if rc == 0 {
      return "?".to_owned();
   }
   let file = if info.fname.is_null() {
      "?".to_owned()
   } else {
      unsafe { CStr::from_ptr(info.fname) }
         .to_string_lossy()
         .rsplit('/')
         .next()
         .unwrap_or("?")
         .to_owned()
   };
   if info.sname.is_null() {
      return file;
   }
   format!(
      "{}:{}",
      file,
      unsafe { CStr::from_ptr(info.sname) }.to_string_lossy()
   )
}

fn loader_proc_addr(symbol: &str) -> usize {
   unsafe extern "C" {
      fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
      fn dlsym(handle: *mut c_void, symbol: *const c_char) -> usize;
   }
   static LIB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
   let lib = *LIB.get_or_init(|| unsafe { dlopen(c"libvulkan.so.1".as_ptr(), 0x102) as usize });
   if lib == 0 {
      return 0;
   }
   let Ok(symbol) = std::ffi::CString::new(symbol) else {
      return 0;
   };
   unsafe { dlsym(lib as *mut c_void, symbol.as_ptr()) }
}

fn fill_dispatch(
   state: &mut DeviceState,
   next_get_dev: usize,
   next_get_inst: usize,
   prefer_loader: bool,
) {
   let loader_get_dev = if prefer_loader {
      loader_proc_addr("vkGetDeviceProcAddr")
   } else {
      0
   };
   let get_dev: GetDeviceProcAddr = if loader_get_dev != 0 {
      unsafe { cast(loader_get_dev) }
   } else {
      unsafe { cast(next_get_dev) }
   };
   let lookup = |name: &[u8]| -> usize {
      if let Ok(s) = std::str::from_utf8(name) {
         let entry = loader_proc_addr(s.trim_end_matches('\0'));
         if entry != 0 {
            return entry;
         }
      }
      get_dev.map_or(0, |f| {
         unsafe { f(state.device, name.as_ptr().cast::<c_char>()) }.map_or(0, |p| fn_addr!(p))
      })
   };
   let d = &mut state.d;
   d.create_image = lookup(b"vkCreateImage\0");
   d.get_image_memory_requirements = lookup(b"vkGetImageMemoryRequirements\0");
   d.allocate_memory = lookup(b"vkAllocateMemory\0");
   d.bind_image_memory = lookup(b"vkBindImageMemory\0");
   d.create_image_view = lookup(b"vkCreateImageView\0");
   d.create_sampler = lookup(b"vkCreateSampler\0");
   d.create_buffer = lookup(b"vkCreateBuffer\0");
   d.get_buffer_memory_requirements = lookup(b"vkGetBufferMemoryRequirements\0");
   d.map_memory = lookup(b"vkMapMemory\0");
   d.unmap_memory = lookup(b"vkUnmapMemory\0");
   // Loader entry points trampoline through the loader's handle unwrapping,
   // which the raw ICD entries captured above do not survive for map/unmap
   // on some drivers; prefer them when present.
   let loader_map = loader_proc_addr("vkMapMemory");
   if loader_map != 0 {
      d.map_memory = loader_map;
   }
   let loader_unmap = loader_proc_addr("vkUnmapMemory");
   if loader_unmap != 0 {
      d.unmap_memory = loader_unmap;
   }
   d.get_memory_fd_khr = lookup(b"vkGetMemoryFdKHR\0");
   d.bind_buffer_memory = lookup(b"vkBindBufferMemory\0");
   d.create_descriptor_set_layout = lookup(b"vkCreateDescriptorSetLayout\0");
   d.create_descriptor_pool = lookup(b"vkCreateDescriptorPool\0");
   d.allocate_descriptor_sets = lookup(b"vkAllocateDescriptorSets\0");
   d.update_descriptor_sets = lookup(b"vkUpdateDescriptorSets\0");
   d.create_pipeline_layout = lookup(b"vkCreatePipelineLayout\0");
   d.create_shader_module = lookup(b"vkCreateShaderModule\0");
   d.create_graphics_pipelines = lookup(b"vkCreateGraphicsPipelines\0");
   d.create_command_pool = lookup(b"vkCreateCommandPool\0");
   d.allocate_command_buffers = lookup(b"vkAllocateCommandBuffers\0");
   d.free_command_buffers = lookup(b"vkFreeCommandBuffers\0");
   d.destroy_command_pool = lookup(b"vkDestroyCommandPool\0");
   d.begin_command_buffer = lookup(b"vkBeginCommandBuffer\0");
   d.end_command_buffer = lookup(b"vkEndCommandBuffer\0");
   d.queue_submit = lookup(b"vkQueueSubmit\0");
   d.queue_wait_idle = lookup(b"vkQueueWaitIdle\0");
   d.device_wait_idle = lookup(b"vkDeviceWaitIdle\0");
   d.cmd_copy_buffer_to_image = lookup(b"vkCmdCopyBufferToImage\0");
   d.cmd_pipeline_barrier = lookup(b"vkCmdPipelineBarrier\0");
   d.cmd_bind_pipeline = lookup(b"vkCmdBindPipeline\0");
   d.cmd_bind_descriptor_sets = lookup(b"vkCmdBindDescriptorSets\0");
   d.cmd_set_viewport = lookup(b"vkCmdSetViewport\0");
   d.cmd_set_scissor = lookup(b"vkCmdSetScissor\0");
   d.cmd_push_constants = lookup(b"vkCmdPushConstants\0");
   d.cmd_draw = lookup(b"vkCmdDraw\0");
   d.destroy_image = lookup(b"vkDestroyImage\0");
   d.free_memory = lookup(b"vkFreeMemory\0");
   d.destroy_image_view = lookup(b"vkDestroyImageView\0");
   d.destroy_sampler = lookup(b"vkDestroySampler\0");
   d.destroy_buffer = lookup(b"vkDestroyBuffer\0");
   d.destroy_descriptor_set_layout = lookup(b"vkDestroyDescriptorSetLayout\0");
   d.destroy_descriptor_pool = lookup(b"vkDestroyDescriptorPool\0");
   d.destroy_pipeline_layout = lookup(b"vkDestroyPipelineLayout\0");
   d.destroy_shader_module = lookup(b"vkDestroyShaderModule\0");
   d.destroy_pipeline = lookup(b"vkDestroyPipeline\0");
   let get_inst: GetInstanceProcAddr = unsafe { cast(next_get_inst) };
   if let Some(f) = get_inst
      && let Some(p) = unsafe {
         f(
            INSTANCE_HANDLE.load(Ordering::Relaxed),
            c"vkGetPhysicalDeviceMemoryProperties".as_ptr(),
         )
      }
   {
      d.get_physical_device_memory_properties = fn_addr!(p);
   }
   let get_dev_chain: GetDeviceProcAddr = unsafe { cast(next_get_dev) };
   let lookup = |name: &[u8]| -> usize {
      get_dev_chain.map_or(0, |f| {
         unsafe { f(state.device, name.as_ptr().cast::<c_char>()) }.map_or(0, |p| fn_addr!(p))
      })
   };
   let o = &mut state.orig;
   o.begin_render_pass = lookup(b"vkCmdBeginRenderPass\0");
   o.begin_render_pass2 = lookup(b"vkCmdBeginRenderPass2\0");
   if o.begin_render_pass2 == 0 {
      o.begin_render_pass2 = lookup(b"vkCmdBeginRenderPass2KHR\0");
   }
   o.begin_rendering = lookup(b"vkCmdBeginRendering\0");
   if o.begin_rendering == 0 {
      o.begin_rendering = lookup(b"vkCmdBeginRenderingKHR\0");
   }
   o.create_swapchain_khr = lookup(b"vkCreateSwapchainKHR\0");
   o.get_swapchain_images_khr = lookup(b"vkGetSwapchainImagesKHR\0");
   o.create_framebuffer = lookup(b"vkCreateFramebuffer\0");
   o.destroy_framebuffer = lookup(b"vkDestroyFramebuffer\0");
   o.destroy_swapchain_khr = lookup(b"vkDestroySwapchainKHR\0");
   o.create_image_view = lookup(b"vkCreateImageView\0");
   o.destroy_image_view = lookup(b"vkDestroyImageView\0");
   o.get_device_queue = lookup(b"vkGetDeviceQueue\0");
   o.get_device_queue2 = lookup(b"vkGetDeviceQueue2\0");
   if o.get_device_queue2 == 0 {
      o.get_device_queue2 = lookup(b"vkGetDeviceQueue2KHR\0");
   }
   o.destroy_device = lookup(b"vkDestroyDevice\0");
   log_line(&format!(
      "dispatch createImage={:#x}({}) createBuffer={:#x} createImageView={:#x} allocMem={:#x} \
       createSwapchain={:#x} map={:#x}({}) unmap={:#x}({}) commit={:#x} pool={:#x}({}) \
       allocCmd={:#x}({}) begin={:#x}({})",
      d.create_image,
      sym_name(d.create_image),
      d.create_buffer,
      d.create_image_view,
      d.allocate_memory,
      state.orig.create_swapchain_khr,
      d.map_memory,
      sym_name(d.map_memory),
      d.unmap_memory,
      sym_name(d.unmap_memory),
      lookup(b"vkCommitMemoryUpdatesEXT\0"),
      d.create_command_pool,
      sym_name(d.create_command_pool),
      d.allocate_command_buffers,
      sym_name(d.allocate_command_buffers),
      d.begin_command_buffer,
      sym_name(d.begin_command_buffer)
   ));
   state.filled = true;
}

unsafe extern "C" fn layer_get_instance_proc_addr(instance: Handle, name: *const c_char) -> Pfn {
   if name.is_null() {
      return None;
   }
   let cname = unsafe { CStr::from_ptr(name) };
   log_line(&format!(
      "getInstanceProcAddr pid={} name={}",
      std::process::id(),
      cname.to_string_lossy()
   ));
   match cname.to_bytes() {
      b"vkCreateInstance" => Some(unsafe { cast(fn_addr!(hooked_create_instance)) }),
      b"vkCreateDevice" => Some(unsafe { cast(fn_addr!(hooked_create_device)) }),
      b"vkCreateSwapchainKHR" => Some(unsafe { cast(fn_addr!(hooked_create_swapchain)) }),
      b"vkGetSwapchainImagesKHR" => Some(unsafe { cast(fn_addr!(hooked_get_swapchain_images)) }),
      b"vkCreateImageView" => Some(unsafe { cast(fn_addr!(hooked_create_image_view)) }),
      b"vkCreateFramebuffer" => Some(unsafe { cast(fn_addr!(hooked_create_framebuffer)) }),
      b"vkCmdBeginRenderPass" => Some(unsafe { cast(fn_addr!(hooked_begin_render_pass)) }),
      b"vkCmdBeginRenderPass2" | b"vkCmdBeginRenderPass2KHR" => {
         Some(unsafe { cast(fn_addr!(hooked_begin_render_pass2)) })
      },
      b"vkCmdBeginRendering" | b"vkCmdBeginRenderingKHR" => {
         Some(unsafe { cast(fn_addr!(hooked_begin_rendering)) })
      },
      _ => unsafe { next_proc_instance(instance, name) },
   }
}

unsafe extern "C" fn layer_get_device_proc_addr(device: Handle, name: *const c_char) -> Pfn {
   static QUERY_COUNT: AtomicUsize = AtomicUsize::new(0);
   if name.is_null() {
      return None;
   }
   let cname = unsafe { CStr::from_ptr(name) };
   let n = QUERY_COUNT.fetch_add(1, Ordering::Relaxed);
   if n < 25
      || cname.to_bytes().contains(&b'C')
         && (cname.to_bytes().starts_with(b"vkCreate")
            || cname.to_bytes().starts_with(b"vkGetSwapchain")
            || cname.to_bytes().starts_with(b"vkCmdBegin"))
   {
      log_line(&format!(
         "getDeviceProcAddr pid={} name={}",
         std::process::id(),
         cname.to_string_lossy()
      ));
   }
   let hooked: Option<Pfn> = match cname.to_bytes() {
      b"vkCmdBeginRenderPass" => Some(unsafe { cast(fn_addr!(hooked_begin_render_pass)) }),
      b"vkCmdBeginRenderPass2" | b"vkCmdBeginRenderPass2KHR" => {
         Some(unsafe { cast(fn_addr!(hooked_begin_render_pass2)) })
      },
      b"vkCmdBeginRendering" | b"vkCmdBeginRenderingKHR" => {
         Some(unsafe { cast(fn_addr!(hooked_begin_rendering)) })
      },
      b"vkCreateSwapchainKHR" => Some(unsafe { cast(fn_addr!(hooked_create_swapchain)) }),
      b"vkGetSwapchainImagesKHR" => Some(unsafe { cast(fn_addr!(hooked_get_swapchain_images)) }),
      b"vkCreateFramebuffer" => Some(unsafe { cast(fn_addr!(hooked_create_framebuffer)) }),
      b"vkDestroyFramebuffer" => Some(unsafe { cast(fn_addr!(hooked_destroy_framebuffer)) }),
      b"vkDestroySwapchainKHR" => Some(unsafe { cast(fn_addr!(hooked_destroy_swapchain)) }),
      b"vkCreateImageView" => Some(unsafe { cast(fn_addr!(hooked_create_image_view)) }),
      b"vkDestroyImageView" => Some(unsafe { cast(fn_addr!(hooked_destroy_image_view)) }),
      b"vkGetDeviceQueue" => Some(unsafe { cast(fn_addr!(hooked_get_device_queue)) }),
      b"vkGetDeviceQueue2" | b"vkGetDeviceQueue2KHR" => {
         Some(unsafe { cast(fn_addr!(hooked_get_device_queue2)) })
      },
      b"vkDestroyDevice" => Some(unsafe { cast(fn_addr!(hooked_destroy_device)) }),
      _ => None,
   };
   if let Some(p) = hooked {
      return p;
   }
   let next = {
      let map = lock(&DEVICES);
      map.get(&device).map_or(0, |s| s.next_get_device)
   };
   if next == 0 {
      return None;
   }
   let get: GetDeviceProcAddr = unsafe { cast(next) };
   get.and_then(|f| unsafe { f(device, name) })
}

// ---------------------------------------------------------------------------
// Intercepted calls that only track handles

type BeginRenderPassFn = unsafe extern "C" fn(Handle, *const u8, u32);
type BeginRenderingFn = unsafe extern "C" fn(Handle, *const u8);
type CreateSwapchainFn = unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32;
type GetSwapchainImagesFn = unsafe extern "C" fn(Handle, Handle, *mut u32, *mut Handle) -> i32;
type CreateFramebufferFn =
   unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32;
type DestroyFramebufferFn = unsafe extern "C" fn(Handle, Handle, *const c_void);
type DestroySwapchainFn = unsafe extern "C" fn(Handle, Handle, *const c_void);
type CreateImageViewFn = unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32;
type DestroyImageViewFn = unsafe extern "C" fn(Handle, Handle, *const c_void);
type GetDeviceQueueFn = unsafe extern "C" fn(Handle, u32, u32, *mut Handle);
type GetDeviceQueue2Fn = unsafe extern "C" fn(Handle, *const u8, *mut Handle);
type DestroyDeviceFn = unsafe extern "C" fn(Handle, *const c_void);

unsafe extern "C" fn hooked_get_device_queue(
   device: Handle,
   family: u32,
   index: u32,
   queue: *mut Handle,
) {
   let orig = with_state(device, |s| s.orig.get_device_queue).unwrap_or(0);
   if orig != 0 {
      let f: GetDeviceQueueFn = unsafe { cast(orig) };
      unsafe { f(device, family, index, queue) };
   }
   if !queue.is_null() {
      let q = unsafe { *queue };
      with_state(device, |s| {
         s.queue = q;
         s.queue_family = family;
      });
   }
}

unsafe extern "C" fn hooked_get_device_queue2(device: Handle, info: *const u8, queue: *mut Handle) {
   let orig = with_state(device, |s| s.orig.get_device_queue2).unwrap_or(0);
   if orig != 0 {
      let f: GetDeviceQueue2Fn = unsafe { cast(orig) };
      unsafe { f(device, info, queue) };
   }
   if !queue.is_null() && !info.is_null() {
      let family = unsafe { read_u32(info, 16) };
      let q = unsafe { *queue };
      with_state(device, |s| {
         s.queue = q;
         s.queue_family = family;
      });
   }
}

unsafe extern "C" fn hooked_create_swapchain(
   device: Handle,
   info: *const u8,
   allocator: *const c_void,
   swapchain: *mut Handle,
) -> i32 {
   log_line(&format!("hit createSwapchain pid={}", std::process::id()));
   let orig = with_state(device, |s| s.orig.create_swapchain_khr).unwrap_or(0);
   let f: CreateSwapchainFn = unsafe { cast(orig) };
   let result = unsafe { f(device, info, allocator, swapchain) };
   if result == VK_SUCCESS && !info.is_null() {
      let format = unsafe { read_u32(info, 36) };
      let extent = (unsafe { read_u32(info, 44) }, unsafe { read_u32(info, 48) });
      with_state(device, |s| {
         s.swapchain_format = format;
         s.swapchain_extent = extent;
      });
      log_line(&format!(
         "createSwapchain extent={}x{} format={format}",
         extent.0, extent.1
      ));
   }
   result
}

unsafe extern "C" fn hooked_get_swapchain_images(
   device: Handle,
   swapchain: Handle,
   count: *mut u32,
   images: *mut Handle,
) -> i32 {
   log_line(&format!(
      "hit getSwapchainImages pid={}",
      std::process::id()
   ));
   let orig = with_state(device, |s| s.orig.get_swapchain_images_khr).unwrap_or(0);
   let f: GetSwapchainImagesFn = unsafe { cast(orig) };
   let result = unsafe { f(device, swapchain, count, images) };
   if result == VK_SUCCESS && !count.is_null() && !images.is_null() {
      let n = unsafe { *count };
      let captured: Vec<Handle> = (0..n)
         .map(|i| unsafe { images.add(i as usize).read_unaligned() })
         .collect();
      with_state(device, |s| {
         let total: usize = {
            s.swapchain_images.insert(swapchain, captured.clone());
            s.swapchain_images.values().map(Vec::len).sum()
         };
         log_line(&format!(
            "track images pid={} total={} handles={captured:x?}",
            std::process::id(),
            total,
         ));
      });
   }
   result
}

unsafe extern "C" fn hooked_create_image_view(
   device: Handle,
   info: *const u8,
   allocator: *const c_void,
   view: *mut Handle,
) -> i32 {
   log_line(&format!("hit createImageView pid={}", std::process::id()));
   let orig = with_state(device, |s| s.orig.create_image_view).unwrap_or(0);
   let f: CreateImageViewFn = unsafe { cast(orig) };
   let result = unsafe { f(device, info, allocator, view) };
   if result == VK_SUCCESS && !info.is_null() && !view.is_null() {
      let image = unsafe { read_handle(info, 24) };
      let v = unsafe { *view };
      let (known, views) = {
         let mut map = lock(&DEVICES);
         let known = map.values().any(|s| state_has_swap_image(s, image));
         for s in map.values_mut() {
            if s.device == device || state_has_swap_image(s, image) {
               s.view_image.insert(v, image);
            }
         }
         let views = map.get(&device).map_or(0, |s| s.view_image.len());
         drop(map);
         (known, views)
      };
      log_line(&format!(
         "track view pid={} view={v:#x} image={image:#x} in_images={known} views={views}",
         std::process::id()
      ));
   }
   result
}

unsafe extern "C" fn hooked_destroy_image_view(
   device: Handle,
   view: Handle,
   allocator: *const c_void,
) {
   {
      let mut map = lock(&DEVICES);
      for s in map.values_mut() {
         s.view_image.remove(&view);
      }
   }
   let orig = with_state(device, |s| s.orig.destroy_image_view).unwrap_or(0);
   if orig != 0 {
      let f: DestroyImageViewFn = unsafe { cast(orig) };
      unsafe { f(device, view, allocator) };
   }
}

#[expect(
   clippy::cast_ptr_alignment,
   reason = "framebuffer attachments are read unaligned by design"
)]
unsafe extern "C" fn hooked_create_framebuffer(
   device: Handle,
   info: *const u8,
   allocator: *const c_void,
   framebuffer: *mut Handle,
) -> i32 {
   log_line(&format!("hit createFramebuffer pid={}", std::process::id()));
   let orig = with_state(device, |s| s.orig.create_framebuffer).unwrap_or(0);
   let f: CreateFramebufferFn = unsafe { cast(orig) };
   let result = unsafe { f(device, info, allocator, framebuffer) };
   if result == VK_SUCCESS && !info.is_null() && !framebuffer.is_null() {
      let count = unsafe { read_u32(info, 32) } as usize;
      let attachments = unsafe { info.cast::<Handle>().add(5).read_unaligned() as *const Handle };
      let first = if count > 0 && !attachments.is_null() {
         unsafe { attachments.read_unaligned() }
      } else {
         0
      };
      let fb = unsafe { *framebuffer };
      let (known, fbs) = {
         let mut map = lock(&DEVICES);
         let known = map.values().any(|s| state_is_swap_view(s, first));
         for s in map.values_mut() {
            if s.device == device || state_is_swap_view(s, first) {
               s.fb_first_view.insert(fb, first);
            }
         }
         let fbs = map.get(&device).map_or(0, |s| s.fb_first_view.len());
         drop(map);
         (known, fbs)
      };
      log_line(&format!(
         "track fb pid={} fb={fb:#x} first={first:#x} first_in_views={known} fbs={fbs}",
         std::process::id()
      ));
   }
   result
}

unsafe extern "C" fn hooked_destroy_framebuffer(
   device: Handle,
   framebuffer: Handle,
   allocator: *const c_void,
) {
   with_state(device, |s| {
      s.fb_first_view.remove(&framebuffer);
   });
   let orig = with_state(device, |s| s.orig.destroy_framebuffer).unwrap_or(0);
   if orig != 0 {
      let f: DestroyFramebufferFn = unsafe { cast(orig) };
      unsafe { f(device, framebuffer, allocator) };
   }
}

unsafe extern "C" fn hooked_destroy_swapchain(
   device: Handle,
   swapchain: Handle,
   allocator: *const c_void,
) {
   log_line(&format!(
      "hit destroySwapchain pid={} swap={swapchain:#x}",
      std::process::id()
   ));
   with_state(device, |s| {
      let images = s.swapchain_images.remove(&swapchain);
      if let Some(images) = images {
         s.view_image.retain(|_, img| !images.contains(img));
         let live_views: HashSet<Handle> = s.view_image.keys().copied().collect();
         s.fb_first_view.retain(|_, v| live_views.contains(v));
      }
   });
   let orig = with_state(device, |s| s.orig.destroy_swapchain_khr).unwrap_or(0);
   if orig != 0 {
      let f: DestroySwapchainFn = unsafe { cast(orig) };
      unsafe { f(device, swapchain, allocator) };
   }
}

unsafe extern "C" fn hooked_destroy_device(device: Handle, allocator: *const c_void) {
   let orig = with_state(device, |s| s.orig.destroy_device).unwrap_or(0);
   let removed = lock(&DEVICES).remove(&device);
   if let Some(mut state) = removed {
      destroy_gpu_image(&mut state);
      for p in state.pipelines.values() {
         destroy_handle(state.d.destroy_pipeline, device, *p);
      }
   }
   if orig != 0 {
      let f: DestroyDeviceFn = unsafe { cast(orig) };
      unsafe { f(device, allocator) };
   }
}

// ---------------------------------------------------------------------------
// Begin-pass hooks: chain, then draw the background under the app's draws.

fn device_of(cmd: Handle) -> Option<Handle> {
   // Loader dispatchable handles start with their device's dispatch table
   // pointer, shared by every command buffer from that device.
   if cmd == 0 {
      return lock(&DEVICES).keys().next().copied();
   }
   let table = unsafe { *(cmd as *const Handle) };
   let map = lock(&DEVICES);
   map.iter()
      .find(|(_, s)| s.dispatch_table == table)
      .map(|(d, _)| *d)
      .or_else(|| map.keys().next().copied())
}

unsafe extern "C" fn hooked_begin_render_pass(cmd: Handle, info: *const u8, contents: u32) {
   let device = device_of(cmd);
   let orig = device
      .and_then(|d| with_state(d, |s| s.orig.begin_render_pass))
      .unwrap_or(0);
   if orig != 0 {
      let f: BeginRenderPassFn = unsafe { cast(orig) };
      unsafe { f(cmd, info, contents) };
   }
   if info.is_null() {
      return;
   }
   let framebuffer = unsafe { read_handle(info, 24) };
   let render_pass = unsafe { read_handle(info, 16) };
   let w = unsafe { read_u32(info, 40) };
   let h = unsafe { read_u32(info, 44) };
   {
      static RP_CALLS: AtomicUsize = AtomicUsize::new(0);
      let n = RP_CALLS.fetch_add(1, Ordering::Relaxed);
      if n < 20 {
         let extents: Vec<String> = {
            let map = lock(&DEVICES);
            map.values()
               .map(|s| format!("{:?}", s.swapchain_extent))
               .collect()
         };
         log_line(&format!(
            "beginRP pid={} fb={framebuffer:#x} area={w}x{h} extents={extents:?}",
            std::process::id()
         ));
      }
   }
   let owner = {
      let found = {
         let map = lock(&DEVICES);
         map.iter()
            .find(|(_, s)| state_is_swap_fb(s, framebuffer))
            .map(|(d, _)| *d)
      };
      found.or_else(|| {
         let map = lock(&DEVICES);
         map.iter()
            .find(|(_, s)| s.swapchain_extent == (w, h) && w >= 256 && h >= 256)
            .map(|(d, _)| *d)
      })
   };
   if let Some(d) = owner {
      log_line("beginRP swap=true");
      draw_background(cmd, d, PipeKey::Classic(render_pass), w, h);
   }
}

unsafe extern "C" fn hooked_begin_render_pass2(cmd: Handle, info: *const u8) {
   let device = device_of(cmd);
   let orig = device
      .and_then(|d| with_state(d, |s| s.orig.begin_render_pass2))
      .unwrap_or(0);
   if orig != 0 {
      let f: BeginRenderingFn = unsafe { cast(orig) };
      unsafe { f(cmd, info) };
   }
   if info.is_null() {
      return;
   }
   let framebuffer = unsafe { read_handle(info, 24) };
   let render_pass = unsafe { read_handle(info, 16) };
   let w = unsafe { read_u32(info, 40) };
   let h = unsafe { read_u32(info, 44) };
   let owner = {
      let map = lock(&DEVICES);
      map.iter()
         .find(|(_, s)| state_is_swap_fb(s, framebuffer))
         .map(|(d, _)| *d)
   };
   if let Some(d) = owner {
      log_line("beginRP2 swap=true");
      draw_background(cmd, d, PipeKey::Classic(render_pass), w, h);
   }
}

#[expect(
   clippy::cast_ptr_alignment,
   reason = "rendering attachments are read unaligned by design"
)]
unsafe extern "C" fn hooked_begin_rendering(cmd: Handle, info: *const u8) {
   {
      static ENTRY_CALLS: AtomicUsize = AtomicUsize::new(0);
      let n = ENTRY_CALLS.fetch_add(1, Ordering::Relaxed);
      if n < 20 {
         let (stype, count) = if info.is_null() {
            (0, 0)
         } else {
            (unsafe { read_u32(info, 0) }, unsafe { read_u32(info, 48) })
         };
         log_line(&format!(
            "beginRendering ENTRY pid={} sType={stype} colorAtt={count}",
            std::process::id()
         ));
      }
   }
   let device = device_of(cmd);
   let orig = device
      .and_then(|d| with_state(d, |s| s.orig.begin_rendering))
      .unwrap_or(0);
   if orig != 0 {
      let f: BeginRenderingFn = unsafe { cast(orig) };
      unsafe { f(cmd, info) };
   }
   if info.is_null() || unsafe { read_u32(info, 0) } != VK_STRUCTURE_TYPE_RENDERING_INFO {
      return;
   }
   let w = unsafe { read_u32(info, 32) };
   let h = unsafe { read_u32(info, 36) };
   if unsafe { read_u32(info, 48) } == 0 {
      return;
   }
   let attachments = unsafe { info.cast::<Handle>().add(7).read_unaligned() as *const u8 };
   if attachments.is_null() {
      return;
   }
   let view = unsafe { read_handle(attachments, 16) };
   let owner = {
      let map = lock(&DEVICES);
      map.iter()
         .find(|(_, s)| state_is_swap_view(s, view))
         .map(|(d, _)| *d)
   };
   {
      static CALLS: AtomicUsize = AtomicUsize::new(0);
      let n = CALLS.fetch_add(1, Ordering::Relaxed);
      if n < 20 {
         let counts: Vec<String> = {
            let map = lock(&DEVICES);
            map.values()
               .map(|s| {
                  format!(
                     "views={} swapviews={} images={}",
                     s.view_image.len(),
                     s.view_image
                        .keys()
                        .filter(|v| state_is_swap_view(s, **v))
                        .count(),
                     s.swapchain_images.values().map(Vec::len).sum::<usize>()
                  )
               })
               .collect()
         };
         log_line(&format!(
            "beginRendering pid={} view={view:#x} swap={} {}",
            std::process::id(),
            owner.is_some(),
            counts.join(" | ")
         ));
      }
   }
   if let Some(d) = owner {
      log_line("beginRendering swap=true");
      let format = with_state(d, |s| s.swapchain_format).unwrap_or(0);
      draw_background(cmd, d, PipeKey::Dynamic(format), w, h);
   }
}

// ---------------------------------------------------------------------------
// Image load + GPU upload

fn image_file() -> Option<String> {
   std::env::var("SUNBIRD_BACKDROP_IMAGE")
      .ok()
      .filter(|s| !s.is_empty())
}

fn mtime_of(path: &str) -> (u64, u32) {
   std::fs::metadata(path)
      .and_then(|m| m.modified())
      .ok()
      .map_or((0, 0), |t| {
         let dur = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
         (dur.as_secs(), dur.subsec_nanos())
      })
}

fn load_image_file(path: &str) -> Option<ImgData> {
   let bytes = std::fs::read(path).ok()?;
   if bytes.len() < 12 || &bytes[0..4] != b"SBIM" {
      return None;
   }
   let width = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
   let height = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
   if width == 0 || height == 0 || bytes.len() < 12 + (width as usize) * (height as usize) * 4 {
      return None;
   }
   Some(ImgData {
      width,
      height,
      rgba: bytes[12..12 + (width as usize) * (height as usize) * 4].to_vec(),
      mtime: mtime_of(path),
   })
}

fn refresh_image(state: &mut DeviceState) {
   let Some(path) = image_file() else { return };
   let current = mtime_of(&path);
   if state.img.as_ref().is_some_and(|i| i.mtime == current) {
      return;
   }
   if let Some(loaded) = load_image_file(&path) {
      log_line(&format!(
         "image reloaded {}x{}",
         loaded.width, loaded.height
      ));
      state.img = Some(Arc::new(loaded));
      destroy_gpu_image(state);
   }
}

fn destroy_handle(addr: usize, device: Handle, handle: Handle) {
   if addr == 0 || handle == 0 {
      return;
   }
   let f: unsafe extern "C" fn(Handle, Handle, *const c_void) = unsafe { cast(addr) };
   // SAFETY: addr is a dispatch-table entry captured at device creation and
   // handle is an object this layer created on that device (or 0, skipped).
   unsafe { f(device, handle, std::ptr::null()) };
}

fn destroy_gpu_image(state: &mut DeviceState) {
   if let Some(gpu) = state.gpu.take() {
      let d = &state.d;
      destroy_handle(d.destroy_descriptor_pool, state.device, gpu.pool);
      destroy_handle(d.destroy_descriptor_set_layout, state.device, gpu.layout);
      destroy_handle(d.destroy_pipeline_layout, state.device, gpu.pipeline_layout);
      destroy_handle(d.destroy_sampler, state.device, gpu.sampler);
      destroy_handle(d.destroy_image_view, state.device, gpu.view);
      destroy_handle(d.destroy_image, state.device, gpu.image);
      if gpu.memory != 0 && d.free_memory != 0 {
         let f: unsafe extern "C" fn(Handle, Handle, *const c_void) =
            unsafe { cast(d.free_memory) };
         unsafe { f(state.device, gpu.memory, std::ptr::null()) };
      }
   }
}

// Binary layout helpers; offsets verified against vulkan_core.h.
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
   buf[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}
fn put_u64(buf: &mut [u8], off: usize, v: u64) {
   buf[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}
fn put_f32(buf: &mut [u8], off: usize, v: f32) {
   buf[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}
fn put_handle(buf: &mut [u8], off: usize, v: Handle) {
   buf[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}
fn put_ptr(buf: &mut [u8], off: usize, v: usize) {
   buf[off..off + 8].copy_from_slice(&v.to_ne_bytes());
}

fn find_memory_type(state: &DeviceState, type_bits: u32, props: u32, size: u64) -> Option<u32> {
   // Preferred: the physical device's own dispatch table slot for
   // vkGetPhysicalDeviceMemoryProperties (index 9 in the instance dispatch
   // table), which expects the loader handle we hold.
   unsafe {
      let table = read_handle(state.physical_device as *const u8, 0) as *const u8;
      if !table.is_null() {
         let slot = read_handle(table, 9 * 8);
         log_line(&format!("phys dispatch table={table:p} slot9={slot:#x}"));
         if slot != 0 {
            let get_props: unsafe extern "C" fn(Handle, *mut u8) = cast(slot);
            let mut mem = [0_u8; 1024];
            get_props(state.physical_device, mem.as_mut_ptr());
            let count = u32::from_ne_bytes(mem[0..4].try_into().unwrap_or([0; 4]));
            log_line(&format!("props via dispatch count={count}"));
            if (1..=32).contains(&count) {
               for i in 0..count {
                  let at = 4 + (i as usize) * 8;
                  let flags = u32::from_ne_bytes(mem[at..at + 4].try_into().unwrap_or([0; 4]));
                  if flags & !0x7F_u32 != 0 {
                     break;
                  }
                  if (type_bits >> i) & 1 == 1 && flags & props == props {
                     log_line(&format!("props picked type={i} flags={flags:#x}"));
                     return Some(i);
                  }
               }
            }
         }
      }
   }
   let d = &state.d;
   let device = state.device;
   if d.allocate_memory == 0 || d.free_memory == 0 {
      return None;
   }
   let alloc: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
      unsafe { cast(d.allocate_memory) };
   let free: unsafe extern "C" fn(Handle, Handle, *const c_void) = unsafe { cast(d.free_memory) };
   let want_map = props & 0x2 != 0;
   if want_map && (d.map_memory == 0 || d.unmap_memory == 0) {
      return None;
   }
   let map: unsafe extern "C" fn(Handle, Handle, u64, u64, *mut *mut c_void) -> i32 =
      unsafe { cast(d.map_memory) };
   let unmap: unsafe extern "C" fn(Handle, Handle) = unsafe { cast(d.unmap_memory) };
   for i in 0..32_u32 {
      if (type_bits >> i) & 1 == 0 {
         continue;
      }
      let mut ai = [0_u8; 32];
      put_u32(&mut ai, 0, 5);
      put_u64(&mut ai, 16, if want_map { 256 } else { size.max(1) });
      put_u32(&mut ai, 24, i);
      let mut handle: Handle = 0;
      let alloc_r = unsafe { alloc(device, ai.as_ptr(), std::ptr::null(), &raw mut handle) };
      log_line(&format!(
         "trial type={i} alloc={alloc_r} handle={handle:#x}"
      ));
      if alloc_r != VK_SUCCESS {
         continue;
      }
      if !want_map {
         unsafe { free(device, handle, std::ptr::null()) };
         return Some(i);
      }
      let mut mapped: *mut c_void = std::ptr::null_mut();
      let map_r = unsafe { map(device, handle, 0, 256, &raw mut mapped) };
      log_line(&format!("trial type={i} map={map_r} mapped={mapped:p}"));
      let mapped_ok = map_r == VK_SUCCESS && !mapped.is_null();
      if mapped_ok {
         unsafe { unmap(device, handle) };
      }
      unsafe { free(device, handle, std::ptr::null()) };
      if mapped_ok {
         log_line(&format!("find_memory_type trial picked {i}"));
         return Some(i);
      }
   }
   None
}

fn ensure_gpu_image(state: &mut DeviceState) -> bool {
   let Some(img) = state.img.clone() else {
      return false;
   };
   if state.gpu.is_none() && state.gpu_failed_mtime == img.mtime {
      return false;
   }
   let ok = ensure_gpu_image_inner(state);
   if !ok && let Some(img) = &state.img {
      state.gpu_failed_mtime = img.mtime;
   }
   ok
}

#[allow(clippy::too_many_lines)]
#[expect(
   clippy::cast_possible_truncation,
   reason = "offsets and sizes come from the live GPU image layout"
)]
fn ensure_gpu_image_inner(state: &mut DeviceState) -> bool {
   let Some(img) = state.img.clone() else {
      return false;
   };
   if state.gpu.as_ref().is_some_and(|g| g.mtime == img.mtime) {
      return true;
   }
   if state.queue == 0 {
      return false;
   }
   destroy_gpu_image(state);
   let device = state.device;
   let queue = state.queue;
   let d = &state.d;
   let missing: Vec<&str> = [
      ("create_image", d.create_image),
      (
         "get_image_memory_requirements",
         d.get_image_memory_requirements,
      ),
      ("allocate_memory", d.allocate_memory),
      ("bind_image_memory", d.bind_image_memory),
      ("create_image_view", d.create_image_view),
      ("create_sampler", d.create_sampler),
      ("create_buffer", d.create_buffer),
      (
         "get_buffer_memory_requirements",
         d.get_buffer_memory_requirements,
      ),
      ("map_memory", d.map_memory),
      ("get_memory_fd_khr", d.get_memory_fd_khr),
      ("unmap_memory", d.unmap_memory),
      ("bind_buffer_memory", d.bind_buffer_memory),
      (
         "create_descriptor_set_layout",
         d.create_descriptor_set_layout,
      ),
      ("create_descriptor_pool", d.create_descriptor_pool),
      ("allocate_descriptor_sets", d.allocate_descriptor_sets),
      ("update_descriptor_sets", d.update_descriptor_sets),
      ("create_pipeline_layout", d.create_pipeline_layout),
      ("create_shader_module", d.create_shader_module),
      ("create_graphics_pipelines", d.create_graphics_pipelines),
      ("create_command_pool", d.create_command_pool),
      ("allocate_command_buffers", d.allocate_command_buffers),
      ("free_command_buffers", d.free_command_buffers),
      ("destroy_command_pool", d.destroy_command_pool),
      ("begin_command_buffer", d.begin_command_buffer),
      ("end_command_buffer", d.end_command_buffer),
      ("queue_submit", d.queue_submit),
      ("queue_wait_idle", d.queue_wait_idle),
      ("cmd_copy_buffer_to_image", d.cmd_copy_buffer_to_image),
      ("cmd_pipeline_barrier", d.cmd_pipeline_barrier),
      ("cmd_bind_pipeline", d.cmd_bind_pipeline),
      ("cmd_bind_descriptor_sets", d.cmd_bind_descriptor_sets),
      ("cmd_set_viewport", d.cmd_set_viewport),
      ("cmd_set_scissor", d.cmd_set_scissor),
      ("cmd_push_constants", d.cmd_push_constants),
      ("cmd_draw", d.cmd_draw),
      (
         "get_physical_device_memory_properties",
         d.get_physical_device_memory_properties,
      ),
   ]
   .iter()
   .filter(|(_, addr)| *addr == 0)
   .map(|(name, _)| *name)
   .collect();
   if !missing.is_empty() {
      log_line(&format!("gpu image skipped, missing dispatch: {missing:?}"));
      return false;
   }
   // VkImageCreateInfo: sType0 pNext8 flags16 imageType20 format24
   // extent{28,32,36} mipLevels40 arrayLayers44 samples48 tiling52
   // usage56 sharingMode60 queueFamilyCount64 pQueueFamilyIndices72
   // initialLayout80.
   let image = {
      let mut ci = [0_u8; 88];
      put_u32(&mut ci, 0, 14);
      put_u32(&mut ci, 20, 2);
      put_u32(&mut ci, 24, 37);
      put_u32(&mut ci, 28, img.width);
      put_u32(&mut ci, 32, img.height);
      put_u32(&mut ci, 36, 1);
      put_u32(&mut ci, 40, 1);
      put_u32(&mut ci, 44, 1);
      put_u32(&mut ci, 48, 1);
      put_u32(&mut ci, 52, 0);
      put_u32(&mut ci, 56, 0x100 | 0x2);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_image) };
      let create_result = unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) };
      if create_result != VK_SUCCESS {
         log_line(&format!(
            "createImage failed result={create_result} addr={:#x} dev={device:#x}",
            d.create_image
         ));
         return false;
      }
      handle
   };
   // VkMemoryRequirements: size0 alignment8 memoryTypeBits16.
   log_line("step createImage ok");
   let mut requirements = [0_u8; 24];
   {
      let f: unsafe extern "C" fn(Handle, Handle, *mut u8) =
         unsafe { cast(d.get_image_memory_requirements) };
      unsafe { f(device, image, requirements.as_mut_ptr()) };
   }
   let mem_size = u64::from_ne_bytes(requirements[0..8].try_into().expect("mem size"));
   let mem_bits = u32::from_ne_bytes(requirements[16..20].try_into().expect("mem bits"));
   let host_type = find_memory_type(state, mem_bits, 0x6, mem_size);
   let direct_ok = host_type.is_some();
   let Some(mem_type) = host_type.or_else(|| find_memory_type(state, mem_bits, 0x1, mem_size))
   else {
      destroy_handle(d.destroy_image, device, image);
      return false;
   };
   // VkMemoryAllocateInfo: sType0 pNext8 allocationSize16 memoryTypeIndex24.
   let memory = {
      let mut export_info = [0_u8; 24];
      put_u32(&mut export_info, 0, 1_000_072_001);
      put_u32(&mut export_info, 16, 0x200);
      let mut ai = [0_u8; 32];
      put_u32(&mut ai, 0, 5);
      put_ptr(&mut ai, 8, &raw const export_info as usize);
      put_u64(&mut ai, 16, mem_size);
      put_u32(&mut ai, 24, mem_type);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.allocate_memory) };
      if unsafe { f(device, ai.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         destroy_handle(d.destroy_image, device, image);
         return false;
      }
      handle
   };
   {
      let f: unsafe extern "C" fn(Handle, Handle, Handle, u64) -> i32 =
         unsafe { cast(d.bind_image_memory) };
      if unsafe { f(device, image, memory, 0) } != VK_SUCCESS {
         destroy_handle(d.destroy_image, device, image);
         return false;
      }
   }
   // VkBufferCreateInfo: sType0 pNext8 flags16 size24 usage32 sharing40
   // queueFamilyCount48 pQueueFamilyIndices56.
   log_line("step bind image ok");
   if !direct_ok {
      if d.free_memory != 0 {
         let f: unsafe extern "C" fn(Handle, Handle, *const c_void) =
            unsafe { cast(d.free_memory) };
         unsafe { f(device, memory, std::ptr::null()) };
      }
      destroy_handle(d.destroy_image, device, image);
      log_line("direct write unavailable, skipping draw");
      return false;
   }
   {
      unsafe extern "C" {
         fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            off: i64,
         ) -> *mut c_void;
         fn munmap(addr: *mut c_void, len: usize) -> i32;
         fn close(fd: i32) -> i32;
      }
      let get_fd: unsafe extern "C" fn(Handle, *const u8, *mut i32) -> i32 =
         unsafe { cast(d.get_memory_fd_khr) };
      let mut gi = [0_u8; 32];
      put_u32(&mut gi, 0, 1_000_072_002);
      put_handle(&mut gi, 16, memory);
      put_u32(&mut gi, 24, 0x200);
      let mut fd: i32 = -1;
      let r = unsafe { get_fd(device, gi.as_ptr(), &raw mut fd) };
      log_line(&format!("image getMemoryFd result={r} fd={fd}"));
      if r != VK_SUCCESS || fd < 0 {
         return false;
      }
      let layout_fn = loader_proc_addr("vkGetImageSubresourceLayout");
      if layout_fn == 0 {
         unsafe { close(fd) };
         return false;
      }
      let get_layout: unsafe extern "C" fn(Handle, Handle, *const u8, *mut u8) =
         unsafe { cast(layout_fn) };
      let mut sub = [0_u8; 12];
      put_u32(&mut sub, 0, 1);
      let mut layout = [0_u8; 40];
      unsafe { get_layout(device, image, sub.as_ptr(), layout.as_mut_ptr()) };
      let offset = u64::from_ne_bytes(layout[0..8].try_into().expect("off")) as usize;
      let row_pitch = u64::from_ne_bytes(layout[16..24].try_into().expect("pitch")) as usize;
      let row_bytes = (img.width as usize) * 4;
      let need = offset + row_pitch * ((img.height as usize).saturating_sub(1)) + row_bytes;
      log_line(&format!(
         "image layout offset={offset} pitch={row_pitch} need={need} mem={mem_size}"
      ));
      if img.height == 0 || row_pitch < row_bytes || need > mem_size as usize {
         unsafe { close(fd) };
         return false;
      }
      let mapped = unsafe { mmap(std::ptr::null_mut(), mem_size as usize, 0x3, 0x01, fd, 0) };
      if mapped == usize::MAX as *mut c_void || mapped.is_null() {
         unsafe { close(fd) };
         log_line("mmap image failed");
         return false;
      }
      for y in 0..img.height as usize {
         unsafe {
            std::ptr::copy_nonoverlapping(
               img.rgba.as_ptr().add(y * row_bytes),
               mapped.cast::<u8>().add(offset + y * row_pitch),
               row_bytes,
            );
         }
      }
      unsafe { munmap(mapped, mem_size as usize) };
      unsafe { close(fd) };
      log_line("direct write ok");
   }

   // One-time command buffer: transition, copy, transition, submit, idle.
   {
      let mut pool: Handle = 0;
      // VkCommandPoolCreateInfo: sType0 pNext8 flags16 queueFamilyIndex20.
      let mut pci = [0_u8; 24];
      put_u32(&mut pci, 0, 39);
      put_u32(&mut pci, 20, state.queue_family);
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_command_pool) };
      if unsafe { f(device, pci.as_ptr(), std::ptr::null(), &raw mut pool) } != VK_SUCCESS {
         return false;
      }
      log_line("step pool ok");
      let mut cmd: Handle = 0;
      // VkCommandBufferAllocateInfo: sType0 pNext8 commandPool16 level24
      // commandBufferCount28.
      let mut ai = [0_u8; 32];
      put_u32(&mut ai, 0, 40);
      put_handle(&mut ai, 16, pool);
      put_u32(&mut ai, 24, 0);
      put_u32(&mut ai, 28, 1);
      let f: unsafe extern "C" fn(Handle, *const u8, *mut Handle) -> i32 =
         unsafe { cast(d.allocate_command_buffers) };
      log_line(&format!(
         "allocCmd ai={:016x} {:016x} {:016x} pool={pool:#x}",
         u64::from_ne_bytes(ai[0..8].try_into().expect("ai0")),
         u64::from_ne_bytes(ai[8..16].try_into().expect("ai1")),
         u64::from_ne_bytes(ai[16..24].try_into().expect("ai2")),
      ));
      let alloc_cmd_result = unsafe { f(device, ai.as_ptr(), &raw mut cmd) };
      log_line(&format!(
         "allocCmd result={alloc_cmd_result} cmd={cmd:#x} ai3={:016x}",
         u64::from_ne_bytes(ai[24..32].try_into().expect("ai3"))
      ));
      if alloc_cmd_result != VK_SUCCESS {
         return false;
      }
      log_line(&format!(
         "step alloc cmd ok pool={pool:#x} cmd={cmd:#x} queue={queue:#x} family={}",
         state.queue_family
      ));
      // VkCommandBufferBeginInfo: sType0 pNext8 flags16 pInheritance24.
      let mut bi = [0_u8; 32];
      put_u32(&mut bi, 0, 42);
      put_u32(&mut bi, 16, 1);
      let f: unsafe extern "C" fn(Handle, *const u8) -> i32 =
         unsafe { cast(d.begin_command_buffer) };
      if unsafe { f(cmd, bi.as_ptr()) } != VK_SUCCESS {
         return false;
      }
      log_line("step begin ok");
      // VkImageMemoryBarrier: sType0 pNext8 srcAccess16 dstAccess20
      // oldLayout24 newLayout28 srcQueue32 dstQueue36 image40
      // subresourceRange{aspect48 baseMip52 levelCount56 baseArray60
      // layerCount64}.
      let mut barrier = [0_u8; 72];
      put_u32(&mut barrier, 0, 45);
      put_u32(&mut barrier, 20, 0x80);
      put_u32(&mut barrier, 28, 15);
      put_u32(&mut barrier, 32, 0xFFFF_FFFF);
      put_u32(&mut barrier, 36, 0xFFFF_FFFF);
      put_handle(&mut barrier, 40, image);
      put_u32(&mut barrier, 48, 0x1);
      put_u32(&mut barrier, 56, 1);
      put_u32(&mut barrier, 64, 1);
      let _barrier_fn: unsafe extern "C" fn(
         Handle,
         u32,
         u32,
         u32,
         *const c_void,
         u32,
         *const c_void,
         u32,
         *const c_void,
      ) = unsafe { cast(d.cmd_pipeline_barrier) };
      // Memory barrier args are (cmdBuffer, srcStage, dstStage,
      // dependencyFlags, memoryBarrierCount, pMemoryBarriers,
      // bufferBarrierCount, pBufferBarriers, imageBarrierCount,
      // pImageBarriers); count fields are u32 pairs.
      let barrier_fn: unsafe extern "C" fn(
         Handle,
         u32,
         u32,
         u32,
         u32,
         *const c_void,
         u32,
         *const c_void,
         u32,
         *const c_void,
      ) = unsafe { cast(d.cmd_pipeline_barrier) };
      unsafe {
         barrier_fn(
            cmd,
            0x1000,
            0x80,
            0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            1,
            barrier.as_ptr().cast(),
         );
      }
      log_line("step barrier1 ok");
      let f: unsafe extern "C" fn(Handle) -> i32 = unsafe { cast(d.end_command_buffer) };
      if unsafe { f(cmd) } != VK_SUCCESS {
         return false;
      }
      log_line("step end ok");
      // VkSubmitInfo: sType0 pNext8 waitSemaphoreCount16 pWaitSemaphores24
      // pWaitDstStageMask32 commandBufferCount40 pCommandBuffers48
      // signalSemaphoreCount56 pSignalSemaphores64.
      let mut submit = [0_u8; 72];
      put_u32(&mut submit, 0, 4);
      put_u32(&mut submit, 40, 1);
      put_handle(&mut submit, 48, cmd);
      let mut submit_queue = queue;
      {
         let getter = loader_proc_addr("vkGetDeviceQueue");
         if getter != 0 {
            let f: unsafe extern "C" fn(Handle, u32, u32, *mut Handle) = unsafe { cast(getter) };
            let mut q: Handle = 0;
            unsafe { f(device, state.queue_family, 0, &raw mut q) };
            if q != 0 {
               submit_queue = q;
            }
         }
      }
      let f: unsafe extern "C" fn(Handle, u32, *const u8, Handle) -> i32 =
         unsafe { cast(d.queue_submit) };
      if unsafe { f(submit_queue, 1, submit.as_ptr(), 0) } != VK_SUCCESS {
         return false;
      }
      let f: unsafe extern "C" fn(Handle) -> i32 = unsafe { cast(d.queue_wait_idle) };
      let _ = unsafe { f(submit_queue) };
      let f: unsafe extern "C" fn(Handle, Handle, u32, *const Handle) =
         unsafe { cast(d.free_command_buffers) };
      unsafe { f(device, pool, 1, &raw const cmd) };
      let f: unsafe extern "C" fn(Handle, Handle, *const c_void) =
         unsafe { cast(d.destroy_command_pool) };
      unsafe { f(device, pool, std::ptr::null()) };
   }
   log_line("step submit ok");
   // VkImageViewCreateInfo: sType0 pNext8 flags16 image24 viewType32
   // format36 components{r40 g44 b48 a52} subresourceRange{aspect56
   // baseMip60 levelCount64 baseArray68 layerCount72}.
   let view = {
      let mut ci = [0_u8; 80];
      put_u32(&mut ci, 0, 15);
      put_handle(&mut ci, 24, image);
      put_u32(&mut ci, 32, 2);
      put_u32(&mut ci, 36, 37);
      put_u32(&mut ci, 56, 0x1);
      put_u32(&mut ci, 64, 1);
      put_u32(&mut ci, 72, 1);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_image_view) };
      if unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   // VkSamplerCreateInfo: sType0 pNext8 magFilter16 minFilter20
   // mipmapMode24 addressModeU28 V32 W36 mipLodBias40 anisotropyEnable44
   // maxAnisotropy48 compareEnable52 compareOp56 minLod60 maxLod64
   // borderColor68 unnormalizedCoordinates72.
   let sampler = {
      let mut ci = [0_u8; 80];
      put_u32(&mut ci, 0, 31);
      put_u32(&mut ci, 16, 1);
      put_u32(&mut ci, 20, 1);
      put_u32(&mut ci, 24, 2);
      put_u32(&mut ci, 28, 3);
      put_u32(&mut ci, 32, 3);
      put_u32(&mut ci, 36, 3);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_sampler) };
      if unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   // VkDescriptorSetLayoutBinding: binding0 descriptorType4
   // descriptorCount8 stageFlags12 pImmutableSamplers16.
   let layout = {
      let mut binding = [0_u8; 24];
      put_u32(&mut binding, 0, 0);
      put_u32(&mut binding, 4, 1);
      put_u32(&mut binding, 8, 1);
      put_u32(&mut binding, 12, 0x10);
      // VkDescriptorSetLayoutCreateInfo: sType0 pNext8 flags16 bindingCount20
      // pBindings24.
      let mut ci = [0_u8; 32];
      put_u32(&mut ci, 0, 32);
      put_u32(&mut ci, 20, 1);
      put_ptr(&mut ci, 24, data_addr(&binding));
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_descriptor_set_layout) };
      if unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   // VkDescriptorPoolSize: type0 descriptorCount4.
   // VkDescriptorPoolCreateInfo: sType0 pNext8 flags16 maxSets20 pPoolSizes24
   // poolSizeCount28.
   let pool = {
      let mut sizes = [0_u8; 8];
      put_u32(&mut sizes, 0, 1);
      put_u32(&mut sizes, 4, 1);
      let mut ci = [0_u8; 32];
      put_u32(&mut ci, 0, 33);
      put_u32(&mut ci, 20, 1);
      put_ptr(&mut ci, 24, data_addr(&sizes));
      put_u32(&mut ci, 28, 1);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_descriptor_pool) };
      if unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   // VkDescriptorSetAllocateInfo: sType0 pNext8 descriptorPool16
   // descriptorSetCount24 pSetLayouts32.
   let set = {
      let mut ai = [0_u8; 40];
      put_u32(&mut ai, 0, 34);
      put_handle(&mut ai, 16, pool);
      put_u32(&mut ai, 24, 1);
      put_ptr(&mut ai, 32, data_addr(&layout));
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *mut Handle) -> i32 =
         unsafe { cast(d.allocate_descriptor_sets) };
      if unsafe { f(device, ai.as_ptr(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   {
      // VkDescriptorImageInfo: sampler0 imageView8 imageLayout16.
      let mut image_info = [0_u8; 24];
      put_handle(&mut image_info, 8, view);
      put_u32(&mut image_info, 16, 15);
      // VkWriteDescriptorSet: sType0 pNext8 dstSet16 dstBinding24
      // dstArrayElement28 descriptorCount32 descriptorType36 pImageInfo40
      // pBufferInfo48 pTexelBufferView56.
      let mut write = [0_u8; 64];
      put_u32(&mut write, 0, 35);
      put_handle(&mut write, 16, set);
      put_u32(&mut write, 32, 1);
      put_u32(&mut write, 36, 1);
      put_ptr(&mut write, 40, data_addr(&image_info));
      let f: unsafe extern "C" fn(Handle, u32, *const c_void, u32, *const c_void) =
         unsafe { cast(d.update_descriptor_sets) };
      unsafe { f(device, 1, write.as_ptr().cast(), 0, std::ptr::null()) };
   }
   // VkPushConstantRange: stageFlags0 offset4 size8.
   // VkPipelineLayoutCreateInfo: sType0 pNext8 flags16 setLayoutCount24
   // pSetLayouts32 pushConstantRangeCount40 pPushConstantRanges48.
   let pipeline_layout = {
      let mut range = [0_u8; 12];
      put_u32(&mut range, 0, 0x10);
      put_u32(&mut range, 8, 16);
      let mut ci = [0_u8; 56];
      put_u32(&mut ci, 0, 30);
      put_u32(&mut ci, 24, 1);
      put_ptr(&mut ci, 32, data_addr(&layout));
      put_u32(&mut ci, 40, 1);
      put_ptr(&mut ci, 48, data_addr(&range));
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_pipeline_layout) };
      if unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } != VK_SUCCESS {
         return false;
      }
      handle
   };
   log_line("step descriptors ok");
   state.gpu = Some(GpuImage {
      image,
      memory,
      view,
      sampler,
      layout,
      pool,
      set,
      pipeline_layout,
      mtime: img.mtime,
   });
   log_line("gpu image ready");
   true
}

#[allow(clippy::too_many_lines)]
fn ensure_pipeline(state: &mut DeviceState, key: PipeKey) -> Option<Handle> {
   if let Some(p) = state.pipelines.get(&key) {
      return Some(*p);
   }
   let device = state.device;
   let d = &state.d;
   let gpu = state.gpu.as_ref()?;
   let make_module = |bytes: &[u8]| -> Option<Handle> {
      // VkShaderModuleCreateInfo: sType0 pNext8 flags16 codeSize24 pCode32.
      let mut ci = [0_u8; 40];
      put_u32(&mut ci, 0, 16);
      put_u64(&mut ci, 24, bytes.len() as u64);
      put_ptr(&mut ci, 32, bytes.as_ptr() as usize);
      let mut handle: Handle = 0;
      let f: unsafe extern "C" fn(Handle, *const u8, *const c_void, *mut Handle) -> i32 =
         unsafe { cast(d.create_shader_module) };
      (unsafe { f(device, ci.as_ptr(), std::ptr::null(), &raw mut handle) } == VK_SUCCESS)
         .then_some(handle)
   };
   let vs_mod = make_module(include_bytes!("../shaders/bg.vert.spv"))?;
   let fs_mod = make_module(include_bytes!("../shaders/bg.frag.spv"))?;
   // VkPipelineShaderStageCreateInfo: sType0 pNext8 flags16 stage20
   // module24 pName32 pSpecializationInfo40 (48 bytes).
   let mut stages = [0_u8; 2 * 48];
   for (i, (stage, module)) in [(1_u32, vs_mod), (4_u32, fs_mod)].iter().enumerate() {
      let at = i * 48;
      put_u32(&mut stages, at, 18);
      put_u32(&mut stages, at + 20, *stage);
      put_handle(&mut stages, at + 24, *module);
      put_ptr(&mut stages, at + 32, data_addr(b"main\0"));
   }
   // VkPipelineVertexInputStateCreateInfo: sType0 pNext8 flags16
   // vertexBindingDescriptionCount20 pVertexBindingDescriptions24
   // vertexAttributeDescriptionCount28 pVertexAttributeDescriptions32.
   let mut vertex_input = [0_u8; 40];
   put_u32(&mut vertex_input, 0, 19);
   // VkPipelineInputAssemblyStateCreateInfo: sType0 pNext8 flags16
   // topology20 primitiveRestartEnable24.
   let mut input_assembly = [0_u8; 28];
   put_u32(&mut input_assembly, 0, 20);
   put_u32(&mut input_assembly, 20, 3);
   // VkPipelineViewportStateCreateInfo: sType0 pNext8 flags16
   // viewportCount20 pViewports24 scissorCount28 pScissors32.
   let mut viewport_state = [0_u8; 40];
   put_u32(&mut viewport_state, 0, 22);
   // VkPipelineRasterizationStateCreateInfo: sType0 pNext8 flags16
   // depthClampEnable20 rasterizerDiscardEnable24 polygonMode28
   // cullMode32 frontFace36 depthBiasEnable40 depthBiasConstantFactor44
   // slopeScaledDepthBias48 lineWidth52.
   let mut raster = [0_u8; 56];
   put_u32(&mut raster, 0, 23);
   put_f32(&mut raster, 52, 1.0);
   // VkPipelineMultisampleStateCreateInfo: sType0 pNext8 flags16
   // rasterizationSamples20 sampleShadingEnable24 ...
   let mut multisample = [0_u8; 40];
   put_u32(&mut multisample, 0, 24);
   put_u32(&mut multisample, 20, 1);
   // VkPipelineDepthStencilStateCreateInfo: sType0 pNext8 flags16
   // depthTestEnable20 depthWriteEnable24 depthCompareOp28 ...
   let mut depth_stencil = [0_u8; 48];
   put_u32(&mut depth_stencil, 0, 25);
   put_u32(&mut depth_stencil, 28, 7);
   // VkPipelineColorBlendAttachmentState: blendEnable0 srcColor4 dstColor8
   // colorBlendOp12 srcAlpha16 dstAlpha20 alphaBlendOp24 colorWriteMask28.
   let mut blend_att = [0_u8; 32];
   put_u32(&mut blend_att, 28, 0xF);
   // VkPipelineColorBlendStateCreateInfo: sType0 pNext8 flags16
   // logicOpEnable20 logicOp24 attachmentCount28 pAttachments32
   // blendConstants36.
   let mut blend = [0_u8; 64];
   put_u32(&mut blend, 0, 26);
   put_u32(&mut blend, 28, 1);
   put_ptr(&mut blend, 32, data_addr(&blend_att));
   // VkPipelineDynamicStateCreateInfo: sType0 pNext8 flags16
   // dynamicStateCount20 pDynamicStates24.
   let dyn_states = [0_u32, 1_u32];
   let mut dynamic_state = [0_u8; 32];
   put_u32(&mut dynamic_state, 0, 27);
   put_u32(&mut dynamic_state, 20, 2);
   put_ptr(&mut dynamic_state, 24, data_addr(&dyn_states));
   // VkPipelineRenderingCreateInfo: sType0 pNext8 viewMask16
   // colorAttachmentCount20 pColorAttachmentFormats24.
   let (render_pass, mut rendering_info, format_holder) = match key {
      PipeKey::Classic(rp) => (rp, [0_u8; 32], 0_u32),
      PipeKey::Dynamic(fmt) => {
         let mut ri = [0_u8; 32];
         put_u32(&mut ri, 0, 1_000_044_002);
         put_u32(&mut ri, 20, 1);
         (0, ri, fmt)
      },
   };
   if matches!(key, PipeKey::Dynamic(_)) {
      put_ptr(&mut rendering_info, 24, data_addr(&format_holder));
   }
   // VkGraphicsPipelineCreateInfo: sType0 pNext8 flags16 stageCount24
   // pStages32 pVertexInputState40 pInputAssemblyState48
   // pTessellationState56 pViewportState64 pRasterizationState72
   // pMultisampleState80 pDepthStencilState88 pColorBlendState96
   // pDynamicState104 layout112 renderPass120 subpass128
   // basePipelineHandle136 basePipelineIndex144.
   let mut ci = [0_u8; 152];
   put_u32(&mut ci, 0, 28);
   if matches!(key, PipeKey::Dynamic(_)) {
      put_ptr(&mut ci, 8, data_addr(&rendering_info));
   }
   put_u32(&mut ci, 24, 2);
   put_ptr(&mut ci, 32, data_addr(&stages));
   put_ptr(&mut ci, 40, data_addr(&vertex_input));
   put_ptr(&mut ci, 48, data_addr(&input_assembly));
   put_ptr(&mut ci, 64, data_addr(&viewport_state));
   put_ptr(&mut ci, 72, data_addr(&raster));
   put_ptr(&mut ci, 80, data_addr(&multisample));
   put_ptr(&mut ci, 88, data_addr(&depth_stencil));
   put_ptr(&mut ci, 96, data_addr(&blend));
   put_ptr(&mut ci, 104, data_addr(&dynamic_state));
   put_handle(&mut ci, 112, gpu.pipeline_layout);
   put_handle(&mut ci, 120, render_pass);
   put_u32(&mut ci, 144, 0xFFFF_FFFF);
   let mut pipeline: Handle = 0;
   {
      let f: unsafe extern "C" fn(
         Handle,
         Handle,
         Handle,
         u32,
         *const u8,
         *const Handle,
         *mut Handle,
      ) -> i32 = unsafe { cast(d.create_graphics_pipelines) };
      if unsafe {
         f(
            device,
            0,
            0,
            1,
            ci.as_ptr(),
            std::ptr::null(),
            &raw mut pipeline,
         )
      } != VK_SUCCESS
      {
         log_line("createGraphicsPipelines failed");
         return None;
      }
   }
   destroy_handle(d.destroy_shader_module, device, vs_mod);
   destroy_handle(d.destroy_shader_module, device, fs_mod);
   state.pipelines.insert(key, pipeline);
   Some(pipeline)
}

#[expect(
   clippy::cast_possible_wrap,
   clippy::cast_precision_loss,
   reason = "extents come from the live swapchain window size"
)]
fn draw_background(cmd: Handle, device: Handle, key: PipeKey, width: u32, height: u32) {
   if width == 0 || height == 0 {
      return;
   }
   let snapshot = with_state(device, |s| {
      if !s.loader_resolved {
         let nd = s.next_get_device;
         let ni = s.next_get_instance;
         fill_dispatch(s, nd, ni, true);
         s.loader_resolved = true;
      }
      refresh_image(s);
      if s.img.is_none() || !ensure_gpu_image(s) {
         return None;
      }
      let pipeline = ensure_pipeline(s, key)?;
      let gpu = s.gpu.as_ref()?;
      Some((
         pipeline,
         gpu.pipeline_layout,
         gpu.set,
         s.d.cmd_bind_pipeline,
         s.d.cmd_bind_descriptor_sets,
         s.d.cmd_set_viewport,
         s.d.cmd_set_scissor,
         s.d.cmd_push_constants,
         s.d.cmd_draw,
         s.img.as_ref().expect("img").width,
         s.img.as_ref().expect("img").height,
      ))
   });
   let Some((
      pipeline,
      layout,
      set,
      bind_pipe,
      bind_sets,
      set_vp,
      set_sc,
      push_consts,
      draw,
      iw,
      ih,
   )) = snapshot.flatten()
   else {
      return;
   };
   let ia = iw as f32 / ih.max(1) as f32;
   let va = width as f32 / height.max(1) as f32;
   let cover: [f32; 4] = if ia > va {
      let su = va / ia;
      [su, 1.0, (1.0 - su) / 2.0, 0.0]
   } else {
      let sv = ia / va;
      [1.0, sv, 0.0, (1.0 - sv) / 2.0]
   };
   let viewport = [0.0_f32, 0.0, width as f32, height as f32, 0.0, 1.0];
   let scissor = [0_i32, 0, width as i32, height as i32];
   let bind_pipe_f: unsafe extern "C" fn(Handle, u32, Handle) = unsafe { cast(bind_pipe) };
   unsafe { bind_pipe_f(cmd, 0, pipeline) };
   let bind_sets_f: unsafe extern "C" fn(
      Handle,
      u32,
      Handle,
      u32,
      u32,
      *const Handle,
      u32,
      *const u32,
   ) = unsafe { cast(bind_sets) };
   unsafe { bind_sets_f(cmd, 0, layout, 0, 1, &raw const set, 0, std::ptr::null()) };
   let set_vp_f: unsafe extern "C" fn(Handle, u32, u32, *const f32) = unsafe { cast(set_vp) };
   unsafe { set_vp_f(cmd, 0, 1, viewport.as_ptr()) };
   let set_sc_f: unsafe extern "C" fn(Handle, u32, u32, *const i32) = unsafe { cast(set_sc) };
   unsafe { set_sc_f(cmd, 0, 1, scissor.as_ptr()) };
   let push_f: unsafe extern "C" fn(Handle, Handle, u32, u32, u32, *const c_void) =
      unsafe { cast(push_consts) };
   unsafe { push_f(cmd, layout, 0x10, 0, 16, cover.as_ptr().cast()) };
   let draw_f: unsafe extern "C" fn(Handle, u32, u32, u32, u32) = unsafe { cast(draw) };
   unsafe { draw_f(cmd, 3, 1, 0, 0) };
   with_state(device, |s| {
      if !s.marker_written {
         s.marker_written = true;
         if let Ok(path) = std::env::var("SUNBIRD_BACKDROP_READY_MARKER") {
            let _ = std::fs::write(path, "ok\n");
         }
         log_line("first background draw");
      }
   });
}

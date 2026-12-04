//! Vulkan side of theme background shaders on Linux: an explicit Vulkan layer
//! living in this library, which draws the theme's shader as GPUI's window
//! pass begins.
//!
//! [`register`] writes the layer's manifest into the Sunbird home and names
//! it in the loader's environment before Discord's own code runs, so the
//! instance wgpu creates goes through it. Every call it doesn't intercept
//! goes straight to the next layer or driver.
//!
//! wgpu begins GPUI's window pass with `vkCmdBeginRenderPass`, clearing its
//! one color attachment to transparent. While a renderer draw is armed on
//! this thread ([`arm`]), the layer swaps that clear for the theme's opaque
//! base color and, once the shader is ready, draws a fullscreen triangle with
//! it before GPUI's own draws. The window pass is told apart from GPUI's
//! other passes by what it draws into: an image of the largest swapchain,
//! which leaves popups and offscreen textures alone. The layer follows
//! swapchain images through their views into framebuffers, or into the
//! attachments an imageless framebuffer gets when the pass begins.
//!
//! `SUNBIRD_VULKAN_LAYER=0` leaves the layer out. GPUI's OpenGL fallback
//! draws no background.

use std::{
   cell::Cell,
   ffi::{
      CStr,
      OsStr,
      c_char,
      c_void,
   },
   os::unix::ffi::OsStrExt,
   panic::AssertUnwindSafe,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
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
   blur,
   events,
   input::{
      self,
      Input,
      Window,
   },
   shader::{
      Bytecode,
      Uniforms,
   },
};

const LAYER_NAME: &str = "VK_LAYER_SUNBIRD_background";
/// What the manifest names [`sunbird_vk_negotiate_layer`] by.
const NEGOTIATE: &str = "sunbird_vk_negotiate_layer";
const MANIFEST: &str = "sunbird_background.json";

const SUCCESS: i32 = 0;
const INCOMPLETE: i32 = 5;
const ERROR_INITIALIZATION_FAILED: i32 = -3;

/// `VkStructureType` values.
mod ty {
   pub const SHADER_MODULE_CREATE_INFO: u32 = 16;
   pub const PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
   pub const PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
   pub const PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
   pub const PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
   pub const PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
   pub const PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
   pub const PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO: u32 = 25;
   pub const PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
   pub const PIPELINE_DYNAMIC_STATE_CREATE_INFO: u32 = 27;
   pub const GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
   pub const PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
   pub const LOADER_INSTANCE_CREATE_INFO: u32 = 47;
   pub const LOADER_DEVICE_CREATE_INFO: u32 = 48;
   pub const RENDER_PASS_ATTACHMENT_BEGIN_INFO: u32 = 1_000_108_003;
}

/// `VK_LAYER_LINK_INFO`: the chain info that carries the next layer.
const LAYER_LINK_INFO: u32 = 0;
const ATTACHMENT_LOAD_OP_CLEAR: u32 = 1;
const FRAMEBUFFER_CREATE_IMAGELESS: u32 = 0x1;
const SUBPASS_CONTENTS_INLINE: u32 = 0;
const PIPELINE_BIND_POINT_GRAPHICS: u32 = 0;
const SHADER_STAGE_VERTEX: u32 = 0x1;
const SHADER_STAGE_FRAGMENT: u32 = 0x10;
const PRIMITIVE_TOPOLOGY_TRIANGLE_LIST: u32 = 3;
const DYNAMIC_STATE_VIEWPORT: u32 = 0;
const DYNAMIC_STATE_SCISSOR: u32 = 1;
const BLEND_FACTOR_ZERO: u32 = 0;
const BLEND_FACTOR_ONE: u32 = 1;
const BLEND_FACTOR_SRC_ALPHA: u32 = 6;
const BLEND_OP_ADD: u32 = 0;
const COLOR_WRITE_ALL: u32 = 0b1111;
/// Window draws between retiring a pipeline and destroying it, far more than
/// the frames wgpu keeps in flight.
const RETIRE_FRAMES: u64 = 16;
/// Armed draws in a row whose window pass missed the hook before that is
/// logged.
const MISSED_LIMIT: usize = 120;
/// Render pass shapes logged as they are created, for reports from machines
/// this was never run on.
const LOGGED_PASSES: usize = 24;
/// Passes logged as armed draws begin them without being the window pass,
/// for the same reports.
const NOTED_PASSES: usize = 16;

/// A dispatchable handle: `VkInstance`, `VkPhysicalDevice`, `VkDevice` or
/// `VkCommandBuffer`.
type Handle = *mut c_void;
type VoidFn = unsafe extern "system" fn();
type GipaFn = unsafe extern "system" fn(Handle, *const c_char) -> Option<VoidFn>;
type CreateInstanceFn =
   unsafe extern "system" fn(*const Chained, *const c_void, *mut Handle) -> i32;
type DestroyInstanceFn = unsafe extern "system" fn(Handle, *const c_void);
type CreateDeviceFn =
   unsafe extern "system" fn(Handle, *const Chained, *const c_void, *mut Handle) -> i32;
type DestroyDeviceFn = unsafe extern "system" fn(Handle, *const c_void);
type CreateFn<Info> =
   unsafe extern "system" fn(Handle, *const Info, *const c_void, *mut u64) -> i32;
type DestroyFn = unsafe extern "system" fn(Handle, u64, *const c_void);
type CreatePipelinesFn = unsafe extern "system" fn(
   Handle,
   u64,
   u32,
   *const GraphicsPipelineCreateInfo,
   *const c_void,
   *mut u64,
) -> i32;
type GetSwapchainImagesFn = unsafe extern "system" fn(Handle, u64, *mut u32, *mut u64) -> i32;
type BeginRenderPassFn = unsafe extern "system" fn(Handle, *const RenderPassBeginInfo, u32);
type BindPipelineFn = unsafe extern "system" fn(Handle, u32, u64);
type PushConstantsFn = unsafe extern "system" fn(Handle, u64, u32, u32, u32, *const c_void);
type DrawFn = unsafe extern "system" fn(Handle, u32, u32, u32, u32);

/// The `sType` and `pNext` every chained Vulkan struct starts with.
#[repr(C)]
struct Chained {
   s_type: u32,
   next:   *const Self,
}

/// `VkLayerInstanceCreateInfo` and `VkLayerDeviceCreateInfo` holding
/// `VK_LAYER_LINK_INFO`.
#[repr(C)]
struct LayerCreateInfo<Link> {
   s_type:   u32,
   next:     *const Chained,
   function: u32,
   link:     *mut Link,
}

/// `VkLayerInstanceLink`.
#[repr(C)]
struct InstanceLink {
   next:                *mut Self,
   get_instance_proc:   Option<GipaFn>,
   get_physical_device: *const c_void,
}

/// `VkLayerDeviceLink`.
#[repr(C)]
struct DeviceLink {
   next:              *mut Self,
   get_instance_proc: Option<GipaFn>,
   get_device_proc:   Option<GipaFn>,
}

/// `VkNegotiateLayerInterface`.
#[repr(C)]
pub struct NegotiateLayerInterface {
   s_type:              u32,
   next:                *mut c_void,
   version:             u32,
   get_instance_proc:   Option<GipaFn>,
   get_device_proc:     Option<GipaFn>,
   get_physical_device: *const c_void,
}

#[repr(C)]
struct AttachmentDescription {
   flags:            u32,
   format:           u32,
   samples:          u32,
   load_op:          u32,
   store_op:         u32,
   stencil_load_op:  u32,
   stencil_store_op: u32,
   initial_layout:   u32,
   final_layout:     u32,
}

#[repr(C)]
struct AttachmentReference {
   attachment: u32,
   layout:     u32,
}

#[repr(C)]
struct SubpassDescription {
   flags:          u32,
   bind_point:     u32,
   input_count:    u32,
   inputs:         *const AttachmentReference,
   color_count:    u32,
   colors:         *const AttachmentReference,
   resolves:       *const AttachmentReference,
   depth:          *const AttachmentReference,
   preserve_count: u32,
   preserves:      *const u32,
}

#[repr(C)]
struct RenderPassCreateInfo {
   s_type:           u32,
   next:             *const c_void,
   flags:            u32,
   attachment_count: u32,
   attachments:      *const AttachmentDescription,
   subpass_count:    u32,
   subpasses:        *const SubpassDescription,
   dependency_count: u32,
   dependencies:     *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
   x:      i32,
   y:      i32,
   width:  u32,
   height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RenderPassBeginInfo {
   s_type:       u32,
   next:         *const c_void,
   render_pass:  u64,
   framebuffer:  u64,
   area:         Rect,
   clear_count:  u32,
   /// `VkClearValue`s, unions of 16 bytes.
   clear_values: *const [u32; 4],
}

/// The start of `VkSwapchainCreateInfoKHR`, up to its extent.
#[repr(C)]
struct SwapchainCreateInfo {
   s_type:      u32,
   next:        *const c_void,
   flags:       u32,
   surface:     u64,
   min_images:  u32,
   format:      u32,
   color_space: u32,
   width:       u32,
   height:      u32,
}

/// The start of `VkImageViewCreateInfo`, up to its image.
#[repr(C)]
struct ImageViewCreateInfo {
   s_type: u32,
   next:   *const c_void,
   flags:  u32,
   image:  u64,
}

#[repr(C)]
struct FramebufferCreateInfo {
   s_type:           u32,
   next:             *const c_void,
   flags:            u32,
   render_pass:      u64,
   attachment_count: u32,
   attachments:      *const u64,
   width:            u32,
   height:           u32,
   layers:           u32,
}

/// `VkRenderPassAttachmentBeginInfo`: an imageless framebuffer's views.
#[repr(C)]
struct AttachmentBeginInfo {
   s_type: u32,
   next:   *const c_void,
   count:  u32,
   views:  *const u64,
}

#[repr(C)]
struct WaylandSurfaceCreateInfo {
   s_type:  u32,
   next:    *const c_void,
   flags:   u32,
   display: *mut c_void,
   surface: *mut c_void,
}

#[repr(C)]
struct XcbSurfaceCreateInfo {
   s_type:     u32,
   next:       *const c_void,
   flags:      u32,
   connection: *mut c_void,
   window:     u32,
}

#[repr(C)]
struct XlibSurfaceCreateInfo {
   s_type:  u32,
   next:    *const c_void,
   flags:   u32,
   display: *mut c_void,
   window:  std::ffi::c_ulong,
}

#[repr(C)]
struct ShaderModuleCreateInfo {
   s_type:    u32,
   next:      *const c_void,
   flags:     u32,
   code_size: usize,
   code:      *const u32,
}

#[repr(C)]
struct PushConstantRange {
   stages: u32,
   offset: u32,
   size:   u32,
}

#[repr(C)]
struct PipelineLayoutCreateInfo {
   s_type:         u32,
   next:           *const c_void,
   flags:          u32,
   set_count:      u32,
   sets:           *const u64,
   constant_count: u32,
   constants:      *const PushConstantRange,
}

#[repr(C)]
struct ShaderStage {
   s_type:         u32,
   next:           *const c_void,
   flags:          u32,
   stage:          u32,
   module:         u64,
   name:           *const c_char,
   specialization: *const c_void,
}

#[repr(C)]
struct VertexInputState {
   s_type:          u32,
   next:            *const c_void,
   flags:           u32,
   binding_count:   u32,
   bindings:        *const c_void,
   attribute_count: u32,
   attributes:      *const c_void,
}

#[repr(C)]
struct InputAssemblyState {
   s_type:            u32,
   next:              *const c_void,
   flags:             u32,
   topology:          u32,
   primitive_restart: u32,
}

#[repr(C)]
struct ViewportState {
   s_type:         u32,
   next:           *const c_void,
   flags:          u32,
   viewport_count: u32,
   viewports:      *const c_void,
   scissor_count:  u32,
   scissors:       *const c_void,
}

#[repr(C)]
struct RasterizationState {
   s_type:        u32,
   next:          *const c_void,
   flags:         u32,
   depth_clamp:   u32,
   discard:       u32,
   polygon_mode:  u32,
   cull_mode:     u32,
   front_face:    u32,
   depth_bias:    u32,
   bias_constant: f32,
   bias_clamp:    f32,
   bias_slope:    f32,
   line_width:    f32,
}

#[repr(C)]
struct MultisampleState {
   s_type:             u32,
   next:               *const c_void,
   flags:              u32,
   samples:            u32,
   sample_shading:     u32,
   min_sample_shading: f32,
   sample_mask:        *const u32,
   alpha_to_coverage:  u32,
   alpha_to_one:       u32,
}

#[repr(C)]
struct StencilOpState {
   fail:         u32,
   pass:         u32,
   depth_fail:   u32,
   compare:      u32,
   compare_mask: u32,
   write_mask:   u32,
   reference:    u32,
}

#[repr(C)]
struct DepthStencilState {
   s_type:        u32,
   next:          *const c_void,
   flags:         u32,
   depth_test:    u32,
   depth_write:   u32,
   depth_compare: u32,
   depth_bounds:  u32,
   stencil_test:  u32,
   front:         StencilOpState,
   back:          StencilOpState,
   min_bounds:    f32,
   max_bounds:    f32,
}

#[repr(C)]
struct ColorBlendAttachment {
   enable:     u32,
   src_color:  u32,
   dst_color:  u32,
   color_op:   u32,
   src_alpha:  u32,
   dst_alpha:  u32,
   alpha_op:   u32,
   write_mask: u32,
}

#[repr(C)]
struct ColorBlendState {
   s_type:           u32,
   next:             *const c_void,
   flags:            u32,
   logic_op_enable:  u32,
   logic_op:         u32,
   attachment_count: u32,
   attachments:      *const ColorBlendAttachment,
   constants:        [f32; 4],
}

#[repr(C)]
struct DynamicState {
   s_type: u32,
   next:   *const c_void,
   flags:  u32,
   count:  u32,
   states: *const u32,
}

#[repr(C)]
struct GraphicsPipelineCreateInfo {
   s_type:         u32,
   next:           *const c_void,
   flags:          u32,
   stage_count:    u32,
   stages:         *const ShaderStage,
   vertex_input:   *const VertexInputState,
   input_assembly: *const InputAssemblyState,
   tessellation:   *const c_void,
   viewport:       *const ViewportState,
   rasterization:  *const RasterizationState,
   multisample:    *const MultisampleState,
   depth_stencil:  *const DepthStencilState,
   color_blend:    *const ColorBlendState,
   dynamic:        *const DynamicState,
   layout:         u64,
   render_pass:    u64,
   subpass:        u32,
   base_pipeline:  u64,
   base_index:     i32,
}

/// What the next layer or driver does for the device calls this layer
/// intercepts or makes.
#[derive(Clone, Copy)]
struct Next {
   destroy_device:          Option<DestroyDeviceFn>,
   create_render_pass:      Option<CreateFn<RenderPassCreateInfo>>,
   destroy_render_pass:     Option<DestroyFn>,
   create_swapchain:        Option<CreateFn<SwapchainCreateInfo>>,
   destroy_swapchain:       Option<DestroyFn>,
   get_swapchain_images:    Option<GetSwapchainImagesFn>,
   create_image_view:       Option<CreateFn<ImageViewCreateInfo>>,
   destroy_image_view:      Option<DestroyFn>,
   create_framebuffer:      Option<CreateFn<FramebufferCreateInfo>>,
   destroy_framebuffer:     Option<DestroyFn>,
   begin_render_pass:       Option<BeginRenderPassFn>,
   create_shader_module:    Option<CreateFn<ShaderModuleCreateInfo>>,
   destroy_shader_module:   Option<DestroyFn>,
   create_pipeline_layout:  Option<CreateFn<PipelineLayoutCreateInfo>>,
   destroy_pipeline_layout: Option<DestroyFn>,
   create_pipelines:        Option<CreatePipelinesFn>,
   destroy_pipeline:        Option<DestroyFn>,
   bind_pipeline:           Option<BindPipelineFn>,
   push_constants:          Option<PushConstantsFn>,
   draw:                    Option<DrawFn>,
}

impl Next {
   /// # Safety
   ///
   /// `gdpa` is the next layer's `vkGetDeviceProcAddr` and `device` a device
   /// it created.
   unsafe fn load(gdpa: GipaFn, device: Handle) -> Self {
      // SAFETY: forwarded from the caller; each name's signature is the
      // field's.
      unsafe {
         Self {
            destroy_device:          proc(gdpa, device, c"vkDestroyDevice"),
            create_render_pass:      proc(gdpa, device, c"vkCreateRenderPass"),
            destroy_render_pass:     proc(gdpa, device, c"vkDestroyRenderPass"),
            create_swapchain:        proc(gdpa, device, c"vkCreateSwapchainKHR"),
            destroy_swapchain:       proc(gdpa, device, c"vkDestroySwapchainKHR"),
            get_swapchain_images:    proc(gdpa, device, c"vkGetSwapchainImagesKHR"),
            create_image_view:       proc(gdpa, device, c"vkCreateImageView"),
            destroy_image_view:      proc(gdpa, device, c"vkDestroyImageView"),
            create_framebuffer:      proc(gdpa, device, c"vkCreateFramebuffer"),
            destroy_framebuffer:     proc(gdpa, device, c"vkDestroyFramebuffer"),
            begin_render_pass:       proc(gdpa, device, c"vkCmdBeginRenderPass"),
            create_shader_module:    proc(gdpa, device, c"vkCreateShaderModule"),
            destroy_shader_module:   proc(gdpa, device, c"vkDestroyShaderModule"),
            create_pipeline_layout:  proc(gdpa, device, c"vkCreatePipelineLayout"),
            destroy_pipeline_layout: proc(gdpa, device, c"vkDestroyPipelineLayout"),
            create_pipelines:        proc(gdpa, device, c"vkCreateGraphicsPipelines"),
            destroy_pipeline:        proc(gdpa, device, c"vkDestroyPipeline"),
            bind_pipeline:           proc(gdpa, device, c"vkCmdBindPipeline"),
            push_constants:          proc(gdpa, device, c"vkCmdPushConstants"),
            draw:                    proc(gdpa, device, c"vkCmdDraw"),
         }
      }
   }
}

/// A render pass the background can draw into: one subpass with one color
/// attachment.
#[derive(Clone, Copy, Debug)]
struct WindowPass {
   /// The color attachment's index, which its clear value has too.
   color:   u32,
   samples: u32,
   format:  u32,
   load_op: u32,
}

/// What a pass an armed draw begins draws into.
struct Begun {
   shape:     Option<WindowPass>,
   /// The extent of the swapchain its color attachment is an image of.
   swapchain: Option<[u32; 2]>,
   /// The `VkSurfaceKHR` that swapchain presents to, 0 when unknown.
   surface:   u64,
   window:    bool,
}

struct Swapchain {
   handle:  u64,
   extent:  [u32; 2],
   /// The `VkSurfaceKHR` it presents to.
   surface: u64,
}

/// One theme shader's pipeline for one render pass.
struct Pipeline {
   pass:       u64,
   generation: u64,
   handle:     u64,
}

struct Instance {
   key:     usize,
   handle:  usize,
   gipa:    GipaFn,
   destroy: Option<DestroyInstanceFn>,
}

struct Device {
   key:          usize,
   handle:       usize,
   gdpa:         GipaFn,
   next:         Next,
   passes:       Vec<(u64, WindowPass)>,
   swapchains:   Vec<Swapchain>,
   /// Swapchain images, with their swapchain.
   images:       Vec<(u64, u64)>,
   /// Views of swapchain images, with their swapchain.
   views:        Vec<(u64, u64)>,
   /// Framebuffers made with a view of a swapchain image, with all their
   /// views.
   framebuffers: Vec<(u64, Vec<u64>)>,
   /// The pipeline layout every background shares, 0 until one is built.
   layout:     u64,
   pipelines:  Vec<Pipeline>,
   /// Pipelines no longer drawn with, and the window draw they stopped at.
   retired:    Vec<(u64, u64)>,
}

impl Device {
   /// The main window's swapchain: popups have smaller ones.
   fn largest(&self) -> Option<&Swapchain> {
      self
         .swapchains
         .iter()
         .max_by_key(|known| u64::from(known.extent[0]) * u64::from(known.extent[1]))
   }

   /// What `begin` draws into, and whether that is the main window. Its
   /// views are `imageless` when its framebuffer is imageless.
   fn classify(&self, begin: &RenderPassBeginInfo, imageless: Option<&[u64]>) -> Begun {
      let shape = self
         .passes
         .iter()
         .find(|(pass, _)| *pass == begin.render_pass)
         .map(|(_, shape)| *shape);
      let views = imageless.or_else(|| {
         self
            .framebuffers
            .iter()
            .find(|(framebuffer, _)| *framebuffer == begin.framebuffer)
            .map(|(_, views)| views.as_slice())
      });
      let presents = shape
         .zip(views)
         .and_then(|(shape, views)| views.get(shape.color as usize))
         .and_then(|view| self.views.iter().find(|(known, _)| known == view))
         .and_then(|(_, swapchain)| {
            self
               .swapchains
               .iter()
               .find(|known| known.handle == *swapchain)
         });
      let largest = self.largest();
      let window = match (shape, presents) {
         (Some(_), Some(presents)) => {
            largest.is_some_and(|largest| largest.extent == presents.extent)
         },
         // No swapchain image went through the layer: a pass clearing the
         // whole of the largest swapchain is the best guess.
         (Some(shape), None) if self.images.is_empty() => {
            shape.load_op == ATTACHMENT_LOAD_OP_CLEAR
               && largest.is_some_and(|largest| {
                  let [width, height] = largest.extent;
                  begin.area
                     == Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                     }
               })
         },
         _ => false,
      };
      let surface = presents
         .or_else(|| largest.filter(|_| window))
         .map_or(0, |known| known.surface);
      Begun {
         shape,
         swapchain: presents.map(|known| known.extent),
         surface,
         window,
      }
   }

   /// Moves the pipelines `keep` refuses to the retired list.
   fn retire(&mut self, frame: u64, keep: impl Fn(&Pipeline) -> bool) {
      let (kept, retired) = std::mem::take(&mut self.pipelines)
         .into_iter()
         .partition(keep);
      self.pipelines = kept;
      self
         .retired
         .extend(retired.into_iter().map(|old: Pipeline| (old.handle, frame)));
   }
}

static INSTANCES: Mutex<Vec<Instance>> = Mutex::new(Vec::new());
static DEVICES: Mutex<Vec<Device>> = Mutex::new(Vec::new());
/// Every `VkSurfaceKHR`, with the window it shows.
static SURFACES: Mutex<Vec<(u64, Window)>> = Mutex::new(Vec::new());
/// Whether theme backgrounds were located, so the layer may load.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Whether the Vulkan loader took the layer.
static LOADED: AtomicBool = AtomicBool::new(false);
/// Outer window draws so far, which time retired pipelines.
static FRAMES: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicUsize = AtomicUsize::new(0);
static TOLD_MISSED: AtomicBool = AtomicBool::new(false);
static TOLD_FOUND: AtomicBool = AtomicBool::new(false);
static LOGGED: AtomicUsize = AtomicUsize::new(0);
static NOTED: AtomicUsize = AtomicUsize::new(0);

thread_local! {
   /// Whether a GPUI window draw on this thread still waits for its pass.
   static ARMED: Cell<bool> = const { Cell::new(false) };
   /// Whether a background was drawn on this thread since last asked.
   static DRAWN: Cell<bool> = const { Cell::new(false) };
}

fn instances() -> MutexGuard<'static, Vec<Instance>> {
   INSTANCES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn devices() -> MutexGuard<'static, Vec<Device>> {
   DEVICES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn surfaces() -> MutexGuard<'static, Vec<(u64, Window)>> {
   SURFACES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Discord's main window: the one the largest swapchain shows.
pub fn main_window() -> Option<Window> {
   let surface = devices()
      .iter()
      .filter_map(Device::largest)
      .max_by_key(|known| u64::from(known.extent[0]) * u64::from(known.extent[1]))
      .map(|known| known.surface)?;
   window_of(surface)
}

/// The window `surface` shows.
fn window_of(surface: u64) -> Option<Window> {
   surfaces()
      .iter()
      .find(|(known, _)| *known == surface && surface != 0)
      .map(|(_, window)| *window)
}

/// The loader's dispatch table pointer, which a device shares with its
/// command buffers and an instance with its physical devices.
///
/// # Safety
///
/// `handle` is a live dispatchable handle.
const unsafe fn key(handle: Handle) -> usize {
   // SAFETY: forwarded from the caller; dispatchable handles start with it.
   unsafe { handle.cast::<usize>().read() }
}

/// Runs `f` on the device `handle` belongs to.
///
/// # Safety
///
/// `handle` is a live device or command buffer.
unsafe fn with_device<T>(handle: Handle, f: impl FnOnce(&mut Device) -> T) -> Option<T> {
   // SAFETY: forwarded from the caller.
   let key = unsafe { key(handle) };
   devices().iter_mut().find(|device| device.key == key).map(f)
}

/// Looks `name` up through `get` as `F`.
///
/// # Safety
///
/// `get` is a `vkGet*ProcAddr` that takes `handle`, and `F` is `name`'s
/// signature.
unsafe fn proc<F: Copy>(get: GipaFn, handle: Handle, name: &CStr) -> Option<F> {
   const { assert!(size_of::<F>() == size_of::<VoidFn>()) };
   // SAFETY: forwarded from the caller.
   let found = unsafe { get(handle, name.as_ptr()) }?;
   // SAFETY: forwarded from the caller.
   Some(unsafe { std::mem::transmute_copy::<VoidFn, F>(&found) })
}

fn erase(f: *const ()) -> VoidFn {
   // SAFETY: `f` is one of this layer's entry points, which the loader calls
   // through the signature of the name it asked for.
   unsafe { std::mem::transmute::<*const (), VoidFn>(f) }
}

/// Writes the layer's manifest and names it in the environment the Vulkan
/// loader reads, unless `SUNBIRD_VULKAN_LAYER=0`.
///
/// # Safety
///
/// No other thread reads or writes the environment: this runs from the
/// library constructor, before Discord's `main` and Sunbird's own threads.
pub unsafe fn register(home: &Path) {
   if std::env::var_os("SUNBIRD_VULKAN_LAYER").is_some_and(|value| value == "0") {
      log::info!("theme shader: SUNBIRD_VULKAN_LAYER=0, backgrounds draw nothing");
      return;
   }
   let Some(library) = library_path() else {
      log::warn!("theme shader: this library's path is unknown, backgrounds draw nothing");
      return;
   };
   let Some(library) = library.to_str() else {
      log::warn!(
         "theme shader: {} isn't UTF-8, backgrounds draw nothing",
         library.display()
      );
      return;
   };
   let manifest = serde_json::json!({
      "file_format_version": "1.1.2",
      "layer": {
         "name": LAYER_NAME,
         "type": "GLOBAL",
         "library_path": library,
         "api_version": "1.3.0",
         "implementation_version": "1",
         "description": "Sunbird theme background shaders",
         "functions": { "vkNegotiateLoaderLayerInterfaceVersion": NEGOTIATE },
      },
   });
   let dir = home.join("vulkan");
   let written = std::fs::create_dir_all(&dir)
      .and_then(|()| std::fs::write(dir.join(MANIFEST), manifest.to_string()));
   if let Err(err) = written {
      log::warn!(
         "theme shader: writing {}: {err}, backgrounds draw nothing",
         dir.display()
      );
      return;
   }
   // SAFETY: forwarded from the caller.
   unsafe {
      add_to_env("VK_ADD_LAYER_PATH", dir.as_os_str());
      add_to_env("VK_INSTANCE_LAYERS", OsStr::new(LAYER_NAME));
   }
}

/// Appends `value` to the `:`-separated list in `name` unless it is there.
///
/// # Safety
///
/// As [`register`].
unsafe fn add_to_env(name: &str, value: &OsStr) {
   let joined = match std::env::var_os(name) {
      Some(old)
         if old
            .as_bytes()
            .split(|&byte| byte == b':')
            .any(|item| item == value.as_bytes()) =>
      {
         return;
      },
      Some(mut old) if !old.is_empty() => {
         old.push(":");
         old.push(value);
         old
      },
      _ => value.to_owned(),
   };
   // SAFETY: forwarded from the caller.
   unsafe { std::env::set_var(name, joined) };
}

/// The file this library was loaded from.
fn library_path() -> Option<PathBuf> {
   let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
   let here = (sunbird_vk_negotiate_layer as *const ()).cast::<c_void>();
   // SAFETY: `here` is an address in this library and `info` is writable.
   if unsafe { libc::dladdr(here, info.as_mut_ptr()) } == 0 {
      return None;
   }
   // SAFETY: `dladdr` filled `info` when it returned nonzero.
   let info = unsafe { info.assume_init() };
   if info.dli_fname.is_null() {
      return None;
   }
   // SAFETY: `dli_fname` is a NUL-terminated path owned by the dynamic
   // linker.
   let name = unsafe { CStr::from_ptr(info.dli_fname) };
   std::fs::canonicalize(OsStr::from_bytes(name.to_bytes())).ok()
}

/// Lets the layer load into Discord's instance, once `install` located what
/// backgrounds draw with. Elsewhere, such as the processes Discord starts,
/// which inherit its environment, it stays out.
pub fn enable() {
   ENABLED.store(true, Ordering::Release);
}

/// The loader's handshake with the layer, named in its manifest.
///
/// # Safety
///
/// Only the Vulkan loader calls this, with a live `VkNegotiateLayerInterface`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn sunbird_vk_negotiate_layer(
   interface: *mut NegotiateLayerInterface,
) -> i32 {
   const INTERFACE_STRUCT: u32 = 1;
   const VERSION: u32 = 2;
   if !ENABLED.load(Ordering::Acquire) {
      return ERROR_INITIALIZATION_FAILED;
   }
   // SAFETY: forwarded from the caller.
   let Some(interface) = (unsafe { interface.as_mut() }) else {
      return ERROR_INITIALIZATION_FAILED;
   };
   if interface.s_type != INTERFACE_STRUCT || interface.version < VERSION {
      log::warn!(
         "theme shader: the Vulkan loader speaks layer interface {}, backgrounds draw nothing",
         interface.version
      );
      return ERROR_INITIALIZATION_FAILED;
   }
   interface.version = VERSION;
   // SAFETY: both have `PFN_vkGet*ProcAddr`'s signature.
   unsafe {
      interface.get_instance_proc = Some(std::mem::transmute::<*const (), GipaFn>(
         get_instance_proc_addr as *const (),
      ));
      interface.get_device_proc = Some(std::mem::transmute::<*const (), GipaFn>(
         get_device_proc_addr as *const (),
      ));
   }
   interface.get_physical_device = std::ptr::null();
   LOADED.store(true, Ordering::Release);
   log::info!("theme shader: the Vulkan layer is loaded");
   SUCCESS
}

/// This layer's instance-level entry points.
fn instance_intercept(name: &CStr) -> Option<VoidFn> {
   let f = match name.to_bytes() {
      b"vkGetInstanceProcAddr" => get_instance_proc_addr as *const (),
      b"vkGetDeviceProcAddr" => get_device_proc_addr as *const (),
      b"vkCreateInstance" => create_instance as *const (),
      b"vkDestroyInstance" => destroy_instance as *const (),
      b"vkCreateDevice" => create_device as *const (),
      _ => return None,
   };
   Some(erase(f))
}

/// This layer's surface entry points, which note the window each surface
/// shows, for the pointer over it.
fn surface_intercept(name: &CStr) -> Option<VoidFn> {
   let f = match name.to_bytes() {
      b"vkCreateWaylandSurfaceKHR" => create_wayland_surface as *const (),
      b"vkCreateXcbSurfaceKHR" => create_xcb_surface as *const (),
      b"vkCreateXlibSurfaceKHR" => create_xlib_surface as *const (),
      b"vkDestroySurfaceKHR" => destroy_surface as *const (),
      _ => return None,
   };
   Some(erase(f))
}

/// This layer's device-level entry points.
fn device_intercept(name: &CStr) -> Option<VoidFn> {
   let f = match name.to_bytes() {
      b"vkDestroyDevice" => destroy_device as *const (),
      b"vkCreateRenderPass" => create_render_pass as *const (),
      b"vkDestroyRenderPass" => destroy_render_pass as *const (),
      b"vkCreateSwapchainKHR" => create_swapchain as *const (),
      b"vkDestroySwapchainKHR" => destroy_swapchain as *const (),
      b"vkGetSwapchainImagesKHR" => get_swapchain_images as *const (),
      b"vkCreateImageView" => create_image_view as *const (),
      b"vkDestroyImageView" => destroy_image_view as *const (),
      b"vkCreateFramebuffer" => create_framebuffer as *const (),
      b"vkDestroyFramebuffer" => destroy_framebuffer as *const (),
      b"vkCmdBeginRenderPass" => begin_render_pass as *const (),
      _ => return None,
   };
   Some(erase(f))
}

unsafe extern "system" fn get_instance_proc_addr(
   instance: Handle,
   name: *const c_char,
) -> Option<VoidFn> {
   // SAFETY: the loader passes a NUL-terminated name.
   let name = unsafe { CStr::from_ptr(name) };
   if let Some(ours) = instance_intercept(name) {
      return Some(ours);
   }
   if instance.is_null() {
      return None;
   }
   // SAFETY: a non-null instance handle the loader passes is live.
   let key = unsafe { key(instance) };
   let gipa = instances()
      .iter()
      .find(|known| known.key == key)
      .map(|known| known.gipa)?;
   // SAFETY: the next layer's own entry point, given its own instance.
   let theirs = unsafe { gipa(instance, name.as_ptr()) }?;
   // Device and surface calls asked through the instance are ours only where
   // the driver has them.
   Some(
      device_intercept(name)
         .or_else(|| surface_intercept(name))
         .unwrap_or(theirs),
   )
}

unsafe extern "system" fn get_device_proc_addr(
   device: Handle,
   name: *const c_char,
) -> Option<VoidFn> {
   // SAFETY: the loader passes a NUL-terminated name.
   let name = unsafe { CStr::from_ptr(name) };
   if name == c"vkGetDeviceProcAddr" {
      return Some(erase(get_device_proc_addr as *const ()));
   }
   // SAFETY: the loader passes a live device.
   let gdpa = unsafe { with_device(device, |known| known.gdpa) }?;
   // SAFETY: the next layer's own entry point, given its own device.
   let theirs = unsafe { gdpa(device, name.as_ptr()) }?;
   Some(device_intercept(name).unwrap_or(theirs))
}

/// The loader's link to the next layer in `info`'s chain, of `s_type`.
///
/// # Safety
///
/// `info` is a live create info struct handed to this layer.
unsafe fn layer_link<Link>(
   info: *const Chained,
   s_type: u32,
) -> Option<&'static mut LayerCreateInfo<Link>> {
   // SAFETY: forwarded from the caller; chains end in null.
   let mut at = unsafe { info.as_ref() }?.next;
   // SAFETY: as above, every struct in the chain starts with `Chained`.
   while let Some(chained) = unsafe { at.as_ref() } {
      if chained.s_type == s_type {
         let candidate = at.cast::<LayerCreateInfo<Link>>().cast_mut();
         // SAFETY: an `s_type` of a loader create info means its layout;
         // layers move its link along by protocol.
         let candidate = unsafe { &mut *candidate };
         if candidate.function == LAYER_LINK_INFO {
            return Some(candidate);
         }
      }
      at = chained.next;
   }
   None
}

unsafe extern "system" fn create_instance(
   info: *const Chained,
   allocator: *const c_void,
   instance: *mut Handle,
) -> i32 {
   // SAFETY: the loader passes its live create info.
   let Some(chain) = (unsafe { layer_link::<InstanceLink>(info, ty::LOADER_INSTANCE_CREATE_INFO) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: the loader's link is live through the call.
   let Some(link) = (unsafe { chain.link.as_ref() }) else {
      return ERROR_INITIALIZATION_FAILED;
   };
   let Some(gipa) = link.get_instance_proc else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // The next layer reads its own link.
   chain.link = link.next;
   // SAFETY: the next layer's `vkGetInstanceProcAddr` takes a null instance
   // for `vkCreateInstance`.
   let create =
      unsafe { proc::<CreateInstanceFn>(gipa, std::ptr::null_mut(), c"vkCreateInstance") };
   let Some(create) = create else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(info, allocator, instance) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: a successful create wrote a live instance.
   let handle = unsafe { *instance };
   // SAFETY: `gipa` takes the instance it created.
   let destroy = unsafe { proc::<DestroyInstanceFn>(gipa, handle, c"vkDestroyInstance") };
   instances().push(Instance {
      // SAFETY: as above.
      key: unsafe { key(handle) },
      handle: handle.addr(),
      gipa,
      destroy,
   });
   result
}

unsafe extern "system" fn destroy_instance(instance: Handle, allocator: *const c_void) {
   if instance.is_null() {
      return;
   }
   // SAFETY: a non-null instance being destroyed is still live.
   let key = unsafe { key(instance) };
   let mut instances = instances();
   let removed = instances
      .iter()
      .position(|known| known.key == key)
      .map(|at| instances.swap_remove(at));
   drop(instances);
   if let Some(destroy) = removed.and_then(|known| known.destroy) {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(instance, allocator) };
   }
}

unsafe extern "system" fn create_device(
   physical: Handle,
   info: *const Chained,
   allocator: *const c_void,
   device: *mut Handle,
) -> i32 {
   // SAFETY: the loader passes its live create info.
   let Some(chain) = (unsafe { layer_link::<DeviceLink>(info, ty::LOADER_DEVICE_CREATE_INFO) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: the loader's link is live through the call.
   let Some(link) = (unsafe { chain.link.as_ref() }) else {
      return ERROR_INITIALIZATION_FAILED;
   };
   let (Some(instance_proc), Some(device_proc)) = (link.get_instance_proc, link.get_device_proc)
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   chain.link = link.next;
   // A physical device shares its instance's dispatch key.
   // SAFETY: the loader passes a live physical device.
   let physical_key = unsafe { key(physical) };
   let instance = {
      let instances = instances();
      instances
         .iter()
         .find(|known| known.key == physical_key)
         .or_else(|| instances.first().filter(|_| instances.len() == 1))
         .map_or(std::ptr::null_mut(), |known| {
            std::ptr::with_exposed_provenance_mut(known.handle)
         })
   };
   // SAFETY: the next layer's `vkGetInstanceProcAddr`, given its instance.
   let create = unsafe { proc::<CreateDeviceFn>(instance_proc, instance, c"vkCreateDevice") };
   let Some(create) = create else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(physical, info, allocator, device) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: a successful create wrote a live device.
   let handle = unsafe { *device };
   // SAFETY: `device_proc` takes the device it created.
   let next = unsafe { Next::load(device_proc, handle) };
   devices().push(Device {
      // SAFETY: as above.
      key: unsafe { key(handle) },
      handle: handle.addr(),
      gdpa: device_proc,
      next,
      passes: Vec::new(),
      swapchains: Vec::new(),
      images: Vec::new(),
      views: Vec::new(),
      framebuffers: Vec::new(),
      layout: 0,
      pipelines: Vec::new(),
      retired: Vec::new(),
   });
   result
}

unsafe extern "system" fn destroy_device(device: Handle, allocator: *const c_void) {
   if device.is_null() {
      return;
   }
   // SAFETY: a non-null device being destroyed is still live.
   let key = unsafe { key(device) };
   let mut devices = devices();
   let removed = devices
      .iter()
      .position(|known| known.key == key)
      .map(|at| devices.swap_remove(at));
   drop(devices);
   let Some(known) = removed else {
      return;
   };
   // The app waited for the device to idle, so nothing still draws with
   // what the layer made.
   let next = known.next;
   if let Some(destroy) = next.destroy_pipeline {
      let pipelines = known.pipelines.iter().map(|live| live.handle);
      for pipeline in pipelines.chain(known.retired.iter().map(|(pipeline, _)| *pipeline)) {
         // SAFETY: the layer created `pipeline` on `device`.
         unsafe { destroy(device, pipeline, std::ptr::null()) };
      }
   }
   if known.layout != 0
      && let Some(destroy) = next.destroy_pipeline_layout
   {
      // SAFETY: as above.
      unsafe { destroy(device, known.layout, std::ptr::null()) };
   }
   if let Some(destroy) = next.destroy_device {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(device, allocator) };
   }
}

/// The shape of a pass the background can draw into: one subpass with one
/// color attachment, with a depth attachment or not.
///
/// # Safety
///
/// `info` describes a render pass that was just created, so its arrays are
/// live.
const unsafe fn window_pass_shape(info: &RenderPassCreateInfo) -> Option<WindowPass> {
   if info.subpass_count != 1 || info.subpasses.is_null() || info.attachments.is_null() {
      return None;
   }
   // SAFETY: forwarded from the caller.
   let subpass = unsafe { &*info.subpasses };
   if subpass.color_count != 1 || subpass.colors.is_null() {
      return None;
   }
   // SAFETY: as above, with one color attachment.
   let color = unsafe { (*subpass.colors).attachment };
   // Also refuses `VK_ATTACHMENT_UNUSED`.
   if color >= info.attachment_count {
      return None;
   }
   // SAFETY: `color` indexes the pass's attachments.
   let attachment = unsafe { &*info.attachments.add(color as usize) };
   Some(WindowPass {
      color,
      samples: attachment.samples,
      format: attachment.format,
      load_op: attachment.load_op,
   })
}

unsafe extern "system" fn create_render_pass(
   device: Handle,
   info: *const RenderPassCreateInfo,
   allocator: *const c_void,
   pass: *mut u64,
) -> i32 {
   // SAFETY: the app passes a live device.
   let Some(Some(create)) = (unsafe { with_device(device, |known| known.next.create_render_pass) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(device, info, allocator, pass) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: the create info outlives the call, and a successful create
   // wrote the pass.
   let (shape, pass) = unsafe {
      (
         info.as_ref().and_then(|info| window_pass_shape(info)),
         *pass,
      )
   };
   if LOGGED.fetch_add(1, Ordering::Relaxed) < LOGGED_PASSES {
      // SAFETY: as above.
      let attachments = unsafe { info.as_ref() }.map_or(0, |info| info.attachment_count);
      log::info!("theme shader: render pass {pass:#x}, {attachments} attachments, color {shape:?}");
   }
   if let Some(shape) = shape {
      // SAFETY: as above.
      unsafe { with_device(device, |known| known.passes.push((pass, shape))) };
   }
   result
}

unsafe extern "system" fn destroy_render_pass(device: Handle, pass: u64, allocator: *const c_void) {
   let frame = FRAMES.load(Ordering::Relaxed);
   // SAFETY: the app passes a live device.
   let destroy = unsafe {
      with_device(device, |known| {
         known.passes.retain(|(known_pass, _)| *known_pass != pass);
         // A pipeline outlives its pass, but nothing draws with it anymore.
         known.retire(frame, |live| live.pass != pass);
         known.next.destroy_render_pass
      })
   };
   if let Some(Some(destroy)) = destroy {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(device, pass, allocator) };
   }
}

unsafe extern "system" fn create_swapchain(
   device: Handle,
   info: *const SwapchainCreateInfo,
   allocator: *const c_void,
   swapchain: *mut u64,
) -> i32 {
   // SAFETY: the app passes a live device.
   let Some(Some(create)) = (unsafe { with_device(device, |known| known.next.create_swapchain) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(device, info, allocator, swapchain) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: the create info outlives the call, and a successful create
   // wrote the swapchain.
   let (created, handle) = unsafe {
      (
         info
            .as_ref()
            .map(|info| ([info.width, info.height], info.surface)),
         *swapchain,
      )
   };
   if let Some((extent, surface)) = created {
      let swapchain = Swapchain {
         handle,
         extent,
         surface,
      };
      // SAFETY: as above.
      unsafe { with_device(device, |known| known.swapchains.push(swapchain)) };
   }
   result
}

unsafe extern "system" fn destroy_swapchain(
   device: Handle,
   swapchain: u64,
   allocator: *const c_void,
) {
   // SAFETY: the app passes a live device.
   let destroy = unsafe {
      with_device(device, |known| {
         known.swapchains.retain(|known| known.handle != swapchain);
         known.images.retain(|(_, of)| *of != swapchain);
         known.views.retain(|(_, of)| *of != swapchain);
         known.next.destroy_swapchain
      })
   };
   if let Some(Some(destroy)) = destroy {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(device, swapchain, allocator) };
   }
}

/// The next layer's `name` for `instance`, as `F`.
///
/// # Safety
///
/// `instance` is live and `F` is `name`'s signature.
unsafe fn instance_proc<F: Copy>(instance: Handle, name: &CStr) -> Option<F> {
   // SAFETY: forwarded from the caller.
   let key = unsafe { key(instance) };
   let gipa = instances()
      .iter()
      .find(|known| known.key == key)
      .map(|known| known.gipa)?;
   // SAFETY: the next layer's own entry point, given its own instance.
   unsafe { proc::<F>(gipa, instance, name) }
}

/// Creates a surface through the next layer's `name`, noting the window
/// `window` reads from its create info.
///
/// # Safety
///
/// The arguments are the app's, for `name`, which takes `Info`.
unsafe fn create_surface<Info>(
   name: &CStr,
   instance: Handle,
   info: *const Info,
   allocator: *const c_void,
   surface: *mut u64,
   window: impl FnOnce(&Info) -> Window,
) -> i32 {
   // SAFETY: forwarded from the caller.
   let Some(create) = (unsafe { instance_proc::<CreateFn<Info>>(instance, name) }) else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(instance, info, allocator, surface) };
   // SAFETY: the create info outlives the call.
   if let (SUCCESS, Some(info)) = (result, unsafe { info.as_ref() }) {
      // SAFETY: a successful create wrote the surface.
      let handle = unsafe { *surface };
      let window = window(info);
      surfaces().push((handle, window));
   }
   result
}

unsafe extern "system" fn create_wayland_surface(
   instance: Handle,
   info: *const WaylandSurfaceCreateInfo,
   allocator: *const c_void,
   surface: *mut u64,
) -> i32 {
   // SAFETY: the app's arguments.
   unsafe {
      create_surface(
         c"vkCreateWaylandSurfaceKHR",
         instance,
         info,
         allocator,
         surface,
         |info| {
            blur::note_display(info.display);
            Window::Wayland(info.surface.addr())
         },
      )
   }
}

unsafe extern "system" fn create_xcb_surface(
   instance: Handle,
   info: *const XcbSurfaceCreateInfo,
   allocator: *const c_void,
   surface: *mut u64,
) -> i32 {
   // SAFETY: the app's arguments.
   unsafe {
      create_surface(
         c"vkCreateXcbSurfaceKHR",
         instance,
         info,
         allocator,
         surface,
         |info| Window::X11(info.window),
      )
   }
}

unsafe extern "system" fn create_xlib_surface(
   instance: Handle,
   info: *const XlibSurfaceCreateInfo,
   allocator: *const c_void,
   surface: *mut u64,
) -> i32 {
   // SAFETY: the app's arguments.
   unsafe {
      create_surface(
         c"vkCreateXlibSurfaceKHR",
         instance,
         info,
         allocator,
         surface,
         // X11 resource ids have 29 bits.
         |info| Window::X11(u32::try_from(info.window).unwrap_or(0)),
      )
   }
}

unsafe extern "system" fn destroy_surface(
   instance: Handle,
   surface: u64,
   allocator: *const c_void,
) {
   let gone = {
      let mut known = surfaces();
      let gone = known
         .iter()
         .find(|(known, _)| *known == surface)
         .map(|&(_, window)| window);
      known.retain(|(known, _)| *known != surface);
      gone
   };
   // Its `wl_surface` still lives, so the blur behind it can still go.
   if let Some(Window::Wayland(surface)) = gone {
      blur::forget(surface);
   }
   // SAFETY: the app passes a live instance.
   if let Some(destroy) = unsafe { instance_proc::<DestroyFn>(instance, c"vkDestroySurfaceKHR") } {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(instance, surface, allocator) };
   }
}

unsafe extern "system" fn get_swapchain_images(
   device: Handle,
   swapchain: u64,
   count: *mut u32,
   images: *mut u64,
) -> i32 {
   // SAFETY: the app passes a live device.
   let Some(Some(get)) = (unsafe { with_device(device, |known| known.next.get_swapchain_images) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { get(device, swapchain, count, images) };
   if (result != SUCCESS && result != INCOMPLETE) || images.is_null() {
      return result;
   }
   // SAFETY: with an array to fill, the app passes its length in `count`,
   // which the call set to the images it wrote.
   let written = unsafe { std::slice::from_raw_parts(images, count.read() as usize) }.to_vec();
   // SAFETY: as above.
   unsafe {
      with_device(device, |known| {
         if result == SUCCESS {
            known.images.retain(|(_, of)| *of != swapchain);
         } else {
            // A partial list leaves out images the swapchain still has.
            known.images.retain(|(image, _)| !written.contains(image));
         }
         known
            .images
            .extend(written.iter().map(|image| (*image, swapchain)));
      });
   }
   result
}

unsafe extern "system" fn create_image_view(
   device: Handle,
   info: *const ImageViewCreateInfo,
   allocator: *const c_void,
   view: *mut u64,
) -> i32 {
   // SAFETY: the app passes a live device.
   let Some(Some(create)) = (unsafe { with_device(device, |known| known.next.create_image_view) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(device, info, allocator, view) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: the create info outlives the call, and a successful create
   // wrote the view.
   let (image, view) = unsafe { (info.as_ref().map(|info| info.image), *view) };
   if let Some(image) = image {
      // SAFETY: as above.
      unsafe {
         with_device(device, |known| {
            let swapchain = known
               .images
               .iter()
               .find(|(known_image, _)| *known_image == image)
               .map(|(_, swapchain)| *swapchain);
            if let Some(swapchain) = swapchain {
               known.views.push((view, swapchain));
            }
         });
      }
   }
   result
}

unsafe extern "system" fn destroy_image_view(device: Handle, view: u64, allocator: *const c_void) {
   // SAFETY: the app passes a live device.
   let destroy = unsafe {
      with_device(device, |known| {
         known.views.retain(|(known_view, _)| *known_view != view);
         known.next.destroy_image_view
      })
   };
   if let Some(Some(destroy)) = destroy {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(device, view, allocator) };
   }
}

unsafe extern "system" fn create_framebuffer(
   device: Handle,
   info: *const FramebufferCreateInfo,
   allocator: *const c_void,
   framebuffer: *mut u64,
) -> i32 {
   // SAFETY: the app passes a live device.
   let Some(Some(create)) = (unsafe { with_device(device, |known| known.next.create_framebuffer) })
   else {
      return ERROR_INITIALIZATION_FAILED;
   };
   // SAFETY: forwarding the caller's own arguments.
   let result = unsafe { create(device, info, allocator, framebuffer) };
   if result != SUCCESS {
      return result;
   }
   // SAFETY: the create info outlives the call.
   let info = unsafe { info.as_ref() };
   // An imageless framebuffer gets its views when a pass begins.
   let views = info
      .filter(|info| info.flags & FRAMEBUFFER_CREATE_IMAGELESS == 0 && !info.attachments.is_null())
      .map(|info| {
         // SAFETY: as above, with `attachment_count` views.
         unsafe { std::slice::from_raw_parts(info.attachments, info.attachment_count as usize) }
            .to_vec()
      });
   // SAFETY: a successful create wrote the framebuffer.
   let framebuffer = unsafe { *framebuffer };
   if let Some(views) = views {
      // SAFETY: as above.
      unsafe {
         with_device(device, |known| {
            let shows_swapchain = views
               .iter()
               .any(|view| known.views.iter().any(|(known_view, _)| known_view == view));
            if shows_swapchain {
               known.framebuffers.push((framebuffer, views));
            }
         });
      }
   }
   result
}

unsafe extern "system" fn destroy_framebuffer(
   device: Handle,
   framebuffer: u64,
   allocator: *const c_void,
) {
   // SAFETY: the app passes a live device.
   let destroy = unsafe {
      with_device(device, |known| {
         known
            .framebuffers
            .retain(|(known_framebuffer, _)| *known_framebuffer != framebuffer);
         known.next.destroy_framebuffer
      })
   };
   if let Some(Some(destroy)) = destroy {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { destroy(device, framebuffer, allocator) };
   }
}

/// The views an imageless framebuffer gets as `begin` starts its pass.
///
/// # Safety
///
/// `begin` is the app's live begin info, whose chain is live too.
const unsafe fn imageless_views(begin: &RenderPassBeginInfo) -> Option<&[u64]> {
   let mut at = begin.next.cast::<Chained>();
   // SAFETY: forwarded from the caller; chains end in null and every struct
   // in them starts with `Chained`.
   while let Some(chained) = unsafe { at.as_ref() } {
      if chained.s_type == ty::RENDER_PASS_ATTACHMENT_BEGIN_INFO {
         // SAFETY: that `sType` means this layout.
         let info = unsafe { &*at.cast::<AttachmentBeginInfo>() };
         if info.views.is_null() {
            return None;
         }
         // SAFETY: it holds `count` views.
         return Some(unsafe { std::slice::from_raw_parts(info.views, info.count as usize) });
      }
      at = chained.next;
   }
   None
}

/// Logs the first passes armed draws begin that aren't the window pass.
fn note(seen: &Begun, begin: &RenderPassBeginInfo) {
   if NOTED.fetch_add(1, Ordering::Relaxed) >= NOTED_PASSES {
      return;
   }
   let into = seen.swapchain.map_or_else(
      || "no swapchain image".to_owned(),
      |[width, height]| format!("a {width}x{height} swapchain image"),
   );
   log::info!(
      "theme shader: a window draw began render pass {:#x} over {}x{} into {into}: {:?}",
      begin.render_pass,
      begin.area.width,
      begin.area.height,
      seen.shape
   );
}

/// Begins the pass, and when it is the armed draw's window pass, clears it
/// opaque and draws the background first.
unsafe extern "system" fn begin_render_pass(
   cmd: Handle,
   begin: *const RenderPassBeginInfo,
   contents: u32,
) {
   // Only armed draws look for the window pass.
   // SAFETY: the app passes a live begin info.
   let armed = unsafe { begin.as_ref() }.filter(|_| ARMED.get());
   // SAFETY: as above, with its chain.
   let imageless = armed.and_then(|begin_info| unsafe { imageless_views(begin_info) });
   // SAFETY: the app passes a live command buffer.
   let found = unsafe {
      with_device(cmd, |known| {
         let seen = armed.map(|begin_info| known.classify(begin_info, imageless));
         (known.next.begin_render_pass, seen)
      })
   };
   let Some((Some(next), seen)) = found else {
      return;
   };
   let target = match (&seen, armed) {
      (Some(seen), Some(begin_info)) if !seen.window => {
         note(seen, begin_info);
         None
      },
      (Some(seen), Some(begin_info)) => seen.shape.map(|shape| (shape, begin_info)),
      _ => None,
   };
   let Some((pass, begin_info)) = target else {
      // SAFETY: forwarding the caller's own arguments.
      unsafe { next(cmd, begin, contents) };
      return;
   };
   ARMED.set(false);
   MISSED.store(0, Ordering::Relaxed);
   let surface = seen.as_ref().map_or(0, |seen| seen.surface);
   if !TOLD_FOUND.swap(true, Ordering::Relaxed) {
      let into = seen.and_then(|seen| seen.swapchain).map_or_else(
         || "a guess".to_owned(),
         |[width, height]| format!("{width}x{height}"),
      );
      log::info!(
         "theme shader: found the window pass {:#x} into the main swapchain ({into}, {:?}):           {pass:?}",
         begin_info.render_pass,
         window_of(surface)
      );
   }
   let Some(job) = job() else {
      // SAFETY: as above.
      unsafe { next(cmd, begin, contents) };
      return;
   };
   // An opaque clear in the theme's base color: all that shows when the
   // shader can't draw, and what it replaces when it can.
   let count = begin_info.clear_count as usize;
   let mut clears = if begin_info.clear_values.is_null() {
      Vec::new()
   } else {
      // SAFETY: the begin info holds `clear_count` clear values.
      unsafe { std::slice::from_raw_parts(begin_info.clear_values, count) }.to_vec()
   };
   if pass.load_op == ATTACHMENT_LOAD_OP_CLEAR
      && let Some(clear) = clears.get_mut(pass.color as usize)
   {
      *clear = job.fallback.map(f32::to_bits);
   }
   let ours = RenderPassBeginInfo {
      clear_values: if clears.is_empty() {
         begin_info.clear_values
      } else {
         clears.as_ptr()
      },
      ..*begin_info
   };
   // SAFETY: the caller's begin info with its clear values replaced, which
   // outlive the call.
   unsafe { next(cmd, &raw const ours, contents) };
   let Program::Ready(bytecode) = &job.program else {
      return;
   };
   if contents != SUBPASS_CONTENTS_INLINE {
      return;
   }
   let area = begin_info.area;
   let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| {
      // SAFETY: `cmd` is recording the window pass it just began.
      unsafe {
         draw(
            cmd,
            pass,
            begin_info.render_pass,
            area,
            surface,
            &job,
            bytecode,
         )
      }
   }));
   match drawn {
      Ok(Ok(())) => DRAWN.set(true),
      Ok(Err(err)) => fail(job.generation, &err),
      Err(_) => fail(job.generation, "drawing panicked"),
   }
}

/// Draws the background into the pass `cmd` just began.
///
/// # Safety
///
/// `cmd` is a live command buffer recording `render_pass`, shaped as `pass`.
#[expect(
   clippy::cast_precision_loss,
   reason = "render areas are far below 2^24 pixels wide"
)]
unsafe fn draw(
   cmd: Handle,
   pass: WindowPass,
   render_pass: u64,
   area: Rect,
   surface: u64,
   job: &Job,
   bytecode: &Bytecode,
) -> Result<(), String> {
   // SAFETY: forwarded from the caller.
   let (pipeline, layout, next) =
      unsafe { pipeline(cmd, pass, render_pass, job.generation, bytecode) }?;
   let (Some(bind), Some(push), Some(draw)) = (next.bind_pipeline, next.push_constants, next.draw)
   else {
      return Err("the driver has no vkCmdDraw".to_owned());
   };
   let (width, height) = (area.width as f32, area.height as f32);
   let input = window_of(surface).map_or_else(Input::default, input::read);
   let uniforms = Uniforms {
      resolution: [width, height],
      mouse:      input.mouse.unwrap_or([width / 2.0, height / 2.0]),
      mouse_down: f32::from(u8::from(input.down)),
      time:       job.time,
      scale:      input.scale,
      focused:    f32::from(u8::from(input.focused)),
      discord:    events::signals(),
   };
   let size = u32::try_from(size_of::<Uniforms>()).unwrap_or(0);
   // SAFETY: `cmd` is recording a pass the pipeline was built for, and the
   // uniforms outlive the call that copies them.
   unsafe {
      bind(cmd, PIPELINE_BIND_POINT_GRAPHICS, pipeline);
      push(
         cmd,
         layout,
         SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
         0,
         size,
         (&raw const uniforms).cast(),
      );
      draw(cmd, 3, 1, 0, 0);
   }
   Ok(())
}

/// The pipeline drawing `generation` into `render_pass`, built on first use.
///
/// # Safety
///
/// `cmd` is a live command buffer of the device that created `render_pass`.
unsafe fn pipeline(
   cmd: Handle,
   pass: WindowPass,
   render_pass: u64,
   generation: u64,
   bytecode: &Bytecode,
) -> Result<(u64, u64, Next), String> {
   let frame = FRAMES.load(Ordering::Relaxed);
   // SAFETY: forwarded from the caller.
   let known = unsafe {
      with_device(cmd, |known| {
         known.retire(frame, |live| live.generation == generation);
         let live = known
            .pipelines
            .iter()
            .find(|live| live.pass == render_pass)
            .map(|live| live.handle);
         (live, known.layout, known.handle, known.next)
      })
   };
   let (live, layout, device, next) = known.ok_or("the command buffer's device is unknown")?;
   if let Some(live) = live {
      return Ok((live, layout, next));
   }
   let device = std::ptr::with_exposed_provenance_mut::<c_void>(device);
   let layout = if layout == 0 {
      // SAFETY: `device` is live while it records.
      let layout = unsafe { create_layout(device, &next) }?;
      // SAFETY: forwarded from the caller.
      unsafe { with_device(cmd, |known| known.layout = layout) };
      layout
   } else {
      layout
   };
   // SAFETY: `device` is live and `layout` and `render_pass` are its own.
   let pipeline = unsafe { create_pipeline(device, &next, layout, render_pass, pass, bytecode) }?;
   // SAFETY: forwarded from the caller.
   unsafe {
      with_device(cmd, |known| {
         known.pipelines.push(Pipeline {
            pass: render_pass,
            generation,
            handle: pipeline,
         });
      });
   }
   log::info!(
      "theme shader: built a background pipeline for render pass {render_pass:#x} ({} \
       samples, format {})",
      pass.samples,
      pass.format
   );
   Ok((pipeline, layout, next))
}

/// # Safety
///
/// `device` is live and `next` its next layer.
unsafe fn create_layout(device: Handle, next: &Next) -> Result<u64, String> {
   let create = next
      .create_pipeline_layout
      .ok_or("the driver has no vkCreatePipelineLayout")?;
   let range = PushConstantRange {
      stages: SHADER_STAGE_VERTEX | SHADER_STAGE_FRAGMENT,
      offset: 0,
      size:   u32::try_from(size_of::<Uniforms>()).unwrap_or(0),
   };
   let info = PipelineLayoutCreateInfo {
      s_type:         ty::PIPELINE_LAYOUT_CREATE_INFO,
      next:           std::ptr::null(),
      flags:          0,
      set_count:      0,
      sets:           std::ptr::null(),
      constant_count: 1,
      constants:      &raw const range,
   };
   let mut layout = 0;
   // SAFETY: forwarded from the caller; `info` and `range` outlive the call.
   let result = unsafe { create(device, &raw const info, std::ptr::null(), &raw mut layout) };
   if result != SUCCESS {
      return Err(format!("vkCreatePipelineLayout failed ({result})"));
   }
   Ok(layout)
}

/// # Safety
///
/// `device` is live, `next` its next layer, and `layout` and `render_pass`
/// its own.
#[expect(
   clippy::too_many_lines,
   reason = "one Vulkan pipeline description, field by field"
)]
unsafe fn create_pipeline(
   device: Handle,
   next: &Next,
   layout: u64,
   render_pass: u64,
   pass: WindowPass,
   bytecode: &Bytecode,
) -> Result<u64, String> {
   let (Some(create_module), Some(destroy_module), Some(create_pipelines)) = (
      next.create_shader_module,
      next.destroy_shader_module,
      next.create_pipelines,
   ) else {
      return Err("the driver has no vkCreateGraphicsPipelines".to_owned());
   };
   let module_info = ShaderModuleCreateInfo {
      s_type:    ty::SHADER_MODULE_CREATE_INFO,
      next:      std::ptr::null(),
      flags:     0,
      code_size: bytecode.words.len() * size_of::<u32>(),
      code:      bytecode.words.as_ptr(),
   };
   let mut module = 0;
   // SAFETY: forwarded from the caller; the words outlive the call.
   let result = unsafe {
      create_module(
         device,
         &raw const module_info,
         std::ptr::null(),
         &raw mut module,
      )
   };
   if result != SUCCESS {
      return Err(format!("vkCreateShaderModule failed ({result})"));
   }
   let stage = |stage, name: &CStr| {
      ShaderStage {
         s_type: ty::PIPELINE_SHADER_STAGE_CREATE_INFO,
         next: std::ptr::null(),
         flags: 0,
         stage,
         module,
         name: name.as_ptr(),
         specialization: std::ptr::null(),
      }
   };
   let stages = [
      stage(SHADER_STAGE_VERTEX, &bytecode.vertex_entry),
      stage(SHADER_STAGE_FRAGMENT, &bytecode.fragment_entry),
   ];
   let vertex_input = VertexInputState {
      s_type:          ty::PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
      next:            std::ptr::null(),
      flags:           0,
      binding_count:   0,
      bindings:        std::ptr::null(),
      attribute_count: 0,
      attributes:      std::ptr::null(),
   };
   let input_assembly = InputAssemblyState {
      s_type:            ty::PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
      next:              std::ptr::null(),
      flags:             0,
      topology:          PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
      primitive_restart: 0,
   };
   // wgpu set the viewport and scissor before beginning the pass.
   let viewport = ViewportState {
      s_type:         ty::PIPELINE_VIEWPORT_STATE_CREATE_INFO,
      next:           std::ptr::null(),
      flags:          0,
      viewport_count: 1,
      viewports:      std::ptr::null(),
      scissor_count:  1,
      scissors:       std::ptr::null(),
   };
   // Fill, no culling: the triangle's winding flips with wgpu's viewport.
   let rasterization = RasterizationState {
      s_type:        ty::PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
      next:          std::ptr::null(),
      flags:         0,
      depth_clamp:   0,
      discard:       0,
      polygon_mode:  0,
      cull_mode:     0,
      front_face:    0,
      depth_bias:    0,
      bias_constant: 0.0,
      bias_clamp:    0.0,
      bias_slope:    0.0,
      line_width:    1.0,
   };
   let multisample = MultisampleState {
      s_type:             ty::PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
      next:               std::ptr::null(),
      flags:              0,
      samples:            pass.samples,
      sample_shading:     0,
      min_sample_shading: 0.0,
      sample_mask:        std::ptr::null(),
      alpha_to_coverage:  0,
      alpha_to_one:       0,
   };
   let no_stencil = || {
      StencilOpState {
         fail:         0,
         pass:         0,
         depth_fail:   0,
         compare:      0,
         compare_mask: 0,
         write_mask:   0,
         reference:    0,
      }
   };
   // The background sits under everything: no depth test or write.
   let depth_stencil = DepthStencilState {
      s_type:        ty::PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
      next:          std::ptr::null(),
      flags:         0,
      depth_test:    0,
      depth_write:   0,
      depth_compare: 0,
      depth_bounds:  0,
      stencil_test:  0,
      front:         no_stencil(),
      back:          no_stencil(),
      min_bounds:    0.0,
      max_bounds:    1.0,
   };
   // Replaces the clear with the shader's color premultiplied by its alpha,
   // and that alpha, as on Windows.
   let blend_attachment = ColorBlendAttachment {
      enable:     1,
      src_color:  BLEND_FACTOR_SRC_ALPHA,
      dst_color:  BLEND_FACTOR_ZERO,
      color_op:   BLEND_OP_ADD,
      src_alpha:  BLEND_FACTOR_ONE,
      dst_alpha:  BLEND_FACTOR_ZERO,
      alpha_op:   BLEND_OP_ADD,
      write_mask: COLOR_WRITE_ALL,
   };
   let color_blend = ColorBlendState {
      s_type:           ty::PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
      next:             std::ptr::null(),
      flags:            0,
      logic_op_enable:  0,
      logic_op:         0,
      attachment_count: 1,
      attachments:      &raw const blend_attachment,
      constants:        [0.0; 4],
   };
   let dynamic_states = [DYNAMIC_STATE_VIEWPORT, DYNAMIC_STATE_SCISSOR];
   let dynamic = DynamicState {
      s_type: ty::PIPELINE_DYNAMIC_STATE_CREATE_INFO,
      next:   std::ptr::null(),
      flags:  0,
      count:  2,
      states: dynamic_states.as_ptr(),
   };
   let info = GraphicsPipelineCreateInfo {
      s_type: ty::GRAPHICS_PIPELINE_CREATE_INFO,
      next: std::ptr::null(),
      flags: 0,
      stage_count: 2,
      stages: stages.as_ptr(),
      vertex_input: &raw const vertex_input,
      input_assembly: &raw const input_assembly,
      tessellation: std::ptr::null(),
      viewport: &raw const viewport,
      rasterization: &raw const rasterization,
      multisample: &raw const multisample,
      depth_stencil: &raw const depth_stencil,
      color_blend: &raw const color_blend,
      dynamic: &raw const dynamic,
      layout,
      render_pass,
      subpass: 0,
      base_pipeline: 0,
      base_index: -1,
   };
   let mut pipeline = 0;
   // SAFETY: forwarded from the caller; every struct `info` points to
   // outlives the call.
   let result = unsafe {
      create_pipelines(
         device,
         0,
         1,
         &raw const info,
         std::ptr::null(),
         &raw mut pipeline,
      )
   };
   // SAFETY: a pipeline keeps what it needs from its module.
   unsafe { destroy_module(device, module, std::ptr::null()) };
   if result != SUCCESS {
      return Err(format!("vkCreateGraphicsPipelines failed ({result})"));
   }
   Ok(pipeline)
}

/// Destroys the pipelines retired long enough ago that no frame in flight
/// still draws with them. Under the lock, so their device can't be
/// destroyed meanwhile; destroying calls only down the chain.
fn bury(frame: u64) {
   for known in devices().iter_mut() {
      let Some(destroy) = known.next.destroy_pipeline else {
         continue;
      };
      let device = std::ptr::with_exposed_provenance_mut::<c_void>(known.handle);
      known.retired.retain(|&(pipeline, retired)| {
         if frame < retired + RETIRE_FRAMES {
            return true;
         }
         // SAFETY: the layer created `pipeline` on `device`, which is live
         // while registered, and no recorded frame uses it anymore.
         unsafe { destroy(device, pipeline, std::ptr::null()) };
         false
      });
   }
}

/// Counts a window draw and buries what it can.
fn next_frame() -> u64 {
   let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
   bury(frame);
   frame
}

/// Marks a GPUI window draw on this thread for the layer. Returns false
/// when the layer isn't loaded, so there is nothing to draw with.
///
/// # Safety
///
/// None needed: unsafe only to match `d3d11::arm`. Vulkan reads neither the
/// renderer nor what was located, since the layer sees the window pass
/// itself.
pub unsafe fn arm(_renderer: usize, _found: &ThemeBackground) -> bool {
   static TOLD: AtomicBool = AtomicBool::new(false);
   next_frame();
   if !LOADED.load(Ordering::Acquire) {
      if !TOLD.swap(true, Ordering::Relaxed) {
         log::warn!(
            "theme shader: the Vulkan layer isn't loaded (OpenGL renderer, an old Vulkan loader \
             or SUNBIRD_VULKAN_LAYER=0), no background drawn"
         );
      }
      return false;
   }
   ARMED.set(true);
   true
}

/// Ends the draw [`arm`] marked, noting when no window pass went through the
/// layer.
pub fn disarm() {
   if ARMED.replace(false)
      && MISSED.fetch_add(1, Ordering::Relaxed) == MISSED_LIMIT
      && !TOLD_MISSED.swap(true, Ordering::Relaxed)
   {
      let devices = devices();
      let count = |of: fn(&Device) -> usize| devices.iter().map(of).sum::<usize>();
      let (passes, images, views, framebuffers) = (
         count(|known| known.passes.len()),
         count(|known| known.images.len()),
         count(|known| known.views.len()),
         count(|known| known.framebuffers.len()),
      );
      let swapchains = devices
         .iter()
         .flat_map(|known| known.swapchains.iter().map(|swapchain| swapchain.extent))
         .collect::<Vec<_>>();
      drop(devices);
      log::warn!(
         "theme shader: GPUI's draws begin no pass into the main swapchain ({passes} passes, \
          swapchains {swapchains:?}, {images} images, {views} views, {framebuffers} \
          framebuffers), no background drawn"
      );
   }
}

/// Whether a background was drawn on this thread since the last call.
pub fn take_drawn() -> bool {
   DRAWN.take()
}

/// Retires the pipelines of a theme that is gone. Called by renderer draws
/// while no theme has a background shader.
pub fn drop_pipeline() {
   let frame = next_frame();
   for known in devices().iter_mut() {
      if !known.pipelines.is_empty() {
         known.retire(frame, |_| false);
      }
   }
}

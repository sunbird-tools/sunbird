//! Native adapter for the inline focused call tile. Placement policy lives in
//! plugins, and the renderer only consumes the resolved rectangle.

use std::{
   cell::Cell,
   ptr,
   sync::atomic::{
      AtomicBool,
      AtomicUsize,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::{index::Isa, locate::focused_stream};

use crate::{
   gpui::{
      self,
      RawAnyElement,
      gpui_px,
   },
   layout::{
      self,
      Rect,
      Reference,
      Target,
   },
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod arm64;
#[cfg(all(any(target_os = "windows", target_os = "linux"), target_arch = "x86_64"))]
mod cross_platform;

static READY: AtomicBool = AtomicBool::new(false);
static STAGE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SPACER_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static MEMBER_STRIP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static MEMBER_STRIP_RETURN: AtomicUsize = AtomicUsize::new(0);

pub fn supported() -> bool {
   READY.load(Ordering::Acquire)
}

pub const fn supports_image(image: &Image<'_>) -> bool {
   focused_stream::supports_platform(Isa::HOST, image.format)
}

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), x86_desktop))]
struct Sites {
   stage: usize,
   tile: focused_stream::InlinePath,
   name: usize,
   badge: usize,
   zoom: usize,
   strip: focused_stream::MemberStripPath,
}

pub enum InstallError {
   Unavailable(String),
   IncompleteRollback(String),
}

impl From<String> for InstallError {
   fn from(error: String) -> Self {
      Self::Unavailable(error)
   }
}

impl From<&str> for InstallError {
   fn from(error: &str) -> Self {
      error.to_owned().into()
   }
}

pub fn install(
   image: &Image<'static>,
   ix: &crate::located::LazyIndex<'_>,
) -> Result<(), InstallError> {
   #[cfg(any(all(target_os = "macos", target_arch = "aarch64"), x86_desktop))]
   {
      static INCOMPLETE_ROLLBACK: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
      let mut incomplete = INCOMPLETE_ROLLBACK
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      if *incomplete {
         return Err(InstallError::IncompleteRollback(
            "a previous focused call installation could not be rolled back".to_owned(),
         ));
      }
      if supported() {
         return Ok(());
      }
      if !supports_image(image) {
         return Err("no focused call adapter for this platform".into());
      }
      if !gpui::supports_push_any() {
         return Err("focused stream: GPUI element builders unavailable".into());
      }
      let stage = crate::located::get("focused_stream::geometry_ready_v2", || {
         focused_stream::geometry_ready(ix)
      })?;
      // Use new keys for these locators because earlier builds cached misses.
      let tile = crate::located::get("focused_stream::inline_call_v2", || {
         focused_stream::inline_path(ix)
      })?;
      focused_stream::verify_abi(image, Isa::HOST, stage, tile)?;
      let name = crate::located::get("focused_stream::name_bottom", || {
         focused_stream::name_bottom(ix)
      })?;
      let sites = Sites {
         stage,
         tile,
         name,
         badge: crate::located::get("focused_stream::name_badge_after", || {
            focused_stream::name_badge_after(ix, name)
         })?,
         zoom: crate::located::get("focused_stream::zoom_lift_v2", || {
            focused_stream::zoom_lift(ix)
         })?,
         // Recheck the Linux GOT target even if the former locator succeeded.
         strip: crate::located::get("focused_stream::member_strip_call", || {
            focused_stream::member_strip_path(ix)
         })?,
      };
      #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
      let outcome = arm64::install(image, &sites);
      #[cfg(x86_desktop)]
      let outcome = cross_platform::install(image, &sites);
      *incomplete = matches!(outcome, Err(InstallError::IncompleteRollback(_)));
      outcome?;
      overlays::READY.store(true, Ordering::Release);
      READY.store(true, Ordering::Release);
      drop(incomplete);
      log::info!(
         "focused stream: stage {stage:#x}, inline tile call {:#x}",
         sites.tile.call_site
      );
      Ok(())
   }
   #[cfg(not(any(all(target_os = "macos", target_arch = "aarch64"), x86_desktop)))]
   {
      let _ = (image, ix);
      Err("no focused call adapter for this platform".into())
   }
}

#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), x86_desktop))]
mod install;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), x86_desktop))]
use install::CodeEdit;

/// A snapshot copied by the stage shim before Phoenix builds the focused tile.
#[repr(C)]
#[derive(Clone, Copy)]
struct Geometry {
   width:            f32,
   stage_height:     f32,
   call_height:      f32,
   members_progress: f32,
   stream_aspect:    f32,
}

#[derive(Clone, Copy)]
struct Viewport {
   rect:                 Rect,
   stage_width:          f32,
   wrap_tile:            bool,
   overlay_bottom_inset: f32,
   zoom_lift:            ZoomLift,
   member_toggle:        MemberToggle,
   overlay_avoidance:    Option<OverlayAvoidance>,
}

#[derive(Clone, Copy)]
struct OverlayAvoidance {
   options:       layout::MemberOverlayAvoidance,
   expanded_top:  f32,
   progress:      f32,
   stream_aspect: f32,
   strip:         Option<Rect>,
}

impl OverlayAvoidance {
   fn place(self, overlay: Rect) -> Rect {
      let Some(row) = self.strip else { return overlay };
      if !overlay.valid() || !overlap(overlay.x, overlay.width, row.x, row.width)
         || !overlap(overlay.y, overlay.height, row.y, row.height)
      {
         return overlay;
      }
      let bottom = row.y - self.options.gap.resolve(row.height);
      Rect { y: blend(overlay.y, bottom - overlay.height, self.progress), ..overlay }
   }

   fn name(self, tile: Rect, bottom: f32, left: f32) -> Option<Rect> {
      let row = self.strip?;
      let scale = row.height / 112.0;
      let height = 32.0 * scale;
      let width = (self.options.name_width.resolve(tile.width) * scale).min(tile.width - left);
      Some(Rect { x: tile.x + left, y: tile.y + tile.height - bottom - height, width, height })
   }

   fn zoom(self, tile: Rect, bottom_inset: f32, margin: f32) -> Option<Rect> {
      let row = self.strip?;
      if !self.stream_aspect.is_finite() || self.stream_aspect <= 0.0 {
         return None;
      }
      let scale = row.height / 112.0;
      // Phoenix uses a 120px minimap, capped at a 32:9 aspect ratio, and
      // a 32px controls row with an 8px gap. Both share the same right edge.
      let width = (self.stream_aspect.min(32.0 / 9.0) * 120.0).max(64.0) * scale;
      let height = 160.0 * scale;
      let padding = 12.0 * scale;
      Some(Rect {
         x: tile.x + tile.width - padding - width,
         y: tile.y + tile.height - padding - bottom_inset - margin - height,
         width,
         height,
      })
   }

   fn name_limit(self, name: Rect, zoom: Rect) -> Option<f32> {
      if !overlap(name.y, name.height, zoom.y, zoom.height) {
         return None;
      }
      let gap = self.options.gap.resolve(self.strip?.height);
      // Change the badge row's width, leaving its native children to truncate
      // the rendered text while retaining the original name.
      Some((zoom.x - name.x - gap).max(0.0))
   }
}

fn overlap(start: f32, length: f32, other_start: f32, other_length: f32) -> bool {
   length > 0.0 && other_length > 0.0 && start < other_start + other_length && other_start < start + length
}

#[derive(Clone, Copy)]
enum MemberToggle {
   Shift(f32),
   Top(f32),
}

impl MemberToggle {
   fn resolve(self, native_top: f32) -> Option<f32> {
      match self {
         Self::Shift(shift) if shift != 0.0 && native_top.is_finite() => Some(native_top + shift),
         Self::Shift(_) => None,
         Self::Top(top) => Some(top),
      }
   }
}

#[derive(Clone, Copy)]
struct ZoomLift {
   native_weight: f32,
   custom_pixels: f32,
}

impl ZoomLift {
   const NATIVE: Self = Self { native_weight: 1.0, custom_pixels: 0.0 };

   fn target(pixels: Option<f32>) -> Self {
      pixels.map_or(Self::NATIVE, |custom_pixels| Self { native_weight: 0.0, custom_pixels })
   }

   fn mix(self, to: Self, progress: f32) -> Self {
      Self {
         native_weight: blend(self.native_weight, to.native_weight, progress),
         custom_pixels: blend(self.custom_pixels, to.custom_pixels, progress),
      }
   }

   fn apply(self, native: f32) -> f32 {
      if self.native_weight == 0.0 || !native.is_finite() {
         return self.custom_pixels;
      }
      self.native_weight.mul_add(native, self.custom_pixels)
   }
}

#[derive(Clone, Copy, Default)]
enum Handoff {
   #[default]
   Idle,
   Prepared { spacer: *mut f32, viewport: Viewport },
   Armed(Viewport),
}

thread_local! {
   static FRAME: Cell<Handoff> = const { Cell::new(Handoff::Idle) };
}

fn resolve(geometry: Geometry, rule: layout::Rule) -> Option<Rect> {
   let height = match rule.relative_to {
      Reference::Call => geometry.call_height,
      Reference::Stage => geometry.stage_height,
   };
   rule.resolve(Rect { x: 0.0, y: 0.0, width: geometry.width, height })
}

fn resolve_rules(geometry: Geometry, rules: layout::Rules) -> Option<Viewport> {
   let placement = |rule: layout::Rule| {
      let rect = resolve(geometry, rule)?;
      let resolve_inset = |inset: layout::Length| inset.resolve(rect.height).min(rect.height);
      let name = resolve_inset(rule.overlay_bottom_inset);
      let zoom = rule.zoom_bottom_inset.map(resolve_inset).or_else(|| (name > 0.0).then_some(name));
      Some((rect, name, ZoomLift::target(zoom)))
   };
   let expanded = placement(rules.base);
   let ((rect, overlay_bottom_inset, zoom_lift), wrap_tile) = if let Some(collapsed) = rules.when_members_collapsed {
      let progress = geometry.members_progress;
      if !progress.is_finite() {
         return None;
      }
      let collapsed = placement(collapsed);
      let at_progress = match progress {
         t if t <= 0.0 => collapsed?,
         t if t >= 1.0 => expanded?,
         t => {
            let (from, from_bottom, from_zoom) = collapsed?;
            let (to, to_bottom, to_zoom) = expanded?;
            (interpolate(from, to, t), blend(from_bottom, to_bottom, t), from_zoom.mix(to_zoom, t))
         },
      };
      // Keep the same element structure throughout a two-position rule.
      let wrap = [collapsed, expanded].into_iter().flatten().any(|(rect, ..)| needs_wrap(geometry, rect));
      (at_progress, wrap)
   } else {
      let placement = expanded?;
      (placement, needs_wrap(geometry, placement.0))
   };
   rect.valid().then_some(Viewport {
      rect,
      stage_width: geometry.width,
      wrap_tile,
      overlay_bottom_inset,
      zoom_lift,
      member_toggle: MemberToggle::Shift(member_toggle_shift(geometry)),
      overlay_avoidance: None,
   })
}

fn member_toggle_shift(geometry: Geometry) -> f32 {
   let Geometry { width, call_height, members_progress, stream_aspect, .. } = geometry;
   if !stream_aspect.is_finite() || stream_aspect <= 0.0 || !members_progress.is_finite() {
      return 0.0;
   }
   let fitted_height = (width.min(call_height * stream_aspect).floor() / stream_aspect).floor();
   // Phoenix already makes up the first 72 px of space below its centered
   // stream. Any remaining gap lifts Show Members away from the call controls.
   let lower_gap = (call_height - fitted_height) * 0.5;
   (lower_gap - 72.0).max(0.0) * (1.0 - members_progress.clamp(0.0, 1.0))
}

fn member_row_shift(geometry: Geometry, native_top: f32, inset: layout::Length) -> f32 {
   if !native_top.is_finite() || !geometry.members_progress.is_finite()
      || !geometry.call_height.is_finite() || geometry.call_height <= 0.0
   {
      return 0.0;
   }
   let call_anchored_top = top_from_call_bottom(geometry.call_height, inset);
   (call_anchored_top - native_top) * geometry.members_progress.clamp(0.0, 1.0)
}

fn animated_member_positions(
   geometry: Geometry,
   expanded_inset: layout::Length,
   motion: layout::MemberRowAnimation,
) -> Option<(f32, f32)> {
   let height = geometry.call_height;
   let progress = geometry.members_progress;
   if !height.is_finite() || height <= 0.0 || !progress.is_finite() {
      return None;
   }
   let collapsed = top_from_call_bottom(height, motion.collapsed_top_from_call_bottom);
   let expanded = top_from_call_bottom(height, expanded_inset);
   let row_top = blend(collapsed, expanded, progress.clamp(0.0, 1.0));
   let toggle_top = row_top + motion.toggle_offset_from_row_top.resolve(height);
   toggle_top.is_finite().then_some((row_top, toggle_top))
}

fn top_from_call_bottom(height: f32, inset: layout::Length) -> f32 {
   (height - inset.resolve(height)).max(0.0)
}

const fn focus_target(tag: u64) -> Option<Target> {
   const PARTICIPANT: u64 = 1 << 63;
   const STREAM: u64 = PARTICIPANT + 1;
   match tag {
      PARTICIPANT => Some(Target::FocusedParticipant),
      tag if tag < PARTICIPANT || tag == STREAM => Some(Target::FocusedStream),
      _ => None,
   }
}

fn interpolate(collapsed: Rect, expanded: Rect, progress: f32) -> Rect {
   let edge = |from, to| blend(from, to, progress);
   let x = edge(collapsed.x, expanded.x);
   let y = edge(collapsed.y, expanded.y);
   Rect {
      x,
      y,
      width: edge(collapsed.x + collapsed.width, expanded.x + expanded.width) - x,
      height: edge(collapsed.y + collapsed.height, expanded.y + expanded.height) - y,
   }
}

fn blend(from: f32, to: f32, progress: f32) -> f32 {
   (to - from).mul_add(progress, from)
}

fn needs_wrap(geometry: Geometry, rect: Rect) -> bool {
   let centered_left = (geometry.width - rect.width) * 0.5;
   (rect.x - centered_left).abs() >= 0.001
}

/// Resolve once per native render without changing the fitting pass or any
/// of the other branches that build the member strip and its controls.
unsafe extern "C" fn prepare(
   geometry: *const Geometry,
   spacer: *mut f32,
   member_row_top: *mut f32,
   focused_tile: *const u64,
) {
   let viewport = if supported() && !focused_tile.is_null() {
      // SAFETY: the shim copied all five floats to an aligned Geometry.
      let geometry = unsafe { geometry.read() };
      // SAFETY: the ABI guard verifies the live enum passed to the native
      // aspect-ratio helper and to this renderer's main tile builder.
      let target = focus_target(unsafe { focused_tile.read() });
      target.and_then(layout::current).and_then(|rules| {
         let mut view = resolve_rules(geometry, rules)?;
         // SAFETY: this is the fit helper's output that the strip reads next.
         let mut row_top = unsafe { member_row_top.read() };
         if let Some(inset) = rules.member_row_top_from_call_bottom {
            if let Some(motion) = rules.member_row_animation {
               if let Some((top, toggle_top)) = animated_member_positions(geometry, inset, motion) {
                  // SAFETY: the row has yet to consume the verified position slot.
                  unsafe { member_row_top.write(top) };
                  row_top = top;
                  view.member_toggle = MemberToggle::Top(toggle_top);
               }
            } else {
               let shift = member_row_shift(geometry, row_top, inset);
               if shift != 0.0 {
                  row_top += shift;
                  // SAFETY: the row has yet to consume the position in this frame.
                  unsafe { member_row_top.write(row_top) };
                  view.member_toggle = MemberToggle::Shift(member_toggle_shift(geometry) + shift);
               }
            }
         }
         if let Some(options) = rules.member_overlay_avoidance
            && row_top.is_finite()
            && geometry.members_progress.is_finite()
            && geometry.members_progress > 0.0
         {
            view.overlay_avoidance = Some(OverlayAvoidance {
               options,
               expanded_top: rules.member_row_top_from_call_bottom
                  .filter(|_| rules.member_row_animation.is_some())
                  .map_or(row_top, |inset| top_from_call_bottom(geometry.call_height, inset)),
               progress: geometry.members_progress.clamp(0.0, 1.0),
               stream_aspect: geometry.stream_aspect,
               strip: None,
            });
         }
         Some(view)
      })
   } else {
      None
   };
   let _ = FRAME.try_with(|frame| {
      frame.set(viewport.map_or(Handoff::Idle, |viewport| Handoff::Prepared { spacer, viewport }));
   });
}

/// The child renderer knows the visible tile count from the same model it
/// uses to build the row. Only forward its dimensions to that call's tile.
unsafe extern "C" fn capture_member_strip(
   caller: usize,
   count: usize,
   pinned: usize,
   dimensions: *const [f32; 3],
) {
   if caller != MEMBER_STRIP_RETURN.load(Ordering::Acquire) {
      return;
   }
   let _ = FRAME.try_with(|frame| {
      if let Handoff::Prepared { spacer, mut viewport } = frame.get()
         && let Some(mut overlay) = viewport.overlay_avoidance
      {
         // SAFETY: the checked shim copied three initialized dimension floats.
         let sizes = unsafe { dimensions.read() };
         overlay.strip = member_strip_rect(viewport.stage_width, overlay.expanded_top, count, pinned, sizes);
         viewport.overlay_avoidance = Some(overlay);
         frame.set(Handoff::Prepared { spacer, viewport });
      }
   });
}

#[expect(clippy::cast_precision_loss, reason = "guarded UI counts are limited before conversion")]
fn member_strip_rect(
   width: f32,
   top: f32,
   count: usize,
   pinned: usize,
   [tile_width, tile_height, pinned_width]: [f32; 3],
) -> Option<Rect> {
   let total = count.checked_add(pinned)?;
   if !(1..=65_536).contains(&total) || pinned > 1
      || ![tile_width, tile_height, pinned_width].into_iter().all(|value| value.is_finite() && value > 0.0)
   {
      return None;
   }
   let gap = tile_height / 14.0;
   let tiles = count as f32 * tile_width;
   let pinned_tile = pinned as f32 * pinned_width;
   let gaps = (total - 1) as f32 * gap;
   let edge_padding = 2.0 * gap;
   let span = (tiles + pinned_tile + gaps).min(width - edge_padding);
   let rect = Rect { x: (width - span) * 0.5, y: top, width: span, height: tile_height };
   rect.valid().then_some(rect)
}

/// Only the verified main tile path can commit the prepared viewport. Match
/// the live spacer slot so an unrelated or incomplete render cannot arm it.
unsafe extern "C" fn arm_spacer(spacer: *mut f32, member_toggle_top: *mut f32) {
   let _ = FRAME.try_with(|frame| {
      if let Handoff::Prepared { spacer: expected, viewport } = frame.take()
         && expected == spacer
      {
         // SAFETY: the shim is at the verified load from this live slot.
         unsafe { spacer.write(viewport.rect.y) };
         if !member_toggle_top.is_null() {
            // SAFETY: the shim passes the verified position slot in this same frame.
            let native_top = unsafe { member_toggle_top.read() };
            if let Some(top) = viewport.member_toggle.resolve(native_top) {
               // SAFETY: this position is consumed later by the member toggle builder.
               unsafe { member_toggle_top.write(top) };
            }
         }
         frame.set(Handoff::Armed(viewport));
      }
   });
}

fn take_viewport() -> Option<Viewport> {
   FRAME.try_with(|frame| {
      let Handoff::Armed(viewport) = frame.get() else { return None };
      frame.set(Handoff::Idle);
      Some(viewport)
   }).ok().flatten()
}

mod overlays {
   use std::{
      cell::Cell,
      ffi::c_void,
      sync::atomic::{AtomicBool, Ordering},
   };

   use super::Viewport;
   use crate::gpui::{self, gpui_px};

   pub(super) static READY: AtomicBool = AtomicBool::new(false);

   #[derive(Clone, Copy)]
   struct NameAnchor {
      bottom: f32,
      left: f32,
   }

   thread_local! {
      static VIEWPORT: Cell<Option<Viewport>> = const { Cell::new(None) };
      static NAME_ANCHOR: Cell<Option<NameAnchor>> = const { Cell::new(None) };
   }

   pub(super) fn render_tile<T>(viewport: Option<Viewport>, render: impl FnOnce() -> T) -> T {
      VIEWPORT.with(|slot| NAME_ANCHOR.with(|anchor| {
         let previous = slot.replace(viewport);
         let previous_anchor = anchor.take();
         let output = render();
         anchor.set(previous_anchor);
         slot.set(previous);
         output
      }))
   }

   #[expect(clippy::float_cmp, reason = "skip an unchanged native style setter argument")]
   pub(super) unsafe extern "C" fn move_name(bottom: *mut f32, div: *mut c_void) {
      if !READY.load(Ordering::Acquire) {
         return;
      }
      if let Some(view) = VIEWPORT.with(Cell::get) {
         // SAFETY: the shim uses the saved scalar argument for the bottom setter.
         let native_bottom = unsafe { bottom.read() };
         let inset = native_bottom + view.overlay_bottom_inset;
         if !inset.is_finite() {
            return;
         }
         if view.overlay_avoidance.is_some() {
            // SAFETY: the guarded setter receives this initialized outer Div.
            unsafe {
               gpui::style_borrowed_div(div, |style| {
                  let left = style.pixel_length(style.at.inset[3]);
                  NAME_ANCHOR.with(|slot| slot.set(left.map(|left| NameAnchor { bottom: inset, left })));
               });
            }
         }
         if inset != native_bottom {
            // SAFETY: the same saved scalar feeds the original style setter.
            unsafe { bottom.write(inset) };
         }
      }
   }

   pub(super) unsafe extern "C" fn place_name(div: *mut c_void) {
      let Some(view) = VIEWPORT.with(Cell::get) else { return };
      let Some(avoid) = view.overlay_avoidance else { return };
      let Some(anchor) = NAME_ANCHOR.with(Cell::take) else { return };
      let Some(name) = avoid.name(view.rect, anchor.bottom, anchor.left) else { return };
      let placed = avoid.place(name);
      let width = if view.zoom_lift.native_weight == 0.0 {
         avoid.zoom(view.rect, view.overlay_bottom_inset, view.zoom_lift.custom_pixels)
            .and_then(|zoom| avoid.name_limit(placed, avoid.place(zoom)))
      } else {
         None
      };
      // SAFETY: this is the badge Div owned by the guarded margin setter.
      unsafe {
         gpui::style_borrowed_div(div, |style| {
            shift_up(style, name.y - placed.y);
            if let Some(width) = width {
               let max_width = style.at.max_size[0];
               let width = style.pixel_length(max_width).map_or(width, |native| width.min(native));
               style.length(max_width, gpui_px(width));
            }
         });
      }
   }

   #[expect(clippy::float_cmp, reason = "skip an unchanged native style setter argument")]
   pub(super) unsafe extern "C" fn place_zoom(bottom: *mut f32, div: *mut c_void) {
      if !READY.load(Ordering::Acquire) {
         return;
      }
      if let Some(view) = VIEWPORT.with(Cell::get) {
         // SAFETY: the shim passes the live native lift before the setter consumes it.
         let native = unsafe { bottom.read() };
         let margin = view.zoom_lift.apply(native);
         if let Some(avoid) = view.overlay_avoidance
            && let Some(zoom) = avoid.zoom(view.rect, view.overlay_bottom_inset, margin)
         {
            let lift = zoom.y - avoid.place(zoom).y;
            // SAFETY: this is the zoom Div owned by the guarded margin setter.
            unsafe {
               gpui::style_borrowed_div(div, |style| {
                  if view.zoom_lift.native_weight == 0.0 {
                     style.float(style.at.flex_shrink, 0.0);
                  }
                  shift_up(style, lift);
               });
            }
         }
         if margin != native && margin.is_finite() {
            // SAFETY: the same saved scalar feeds the original style setter.
            unsafe { bottom.write(margin) };
         }
      }
   }

   fn shift_up(style: &gpui::Style, lift: f32) {
      // Both overlays stay in their native flex slots. A relative inset
      // shifts their descendants and hit targets together.
      const RELATIVE: u8 = 0;
      const UNSET_POSITION: u8 = 2;
      if lift > 0.0
         && matches!(style.byte(style.at.position), Some(RELATIVE | UNSET_POSITION))
         && style.pixel_length(style.at.inset[0]).is_none()
         && style.pixel_length(style.at.inset[2]).is_none()
      {
         style.length(style.at.inset[0], gpui_px(-lift));
      }
   }
}

/// The call centers this tile in its stage. Offsetting a same-size relative
/// wrapper moves the native video and its hit targets together, without
/// changing how the surrounding call lays out its controls.
unsafe fn place_tile(sret: *mut RawAnyElement, viewport: Viewport) {
   let rect = viewport.rect;
   let centered_left = (viewport.stage_width - rect.width) * 0.5;
   let left = rect.x - centered_left;
   if !viewport.wrap_tile || sret.is_null() {
      return;
   }
   let Some(mut wrapper) = gpui::raw_div() else {
      return;
   };
   gpui::style_div(&mut wrapper, |style| {
      style.length(style.at.inset[3], gpui_px(left));
      style.length(style.at.size[0], gpui_px(rect.width));
      style.length(style.at.size[1], gpui_px(rect.height));
      style.float(style.at.flex_shrink, 0.0);
   });
   // SAFETY: the original tile builder wrote a complete AnyElement at sret.
   // push_any moves it into the new wrapper, or leaves it available to restore.
   let mut tile = unsafe { ptr::read(sret) };
   if gpui::push_any(&mut wrapper, &mut tile) {
      gpui::write_any(wrapper, sret);
   } else {
      // SAFETY: the original output slot belongs to this render call.
      unsafe { ptr::write(sret, tile) };
   }
}

#[cfg(test)]
#[expect(clippy::float_cmp, reason = "synthetic layout fixtures have exact expected pixel values")]
mod tests {
   use super::*;
   use crate::layout::{Length, Rule};

   #[test]
   fn the_same_insets_resolve_relative_to_the_requested_surface() {
      let geometry = Geometry {
         width: 1200.0,
         stage_height: 800.0,
         call_height: 1000.0,
         members_progress: 1.0,
         stream_aspect: 16.0 / 9.0,
      };
      let rule = Rule {
         relative_to: Reference::Stage,
         inset: [Length::Pixels(0.0), Length::Pixels(20.0), Length::Pixels(8.0), Length::Fraction(0.5)],
         overlay_bottom_inset: Length::Pixels(0.0),
         zoom_bottom_inset: None,
      };
      let stage = resolve(geometry, rule).unwrap();
      assert_eq!(stage, Rect { x: 600.0, y: 0.0, width: 580.0, height: 792.0 });
      let call = resolve(geometry, Rule { relative_to: Reference::Call, ..rule }).unwrap();
      assert_eq!(call, Rect { height: 992.0, ..stage });
   }

   #[test]
   fn interpolates_all_edges_and_reverses_without_a_new_transition() {
      let geometry = Geometry { width: 1200.0, stage_height: 800.0, call_height: 1000.0, members_progress: 0.0, stream_aspect: 16.0 / 9.0 };
      let expanded = Rule {
         relative_to: Reference::Stage,
         inset: [Length::Pixels(40.0), Length::Pixels(40.0), Length::Pixels(8.0), Length::Pixels(120.0)],
         overlay_bottom_inset: Length::Pixels(40.0),
         zoom_bottom_inset: None,
      };
      let collapsed = Rule {
         relative_to: Reference::Call,
         inset: [Length::Pixels(0.0); 4],
         overlay_bottom_inset: Length::Fraction(0.072),
         zoom_bottom_inset: Some(Length::Pixels(0.0)),
      };
      let rules = layout::Rules {
         base: expanded,
         when_members_collapsed: Some(collapsed),
         member_row_top_from_call_bottom: None,
         member_row_animation: None,
         member_overlay_avoidance: None,
      };
      let at = |progress| resolve_rules(Geometry { members_progress: progress, ..geometry }, rules).unwrap();
      assert_eq!(at(0.0).rect, resolve(geometry, collapsed).unwrap());
      assert_eq!(at(1.0).rect, resolve(geometry, expanded).unwrap());
      assert_eq!(at(0.5).rect, Rect { x: 60.0, y: 20.0, width: 1120.0, height: 876.0 });
      assert_eq!(at(0.5).overlay_bottom_inset, 56.0);
      assert_eq!(at(0.5).zoom_lift.apply(72.0), 20.0);
      assert_eq!(at(1.0).member_toggle.resolve(0.0), None);
      assert_eq!(at(0.0).member_toggle.resolve(0.0), Some(90.5));
      assert_eq!(at(0.5).member_toggle.resolve(0.0), Some(45.25));
      assert!(at(0.0).wrap_tile);
      let frames = [0.0, 0.25, 0.5, 0.75, 0.5, 0.25, 0.0].map(|progress| at(progress).rect);
      assert_eq!(frames[..3], [frames[6], frames[5], frames[4]]);
      assert_eq!(at(-0.1).rect, at(0.0).rect);
      assert_eq!(at(1.1).rect, at(1.0).rect);
   }

   #[test]
   fn the_zoom_clearance_replaces_the_native_lift() {
      let fixed = ZoomLift::target(Some(72.0));
      assert_eq!(fixed.apply(72.0), 72.0);
      assert_eq!(fixed.apply(20.0), 72.0);
      assert_eq!(ZoomLift::NATIVE.apply(20.0), 20.0);
      assert_eq!(ZoomLift::NATIVE.mix(fixed, 0.5).apply(20.0), 46.0);
   }

   #[test]
   fn the_expanded_row_moves_to_the_call_edge_for_a_short_stream() {
      let geometry = Geometry {
         width: 1200.0, stage_height: 888.0, call_height: 1000.0,
         members_progress: 1.0, stream_aspect: 3.0,
      };
      let inset = Length::Pixels(32.0);
      let final_top = |native_top| native_top + member_row_shift(geometry, native_top, inset);
      assert_eq!(final_top(700.0), 968.0);
      assert_eq!(final_top(896.0), 968.0);
      assert_eq!(final_top(984.0), 968.0);
      assert_eq!(member_row_shift(Geometry { members_progress: 0.5, ..geometry }, 700.0, inset), 134.0);
      assert_eq!(member_row_shift(Geometry { members_progress: 0.0, ..geometry }, 700.0, inset), 0.0);
      assert!(matches!(focus_target(48), Some(Target::FocusedStream)));
      assert!(matches!(focus_target((1 << 63) + 1), Some(Target::FocusedStream)));
      assert!(matches!(focus_target(1 << 63), Some(Target::FocusedParticipant)));
      assert!(focus_target((1 << 63) + 2).is_none());
   }

   #[test]
   fn the_docked_row_and_toggle_move_down_together_when_members_hide() {
      let geometry = Geometry {
         width: 663.0, stage_height: 1009.0, call_height: 1289.0,
         members_progress: 1.0, stream_aspect: 2.0,
      };
      let motion = layout::MemberRowAnimation {
         collapsed_top_from_call_bottom: Length::Pixels(120.0),
         toggle_offset_from_row_top: Length::Pixels(8.0),
      };
      let at = |members_progress| {
         animated_member_positions(
            Geometry { members_progress, ..geometry }, Length::Pixels(200.0), motion,
         ).unwrap()
      };
      assert_eq!(at(1.0), (1089.0, 1097.0));
      assert_eq!(at(0.0), (1169.0, 1177.0));
      let frames = [1.0, 0.75, 0.5, 0.25, 0.5, 0.75, 1.0].map(at);
      assert!(frames[..4].windows(2).all(|pair| pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1));
      assert_eq!(frames[..3], [frames[6], frames[5], frames[4]]);
      assert_eq!(MemberToggle::Top(frames[2].1).resolve(765.0), Some(1137.0));
   }

   #[test]
   fn stream_overlays_use_independent_collision_and_share_an_aligned_edge() {
      let at = |width, count, progress| {
         let tile = Rect { x: 0.0, y: 0.0, width, height: 1289.0 };
         let overlay = OverlayAvoidance {
            options: layout::MemberOverlayAvoidance {
               gap: Length::Pixels(8.0),
               name_width: Length::Pixels(152.0),
            },
            expanded_top: 1089.0,
            progress,
            stream_aspect: 286.0 / 120.0,
            strip: member_strip_rect(width, 1089.0, count, 0, [195.0, 112.0, 195.0]),
         };
         (tile, overlay)
      };
      let bottom = |rect: Rect| rect.y + rect.height;
      for (width, badge_width) in [(402.0, 84.0), (525.0, 207.0)] {
         let (tile, avoid) = at(width, 2, 1.0);
         let name = avoid.place(avoid.name(tile, 84.0, 12.0).unwrap());
         let zoom = avoid.place(avoid.zoom(tile, 72.0, 0.0).unwrap());
         assert_eq!(bottom(name), 1081.0);
         assert_eq!(bottom(zoom), bottom(name));
         assert_eq!(zoom.width, 286.0);
         assert_eq!(avoid.name_limit(name, zoom).unwrap(), badge_width);
      }

      let (tile, avoid) = at(998.0, 2, 1.0);
      let name = avoid.name(tile, 84.0, 12.0).unwrap();
      let zoom = avoid.zoom(tile, 72.0, 0.0).unwrap();
      let strip = avoid.strip.unwrap();
      assert_eq!(zoom.x - (strip.x + strip.width), 2.0);
      let one_pixel = Rect { x: zoom.x - 1.0, ..zoom };
      assert_eq!(avoid.place(one_pixel), one_pixel);
      assert_eq!(avoid.place(zoom), zoom);
      assert_eq!(avoid.place(name), name);

      let (tile, avoid) = at(759.0, 2, 1.0);
      let name = avoid.name(tile, 84.0, 12.0).unwrap();
      let zoom = avoid.zoom(tile, 72.0, 0.0).unwrap();
      assert_eq!(avoid.place(name), name);
      assert_eq!(bottom(avoid.place(zoom)), 1081.0);

      let (tile, portrait) = at(575.0, 2, 1.0);
      let portrait = OverlayAvoidance { stream_aspect: 9.0 / 16.0, ..portrait };
      let name = portrait.name(tile, 84.0, 12.0).unwrap();
      let zoom = portrait.zoom(tile, 72.0, 0.0).unwrap();
      assert_eq!(bottom(portrait.place(name)), 1081.0);
      assert_eq!(portrait.place(zoom), zoom);

      let (tile, avoid) = at(402.0, 2, 0.5);
      let name = avoid.place(avoid.name(tile, 84.0, 12.0).unwrap());
      let zoom = avoid.place(avoid.zoom(tile, 72.0, 0.0).unwrap());
      assert_eq!(bottom(name), 1143.0);
      assert_eq!(bottom(name), bottom(zoom));
      let (tile, avoid) = at(402.0, 0, 1.0);
      assert!(avoid.zoom(tile, 72.0, 0.0).is_none());
   }

   #[test]
   fn only_the_matching_spacer_arms_a_one_use_viewport() {
      let viewport = Viewport {
         rect: Rect { x: 0.0, y: 20.0, width: 800.0, height: 600.0 },
         stage_width: 800.0,
         wrap_tile: false,
         overlay_bottom_inset: 0.0,
         zoom_lift: ZoomLift::NATIVE,
         member_toggle: MemberToggle::Shift(40.0),
         overlay_avoidance: None,
      };
      let mut spacer = 24.0;
      let mut other = 12.0;
      let mut member_toggle_top = 50.0;
      let spacer_ptr = &raw mut spacer;
      let stage = || FRAME.with(|frame| frame.set(Handoff::Prepared { spacer: spacer_ptr, viewport }));
      stage();
      assert!(take_viewport().is_none());
      // SAFETY: both pointers refer to live local test slots.
      unsafe { arm_spacer(&raw mut other, &raw mut member_toggle_top) };
      assert_eq!(other, 12.0);
      assert_eq!(member_toggle_top, 50.0);
      assert!(take_viewport().is_none());
      stage();
      // SAFETY: the matching prepared slot is still live.
      unsafe { arm_spacer(&raw mut spacer, &raw mut member_toggle_top) };
      assert_eq!(spacer, 20.0);
      assert_eq!(member_toggle_top, 90.0);
      assert_eq!(take_viewport().unwrap().rect, viewport.rect);
      assert!(take_viewport().is_none());
   }

   #[test]
   #[expect(clippy::too_many_lines, reason = "exercise one plugin lifecycle in the same runtime")]
   fn quickjs_plugins_can_move_and_release_the_same_surface() {
      use rquickjs::{
         CatchResultExt,
         Context,
         Runtime,
      };

      let runtime = Runtime::new().unwrap();
      let context = Context::full(&runtime).unwrap();
      context.with(|ctx| {
         let globals = ctx.globals();
         let generation = std::rc::Rc::new(Cell::new(1));
         let load = std::rc::Rc::clone(&generation);
         let zoom = crate::js::test_layout_object(&ctx, "zoom", |_| true).unwrap();
         let custom = crate::js::test_layout_object(&ctx, "custom", move |_| load.get() == 1).unwrap();
         globals.set("zoom", zoom).unwrap();
         globals.set("custom", custom).unwrap();
         let disable = std::rc::Rc::clone(&generation);
         globals.set("replaceLoad", rquickjs::Function::new(ctx.clone(), move || disable.set(2)).unwrap()).unwrap();
         let evaluate = |code: &str| ctx.eval::<(), _>(code).catch(&ctx).unwrap();
         evaluate(r"
            const unsupported = zoom.set('call.focusedStream', {});
            unsupported.update({});
            unsupported();
         ");
         READY.store(true, Ordering::Release);
         evaluate(r"
            const target = 'call.focusedStream';
            const base = zoom.set(target, {relativeTo: 'call'});
            let other;
            function move() {
               other = custom.set(target, {relativeTo: 'call', inset: {left: '50%', top: 16}});
            }
            move();
            base.update({relativeTo: 'stage', inset: {bottom: 8}});
            let rejected = false;
            try { other.update({relativeTo: 'call', inset: {left: NaN}}); }
            catch (error) { rejected = error instanceof TypeError; }
            if (!rejected) throw Error('invalid inset');
            custom.set('unrecognized-surface', {})();
         ");
         let geometry = Geometry {
            width: 1200.0,
            stage_height: 800.0,
            call_height: 1000.0,
            members_progress: 1.0,
            stream_aspect: 16.0 / 9.0,
         };
         let current = |progress| {
            let geometry = Geometry { members_progress: progress, ..geometry };
            layout::current(Target::FocusedStream).and_then(|rules| resolve_rules(geometry, rules)).map(|view| view.rect)
         };
         assert_eq!(current(1.0), Some(Rect { x: 600.0, y: 16.0, width: 600.0, height: 984.0 }));
         assert_eq!(current(0.0), current(1.0));
         evaluate(r"
            other.update({
               relativeTo: 'stage', inset: {right: '50%', top: 8},
               whenMembersCollapsed: {relativeTo: 'call', inset: {left: '50%', top: 16, bottom: 72}},
            });
         ");
         assert_eq!(current(1.0), Some(Rect { x: 0.0, y: 8.0, width: 600.0, height: 792.0 }));
         assert_eq!(current(0.0), Some(Rect { x: 600.0, y: 16.0, width: 600.0, height: 912.0 }));
         assert_eq!(current(0.5), Some(Rect { x: 300.0, y: 12.0, width: 600.0, height: 852.0 }));
         evaluate("other(); other();");
         assert_eq!(current(1.0), Some(Rect { x: 0.0, y: 0.0, width: 1200.0, height: 792.0 }));
         evaluate("base.update({relativeTo: 'stage', inset: {bottom: 8}, whenMembersCollapsed: {relativeTo: 'call', inset: {bottom: 72}}});");
         assert_eq!(current(1.0).unwrap().height, 792.0);
         assert_eq!(current(0.0).unwrap().height, 928.0);
         assert_eq!(current(0.5).unwrap().height, 860.0);
         assert_eq!(current(f32::NAN), None);
         evaluate("move();");
         crate::js::unload(&ctx, "custom");
         evaluate(r"
            other.update({relativeTo: 'call'});
            custom.set(target, {get relativeTo() { replaceLoad(); return 'call'; }});
            move();
         ");
         assert_eq!(generation.get(), 2);
         assert_eq!(current(1.0).unwrap().height, 792.0);
         evaluate("base.update({relativeTo: 'call'});");
         assert_eq!(current(1.0).unwrap().height, 1000.0);
         assert_eq!(current(0.0), current(1.0));
         assert_eq!(current(0.5), current(1.0));
         evaluate("base.update({relativeTo: 'call', overlayBottomInset: 72, zoomControlsBottomInset: 60, memberRowTopFromCallBottom: 32});");
         let rules = layout::current(Target::FocusedStream).unwrap();
         assert!(matches!(rules.member_row_top_from_call_bottom, Some(Length::Pixels(32.0))));
         let view = resolve_rules(geometry, rules).unwrap();
         assert_eq!(view.overlay_bottom_inset, 72.0);
         assert_eq!(view.zoom_lift.apply(72.0), 60.0);
         evaluate(r"
            const participant = zoom.set('call.focusedParticipant', {
               relativeTo: 'call', inset: {bottom: 72}, memberRowTopFromCallBottom: 200,
            });
            participant.update({
               relativeTo: 'call', inset: {bottom: 84}, memberRowTopFromCallBottom: 216,
               memberRowAnimation: {collapsedTopFromCallBottom: '12%', toggleOffsetFromRowTop: 8},
            });
            let rejectedMotion = false;
            try {
               participant.update({
                  relativeTo: 'call',
                  memberRowAnimation: {collapsedTopFromCallBottom: 120, toggleOffsetFromRowTop: 8},
               });
            } catch (error) { rejectedMotion = error instanceof TypeError; }
            if (!rejectedMotion) throw Error('missing expanded member row position');
         ");
         let participant = layout::current(Target::FocusedParticipant).unwrap();
         assert_eq!(resolve_rules(geometry, participant).unwrap().rect.height, 916.0);
         assert!(matches!(participant.member_row_top_from_call_bottom, Some(Length::Pixels(216.0))));
         let row = animated_member_positions(geometry, Length::Pixels(216.0), participant.member_row_animation.unwrap());
         assert_eq!(row, Some((784.0, 792.0)));
         assert_eq!(current(1.0).unwrap().height, 1000.0);
         evaluate(r"
            base.update({
               relativeTo: 'call', memberRowTopFromCallBottom: 200,
               avoidMemberOverlayOverlap: {gap: 8, nameWidth: 160},
            });
         ");
         let narrow = Geometry { width: 848.0, ..geometry };
         let mut spacer = 36.0;
         let mut row_top = 600.0;
         let mut toggle_top = 608.0;
         let tag = 48;
         MEMBER_STRIP_RETURN.store(1, Ordering::Release);
         // SAFETY: the simulated frame slots and strip dimensions are initialized.
         unsafe {
            prepare(&raw const narrow, &raw mut spacer, &raw mut row_top, &raw const tag);
            capture_member_strip(2, 3, 0, &[195.0, 112.0, 195.0]);
            capture_member_strip(1, 3, 0, &[195.0, 112.0, 195.0]);
            arm_spacer(&raw mut spacer, &raw mut toggle_top);
         }
         MEMBER_STRIP_RETURN.store(0, Ordering::Release);
         let view = take_viewport().unwrap();
         let avoid = view.overlay_avoidance.unwrap();
         assert_eq!(row_top, 800.0);
         assert_eq!(avoid.strip.unwrap().width, 601.0);
         let name = avoid.name(view.rect, 84.0, 12.0).unwrap();
         let zoom = avoid.zoom(view.rect, 72.0, 0.0).unwrap();
         assert_eq!(name.y - avoid.place(name).y, 124.0);
         assert_eq!(zoom.y - avoid.place(zoom).y, 124.0);
         crate::js::unload(&ctx, "zoom");
         assert_eq!(current(1.0), None);
         assert!(layout::current(Target::FocusedParticipant).is_none());
         READY.store(false, Ordering::Release);
      });
   }
}

//! Floating panels (`phoenix.ui.showFloatingPanel`): plugin overlays Discord
//! draws over its own window, moved by dragging their header.
//!
//! They ride the overlay stack [`crate::modal`] hooks, so a panel needs no
//! window of ours and no `WebView`, and it is drawn by the same section
//! renderer as `phoenix.ui.openPage`. Discord's mouse-move locator is
//! x86-only, so a drag follows the OS pointer between frames instead.

use std::{
   ffi::c_void,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         Ordering,
      },
   },
};

use phoenix_runtime::{
   PageEvent,
   PageNode,
   PanelHeight,
   PanelWidth,
};

use crate::{
   gpui::{
      self,
      RawDiv,
      RcFnVtbl,
      argb_to_hsla,
      gpui_px,
   },
   modal::PageModalSpec,
};

const WIDTH: f32 = 340.0;
const PADDING: f32 = 12.0;
/// Minimized a panel is only its header, kept wide enough that the title and
/// both controls stay apart.
const MINIMIZED_WIDTH: f32 = 180.0;
/// How much of a panel stays reachable when it is dragged past an edge.
const KEEP_VISIBLE: f32 = 48.0;
/// The strip at the top of Discord's window that its own titlebar claims from
/// the window manager. A press there moves Discord's window and never reaches
/// our overlay, so a card whose header sat inside it could not be grabbed
/// again: no panel is drawn above this line.
const TITLEBAR: f32 = 35.0;
/// The header's height: its controls' line, taller than the title's.
const HEADER_LINE: f32 = 20.0;
const BODY_GAP: f32 = 10.0;
const BORDER: f32 = 1.0;
/// How much room an expanded card keeps under its corner, which a card low in
/// the window is moved up for, since a sliver of body is still worth scrolling.
const MIN_CARD: f32 = 120.0;
/// Default height of Discord's titlebar (`app-title`) above `app-body`,
/// updated dynamically from `app-title`'s layout when available.
const TITLEBAR_DOCK: f32 = 32.0;
/// Height of Discord's native channel / side-panel header bar so a docked
/// sidebar's top divider aligns flush across the whole window.
const DOCK_HEADER_HEIGHT: f32 = 48.0;
/// Discord's native UI font family (inherited by every element in our panels).
const UI_FONT: &str = "gg sans";
/// Fallback top inset when `app-body` workspace displacement is unavailable.
const CHANNEL_HEADER_BOTTOM: f32 = 82.0;
/// Fallback bottom clearance when `app-body` workspace displacement is unavailable.
const COMPOSER_CLEARANCE: f32 = 68.0;
/// Subtle inset margin used only in fallback overlay mode.
const DOCK_MARGIN: f32 = 6.0;
/// Minimum width left visible for Discord's main workspace beside a docked
/// right sidebar, so channels, chat, and screen shares stay usable.
const DOCK_KEEP_DISCORD: f32 = 360.0;
/// Default minimum width of a docked right sidebar when resized by dragging its
/// left border.
const DOCK_MIN_WIDTH: f32 = 360.0;
/// Width of the left-edge resize hit strip on a docked right sidebar.
const RESIZE_HANDLE_W: f32 = 6.0;
const POSITION_ABSOLUTE: u8 = 1;
const ALIGN_CENTER: u8 = 4;

/// A panel opts into native full-height right-docked sidebar layout by setting
/// `at` to a negative X coordinate at `y == 0.0` (which user drags can never
/// produce since floating corners always clamp to `x >= 0, y >= TITLEBAR`).
fn is_docked_right(at: (f32, f32)) -> bool {
   at.0 < 0.0 && at.1 == 0.0
}

/// One floating panel. `spec` is replaced whole on an update, the way a page
/// modal is, so a plugin redraws by sending its sections again.
struct FloatingPanel {
   id:          u64,
   /// The plugin that opened it, so unloading one takes its panels with it.
   owner:       String,
   spec:        PageModalSpec,
   /// Window-relative top-left corner, in pixels (or `(-1.0, 0.0)` when
   /// right-docked as a full-height sidebar).
   at:          (f32, f32),
   /// User-resized width override while docked to the right edge.
   dock_width:  Option<f32>,
   minimized:   bool,
   chrome:      Chrome,
   /// What the plugin draws in the header, if anything.
   header:      Option<Arc<HeaderExtra>>,
   /// Run when its own cross closed it, for a caller with no JS handler of
   /// its own, like a wasm plugin's page.
   on_close:    Option<Arc<dyn Fn() + Send + Sync>>,
}

/// What a plugin draws in a panel's header, before the collapse and close
/// controls: the nodes a page is built from, so a count badge, a button, or
/// a row of them. A press or a pick in one reports through `on_event` the
/// way the body's sections do, and the plugin feeds it new numbers by
/// handing the panel a new tree ([`set_header`]).
pub struct HeaderExtra {
   pub root:     PageNode,
   pub on_event: Arc<dyn Fn(PageEvent) + Send + Sync>,
}

/// A panel as one frame draws it, taken under the lock and used after it.
struct Drawn {
   id:           u64,
   spec:         PageModalSpec,
   at:           (f32, f32),
   docked_right: bool,
   dock_width:   f32,
   minimized:    bool,
   chrome:       Chrome,
   header:       Option<Arc<HeaderExtra>>,
}

/// An active horizontal drag on a docked sidebar's left resize handle.
struct ResizeDrag {
   panel:       u64,
   grab:        phoenix_ui_desktop::Pointer,
   start_width: f32,
}

/// A drag in progress: which panel, where the pointer was when it started,
/// and where the panel was then. Only the difference of two pointer readings
/// is used, so the OS origin never matters.
struct Drag {
   panel: u64,
   grab:  phoenix_ui_desktop::Pointer,
   from:  (f32, f32),
   moved: bool,
}

impl Drag {
   /// A press alone must not replace the requested corner with the one a
   /// narrow window draws. Once moved, a drag can return to its starting point.
   fn target(&mut self, at: (f32, f32)) -> Option<(f32, f32)> {
      if !self.moved && at == (self.grab.x, self.grab.y) {
         return None;
      }
      self.moved = true;
      Some((
         self.from.0 + (at.0 - self.grab.x),
         self.from.1 + (at.1 - self.grab.y),
      ))
   }
}

#[test]
fn a_press_alone_keeps_the_requested_panel_corner() {
   let start = (640.4, 185.6);
   let mut drag = Drag {
      panel: 1,
      grab:  phoenix_ui_desktop::Pointer {
         x:            start.0,
         y:            start.1,
         primary_down: true,
         #[cfg(target_os = "linux")]
         press:        1,
      },
      from:  (600.0, 160.0),
      moved: false,
   };
   assert_eq!(drag.target(start), None);
   assert!(!drag.moved);
   assert_eq!(drag.target((620.4, 185.6)), Some((580.0, 160.0)));
   assert_eq!(drag.target(start), Some(drag.from));
}

/// Element ID prefix assigned to a right-docked sidebar's positioning frame.
const DOCK_FRAME_PREFIX: &str = "sunbird-dock-frame-";

static FLOATING_PANELS: Mutex<Vec<FloatingPanel>> = Mutex::new(Vec::new());
static DRAG: Mutex<Option<Drag>> = Mutex::new(None);
static RESIZE_DRAG: Mutex<Option<ResizeDrag>> = Mutex::new(None);
static SIZE_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Width (in GPUI px) reserved on the right edge of Discord's `app-body` while
/// a docked right sidebar is open and expanded, or `0.0` when none is docked.
static DOCK_RESERVE_WIDTH: AtomicU32 = AtomicU32::new(0);
/// Live height of Discord's `app-title` bar above `app-body`.
static TITLEBAR_HEIGHT: AtomicU32 = AtomicU32::new(TITLEBAR_DOCK.to_bits());
#[cfg(target_os = "macos")]
static FRAME_SIZE: Mutex<Option<(f32, f32)>> = Mutex::new(None);

/// Width (in GPUI px) to reserve on `app-body`'s right margin so Discord's
/// content (screen shares, voice chat, channels, member list) flexes beside
/// the docked sidebar instead of sitting underneath it.
pub fn dock_reserve_width() -> Option<f32> {
   let width = f32::from_bits(DOCK_RESERVE_WIDTH.load(Ordering::Acquire));
   (width.is_finite() && width > 1.0).then_some(width)
}

/// Records the live height of Discord's `app-title` bar so a docked right
/// sidebar starts flush beneath the titlebar on every platform/zoom.
pub fn record_titlebar_height(px: f32) {
   if !px.is_finite() || !(16.0..=80.0).contains(&px) {
      return;
   }
   let rounded = px.round();
   let prev = f32::from_bits(TITLEBAR_HEIGHT.load(Ordering::Relaxed));
   if (prev - rounded).abs() > 0.5 {
      TITLEBAR_HEIGHT.store(rounded.to_bits(), Ordering::Relaxed);
      crate::modal::refresh_overlays();
   }
}

fn dock_top() -> f32 {
   let height = f32::from_bits(TITLEBAR_HEIGHT.load(Ordering::Relaxed));
   if height.is_finite() && (16.0..=80.0).contains(&height) {
      height
   } else {
      TITLEBAR_DOCK
   }
}

/// Maximum right-edge dock width shared across rendering, resizing, and
/// workspace reservation.
const DOCK_MAX_WIDTH: f32 = 1600.0;

fn dock_width_bounds(chrome: &Chrome) -> (f32, f32) {
   let max_w = chrome
      .max_width
      .unwrap_or(960.0)
      .clamp(260.0, DOCK_MAX_WIDTH);
   let avail = window_size().map_or(max_w, |(w, _)| (w - DOCK_KEEP_DISCORD).max(260.0));
   let upper = max_w.min(avail);
   let min_w = chrome
      .min_width
      .unwrap_or_else(|| DOCK_MIN_WIDTH.min(upper))
      .clamp(260.0, upper);
   (min_w, upper)
}

/// Whether `field_key` belongs to a currently minimized panel so keyboard
/// handlers do not submit hidden composers.
pub fn is_minimized_field_key(field_key: &str) -> bool {
   let Some(rest) = field_key.strip_prefix("sunbird-panel-") else {
      return false;
   };
   let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
   let Ok(id) = rest[..digits_len].parse::<u64>() else {
      return false;
   };
   panels().iter().any(|p| p.id == id && p.minimized)
}

/// Computes the right-edge workspace width to reserve for all visible
/// expanded docked sidebars, storing it atomically and returning whether it
/// changed.
fn store_dock_reserve(width: f32) -> bool {
   let sanitized = if width.is_finite() && width > 1.0 && width <= DOCK_MAX_WIDTH {
      width.round()
   } else {
      0.0
   };
   let bits = sanitized.to_bits();
   DOCK_RESERVE_WIDTH.swap(bits, Ordering::AcqRel) != bits
}

/// Syncs `DOCK_RESERVE_WIDTH` with the current open panels and refreshes both
/// `Workspace` (`app-body`) and overlays when workspace reservation changes.
fn sync_dock_tracking() {
   let reserve = panels()
      .iter()
      .filter(|panel| is_docked_right(panel.at) && !panel.minimized)
      .map(effective_dock_width)
      .fold(0.0_f32, f32::max);
   if store_dock_reserve(reserve) {
      crate::mana_theme::request_apply();
      crate::modal::refresh_workspace_and_overlays();
   }
}

#[test]
fn dock_reserve_and_titlebar_height_sanitize_values() {
   let _ = store_dock_reserve(440.4);
   assert_eq!(dock_reserve_width(), Some(440.0));
   assert!(!store_dock_reserve(440.2));

   assert!(store_dock_reserve(0.0));
   assert_eq!(dock_reserve_width(), None);
   assert!(!store_dock_reserve(f32::NAN));
   assert!(!store_dock_reserve(-20.0));
   assert!(!store_dock_reserve(5000.0));

   assert!((dock_top() - TITLEBAR_DOCK).abs() < 1e-3);
}
/// Whether the press being dispatched landed on a control inside a card. A
/// card that drags anywhere hears a press after the control under the
/// pointer does, since the bubble phase runs innermost first, so a mark left
/// here leaves that press to the control.
static CONTROL_PRESS: AtomicBool = AtomicBool::new(false);

// ponytail: GPUI keeps an element id it has seen for the process, so every
// panel opened leaves its id's name behind; pool ids if plugins open panels
// by the thousand.
fn body_id(id: u64) -> String {
   format!("sunbird-panel-{id}")
}

/// Whether a panel is open at all, which the shared page press handlers ask
/// before they answer with no modal on screen.
pub fn any() -> bool {
   !panels().is_empty()
}

fn panels() -> MutexGuard<'static, Vec<FloatingPanel>> {
   FLOATING_PANELS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
}

fn drag() -> MutexGuard<'static, Option<Drag>> {
   DRAG.lock().unwrap_or_else(PoisonError::into_inner)
}

fn resize_drag() -> MutexGuard<'static, Option<ResizeDrag>> {
   RESIZE_DRAG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Leaves a press on `div` to the control it holds: without this a panel set
/// to drag anywhere moves under a slider's knob or a dropdown instead of
/// letting it be used. Only while a panel is open, so a page in Settings
/// draws the same controls with no listener of ours on them.
pub fn leave_press_to_control(div: &mut RawDiv) {
   if any() {
      crate::modal::listen_mouse_down(div, std::ptr::dangling_mut::<u8>(), &CONTROL_VTBL);
   }
}

/// Whether the press being dispatched landed on a control first. Read rather
/// than taken, because one press reaches the header's listener and the card's
/// (a panel dragged anywhere) and both have to leave it alone. What keeps a
/// mark out of the next press is [`clear_control_press`], which GPUI runs for
/// every press before any listener reads one.
fn control_pressed() -> bool {
   CONTROL_PRESS.load(Ordering::Relaxed)
}

/// Forgets a control's mark, in the capture phase that opens a press. GPUI
/// offers every mouse-down listener both phases of every press, whether or
/// not the pointer is over it, so the mark a press leaves cannot reach the
/// next one: capture runs before any bubble listener reads it.
fn clear_control_press() {
   CONTROL_PRESS.store(false, Ordering::Relaxed);
}

/// What a floating panel draws around its sections.
#[derive(Clone, Copy)]
#[expect(
   clippy::struct_excessive_bools,
   reason = "each chrome option is its own flag, as in the plugin API"
)]
pub struct Chrome {
   /// Whether a press anywhere on the card drags it, not only its header.
   pub drag_anywhere: bool,
   /// Which header controls it draws. Without either, only the plugin can
   /// collapse or close it.
   pub minimizable:   bool,
   pub closable:      bool,
   /// Whether a press outside the card closes it, as its close control does.
   pub close_outside: bool,
   pub max_height:    PanelHeight,
   pub width:         PanelWidth,
   /// What the plugin allows the card's width to be. None either way is no
   /// bound at all: a fitted card may then be as narrow or as wide as its
   /// content, including wider than the screen.
   pub min_width:     Option<f32>,
   pub max_width:     Option<f32>,
}

/// What a panel opens with before its options are read.
impl Default for Chrome {
   fn default() -> Self {
      Self {
         drag_anywhere: false,
         minimizable:   true,
         closable:      true,
         close_outside: false,
         max_height:    PanelHeight::Standard,
         width:         PanelWidth::Standard,
         min_width:     None,
         max_width:     None,
      }
   }
}

/// How a floating panel opens.
pub struct Look {
   pub at:        (f32, f32),
   pub minimized: bool,
   pub chrome:    Chrome,
   pub header:    Option<Arc<HeaderExtra>>,
   pub on_close:  Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Just over half the window, as the panel this follows caps itself at 52vh.
fn default_max_height() -> f32 {
   window_height().map_or(520.0, |height| height * 0.52)
}

/// Opens a panel at `at` under the id its caller allocated, which also
/// numbers the buttons and fields its sections draw. A panel is drawn by
/// Discord's own render, so this never has to run on the UI thread.
pub fn open(id: u64, owner: &str, spec: PageModalSpec, look: Look) {
   panels().push(FloatingPanel {
      id,
      owner: owner.to_owned(),
      spec,
      at: look.at,
      dock_width: None,
      minimized: look.minimized,
      chrome: look.chrome,
      header: look.header,
      on_close: look.on_close,
   });
   sync_dock_tracking();
   crate::modal::refresh_overlays();
}

/// Changes open panel `id` and redraws it, or None once it is closed.
fn with_panel<R>(id: u64, change: impl FnOnce(&mut FloatingPanel) -> R) -> Option<R> {
   let changed = panels().iter_mut().find(|panel| panel.id == id).map(change);
   if changed.is_some() {
      crate::modal::refresh_overlays();
   }
   changed
}

fn read_panel<R>(id: u64, read: impl FnOnce(&FloatingPanel) -> R) -> Option<R> {
   panels().iter().find(|panel| panel.id == id).map(read)
}

/// Replaces `id`'s sections, keeping where it sits and whether it is
/// minimized. False when it is already closed.
pub fn update(id: u64, spec: PageModalSpec) -> bool {
   with_panel(id, |panel| panel.spec = spec).is_some()
}

/// Replaces what `id` draws in its header, or clears it with None.
pub fn set_header(id: u64, header: Option<Arc<HeaderExtra>>) -> bool {
   with_panel(id, |panel| panel.header = header).is_some()
}

pub fn set_chrome(id: u64, chrome: Chrome) -> bool {
   let ok = with_panel(id, |panel| panel.chrome = chrome).is_some();
   if ok {
      sync_dock_tracking();
   }
   ok
}

/// Sets `id`'s chrome, minimized state and, given a finite one, its corner
/// in one change, so the close cross cannot land between them.
pub fn restyle(id: u64, chrome: Chrome, minimized: bool, at: Option<(f32, f32)>) -> bool {
   let ok = with_panel(id, |panel| {
      panel.chrome = chrome;
      panel.dock_width = None;
      panel.minimized = minimized;
      if let Some(at) = at.filter(|at| at.0.is_finite() && at.1.is_finite()) {
         panel.at = at;
      }
   })
   .is_some();
   if ok {
      sync_dock_tracking();
   }
   ok
}

pub fn chrome(id: u64) -> Option<Chrome> {
   read_panel(id, |panel| panel.chrome)
}

pub fn set_minimized(id: u64, minimized: bool) -> bool {
   let ok = with_panel(id, |panel| panel.minimized = minimized).is_some();
   if ok {
      sync_dock_tracking();
   }
   ok
}

/// Moves `id` to `at`, kept as asked and drawn inside the window, so a
/// window made wide enough puts it there. A corner that is not finite is
/// refused, since no clamp places it.
pub fn move_to(id: u64, at: (f32, f32)) -> bool {
   let ok =
      at.0.is_finite() && at.1.is_finite() && with_panel(id, |panel| panel.at = at).is_some();
   if ok {
      sync_dock_tracking();
   }
   ok
}

pub fn close(id: u64) -> bool {
   let mut panels = panels();
   let Some(at) = panels.iter().position(|panel| panel.id == id) else {
      return false;
   };
   let panel = panels.remove(at);
   drop(panels);
   drag().take_if(|drag| drag.panel == id);
   resize_drag().take_if(|drag| drag.panel == id);
   recycle(id, panel.owner.is_empty());
   sync_dock_tracking();
   crate::modal::refresh_overlays();
   true
}

/// Hands a closed panel's text boxes and slider states to the ones drawn
/// next. Its header's nodes are keyed by the page it is drawn outside a
/// modal as, its body by the wasm page's own id or, for a JS panel, by the
/// sections the plugin numbered. Only the spaces it drew in are named, since
/// the counters overlap and a stray key would free another page's boxes.
fn recycle(id: u64, wasm: bool) {
   let header = crate::modal::page_outside_modal(id);
   let nodes: &[u64] = if wasm { &[id, header] } else { &[header] };
   crate::modal::recycle_fields((!wasm).then_some(id), nodes);
   for &page in nodes {
      crate::modal::recycle_sliders(page);
   }
   crate::modal::forget_selects(&[id, header]);
   crate::modal::forget_panel_actions(id);
}

/// Closes every panel `owner` opened, for an unloaded or reloaded plugin.
pub fn close_owner(owner: &str) {
   let mut panels = panels();
   let gone: Vec<u64> = panels
      .iter()
      .filter(|panel| panel.owner == owner)
      .map(|panel| panel.id)
      .collect();
   panels.retain(|panel| panel.owner != owner);
   drop(panels);
   if !gone.is_empty() {
      drag().take_if(|drag| gone.contains(&drag.panel));
      resize_drag().take_if(|drag| gone.contains(&drag.panel));
      for id in gone {
         recycle(id, owner.is_empty());
      }
      sync_dock_tracking();
      crate::modal::refresh_overlays();
   }
}

/// How much of a card has to stay inside the window to its right, which is
/// the whole of it where its width is known before it is laid out. A fitted
/// card is as wide as its content, and a minimized one as wide as its title,
/// so there only what the plugin said it is at least holds it in.
fn held_width(panel: &FloatingPanel) -> f32 {
   if panel.minimized {
      return MINIMIZED_WIDTH;
   }
   let drawn = match panel.chrome.width {
      PanelWidth::Standard => Some(WIDTH),
      PanelWidth::Fixed(px) => Some(px),
      PanelWidth::Fit => panel.chrome.min_width,
   };
   drawn
      .map_or(KEEP_VISIBLE, |px| bounded_width(&panel.chrome, px))
      .max(KEEP_VISIBLE)
}

/// Holds `px` to what a card's own `min_width` and `max_width` allow, which
/// is what the card is drawn with, so a width read anywhere else is the
/// width on screen.
fn bounded_width(chrome: &Chrome, px: f32) -> f32 {
   let px = chrome.min_width.map_or(px, |min| px.max(min));
   chrome.max_width.map_or(px, |max| px.min(max))
}

/// Holds a drawn corner inside Discord's window: [`held_width`] of the card on
/// the right, [`TITLEBAR`] at the top, which Discord's window drag owns, and
/// [`MIN_CARD`] (or [`KEEP_VISIBLE`] minimized) at the bottom. Before the window
/// size is known only the titlebar strip holds it.
/// Effective width for a workspace-docked sidebar, honoring `dock_width`,
/// chrome bounds, and leaving Discord's main workspace usable.
fn effective_dock_width(panel: &FloatingPanel) -> f32 {
   let requested = panel.dock_width.unwrap_or(match panel.chrome.width {
      PanelWidth::Fixed(px) => px,
      PanelWidth::Standard | PanelWidth::Fit => 440.0,
   });
   let (min_w, max_w) = dock_width_bounds(&panel.chrome);
   requested.clamp(min_w, max_w).round()
}

/// Whether `spec` uses an internal flex-filling scroll container (`max_height == Some(0)`).
fn has_flex_scroll(spec: &PageModalSpec) -> bool {
   fn walk(node: &PageNode) -> bool {
      if matches!(node.kind, phoenix_runtime::PageKind::Scroll { max_height: Some(0), .. }) {
         return true;
      }
      node.children.iter().any(walk)
   }
   spec.sections.iter().any(|section| {
      matches!(section, crate::modal::ModalSection::Tree { root, .. } if walk(root))
   })
}

fn clamp(at: (f32, f32), panel: &FloatingPanel) -> (f32, f32) {
   let (width, height) = window_size().unwrap_or((f32::MAX, f32::MAX));
   if is_docked_right(at) {
      if panel.minimized {
         let x = if width.is_finite() && width < 1e9 {
            (width - MINIMIZED_WIDTH - 16.0).max(0.0)
         } else {
            24.0
         };
         let y = if height.is_finite() && height < 1e9 {
            (height - 52.0).max(TITLEBAR)
         } else {
            TITLEBAR
         };
         return (x, y);
      }
      return (0.0, TITLEBAR);
   }
   let below = if panel.minimized {
      KEEP_VISIBLE
   } else {
      MIN_CARD
   };
   (
      at.0.max(0.0).min((width - held_width(panel)).max(0.0)),
      at.1.clamp(TITLEBAR, (height - below).max(TITLEBAR)),
   )
}

/// A plugin can ask for the size before opening its first panel. Linux
/// needs a full-window listener to measure it on the next pointer move.
pub fn plugin_window_size() -> Option<(f32, f32)> {
   if cfg!(all(target_os = "linux", x86_desktop)) && !SIZE_REQUESTED.swap(true, Ordering::Relaxed) {
      crate::modal::refresh_overlays();
   }
   window_size()
}

/// Discord's window in the points GPUI uses for floating panels.
pub fn window_size() -> Option<(f32, f32)> {
   let asked = phoenix_ui_desktop::window_size();
   #[cfg(target_os = "macos")]
   let asked = asked.or_else(|| *FRAME_SIZE.lock().unwrap_or_else(PoisonError::into_inner));
   #[cfg(all(target_os = "linux", x86_desktop))]
   let asked = asked.or_else(crate::window_track::size);
   asked
}

pub fn window_height() -> Option<f32> {
   window_size().map(|(_, height)| height)
}

/// How tall the whole card may be drawn: the room under its corner, so a
/// panel taller than the window scrolls. The card rather than the body,
/// since only the layout knows the header's height.
fn card_cap(panel: &Drawn) -> Option<f32> {
   window_height().map(|height| (height - panel.at.1).max(0.0))
}

/// How tall the body may grow before it scrolls. The card's cap is what keeps
/// the panel inside the window.
fn body_cap(panel: &Drawn) -> f32 {
   match panel.chrome.max_height {
      PanelHeight::Fit => window_height().unwrap_or(f32::MAX),
      PanelHeight::Standard => default_max_height(),
      PanelHeight::Fixed(px) => px,
   }
}

/// What the body spans, which is only a slider's business: it maps pointer
/// travel to the track.
fn body_width(panel: &Drawn) -> crate::modal::BodyWidth {
   if panel.docked_right {
      let inner = (panel.dock_width - 28.0).max(1.0);
      return crate::modal::BodyWidth::Known(inner);
   }
   // Through the card's bounds, so a `maxWidth` that narrows the card
   // narrows a track inside it by as much and a drag lands where it was
   // drawn.
   let inner = |px: f32| (bounded_width(&panel.chrome, px) - PADDING - PADDING).max(1.0);
   match panel.chrome.width {
      PanelWidth::Standard => crate::modal::BodyWidth::Known(inner(WIDTH)),
      PanelWidth::Fixed(px) => crate::modal::BodyWidth::Known(inner(px)),
      // A fitted card is as wide as its content, which is not known until
      // it is laid out, so a track inside one takes a width of its own.
      PanelWidth::Fit => crate::modal::BodyWidth::Fitted(inner(WIDTH)),
   }
}

/// Advances a docked sidebar's left-edge horizontal resize drag.
fn step_resize() -> bool {
   let mut resize = resize_drag();
   let Some(live) = resize.as_ref() else {
      return false;
   };
   let pointer = live.grab.during_drag();
   let held = pointer.is_some_and(|at| at.primary_down);
   let (panel, grab_x, start_width) = (live.panel, live.grab.x, live.start_width);
   if !held {
      *resize = None;
   }
   drop(resize);
   if let Some(at) = pointer {
      let delta_x = grab_x - at.x;
      let mut panels = panels();
      if let Some(found) = panels.iter_mut().find(|p| p.id == panel) {
         let (min_w, max_w) = dock_width_bounds(&found.chrome);
         found.dock_width = Some((start_width + delta_x).clamp(min_w, max_w).round());
      }
   }
   held
}

/// Advances a drag from the pointer, and reports whether one is still live so
/// the frame asks for the next one.
fn step_drag() -> bool {
   let mut drag = drag();
   let Some(live) = drag.as_mut() else {
      return false;
   };
   // A released button ends the drag, and so does a pointer that answers
   // nothing (Linux's reader goes quiet outside Discord's window). A release
   // still carries where the pointer let go, which may be past the last frame.
   let pointer = live.grab.during_drag();
   let held = pointer.is_some_and(|at| at.primary_down);
   let (panel, from) = (live.panel, live.from);
   let to = pointer.and_then(|at| live.target((at.x, at.y)));
   let moved = live.moved;
   if !held {
      *drag = None;
   }
   drop(drag);
   if !moved {
      return held;
   }
   let mut panels = panels();
   let Some(found) = panels.iter_mut().find(|found| found.id == panel) else {
      // The panel closed under the drag.
      drop(panels);
      *self::drag() = None;
      return false;
   };
   if let Some(to) = to {
      found.at = clamp(to, found);
   }
   if held {
      return true;
   }
   let at = found.at;
   drop(panels);
   // A press that never moved the card, like one on its header buttons,
   // reports nothing.
   if at != from {
      crate::modal::page_work(move || crate::js::ui::moved_floating_panel(panel, at.0, at.1));
   }
   false
}

/// Whether a card is being dragged or resized, for the pump that keeps frames
/// coming.
pub fn dragging() -> bool {
   drag().is_some() || resize_drag().is_some()
}

/// Whether this build can draw a panel at all: the overlay its card is
/// pushed into, and the builders the title every card carries needs. A
/// binding answers a closed panel rather than a handle nothing would draw.
pub fn supported() -> bool {
   crate::modal::hooked() && crate::gpui::supports_accessories()
}

/// The title `id` draws now, which a later update may have changed.
pub fn title(id: u64) -> Option<String> {
   read_panel(id, |panel| panel.spec.title.clone())
}

pub fn holds(id: u64) -> bool {
   read_panel(id, |_| ()).is_some()
}

/// Drops a drag that a press on a slider's thumb started by reaching the
/// card under it. Which of the two listeners runs first is GPUI's business,
/// so the thumb cancels this one and this one refuses while a thumb is held.
pub fn cancel_drag() {
   *drag() = None;
   *resize_drag() = None;
}

fn begin_resize(panel: u64) {
   if crate::slider::sliding() {
      return;
   }
   let Some(pointer) = phoenix_ui_desktop::pointer() else {
      return;
   };
   let Some(start_width) = read_panel(panel, effective_dock_width) else {
      return;
   };
   *resize_drag() = Some(ResizeDrag {
      panel,
      grab: pointer,
      start_width,
   });
   crate::modal::refresh_overlays();
}

/// Starts dragging `panel` from where the pointer is now.
fn begin_drag(panel: u64) {
   // A docked right sidebar stays pinned to the window's right edge rather
   // than floating away on an accidental header drag.
   if read_panel(panel, |found| is_docked_right(found.at)).unwrap_or(false) {
      return;
   }
   // A slider's thumb cancels this drag from its own press, but the card
   // hears that press after it does, so it has to refuse as well or the
   // panel would follow the pointer with the thumb.
   if crate::slider::sliding() {
      return;
   }
   // So does one of Discord's own controls, which took this press on its way
   // up to the card.
   if control_pressed() {
      return;
   }
   let Some(pointer) = phoenix_ui_desktop::pointer() else {
      return;
   };
   // A drag starts from the drawn corner, which a narrow window pulled
   // inwards, or the pointer would move without the panel at first.
   let Some(from) = read_panel(panel, |found| clamp(found.at, found)) else {
      return;
   };
   *drag() = Some(Drag {
      panel,
      grab: pointer,
      from,
      moved: false,
   });
   // Nothing else repaints while the pointer is over our overlay.
   crate::modal::refresh_overlays();
}

fn toggle_minimized(panel: u64) {
   let mut panels = panels();
   let Some(found) = panels.iter_mut().find(|found| found.id == panel) else {
      return;
   };
   found.minimized = !found.minimized;
   let now = found.minimized;
   drop(panels);
   sync_dock_tracking();
   crate::modal::refresh_overlays();
   // On the page worker with every other report, so a plugin's redraw of
   // this panel cannot run beside one a press started.
   crate::modal::page_work(move || crate::js::ui::minimized_floating_panel(panel, now));
}

/// Every panel, stacked over the window in one absolutely positioned
/// container, or `None` when there are none and nothing is to be measured.
///
/// # Safety
///
/// Called during a GPUI render with its live `window` and `app` pointers.
pub unsafe fn build(window: *mut c_void, app: *mut c_void) -> Option<RawDiv> {
   // AppKit geometry is main-thread only. A worker holding the JS lock
   // must not block on the UI thread to read it.
   #[cfg(target_os = "macos")]
   {
      *FRAME_SIZE.lock().unwrap_or_else(PoisonError::into_inner) =
         phoenix_ui_desktop::window_size();
   }
   let dragging = step_drag() | step_resize();
   let drawn: Vec<Drawn> = panels()
      .iter()
      .map(|panel| {
         let docked_right = is_docked_right(panel.at);
         Drawn {
            id: panel.id,
            spec: panel.spec.clone(),
            // Only the drawing is held inside the window; the corner stays
            // where a drag or the plugin put it, so a window made wide
            // again puts the panel back out where it was left.
            at: clamp(panel.at, panel),
            docked_right,
            dock_width: if docked_right {
               effective_dock_width(panel)
            } else {
               WIDTH
            },
            minimized: panel.minimized,
            chrome: panel.chrome,
            header: panel.header.clone(),
         }
      })
      .collect();
   let reserve = drawn
      .iter()
      .filter(|panel| panel.docked_right && !panel.minimized)
      .map(|panel| panel.dock_width)
      .fold(0.0_f32, f32::max);
   let reserve_changed = store_dock_reserve(reserve);
   let hook_changed = crate::elements::sync_dock();
   if reserve_changed || hook_changed {
      crate::modal::refresh_workspace();
   }
   // A close that lands between this snapshot and the draw below leaves a
   // table the draw registers into again, so each frame drops the tables of
   // panels the list no longer holds.
   crate::modal::retain_panel_actions(&drawn.iter().map(|panel| panel.id).collect::<Vec<u64>>());
   // Plugins and the server row can need this stack's bounds without a panel.
   let measures = cfg!(all(target_os = "linux", x86_desktop))
      && (SIZE_REQUESTED.load(Ordering::Relaxed) || crate::elements::pads_body());
   if drawn.is_empty() && !measures {
      crate::modal::take_panel_menu(window, app);
      return None;
   }
   // The container spans the window but carries no background and takes no
   // press, so it never paints and never swallows one: only the cards below
   // it get a hitbox.
   let mut stack = gpui::raw_div()?;
   gpui::style_div(&mut stack, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui_px(0.0));
   });
   // A mouse-move listener takes no press either, and its bounds are the
   // window's.
   #[cfg(all(target_os = "linux", x86_desktop))]
   crate::window_track::track(&mut stack);
   // A panel that closes on a press outside it lies over a full-window
   // backdrop: a card swallows its own presses, so a press that lands here
   // missed every card, and it closes the frontmost panel that asked and
   // stops there instead of reaching Discord underneath.
   let closes_outside = drawn.iter().rev().find(|panel| panel.chrome.close_outside);
   if let Some(id) = closes_outside.map(|panel| panel.id)
      && let Some(mut backdrop) = gpui::raw_div()
   {
      gpui::style_div(&mut backdrop, |s| {
         s.set(s.at.position, POSITION_ABSOLUTE);
         s.lengths(&s.at.inset, gpui_px(0.0));
      });
      gpui::occlude_mouse(&mut backdrop);
      if crate::modal::listen_mouse_down(&mut backdrop, id as *mut u8, &OUTSIDE_VTBL) {
         stack = gpui::push_div(stack, backdrop);
      }
   }
   for panel in drawn {
      // Its actions are registered again below, in the order they were, so
      // a press from the frame before still runs its own.
      crate::modal::begin_panel_actions(panel.id);
      // SAFETY: the render's live window and app, as supplied by the caller.
      if let Some(card) = unsafe { panel_card(&panel, window, app) } {
         let frame = if panel.docked_right && !panel.minimized {
            place_docked_right(panel.id, card)
         } else {
            place(card, panel.at)
         };
         if let Some(frame) = frame {
            stack = gpui::push_div(stack, frame);
         }
      }
   }
   if let Some(menu) = crate::modal::take_panel_menu(window, app) {
      stack = gpui::push_div(stack, menu);
   }
   if dragging {
      crate::modal::schedule_next_frame(window, app);
   }
   Some(stack)
}

/// Puts `card` with its top-left corner at `at`, which [`clamp`] has already
/// kept inside the window.
///
/// Absolutely, so the corner a panel is drawn at is the corner it is
/// remembered at: a card laid out against a shrinking spacer would be drawn
/// somewhere its own position does not say, and the next drag would have to
/// take up that difference before the panel moved at all.
pub fn place(card: RawDiv, at: (f32, f32)) -> Option<RawDiv> {
   let mut frame = gpui::raw_div()?;
   gpui::style_div(&mut frame, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(at.1.max(0.0)));
      s.length(s.at.inset[3], gpui_px(at.0.max(0.0)));
   });
   Some(gpui::push_div(frame, card))
}

/// Anchors `card` as a full-height native right-hand pane directly below
/// Discord's titlebar while `app-body` reserves the exact same width via
/// `margin-right` so Discord's screen shares, voice chat, channels, and member
/// list flex cleanly beside it. Falls back to an inset card when layout hooks
/// are unavailable.
fn place_docked_right(id: u64, card: RawDiv) -> Option<RawDiv> {
   let mut frame = gpui::raw_div()?;
   let _ = crate::modal::set_div_id(&mut frame, &format!("{DOCK_FRAME_PREFIX}{id}"));
   let embedded = crate::elements::can_reserve_dock();
   gpui::style_div(&mut frame, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      if embedded {
         s.length(s.at.inset[0], gpui_px(dock_top()));
         s.length(s.at.inset[1], gpui_px(0.0));
         s.length(s.at.inset[2], gpui_px(0.0));
      } else {
         s.length(s.at.inset[0], gpui_px(CHANNEL_HEADER_BOTTOM + DOCK_MARGIN));
         s.length(s.at.inset[1], gpui_px(DOCK_MARGIN));
         s.length(s.at.inset[2], gpui_px(COMPOSER_CLEARANCE + DOCK_MARGIN));
      }
   });
   Some(gpui::push_div(frame, card))
}

/// Interactive left-edge resize grip for a right-docked sidebar.
fn resize_handle(id: u64, accent: [f32; 4]) -> Option<RawDiv> {
   let mut grip = gpui::raw_div()?;
   gpui::style_div(&mut grip, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(0.0));
      s.length(s.at.inset[2], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[0], gpui_px(RESIZE_HANDLE_W));
      s.length(s.at.border_widths[3], gpui_px(2.0));
      s.hsla(s.at.border_color, [0.0; 4]);
   });
   gpui::pointing(&mut grip);
   #[cfg(x86_desktop)]
   if gpui::supports_hover_style() {
      gpui::hover_style(&mut grip, &format!("sunbird-dock-resize-{id}"), |s| {
         s.hsla(s.at.border_color, accent);
      });
   }
   #[cfg(not(x86_desktop))]
   let _ = accent;
   crate::modal::listen_mouse_down(&mut grip, id as *mut u8, &RESIZE_VTBL).then_some(grip)
}

fn style_panel_card(
   card: &mut RawDiv,
   panel: &Drawn,
   docked: bool,
   flex_layout: bool,
   pal: &crate::mana_theme::SunbirdPalette,
) {
   let minimized = panel.minimized;
   gpui::style_div(card, |s| {
      // Match Discord's native UI font across every panel element.
      s.shared_string(s.at.font_family, gpui::SharedString::from_static(UI_FONT));
      // Its own width, never squeezed into what is left of the window
      // beside it.
      s.float(s.at.flex_shrink, 0.0);
      if docked {
         let embedded = crate::elements::can_reserve_dock();
         s.length(s.at.size[0], gpui_px(panel.dock_width));
         s.length(s.at.size[1], gpui::W_FULL);
         s.set(s.at.overflow_y, gpui::OVERFLOW_HIDDEN);
         let dock_border = crate::mana_theme::read_token("border-subtle").map_or_else(
            || crate::mana_theme::color_to_hsla(pal.border, Some(0.4)),
            |c| crate::mana_theme::color_to_hsla(c, None),
         );
         if embedded {
            s.lengths(&s.at.padding, gpui_px(0.0));
            s.lengths(&s.at.corner_radii, gpui_px(0.0));
            s.length(s.at.border_widths[0], gpui_px(BORDER));
            s.length(s.at.border_widths[1], gpui_px(0.0));
            s.length(s.at.border_widths[2], gpui_px(0.0));
            s.length(s.at.border_widths[3], gpui_px(BORDER));
         } else {
            s.lengths(&s.at.padding, gpui_px(12.0));
            s.lengths(&s.at.corner_radii, gpui_px(8.0));
            s.lengths(&s.at.border_widths, gpui_px(BORDER));
         }
         s.hsla(s.at.border_color, dock_border);
         let dock_bg = crate::mana_theme::gradient_tinted(
            crate::mana_theme::read_token("background-base-lower")
               .or_else(|| crate::mana_theme::read_token("background-base-low"))
               .unwrap_or(pal.bg_code),
         );
         s.solid_background(crate::mana_theme::color_to_hsla(dock_bg, Some(1.0)));
      } else {
         if let Some(px) = card_cap(panel).filter(|_| !minimized) {
            s.length(s.at.max_size[1], gpui_px(px));
         }
         if flex_layout {
            let capped = card_cap(panel).map_or_else(
               || body_cap(panel),
               |cap| body_cap(panel).min(cap),
            );
            s.length(s.at.size[1], gpui_px(capped.max(320.0)));
            s.set(s.at.overflow_y, gpui::OVERFLOW_HIDDEN);
         }
         if minimized {
            s.length(s.at.min_size[0], gpui_px(MINIMIZED_WIDTH));
         } else {
            match panel.chrome.width {
               PanelWidth::Standard => s.length(s.at.size[0], gpui_px(WIDTH)),
               PanelWidth::Fixed(px) => s.length(s.at.size[0], gpui_px(px)),
               PanelWidth::Fit => (),
            }
            if let Some(px) = panel.chrome.min_width {
               s.length(s.at.min_size[0], gpui_px(px));
            }
            if let Some(px) = panel.chrome.max_width {
               s.length(s.at.max_size[0], gpui_px(px));
            }
         }
         let float_border = crate::mana_theme::read_token("border-subtle").map_or_else(
            || crate::mana_theme::color_to_hsla(pal.border, Some(0.5)),
            |c| crate::mana_theme::color_to_hsla(c, None),
         );
         let float_bg = crate::mana_theme::gradient_tinted(
            crate::mana_theme::read_token("background-surface-high")
               .or_else(|| crate::mana_theme::read_token("background-base-lower"))
               .unwrap_or(pal.bg_surface),
         );
         let float_radius = 8.0 * crate::mana_theme::radius_scale().unwrap_or(1.0);
         s.lengths(&s.at.padding, gpui_px(if minimized { 8.0 } else { PADDING }));
         s.lengths(&s.at.corner_radii, gpui_px(float_radius));
         s.lengths(&s.at.border_widths, gpui_px(BORDER));
         s.hsla(s.at.border_color, float_border);
         s.solid_background(crate::mana_theme::color_to_hsla(float_bg, Some(1.0)));
      }
   });
}

/// One panel: a header that drags, a minimize and a close control, and the
/// page sections below unless it is minimized.
///
/// # Safety
///
/// Called during a GPUI render with its live `window` and `app` pointers.
unsafe fn panel_card(panel: &Drawn, window: *mut c_void, app: *mut c_void) -> Option<RawDiv> {
   let (id, minimized, docked) = (panel.id, panel.minimized, panel.docked_right && !panel.minimized);
   let spec = &panel.spec;
   let flex_layout = !minimized
      && ((docked && matches!(panel.chrome.max_height, PanelHeight::Fit)) || has_flex_scroll(spec));
   let pal = crate::mana_theme::sunbird_palette();
   let embedded_dock = docked && crate::elements::can_reserve_dock();
   let mut card = gpui::v_stack(if minimized || embedded_dock { 0.0 } else { BODY_GAP })?;
   style_panel_card(&mut card, panel, docked, flex_layout, &pal);
   // Block hover, scroll, cursor, and mouse events from passing through the
   // panel to Discord or another panel underneath, while keeping the panel's
   // own header, controls, and scrollable body interactive.
   gpui::occlude_mouse(&mut card);
   // A press anywhere on a panel stays on it: under it lies the chat, or
   // Settings' backdrop, which a fallthrough would close.
   crate::modal::swallow_presses(&mut card);
   // After the swallow: the bubble phase runs an element's listeners back to
   // front, so a drag registered before it would never see the press the
   // swallow stops.
   let listening = if !docked && panel.chrome.drag_anywhere {
      crate::modal::listen_mouse_down(&mut card, id as *mut u8, &DRAG_VTBL)
   } else {
      true
   };
   // A press puts it in front, so the next scroll goes to the panel last
   // touched rather than whichever happens to be drawn last.
   if !(listening && crate::modal::listen_mouse_down(&mut card, id as *mut u8, &RAISE_VTBL)) {
      log::warn!("desktop panels: the card takes no presses, so it neither drags nor raises");
   }
   let icon_argb = crate::mana_theme::color_to_argb(pal.icon);
   let title = crate::mana_theme::color_to_hsla(pal.text, None);
   // SAFETY: the render's live window and app, as supplied by the caller.
   let head = unsafe { header(panel, &spec.title, icon_argb, title, window, app) }?;
   card = gpui::push_div(card, head);
   if !minimized {
      let page = crate::modal::page_outside_modal(id);
      let mode = if flex_layout {
         crate::modal::BodyMode::DockedSidebar
      } else {
         crate::modal::BodyMode::Panel
      };
      // SAFETY: the render's live window and app, as supplied by the caller.
      let mut body = unsafe {
         crate::modal::draw_page_body_mode(spec, page, body_width(panel), mode, window, app)?
      };
      if flex_layout {
         if embedded_dock {
            gpui::style_div(&mut body, |s| s.pad_xy(12.0, 10.0));
         }
         if has_flex_scroll(spec) {
            card = gpui::push_div(card, body);
         } else {
            let mut body = crate::modal::scrollable(body, &body_id(id), body_cap(panel));
            gpui::style_div(&mut body, |s| {
               s.length(s.at.min_size[1], gpui_px(0.0));
               s.float(s.at.flex_shrink, 1.0);
            });
            card = gpui::push_div(card, body);
         }
      } else {
         // Every panel's body takes the wheel where the pointer is over it, while
         // the card's occluding hitbox stops scroll and hover from reaching
         // Discord or overlapping panels behind it.
         let mut body = crate::modal::scrollable(body, &body_id(id), body_cap(panel));
         gpui::style_div(&mut body, |s| {
            // The card's cap is what holds a panel inside the window, so the
            // body is what gives way to it, however tall the header came out.
            s.length(s.at.min_size[1], gpui_px(0.0));
            s.float(s.at.flex_shrink, 1.0);
         });
         card = gpui::push_div(card, body);
      }
   }
   if docked {
      let accent = crate::mana_theme::color_to_hsla(pal.accent, Some(0.8));
      if let Some(grip) = resize_handle(id, accent) {
         card = gpui::push_div(card, grip);
      }
   }
   Some(card)
}

/// The title row: the name on the left, then the plugin's own nodes,
/// minimize and close. The row itself starts a drag, so a press on the title
/// bar moves the panel.
///
/// # Safety
///
/// Called during a GPUI render with its live `window` and `app` pointers.
unsafe fn header(
   panel: &Drawn,
   title: &str,
   muted: u32,
   title_color: [f32; 4],
   window: *mut c_void,
   app: *mut c_void,
) -> Option<RawDiv> {
   let id = panel.id;
   let embedded_dock = panel.docked_right && !panel.minimized && crate::elements::can_reserve_dock();
   let pal = crate::mana_theme::sunbird_palette();
   let mut row = gpui::h_row(8.0, true)?;
   gpui::style_div(&mut row, |s| {
      s.set(s.at.align_items, ALIGN_CENTER);
      // A card held under the window's bottom shrinks its body, not the
      // row that drags it.
      s.float(s.at.flex_shrink, 0.0);
      if embedded_dock {
         let header_border = crate::mana_theme::read_token("border-subtle").map_or_else(
            || crate::mana_theme::color_to_hsla(pal.border, Some(0.4)),
            |c| crate::mana_theme::color_to_hsla(c, None),
         );
         s.length(s.at.size[1], gpui_px(DOCK_HEADER_HEIGHT));
         s.pad_xy(14.0, 0.0);
         s.length(s.at.border_widths[2], gpui_px(BORDER));
         s.hsla(s.at.border_color, header_border);
      }
   });
   let heading = gpui::text_line(
      title,
      title_color,
      if embedded_dock { 15.0 } else { 14.0 },
      Some(600.0),
   )?;
   if embedded_dock
      && let Some(path) = crate::icons::path(&phoenix_runtime::IconSpec::Mana("Sparkles".to_owned()))
      && let Some(mut svg) = gpui::svg_any(
         path,
         gpui_px(16.0),
         crate::mana_theme::color_to_hsla(pal.icon, None),
      )
      && let Some(mut title_group) = gpui::h_row(8.0, false)
   {
      gpui::style_div(&mut title_group, |s| s.set(s.at.align_items, ALIGN_CENTER));
      if gpui::push_any(&mut title_group, &mut svg) {
         title_group = gpui::push_div(title_group, heading);
         row = gpui::push_div(row, title_group);
      } else {
         return None;
      }
   } else {
      row = gpui::push_div(row, heading);
   }
   let mut controls = gpui::h_row(2.0, false)?;
   gpui::style_div(&mut controls, |s| s.set(s.at.align_items, ALIGN_CENTER));
   // Before the collapse and close controls, where an old client drew a
   // channel's unread count. Nodes this build cannot draw come back as
   // nothing, which leaves the controls alone rather than dropping the card.
   if let Some(extra) = &panel.header {
      // SAFETY: the render's live window and app, as the caller gives them.
      let drawn = unsafe {
         crate::modal::draw_page_nodes(
            &extra.root,
            crate::modal::page_outside_modal(id),
            &extra.on_event,
            body_width(panel),
            window,
            app,
         )
      };
      if let Some(div) = drawn {
         controls = gpui::push_div(controls, div);
      }
   }
   if panel.chrome.minimizable {
      let (mana_icon, fallback) = if panel.minimized {
         ("WindowReturn", "\u{25a1}")
      } else {
         ("Minus", "\u{2013}")
      };
      controls = gpui::push_div(
         controls,
         control(
            mana_icon,
            fallback,
            muted,
            id,
            &format!("sunbird-panel-min-{id}"),
            &MINIMIZE_VTBL,
         )?,
      );
   }
   if panel.chrome.closable {
      controls = gpui::push_div(
         controls,
         control(
            "XSmall",
            "\u{d7}",
            muted,
            id,
            &format!("sunbird-panel-close-{id}"),
            &CLOSE_VTBL,
         )?,
      );
   }
   row = gpui::push_div(row, controls);
   // A press on the controls bubbles through the header too; minimize marks
   // its press as a control's, and close takes the panel the drag would move.
   crate::modal::listen_mouse_down(&mut row, id as *mut u8, &DRAG_VTBL).then_some(row)
}

/// One header control: a native Mana SVG icon (falling back to a Unicode glyph)
/// inside a crisp hoverable hit target that reports to `vtbl` when pressed.
fn control(
   mana_icon: &str,
   glyph: &str,
   argb: u32,
   id: u64,
   hover_id: &str,
   vtbl: &'static RcFnVtbl,
) -> Option<RawDiv> {
   const JUSTIFY_CENTER: u8 = 4;
   let mut div = gpui::h_row(0.0, false)?;
   let color = argb_to_hsla(argb);
   gpui::style_div(&mut div, |s| {
      s.length(s.at.size[0], gpui_px(26.0));
      s.length(s.at.size[1], gpui_px(26.0));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.lengths(&s.at.corner_radii, gpui_px(6.0));
      s.length(s.at.font_size, gpui_px(16.0));
      s.length(s.at.line_height, gpui_px(HEADER_LINE));
      s.hsla(s.at.text_color, color);
   });
   #[cfg(x86_desktop)]
   if gpui::supports_hover_style() {
      let hover_bg = crate::mana_theme::read_token("background-mod-subtle").map_or_else(
         || crate::mana_theme::color_to_hsla(crate::mana_theme::sunbird_palette().text, Some(0.09)),
         |c| crate::mana_theme::color_to_hsla(c, None),
      );
      gpui::hover_style(&mut div, hover_id, |s| s.solid_background(hover_bg));
   }
   #[cfg(not(x86_desktop))]
   let _ = hover_id;
   gpui::pointing(&mut div);
   let pushed = crate::icons::path(&phoenix_runtime::IconSpec::Mana(mana_icon.to_owned()))
      .and_then(|path| gpui::svg_any(path, gpui_px(16.0), color))
      .is_some_and(|mut svg| gpui::push_any(&mut div, &mut svg));
   if !pushed {
      let mut any = gpui::str_to_any(glyph)?;
      if !gpui::push_any(&mut div, &mut any) {
         return None;
      }
   }
   crate::modal::listen_mouse_down(&mut div, id as *mut u8, vtbl).then_some(div)
}

// The listeners are zero-sized, so a panel's id rides in the data pointer
// GPUI never reads or frees, as `notices` does for its close cross.
static CONTROL_VTBL: RcFnVtbl = RcFnVtbl::zst(control_press as *const c_void);
static RAISE_VTBL: RcFnVtbl = RcFnVtbl::zst(raise_press as *const c_void);
static DRAG_VTBL: RcFnVtbl = RcFnVtbl::zst(drag_press as *const c_void);
static RESIZE_VTBL: RcFnVtbl = RcFnVtbl::zst(resize_press as *const c_void);
static CLOSE_VTBL: RcFnVtbl = RcFnVtbl::zst(close_press as *const c_void);
static OUTSIDE_VTBL: RcFnVtbl = RcFnVtbl::zst(outside_press as *const c_void);
static MINIMIZE_VTBL: RcFnVtbl = RcFnVtbl::zst(minimize_press as *const c_void);

unsafe fn resize_press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_BUBBLE
         && crate::double_click::primary_press(event.cast())
         && crate::modal::hovered(hitbox, window)
      {
         CONTROL_PRESS.store(true, Ordering::Relaxed);
         begin_resize(data as u64);
      }
   });
}

/// A press that landed on a control, which the card above it then leaves
/// alone. Rust ABI like the `Fn::call` slot it fills, as `drag_press` is.
unsafe fn control_press(
   _data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_CAPTURE {
         clear_control_press();
      } else if crate::modal::hovered(hitbox, window) {
         CONTROL_PRESS.store(true, Ordering::Relaxed);
      }
   });
}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn drag_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_CAPTURE {
         clear_control_press();
      } else if crate::modal::hovered(hitbox, window) {
         begin_drag(data as u64);
      }
   });
}

/// Moves a pressed panel to the end of the list, which is drawn last and
/// so lies over the others.
unsafe fn raise_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != crate::modal::PHASE_BUBBLE || !crate::modal::hovered(hitbox, window) {
         return;
      }
      let id = data as u64;
      let mut panels = panels();
      let Some(at) = panels.iter().position(|panel| panel.id == id) else {
         return;
      };
      if at + 1 == panels.len() {
         return;
      }
      let panel = panels.remove(at);
      panels.push(panel);
      drop(panels);
      crate::modal::refresh_overlays();
   });
}

unsafe fn close_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_BUBBLE && crate::modal::hovered(hitbox, window) {
         dismiss(data as u64);
      }
   });
}

/// Closes `id` for the user, telling its plugin unless the plugin had
/// already closed it itself: then it hears no close of the user's.
fn dismiss(id: u64) {
   let on_close = read_panel(id, |panel| panel.on_close.clone()).flatten();
   if !close(id) {
      return;
   }
   crate::modal::dismiss_page(move || {
      if let Some(on_close) = on_close {
         on_close();
      }
      crate::js::ui::closed_floating_panel(id);
   });
}

/// A press that missed every card, over a panel that closes on one: it
/// closes that panel and stops, so the press never reaches Discord below it.
unsafe fn outside_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != crate::modal::PHASE_BUBBLE || !crate::modal::hovered(hitbox, window) {
         return;
      }
      // SAFETY: GPUI hands its live `app` to every mouse listener, as a
      // modal's backdrop does.
      unsafe { crate::modal::stop_propagation(app) };
      dismiss(data as u64);
   });
}

unsafe fn minimize_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_BUBBLE && crate::modal::hovered(hitbox, window) {
         CONTROL_PRESS.store(true, Ordering::Relaxed);
         toggle_minimized(data as u64);
      }
   });
}

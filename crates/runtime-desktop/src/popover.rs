//! A popover (`ui.open-popover`): a plugin's tree in a card beside a button,
//! as Discord's own pickers open, that closes on Escape or a press outside it.
//! One is open at a time.

use std::{
   ffi::c_void,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
   },
};

use phoenix_runtime::{
   PageEvent,
   PageNode,
   PageSpec,
   PopoverLook,
};

use crate::{
   gpui::{
      self,
      RawDiv,
      RcFnVtbl,
      gpui_px,
   },
   modal::Part,
};

const POSITION_ABSOLUTE: u8 = 1;
/// How far the card's right edge is from the middle of the pressed button, as
/// Discord's own pickers are.
const RIGHT_OF_PRESS: f32 = 44.0;
/// The card keeps this far from the pressed button's middle.
const FROM_PRESS: f32 = 38.0;
/// What stays free between the card and the window's edges.
const MARGIN: f32 = 12.0;
/// The strip at the top of the window that Discord's titlebar takes.
const TITLEBAR: f32 = 35.0;
const RADIUS: f32 = 12.0;
const HEADER_PAD: f32 = 12.0;

struct Popover {
   id:        u64,
   /// Whose keys it takes, on the builds that have the keys.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   plugin:    String,
   header:    Option<Arc<PageNode>>,
   root:      Arc<PageNode>,
   size:      (f32, f32),
   pad:       f32,
   /// The point it opened beside, else the window's middle.
   from:      Option<(f32, f32)>,
   /// Whether its first input still has to get the focus.
   unfocused: bool,
   /// Where it was last drawn: its left, top, width and height.
   card:      [f32; 4],
   /// Its galleries from left to right, each with its width.
   galleries: Vec<(String, f32)>,
}

struct State {
   open:  Option<Popover>,
   /// The plugin button pressed last, and where.
   press: Option<(u64, (f32, f32))>,
   /// What had the window's focus before the popover took it.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   focus: Option<crate::ctrl_enter::FocusId>,
}

static STATE: Mutex<State> = Mutex::new(State {
   open:                                                None,
   press:                                               None,
   #[cfg(any(x86_desktop, target_os = "macos"))]
   focus:                                               None,
});

fn state() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes where the plugin button `id` was pressed.
pub fn pressed(id: u64, at: Option<(f32, f32)>) {
   state().press = at.map(|at| (id, at));
}

/// The page drawn in the open popover.
pub fn page() -> Option<u64> {
   state().open.as_ref().map(|open| open.id)
}

/// Opens page `id`, closing the popover open before it.
pub fn open(id: u64, page: &PageSpec, look: &PopoverLook) {
   dismiss();
   let mut state = state();
   let pressed = state
      .press
      .filter(|&(button, _)| look.button == Some(button))
      .map(|(_, at)| at);
   state.open = Some(Popover {
      id,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      plugin: look.plugin.clone(),
      header: page.header.clone().map(Arc::new),
      root: Arc::new(page.root.clone()),
      size: look.size,
      pad: look.pad,
      from: look.at.or(pressed),
      unfocused: true,
      card: [0.0; 4],
      galleries: Vec::new(),
   });
   drop(state);
   crate::modal::refresh_overlays();
}

/// Draws page `id` anew. False when the popover shows another.
pub fn update(id: u64, page: &PageSpec) -> bool {
   let mut state = state();
   let Some(open) = state.open.as_mut().filter(|open| open.id == id) else {
      return false;
   };
   open.header = page.header.clone().map(Arc::new);
   open.root = Arc::new(page.root.clone());
   // A press on a tile took it from the input.
   open.unfocused = true;
   drop(state);
   crate::modal::refresh_overlays();
   true
}

/// Closes page `id`. False when the popover shows another.
pub fn close(id: u64) -> bool {
   let closed = state().open.take_if(|open| open.id == id).is_some();
   if closed {
      crate::floating_panels::recycle(id, true);
      crate::modal::refresh_overlays();
   }
   closed
}

/// Closes the open popover for the user and tells its plugin.
fn dismiss() -> bool {
   let Some(id) = page() else {
      return false;
   };
   close(id);
   crate::modal::dismiss_page(move || phoenix_runtime::wasm_page_event(id, PageEvent::Dismissed));
   true
}

/// What lies under a popover's body and behind its header's active tile: the
/// darkest of Discord's backgrounds, as in its own pickers.
pub fn under() -> [f32; 4] {
   let color = crate::mana_theme::read_token("background-base-lowest")
      .unwrap_or_else(|| crate::mana_theme::sunbird_palette().bg_code);
   crate::mana_theme::color_to_hsla(color, Some(1.0))
}

/// Notes the gallery `id`, `width` wide, as the popover's next to the right.
pub fn drew_gallery(id: &str, width: f32) {
   if let Some(open) = state().open.as_mut() {
      open.galleries.push((id.to_owned(), width));
   }
}

/// Whether the wheel, turned by `turned` pixels at `at`, was the popover's: it
/// scrolls the gallery there, and nothing under the card.
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub fn take_wheel(at: [f32; 2], turned: f32) -> bool {
   let state = state();
   let Some(open) = state.open.as_ref() else {
      return false;
   };
   let [left, top, width, height] = open.card;
   let (x, y) = (at[0] - left, at[1] - top);
   if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
      return false;
   }
   let mut right = open.pad * crate::headers::zoom_px(1.0);
   let over = open.galleries.iter().find(|(_, width)| {
      right += width;
      x < right
   });
   let over = over
      .or_else(|| open.galleries.last())
      .map(|(id, _)| id.clone());
   drop(state);
   if let Some(id) = over {
      crate::scrolling::turn(&id, turned);
   }
   true
}

/// Whether the one-line input `id` is the popover's and still to be focused.
#[cfg(any(x86_desktop, target_os = "macos"))]
pub fn wants_focus(id: &str) -> bool {
   state().open.as_ref().is_some_and(|open| {
      open.unfocused
         && id.starts_with(&format!(
            "sunbird-tree-{}-",
            crate::modal::page_outside_modal(open.id)
         ))
   })
}

/// Notes that the popover's input took the focus from `before`.
#[cfg(any(x86_desktop, target_os = "macos"))]
pub fn focused(before: Option<crate::ctrl_enter::FocusId>) {
   let mut state = state();
   if let Some(open) = state.open.as_mut() {
      open.unfocused = false;
   }
   if state.focus.is_none() {
      state.focus = before;
   }
}

/// Takes a `key` pressed without Ctrl and Alt while a popover is open: Escape
/// closes it, and any other goes to its plugin if that holds it.
#[cfg(any(x86_desktop, target_os = "macos"))]
pub fn take_key(key: &[u8], shift: bool, held: bool) -> bool {
   let Some(plugin) = state().open.as_ref().map(|open| open.plugin.clone()) else {
      return false;
   };
   if key == b"escape" && !shift {
      return dismiss();
   }
   std::str::from_utf8(key).is_ok_and(|key| crate::shortcuts::take_bare(&plugin, key, shift, held))
}

/// The card's left, top and size in a window that big, `size` as asked: over
/// the point `from`, or under it where that leaves it more room, else in the
/// window's middle.
fn place(
   from: Option<(f32, f32)>,
   size: (f32, f32),
   window: (f32, f32),
) -> ((f32, f32), (f32, f32)) {
   let top = TITLEBAR + MARGIN;
   let bottom = window.1 - MARGIN;
   let left = |right: f32| (right.min(window.0 - MARGIN) - size.0).max(MARGIN);
   let Some((x, y)) = from else {
      let height = size.1.min(bottom - top).max(0.0);
      let at = (
         left(f32::midpoint(window.0, size.0)),
         f32::midpoint(top, bottom - height),
      );
      return (at, (size.0, height));
   };
   let over = (y - FROM_PRESS).min(bottom);
   let under = (y + FROM_PRESS).max(top);
   let (room_over, room_under) = (over - top, bottom - under);
   let goes_over = room_over >= size.1 || room_over >= room_under;
   let room = if goes_over { room_over } else { room_under };
   let height = size.1.min(room).max(0.0);
   let at = if goes_over { over - height } else { under };
   ((left(x + RIGHT_OF_PRESS), at), (size.0, height))
}

/// The open popover over a layer that closes it.
///
/// # Safety
///
/// Called during a GPUI render with its live `window` and `app` pointers.
pub unsafe fn build(window: *mut c_void, app: *mut c_void) -> Option<RawDiv> {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   if page().is_none() {
      let before = state().focus.take();
      if let Some(before) = before {
         // SAFETY: the render's live window.
         unsafe { crate::ctrl_enter::refocus(window, before) };
      }
   }
   page()?;
   // Before the window's size is known the card waits for the next frame.
   let bounds = crate::floating_panels::plugin_window_size()?;
   let zoom = crate::headers::zoom_px(1.0);
   let (id, header, root, at, size, pad) = state().open.as_mut().map(|open| {
      let asked = (open.size.0 * zoom, open.size.1 * zoom);
      let (at, size) = place(open.from, asked, bounds);
      open.card = [at.0, at.1, size.0, size.1];
      open.galleries.clear();
      let header = open.header.clone();
      (
         open.id,
         header,
         Arc::clone(&open.root),
         at,
         size,
         open.pad * zoom,
      )
   })?;
   crate::modal::begin_panel_actions(id);
   let pal = crate::mana_theme::sunbird_palette();
   let mut card = gpui::v_stack(0.0)?;
   gpui::style_div(&mut card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[3], gpui_px(at.0));
      s.length(s.at.inset[0], gpui_px(at.1));
      s.length(s.at.size[0], gpui_px(size.0));
      s.length(s.at.size[1], gpui_px(size.1));
      s.lengths(&s.at.corner_radii, gpui_px(RADIUS));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(
         s.at.border_color,
         crate::mana_theme::color_to_hsla(pal.text, Some(0.12)),
      );
      s.hsla(
         s.at.text_color,
         crate::mana_theme::color_to_hsla(pal.text, None),
      );
      s.length(s.at.padding[2], gpui_px(RADIUS / 2.0));
      s.solid_background(under());
   });
   crate::modal::swallow_presses(&mut card);
   // SAFETY: the render's live window and app, as supplied by the caller.
   let draw = |node: &PageNode, part, width| unsafe {
      crate::modal::draw_popover_tree(node, (id, part), width, window, app)
   };
   if let Some(header) = header {
      let mut strip = gpui::v_stack(0.0)?;
      gpui::style_div(&mut strip, |s| {
         s.length(s.at.size[0], gpui::W_FULL);
         s.float(s.at.flex_shrink, 0.0);
         s.lengths(
            &s.at.padding,
            gpui_px(HEADER_PAD * crate::headers::zoom_px(1.0)),
         );
         s.lengths(&s.at.corner_radii[..2], gpui_px(RADIUS));
         s.solid_background(crate::mana_theme::color_to_hsla(pal.bg_surface, Some(1.0)));
      });
      card = gpui::push_div(
         card,
         gpui::push_div(strip, draw(&header, Part::Header, size.0)?),
      );
   }
   let mut body = gpui::v_stack(0.0)?;
   gpui::style_div(&mut body, |s| {
      s.length(s.at.size[0], gpui::W_FULL);
      s.length(s.at.min_size[1], gpui_px(0.0));
      s.lengths(&s.at.padding, gpui_px(pad));
   });
   let root = draw(&root, Part::Body, 2.0f32.mul_add(-pad, size.0))?;
   card = gpui::push_div(card, gpui::push_div(body, root));
   let mut layer = gpui::raw_div()?;
   gpui::style_div(&mut layer, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui_px(0.0));
   });
   crate::modal::listen_mouse_down(&mut layer, id as *mut u8, &AWAY_VTBL);
   Some(gpui::push_div(layer, card))
}

static AWAY_VTBL: RcFnVtbl = RcFnVtbl::zst(away_press as *const c_void);

/// A press that missed the card closes it and goes no further. Rust ABI like
/// the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn away_press(
   _data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_BUBBLE && crate::modal::hovered(hitbox, window) {
         // SAFETY: GPUI hands its live `app` to every mouse listener.
         unsafe { crate::modal::stop_propagation(app) };
         dismiss();
      }
   });
}

#[cfg(test)]
mod tests {
   use super::place;

   #[test]
   fn it_opens_over_the_pressed_button_and_stays_in_the_window() {
      let asked = (560.0, 600.0);
      assert_eq!(
         place(Some((1204.0, 964.0)), asked, (1280.0, 1000.0)),
         ((688.0, 326.0), asked)
      );
      // Little room: it is less tall, and a button at the edge pushes it left.
      assert_eq!(
         place(Some((1270.0, 464.0)), asked, (1280.0, 500.0)),
         ((708.0, 47.0), (560.0, 379.0))
      );
   }

   #[test]
   fn it_opens_under_a_button_at_the_top_and_right_of_one_at_the_left_edge() {
      let (asked, window) = ((560.0, 600.0), (1280.0, 1000.0));
      assert_eq!(
         place(Some((1200.0, 20.0)), asked, window),
         ((684.0, 58.0), asked)
      );
      assert_eq!(
         place(Some((60.0, 980.0)), asked, window),
         ((12.0, 342.0), asked)
      );
   }

   #[test]
   fn without_a_button_it_opens_in_the_middle() {
      assert_eq!(
         place(None, (560.0, 600.0), (1280.0, 1000.0)),
         ((360.0, 217.5), (560.0, 600.0))
      );
   }
}

//! The server list as a row across the window, for the `horizontal-servers`
//! tweak. It looks like the rail turned a quarter to the left, as the
//! Horizontal Server List theme has it on Discord's other clients: as tall as
//! the rail is wide, its entries as far apart, the marker of the selected
//! server along the bottom edge.
//!
//! The workspace lays the rail's view out in a box at the left of its body.
//! While the tweak is held, the call boxing it places that box over the body's
//! top or bottom edge instead, as wide as the body, and the body's layout gets
//! that much padding there ([`crate::elements::set_room`]), which moves
//! everything else out of its way. The
//! rail's render then shows a row that scrolls sideways in place of its list,
//! which only runs downwards. The row draws every entry through the list's own
//! drawer, so clicks, drags and menus there are the rail's own.
//!
//! The drawer takes some of an entry's badges as arguments, the one for voice,
//! video and events among them. They come from a small view the list keeps per
//! server, which follows the server's state by itself. So the list stays laid
//! out, all of it below the row's clipped edge, [`saw`] keeps what its views
//! hand the drawer, and the rail renders again when that changes.
//!
//! An entry's tooltip opens to its right, where the row has the next entry. The
//! hooks on what gives it one open it away from the row's edge ([`install`]).
//!
//! An entry paints its marker itself, at the left of a box as wide as the
//! rail. The hook on GPUI's `paint_quad` moves it ([`turned`]).
//!
//! The channel column takes the width the rail left ([`crate::sidebar`]), so
//! the sidebar's edge, its resize handle and the user panel stay where they
//! are. An open folder shows its servers beside its tile, so the column of the
//! `folder-column` tweak stays away meanwhile.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   ffi::c_void,
   mem::MaybeUninit,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   RowAlign,
   RowLook,
};

use crate::{
   elements,
   folder_column,
   gpui::{
      self,
      DISPLAY_NONE,
      LENGTH_AUTO,
      POSITION_ABSOLUTE,
      RawAnyElement,
      RawDiv,
      Style,
      W_FULL,
      gpui_px,
      push_any,
      push_div,
      style_div,
   },
   views,
};

/// The ID of the box the entries sit in.
pub const ID: &str = "sunbird-server-row";
/// The space at either side of an icon with the gap to the next, as a share of
/// the rail's width, which follows the zoom: 12 of 72 pixels.
const SIDE: f32 = 12.0 / 72.0;
/// The gap between two entries: 8 of 72 pixels.
const GAP: f32 = 8.0 / 72.0;
/// The widest a marker's own box may be. It is 8 of 72 pixels wide.
const MARKER: f32 = 12.0 / 72.0;
/// `AlignItems::Center`.
const ALIGN_CENTER: u8 = 4;
const OVERFLOW_HIDDEN: u8 = 2;
const OVERFLOW_SCROLL: u8 = 3;
const DISPLAY_FLEX: u8 = 1;
const FLEX_ROW: u8 = 0;
const FLEX_ROW_REVERSE: u8 = 2;
/// `Length`'s tag for pixels, in the low word of an `Option<Length>`.
const PIXELS: u64 = 0;
/// As tall as the list is laid out unseen, so it draws every entry.
const LIST_PX: f32 = 100_000.0;

/// What the list hands its drawer about an entry's badges.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct State {
   /// The number on the entry's purple badge.
   count:  usize,
   /// Whether the entry has the badge with the wand.
   marked: bool,
   /// An `Arc` of the server's media state or null. The drawer takes a
   /// reference, whatever the entry is.
   media:  usize,
}

impl State {
   /// The drawer's three arguments.
   pub fn arguments(self) -> [usize; 3] {
      [self.count, usize::from(self.marked), self.media]
   }

   /// Takes another reference to the media state.
   fn share(self) -> Self {
      if self.media != 0 {
         // SAFETY: the count opens the `Arc`'s allocation, which a reference
         // the caller has keeps alive.
         let count = unsafe { &*std::ptr::with_exposed_provenance::<AtomicUsize>(self.media) };
         count.fetch_add(1, Ordering::Relaxed);
      }
      self
   }
}

/// Whether a plugin holds the tweak.
static HELD: AtomicBool = AtomicBool::new(false);
static LOOK: Mutex<RowLook> = Mutex::new(RowLook {
   bottom:  false,
   align:   RowAlign::Start,
   reverse: false,
});
/// The row's height in pixels as `f32` bits, 0 while the rail keeps its box.
static PLACED: AtomicU32 = AtomicU32::new(0);

thread_local! {
   /// Inside the drawer's call for an entry of the row.
   static DRAWING: Cell<bool> = const { Cell::new(false) };
   /// The `Interactivity` of the last server area turned, which tells its
   /// `Div` among the folder's children.
   static AREA: Cell<usize> = const { Cell::new(0) };
   /// What the list last handed its drawer for each entry.
   static STATES: RefCell<Vec<State>> = const { RefCell::new(Vec::new()) };
   /// What the entries were at the last render, which `STATES` goes by.
   static KINDS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
   /// States the list moved on from. The next render has the drawer take their
   /// references.
   static SPENT: RefCell<Vec<State>> = const { RefCell::new(Vec::new()) };
   /// The window the row was last drawn in.
   static WINDOW: Cell<usize> = const { Cell::new(0) };
}

/// What gives an entry the tooltip with its name ([`rail::Tooltip`]). The
/// last arguments are past those some of them take.
///
/// [`rail::Tooltip`]: phoenix_sigs::locate::rail::Tooltip
type TooltipFn = unsafe extern "C" fn(
   *mut u8,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
) -> *mut u8;

/// The hooked functions and which argument their placement is.
static TOOLTIPS: [OnceLock<(TooltipFn, usize)>; 4] = [const { OnceLock::new() }; 4];
/// GPUI's `Placement::Top`.
const ABOVE: usize = 0;
/// GPUI's `Placement::Bottom`.
const BELOW: usize = 1;

/// Hooks what gives the entries their tooltips. Without it they open to the
/// right of an entry, over the next ones.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::RAIL_TOOLTIPS.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("server row: {err}, its tooltips cover the next servers");
         return;
      },
   };
   let detours: [TooltipFn; 4] = [tooltip::<0>, tooltip::<1>, tooltip::<2>, tooltip::<3>];
   for ((found, detour), hooked) in found.iter().zip(detours).zip(&TOOLTIPS) {
      // SAFETY: runs before Discord's threads, and the detour has the
      // function's ABI with the return slot first.
      let original = unsafe {
         crate::hook_sret::<TooltipFn>(
            image,
            found.entry,
            detour as usize,
            "server row tooltips",
         )
      };
      if let Some(original) = original {
         let _ = hooked.set((original, found.placement));
      }
   }
}

unsafe extern "C" fn tooltip<const N: usize>(
   out: *mut u8,
   a0: usize,
   a1: usize,
   a2: usize,
   a3: usize,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
) -> *mut u8 {
   let Some(&(original, placement)) = TOOLTIPS[N].get() else {
      return out;
   };
   let mut args = [a0, a1, a2, a3, a4, a5, a6, a7];
   // Only the server list calls these, and it draws the servers in an open
   // folder after the row itself.
   if active() {
      args[placement] = if look().bottom { ABOVE } else { BELOW };
   }
   let [a0, a1, a2, a3, a4, a5, a6, a7] = args;
   // SAFETY: the caller's own arguments, and a placement GPUI knows.
   unsafe { original(out, a0, a1, a2, a3, a4, a5, a6, a7) }
}

/// Whether the row can be drawn on this build.
pub fn ready() -> bool {
   folder_column::ready()
      && folder_column::sees_areas()
      && folder_column::boxes_panel()
      && crate::mana_theme::is_supported()
      && crate::modal::supports_div_id()
      && folder_column::corrects()
      && crate::sidebar::ready()
      && elements::supported()
}

/// Turns the row on as `look` says, or off.
pub fn enable(look: Option<RowLook>) {
   let on = look.is_some();
   let wanted = look.unwrap_or_default();
   let old = std::mem::replace(
      &mut *LOOK.lock().unwrap_or_else(PoisonError::into_inner),
      wanted,
   );
   let turned = HELD.swap(on, Ordering::AcqRel) != on;
   if turned {
      elements::pad_body(on);
      // The list measured each open folder with or without its servers.
      crate::server_list::remeasure();
   }
   if turned || old != wanted {
      crate::accessories::invalidate_discord_windows();
   }
}

fn look() -> RowLook {
   *LOOK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The direction the row runs in.
fn direction() -> u8 {
   if look().reverse {
      FLEX_ROW_REVERSE
   } else {
      FLEX_ROW
   }
}

/// The row's height in pixels, the rail's width, or 0 while there is none.
fn height() -> f32 {
   f32::from_bits(PLACED.load(Ordering::Acquire))
}

/// The sides a row begins and ends at, as `padding` and `margin` count them.
fn ends() -> [usize; 2] {
   if look().reverse { [1, 3] } else { [3, 1] }
}

/// Lays Home and the buttons after it out by `s`, so the next entry comes as
/// close as after a server.
pub fn beside_home(s: &Style) {
   s.set(s.at.flex_direction, direction());
   s.length(s.at.padding[ends()[1]], gpui_px(height() * SIDE));
}

/// Moves the first button after Home, styled by `s`, up to its icon.
pub fn next_to_home(s: &Style) {
   s.length(s.at.margin[ends()[0]], gpui_px(-height() * SIDE));
}

/// Where a quad painted at `bounds` (left, top, width and height) inside
/// `clip` goes when it is the marker of an entry: along the row's bottom edge
/// under the icon, as in a rail turned to the left. The marker slides in from
/// behind the left edge of its own narrow box, which is the edge of its
/// entry's box, as wide as the rail, and level with the row's middle.
pub fn turned(bounds: [f32; 4], clip: [f32; 4]) -> Option<[f32; 4]> {
   turned_in(height(), bounds, clip)
}

fn turned_in(
   row: f32,
   [left, top, width, height]: [f32; 4],
   [clip, _, clip_width, _]: [f32; 4],
) -> Option<[f32; 4]> {
   let shown = left + width - clip;
   let marker = row > 0.0
      && clip_width > 0.0
      && clip_width <= row * MARKER
      && height <= row
      && shown > 0.0
      && shown <= clip_width;
   marker.then(|| {
      let middle = clip + row / 2.0;
      let bottom = top + f32::midpoint(height, row);
      [middle - height / 2.0, bottom - shown, height, width]
   })
}

/// Whether the tweak is held and the body can make room for the row. The hook
/// that does goes in at the next flush, and comes out for good if it fails.
pub fn active() -> bool {
   HELD.load(Ordering::Acquire) && elements::pads_body()
}

/// Whether an entry of the row is being drawn.
pub fn drawing() -> bool {
   DRAWING.get()
}

/// Keeps what the list hands its drawer for entry `index`, for the row.
/// `window` is the drawer's argument after the media state: builds without
/// that one have the window in its place, and are left alone.
pub fn saw(index: usize, count: usize, marked: usize, media: usize, window: usize) {
   if !active() || window == 0 || window != WINDOW.get() {
      return;
   }
   if !media.is_multiple_of(align_of::<usize>()) {
      return;
   }
   let state = State {
      // The small arguments ride in whole registers, their rest stale.
      count: count & 0xFFFF_FFFF,
      marked: marked & 0xFF != 0,
      media,
   };
   let changed = STATES.with_borrow_mut(|states| {
      if states.len() <= index {
         states.resize(index + 1, State::default());
      }
      if states[index] == state {
         return false;
      }
      let old = std::mem::replace(&mut states[index], state.share());
      if old.media != 0 {
         SPENT.with_borrow_mut(|spent| spent.push(old));
      }
      true
   });
   if changed {
      crate::server_list::invalidate();
   }
}

/// Places the rail's box, laid out by `style`, over the body's top or bottom
/// edge, or leaves it where it is.
pub fn place(style: *mut u8) {
   let bottom = look().bottom;
   let height = placed_height(style, bottom).unwrap_or(0.0);
   elements::set_room(if bottom { [0.0, height] } else { [height, 0.0] });
   PLACED.store(height.to_bits(), Ordering::Release);
}

fn placed_height(style: *mut u8, bottom: bool) -> Option<f32> {
   if !active() || style.is_null() {
      return None;
   }
   let at = &gpui::layout()?.style;
   // SAFETY: the workspace hands the box its live `StyleRefinement`.
   let style = unsafe { Style::at(style, at) };
   let Some(height) = style.read::<u64>(at.size[0]).and_then(row_height) else {
      static WARNED: AtomicBool = AtomicBool::new(false);
      if !WARNED.swap(true, Ordering::Relaxed) {
         log::warn!("server row: the rail's width is no pixel length, it stays at the side");
      }
      return None;
   };
   style.set(at.position, POSITION_ABSOLUTE);
   // The box's parent lies inside the padding.
   style.length(at.inset[if bottom { 2 } else { 0 }], gpui_px(-height));
   // An entry's marker is drawn off a box at the entry's left, which must not
   // be cut off before the icon is. So the row begins an entry early.
   style.length(at.inset[1], gpui_px(0.0));
   style.length(at.inset[3], gpui_px(-height));
   style.length(at.size[0], LENGTH_AUTO);
   style.length(at.size[1], gpui_px(height));
   Some(height)
}

/// Fits the user panel's box, laid out by `style`, to the channel column. The
/// workspace hangs it one rail left of the column, and makes it a rail wider
/// than the column, which covers the rail's width already.
pub fn place_panel(style: *mut u8) {
   if !active() || style.is_null() {
      return;
   }
   let (Some(layout), Some(rail)) = (gpui::layout(), crate::sidebar::rail_width()) else {
      return;
   };
   let at = &layout.style;
   // SAFETY: the workspace hands the box its live `StyleRefinement`.
   let style = unsafe { Style::at(style, at) };
   if let Some(width) = style.read::<u64>(at.size[0]).and_then(pixels) {
      style.length(at.size[0], gpui_px((width - rail).max(0.0)));
      style.length(at.inset[3], gpui_px(rail));
   }
}

/// The row's height for a rail `width` wide, in whole pixels.
fn row_height(width: u64) -> Option<f32> {
   pixels(width).filter(|&px| px > 0.0).map(f32::round)
}

/// The pixels `length` is, unless it is of another kind.
fn pixels(length: u64) -> Option<f32> {
   (length & 0xFFFF_FFFF == PIXELS)
      .then(|| f32::from_bits((length >> 32) as u32))
      .filter(|px| px.is_finite())
}

/// Puts a row of the rail's entries, which `draw` draws as the list would, in
/// place of the rail's `Div` at `out`, inside the rail's render. Whether it
/// did.
pub fn wrap(
   out: *mut u8,
   rail: *mut u8,
   window: *mut c_void,
   draw: impl Fn(*mut RawAnyElement, usize, State) -> bool,
) -> bool {
   if out.is_null() || rail.is_null() {
      return false;
   }
   if !active() {
      // SAFETY: the render's finished `Div`.
      unsafe { let_go(out, &draw) };
      return false;
   }
   let height = height();
   if height <= 0.0 {
      return false;
   }
   WINDOW.set(window.expose_provenance());
   build(out, rail, height, &draw).is_some()
}

fn build(
   out: *mut u8,
   rail: *mut u8,
   height: f32,
   draw: &impl Fn(*mut RawAnyElement, usize, State) -> bool,
) -> Option<()> {
   let kinds = folder_column::kinds(rail)?;
   let count = kinds.len();
   let size = gpui::layout()?.div.size;
   if size > size_of::<RawDiv>() {
      return None;
   }
   let mut row = gpui::flex(gpui::raw_div()?)?;
   let mut frame = gpui::raw_div()?;
   let mut list = RawDiv::zeroed();
   // SAFETY: `out` holds the render's finished `Div`, `size` bytes.
   unsafe { std::ptr::copy_nonoverlapping(out, list.as_mut_ptr(), size) };
   let mut background = None;
   style_div(&mut list, |s| {
      background = s.read::<[u8; 0x48]>(s.at.background);
      // The frame clips it there, but its entries still draw for `saw`.
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(height));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[0], gpui_px(height));
      s.length(s.at.size[1], gpui_px(LIST_PX));
   });
   style_div(&mut row, |s| {
      s.lengths(&s.at.size, W_FULL);
      s.set(s.at.align_items, ALIGN_CENTER);
   });
   // Without the id the servers past the window's edge are out of reach, so
   // `ready` asks for what it needs.
   if crate::modal::set_div_id(&mut row, ID) {
      // The wheel scrolls a box that only scrolls sideways along it.
      style_div(&mut row, |s| s.set(s.at.overflow_x, OVERFLOW_SCROLL));
   }
   let old = KINDS.replace(kinds.clone());
   let states = STATES.with_borrow_mut(|states| {
      let gone = follow(states, &old, &kinds);
      SPENT.with_borrow_mut(|spent| spent.extend(gone.filter(|state| state.media != 0)));
      states.clone()
   });
   let look = look();
   let (before, after) = match (look.align, look.reverse) {
      (RowAlign::Center, _) => (true, true),
      (RowAlign::Start, false) | (RowAlign::End, true) => (false, true),
      (RowAlign::Start, true) | (RowAlign::End, false) => (true, false),
   };
   if before {
      row = push_div(row, spring()?);
   }
   for nth in 0..count {
      let index = if look.reverse { count - 1 - nth } else { nth };
      let state = states.get(index).copied().unwrap_or_default().share();
      let Some(mut element) = entry(draw, index, state) else {
         continue;
      };
      // SAFETY: the element just drawn, which nothing else holds.
      unsafe { tighten(&element, height) };
      if folder_column::is_open(rail, index) {
         // SAFETY: the element just drawn, which nothing else holds.
         unsafe { sideways(&element) };
      }
      let mut cell = gpui::raw_div()?;
      style_div(&mut cell, |s| {
         s.float(s.at.flex_shrink, 0.0);
         // The entry is as wide as the rail, its icon in the middle. The first
         // and the last keep their distance from the row's ends.
         for (side, outer) in [(3, 0), (1, count - 1)] {
            if nth != outer {
               s.length(s.at.margin[side], gpui_px(-height * SIDE));
            }
         }
         // An entry that shows nothing must not pull the others along.
         s.length(s.at.min_size[0], gpui_px(2.0 * SIDE * height));
      });
      // A `Div` takes any element, so the push only fails without the
      // primitive, which `server_list` checked before hooking.
      let _ = push_any(&mut cell, &mut element);
      row = push_div(row, cell);
   }
   if after {
      row = push_div(row, spring()?);
   }
   // The row begins an entry left of the window, see `placed_height`.
   style_div(&mut row, |s| s.length(s.at.padding[3], gpui_px(height)));
   style_div(&mut frame, |s| {
      s.lengths(&s.at.size, W_FULL);
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
      if let Some(background) = background {
         s.raw(s.at.background, background);
      }
   });
   let mut frame = push_div(push_div(frame, list), row);
   if let Some(bin) = empty_spent(draw) {
      frame = push_div(frame, bin);
   }
   // SAFETY: the frame is a `Div` of the same `size` bytes, which takes the
   // rail's place in the render's return slot.
   unsafe { std::ptr::copy_nonoverlapping(frame.as_ptr(), out, size) };
   Some(())
}

/// Moves `states` along with their entries when the list goes from the kinds
/// `old` to `new`, and returns the ones that are left over. The list draws
/// after the row, so a new message's entry would otherwise give every server
/// its neighbor's icon for a frame. Entries keep their order within a kind. A
/// kind that gained or lost some starts over.
fn follow(states: &mut Vec<State>, old: &[u32], new: &[u32]) -> std::vec::IntoIter<State> {
   let mut left = std::mem::take(states);
   left.resize(left.len().max(old.len()), State::default());
   if old == new {
      let gone = left.split_off(new.len());
      *states = left;
      return gone.into_iter();
   }
   let places = |kinds: &[u32], kind| {
      kinds
         .iter()
         .enumerate()
         .filter_map(|(index, &at)| (at == kind).then_some(index))
         .collect::<Vec<_>>()
   };
   states.resize(new.len(), State::default());
   let mut done = Vec::new();
   for &kind in new {
      if done.contains(&kind) {
         continue;
      }
      done.push(kind);
      let (from, to) = (places(old, kind), places(new, kind));
      if from.len() == to.len() {
         for (from, to) in from.into_iter().zip(to) {
            states[to] = std::mem::take(&mut left[from]);
         }
      }
   }
   left.into_iter()
}

/// A box that takes the room the entries leave. Centering them by style would
/// put the first ones out of the scroll's reach when they need more than the
/// row has.
fn spring() -> Option<RawDiv> {
   let mut spring = gpui::raw_div()?;
   style_div(&mut spring, |s| s.length(s.at.margin[3], LENGTH_AUTO));
   Some(spring)
}

/// Levels the entry `element` with the row's middle, and turns the line
/// between the direct messages and the servers upright.
///
/// # Safety
///
/// `element` is live and no one else touches it during the call.
unsafe fn tighten(element: &RawAnyElement, height: f32) {
   // SAFETY: the caller's element and its child, both live.
   unsafe {
      let Some(entry) = views::root_div(element) else {
         return;
      };
      // The gap to the entry above it in the rail.
      restyle(entry, |s| s.length(s.at.padding[0], gpui_px(0.0)));
      let line = views::children(entry)
         .and_then(<[_]>::first)
         .and_then(|child| views::root_div(child));
      let Some(line) = line else {
         return;
      };
      restyle(line, |s| {
         let [Some(length), Some(thick)] = s.at.size.map(|at| s.read::<u64>(at)) else {
            return;
         };
         if !pixels(thick).is_some_and(|px| px > 0.0 && px <= 2.0) {
            return;
         }
         s.length(s.at.size[0], thick);
         s.length(s.at.size[1], length);
         let width = height.mul_add(2.0_f32.mul_add(SIDE, GAP), pixels(thick).unwrap_or(0.0));
         restyle(entry, |s| s.length(s.at.size[0], gpui_px(width)));
      });
   }
}

/// Draws entry `index` with a reference to `state`'s media state, which the
/// drawer takes.
fn entry(
   draw: &impl Fn(*mut RawAnyElement, usize, State) -> bool,
   index: usize,
   state: State,
) -> Option<RawAnyElement> {
   let mut element = MaybeUninit::<RawAnyElement>::uninit();
   AREA.set(0);
   let outer = DRAWING.replace(true);
   let drawn = draw(element.as_mut_ptr(), index, state);
   DRAWING.set(outer);
   // SAFETY: the drawer wrote the whole element.
   drawn.then(|| unsafe { element.assume_init() })
}

/// Has the drawer take the references of the spent states, in a box that
/// shows nothing.
fn empty_spent(draw: &impl Fn(*mut RawAnyElement, usize, State) -> bool) -> Option<RawDiv> {
   if SPENT.with_borrow(Vec::is_empty) {
      return None;
   }
   let mut bin = gpui::raw_div()?;
   style_div(&mut bin, |s| s.set(s.at.display, DISPLAY_NONE));
   for state in SPENT.take() {
      if let Some(mut element) = entry(draw, 0, state) {
         let _ = push_any(&mut bin, &mut element);
      }
   }
   Some(bin)
}

/// Gives the references kept for the row back once it is off, through a box in
/// the rail's own `Div` at `out` that shows nothing.
///
/// # Safety
///
/// `out` holds the render's finished `Div`.
unsafe fn let_go(out: *mut u8, draw: &impl Fn(*mut RawAnyElement, usize, State) -> bool) {
   let states = STATES.take();
   SPENT.with_borrow_mut(|spent| {
      spent.extend(states.into_iter().filter(|state| state.media != 0));
   });
   let Some(size) = gpui::layout()
      .map(|at| at.div.size)
      .filter(|&size| size <= size_of::<RawDiv>())
   else {
      return;
   };
   if let Some(bin) = empty_spent(draw) {
      let mut rail = RawDiv::zeroed();
      // SAFETY: the caller's `Div` of `size` bytes, moved out and back.
      unsafe {
         std::ptr::copy_nonoverlapping(out, rail.as_mut_ptr(), size);
         let rail = push_div(rail, bin);
         std::ptr::copy_nonoverlapping(rail.as_ptr(), out, size);
      }
   }
}

/// Lays an open folder's tile and servers out beside each other. The drawer
/// stacks the tile and the server area in a column as wide as a tile, inside
/// the entry's box, and the servers in a column of their own in the area.
///
/// # Safety
///
/// `element` is live and no one else touches it during the call.
unsafe fn sideways(element: &RawAnyElement) {
   // SAFETY: the caller's element and its children, all live.
   unsafe {
      let Some(entry) = views::root_div(element) else {
         return;
      };
      let Some(column) = views::children(entry)
         .and_then(<[_]>::first)
         .and_then(|child| views::root_div(child))
      else {
         return;
      };
      restyle(entry, |s| s.length(s.at.size[0], LENGTH_AUTO));
      flip(column);
      // The backdrop reaches as far past the icons as it does in the rail.
      for child in views::children(column).into_iter().flatten() {
         let Some(child) = views::root_div(child) else {
            continue;
         };
         restyle(child, |s| {
            if s.read::<u8>(s.at.position) == Some(POSITION_ABSOLUTE) {
               s.length(s.at.size[0], LENGTH_AUTO);
               for side in ends() {
                  s.length(s.at.inset[side], gpui_px(height() * SIDE));
               }
            }
         });
      }
      let servers = views::children(column)
         .into_iter()
         .flatten()
         .find_map(|child| views::marked_div(child, AREA.get()))
         .and_then(|area| views::children(area));
      for list in servers.into_iter().flatten() {
         if let Some(list) = views::root_div(list) {
            flip(list);
         }
      }
   }
}

/// Turns the `Div` of an open folder's server area at `div`, which the drawer
/// puts its servers in next.
///
/// # Safety
///
/// `div` is a live `Div` no one else touches during the call.
pub unsafe fn turn_area(div: *mut u8) {
   // SAFETY: the caller's `Div`.
   unsafe {
      flip(div);
      AREA.set(views::interactivity(div).unwrap_or(0));
   }
}

/// Has the `Div` at `div` lay its children out in a row, as wide as they are.
/// They are as wide as the rail, so they overlap for their icons to be as far
/// apart as the row's.
///
/// # Safety
///
/// `div` is a live `Div` no one else touches during the call.
unsafe fn flip(div: *mut u8) {
   // SAFETY: the caller's `Div`.
   unsafe {
      restyle(div, |s| {
         s.length(s.at.size[0], LENGTH_AUTO);
         s.set(s.at.display, DISPLAY_FLEX);
         s.set(s.at.flex_direction, direction());
         s.set(s.at.align_items, ALIGN_CENTER);
         s.length(s.at.gap[0], gpui_px(-2.0 * SIDE * height()));
      });
   }
}

/// Runs `change` on the style of the `Div` at `div`.
///
/// # Safety
///
/// `div` is a live `Div` no one else touches during the call.
unsafe fn restyle(div: *mut u8, change: impl FnOnce(&Style)) {
   let Some(size) = gpui::layout()
      .map(|at| at.div.size)
      .filter(|&size| size <= size_of::<RawDiv>())
   else {
      return;
   };
   let mut held = RawDiv::zeroed();
   // SAFETY: the caller's `Div` of `size` bytes, which stay where they are;
   // only its boxed style changes.
   unsafe { std::ptr::copy_nonoverlapping(div, held.as_mut_ptr(), size) };
   style_div(&mut held, change);
}

#[test]
fn the_row_is_as_tall_as_a_pixel_wide_rail_is_wide() {
   assert_eq!(row_height(gpui_px(72.0)), Some(72.0));
   assert_eq!(row_height(gpui_px(0.0)), None);
   assert_eq!(row_height(gpui_px(f32::NAN)), None);
   assert_eq!(row_height(W_FULL), None);
}

#[test]
fn icons_follow_their_servers() {
   let seen = |media| {
      State {
         media,
         ..State::default()
      }
   };
   let media = |states: &[State]| states.iter().map(|state| state.media).collect::<Vec<_>>();
   let gone = |gone: std::vec::IntoIter<State>| {
      gone
         .map(|state| state.media)
         .filter(|&media| media != 0)
         .collect::<Vec<_>>()
   };
   // Home, a line, then servers. A message's entry comes in after Home.
   let mut states = [0, 0, 8, 16].map(seen).to_vec();
   let left = follow(&mut states, &[0, 1, 2, 2], &[0, 3, 1, 2, 2]);
   assert_eq!(media(&states), [0, 0, 0, 8, 16]);
   assert_eq!(gone(left), [0; 0]);
   // And goes again.
   let left = follow(&mut states, &[0, 3, 1, 2, 2], &[0, 1, 2, 2]);
   assert_eq!(media(&states), [0, 0, 8, 16]);
   assert_eq!(gone(left), [0; 0]);
   // A server left, which might be any of them.
   let left = follow(&mut states, &[0, 1, 2, 2], &[0, 1, 2]);
   assert_eq!(media(&states), [0, 0, 0]);
   assert_eq!(gone(left), [8, 16]);
   // Nothing was drawn yet.
   let mut states = Vec::new();
   let _ = follow(&mut states, &[0, 1], &[0, 1]);
   assert_eq!(media(&states), [0, 0]);
}

#[test]
fn a_marker_turns_to_the_row_s_edge() {
   // The marker of the selected server whose box starts at 100, in a row
   // from 30 down. Of its 16 pixels 4 show.
   let clip = [100.0, 46.0, 8.0, 40.0];
   let selected = [88.0, 46.0, 16.0, 40.0];
   assert_eq!(
      turned_in(72.0, selected, clip),
      Some([116.0, 98.0, 40.0, 16.0])
   );
   // One of a server without any news, and an icon.
   assert_eq!(turned_in(72.0, [84.0, 62.0, 16.0, 8.0], clip), None);
   let row = [0.0, 30.0, 1280.0, 72.0];
   assert_eq!(turned_in(72.0, [116.0, 46.0, 40.0, 40.0], row), None);
   assert_eq!(turned_in(0.0, selected, clip), None);
}

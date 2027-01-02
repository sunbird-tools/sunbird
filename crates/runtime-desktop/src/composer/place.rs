//! Where the message box's text goes once plugins add buttons to its row, as
//! the user picked in [`ComposerButtons`].
//!
//! Every button takes its width from the text, on every line of it. With the
//! buttons under or above the text, it gets a line of its own as wide as the
//! box, so typing moves nothing. Beside it, the row stays as Discord has it and
//! only [`super::room`] may widen a long draft.

use std::{
   cell::Cell,
   ffi::c_void,
   mem,
   panic,
   ptr,
   sync::atomic::{
      AtomicU8,
      Ordering,
   },
};

use phoenix_sigs::locate::gpui_layout::StyleOffsets;

use crate::{
   config::ComposerButtons,
   gpui::{
      self,
      LENGTH_AUTO,
      OVERFLOW_HIDDEN,
      RawDiv,
      RcFnVtbl,
      div_any,
      flex,
      gpui_px,
      gpui_rems,
      push_any,
      push_div,
      raw_div,
      restyle,
      style_div,
   },
   modal,
   views,
};

thread_local! {
   /// The editor of the message box this thread rendered last, whose layout
   /// comes next.
   pub(super) static EDITOR: Cell<u64> = const { Cell::new(0) };
}

/// The ID of the element around the row.
pub const AROUND: &[u8] = b"composer-scroller";
/// How far from the box's edge the text starts, which is where the `+` does.
const INSET_REMS: f32 = 1.25;
/// The scrollbar's width, which the row keeps free after its buttons.
const SCROLLBAR_REMS: f32 = 0.75;
/// How high the buttons are in every UI density. The row's padding over and
/// under them is not the same, and the text's line goes into it.
const BUTTON_REMS: f32 = 2.0;
/// How high the row is with the default chat font.
const ROW_REMS: f32 = 3.5;
/// Half a line of 22px and 7px between it and the buttons.
const TEXT_REMS: f32 = 1.125;
/// `AlignItems::Stretch`.
const STRETCH: u8 = 6;
/// `CursorStyle::Arrow`.
const ARROW: u8 = 0;
/// `CursorStyle::IBeam`.
const I_BEAM: u8 = 1;

/// The text is in the row, as Discord has it.
const BESIDE: u8 = 0;
/// `FlexDirection::Column`, for the text's line and then the row.
const UNDER: u8 = 1;
/// `FlexDirection::ColumnReverse`, for the same two the other way round.
const ABOVE: u8 = 3;

/// Where the row is from the text.
static PLACED: AtomicU8 = AtomicU8::new(BESIDE);

const fn placed(choice: ComposerButtons, plugin_buttons: bool) -> u8 {
   match choice {
      ComposerButtons::Under if plugin_buttons => UNDER,
      ComposerButtons::Above if plugin_buttons => ABOVE,
      _ => BESIDE,
   }
}

/// Whether this build's row can be moved away from the text, with the plugin
/// buttons in it.
pub fn supported() -> bool {
   super::buttons::ids_hooked() && crate::elements::supported() && crate::mana_theme::is_supported()
}

/// Whether the text has a line of its own.
pub fn wanted() -> bool {
   PLACED.load(Ordering::Acquire) != BESIDE
}

/// Tells the places apart, for what has to be painted again after a change.
pub fn current() -> u8 {
   PLACED.load(Ordering::Acquire)
}

/// Whether [`lay_out`] has something to do, which takes the layout hook.
pub fn lays_out() -> bool {
   wanted() || super::room::active()
}

/// Follows the user's choice and the buttons plugins have in the row.
pub fn update() {
   let mut now = BESIDE;
   let before = PLACED.update(Ordering::AcqRel, Ordering::Acquire, |_| {
      now = placed(
         crate::config::load().composer_buttons,
         supported() && super::buttons::any(),
      );
      now
   });
   if before != now {
      crate::mana_theme::request_apply();
      super::buttons::invalidate_composers();
   }
}

/// Moves the row over or under `around`, where the text and its scrollbar stay
/// in a line of their own. A row of other parts than the known ones stays as it
/// is.
///
/// # Safety
/// `around` is the live [`AROUND`] `Div`, before it lays out its children.
pub unsafe fn lay_out(around: *mut u8) -> Option<()> {
   // SAFETY: the caller's `Div` and the row in it.
   let (row, inner, parts) = unsafe {
      // After the files about to be sent, if there are any.
      let row = views::children_mut(around)?.last_mut()?;
      let inner = views::root_div(row)?;
      (row, inner, views::children_mut(inner)?)
   };
   let [.., plus, text, buttons, _send, scrollbar] = parts else {
      return None;
   };
   // SAFETY: the row's own elements.
   let (plus, buttons) = unsafe { (views::root_div(plus)?, views::root_div(buttons)?) };
   // SAFETY: the live `Div`s in the row, which no one else touches.
   unsafe {
      // Discord drops the padding over the `+` while a long draft is scrolled,
      if let Some(under) = length(plus, |at| at.padding[2]) {
         restyle(plus, |s| s.length(s.at.padding[0], under));
      }
      // and moves the buttons along with a long one under files.
      restyle(buttons, |s| s.length(s.at.inset[0], gpui_rems(0.0)));
   }
   let placed = PLACED.load(Ordering::Acquire);
   // Discord leaves room below the buttons for the count and, at times,
   // the Nitro offer.
   // SAFETY: as above.
   let (low, hung) = unsafe {
      let low = length(buttons, |at| at.size[1])?;
      (low, hung(length(inner, |at| at.min_size[1])?, low))
   };
   // The text keeps 17px free under its last line. A line scrolled into them
   // would touch the count, so the text ends before most of them.
   let clear = pixels(low) / 4.0;
   if placed == BESIDE {
      // SAFETY: the live `Div`s of the row and of the buttons.
      return unsafe {
         if let Some(hung) = hung {
            let mut under = high(hung, super::room::rem());
            if super::room::scrolls() {
               under += clear;
            }
            restyle(inner, |s| s.length(s.at.padding[2], gpui_px(under)));
         }
         // The row is painted first, so its children get the press first.
         focus_text(inner);
         cover(buttons, pixels(low))
      };
   }
   // The edges the row and the text's line have towards each other. The middle
   // of the one and of the other are where half the row's height leaves them,
   // and the rems after it are what the buttons and a line of text take.
   let (row_edge, line_edge) = if placed == UNDER { (0, 2) } else { (2, 0) };
   let half = pixels(low) / 2.0;

   let mut line = flex(raw_div()?)?;
   style_div(&mut line, |s| {
      s.length(s.at.padding[3], gpui_rems(INSET_REMS));
      s.length(s.at.margin[line_edge], gpui_px(-half));
      s.length(s.at.padding[line_edge], gpui_rems(TEXT_REMS));
      if placed == ABOVE && hung.is_some() {
         s.length(s.at.margin[2], gpui_px(-clear));
      }
   });
   for (part, instead) in [(text, free(row_edge, half)?), (scrollbar, edge()?)] {
      if !push_any(&mut line, part) {
         return None;
      }
      *part = div_any(instead)?;
   }
   // SAFETY: the live `Div`s in the row, which no one else touches.
   unsafe {
      restyle(inner, |s| {
         s.length(s.at.margin[row_edge], gpui_rems(BUTTON_REMS / 2.0));
         s.length(s.at.min_size[1], low);
      });
   }

   // A long draft scrolls in its line, and ends where the buttons begin.
   let mut cut = raw_div()?;
   style_div(&mut cut, |s| {
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
   });
   let mut both = flex(raw_div()?)?;
   style_div(&mut both, |s| {
      s.set(s.at.flex_direction, placed);
      s.length(s.at.gap[1], gpui_px(-half));
   });
   let mut text = push_div(cut, line);
   let over = if placed == UNDER { half } else { clear };
   let mut below = hung.and_then(|hung| spacer(hung, over));
   if placed == ABOVE
      && let Some(below) = below.take()
   {
      text = push_div(push_div(raw_div()?, text), below);
   }
   let mut row = mem::replace(row, div_any(text)?);

   // With files, a long draft scrolls with all that is in `around`, so the row
   // stands outside of it.
   let size = gpui::layout()?.div.size;
   let mut scrolled = RawDiv::zeroed();
   // SAFETY: the caller's `Div` of `size` bytes, moved out and ours in.
   unsafe {
      ptr::copy_nonoverlapping(around, scrolled.as_mut_ptr(), size);
      both = push_div(both, scrolled);
      push_any(&mut both, &mut row);
      if let Some(below) = below {
         both = push_div(both, below);
      }
      ptr::copy_nonoverlapping(both.as_ptr(), around, size);
   }
   Some(())
}

/// The length Discord gave `div` in a field of its style.
///
/// # Safety
/// `div` is a live `Div`.
unsafe fn length(div: *mut u8, field: fn(&StyleOffsets) -> usize) -> Option<u64> {
   let mut length = None;
   // SAFETY: forwarded from the caller.
   unsafe { restyle(div, |s| length = s.read(field(s.at))) };
   length
}

/// A [`gpui_px`] length's pixels.
const fn pixels(length: u64) -> f32 {
   f32::from_bits((length >> 32) as u32)
}

/// How much higher than its buttons Discord makes the row for what hangs under
/// them: in pixels at the current zoom, and in rems, because that grows with
/// the chat font and the row does not.
fn hung(row: u64, buttons: u64) -> Option<[f32; 2]> {
   let buttons = pixels(buttons);
   let extra = pixels(row) - buttons;
   (extra > 0.0).then_some([extra, extra / buttons * ROW_REMS])
}

/// How high that is at the root font size `rem`, 0 while it is not known.
const fn high([px, rems]: [f32; 2], rem: f32) -> f32 {
   px.max(rems * rem)
}

/// An element that high, `over` pixels under the one before it, where a press
/// goes to the text.
fn spacer([px, rems]: [f32; 2], over: f32) -> Option<RawDiv> {
   let mut spacer = raw_div()?;
   style_div(&mut spacer, |s| {
      s.length(s.at.margin[0], gpui_px(over));
      s.length(s.at.size[1], gpui_rems(rems));
      s.length(s.at.min_size[1], gpui_px(px));
   });
   // SAFETY: our own live spacer.
   unsafe { focus_text(spacer.as_mut_ptr()) };
   Some(spacer)
}

/// Has `buttons` cover the text that [`super::room`] made as wide as the row: a
/// press on them must not move the caret of the text under them. The row's
/// padding goes around them, not into them, for the text's second line begins
/// in it. `high` is their height with it.
///
/// # Safety
/// `buttons` is the row's live `Div` with the buttons.
unsafe fn cover(buttons: *mut u8, high: f32) -> Option<()> {
   let button = BUTTON_REMS * super::room::rem();
   // SAFETY: forwarded from the caller.
   unsafe {
      restyle(buttons, |s| {
         s.set(s.at.mouse_cursor, ARROW);
         // Not known before the box was painted once.
         if button > 0.0 && button < high {
            let around = gpui_px((high - button) / 2.0);
            s.length(s.at.size[1], gpui_px(button));
            s.length(s.at.margin[0], around);
            s.length(s.at.margin[2], around);
         }
      });
      let interactivity = ptr::with_exposed_provenance_mut(views::interactivity(buttons)?);
      modal::listen_mouse_down_at(interactivity, ptr::dangling_mut(), &COVER).then_some(())
   }
}

/// A press on the buttons, after the one it hit had it.
static COVER: RcFnVtbl = RcFnVtbl::zst(covered as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn covered(
   _data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         // SAFETY: the live App the press is dispatched with.
         unsafe { modal::stop_propagation(app) };
      }
   });
}

/// The row's free space in the text's place, where a press goes to the text as
/// it does in Discord's row. `edge` is the row's edge towards the text, and
/// `half` of the row's height from its middle.
fn free(edge: usize, half: f32) -> Option<RawDiv> {
   let mut free = raw_div()?;
   style_div(&mut free, |s| {
      if let Some(grow) = s.at.flex_grow {
         s.float(grow, 1.0);
      }
      s.length(s.at.margin[3], LENGTH_AUTO);
      // About where the buttons begin.
      s.length(s.at.margin[edge], gpui_px(half * 3.0 / 7.0));
      s.set(s.at.align_self, STRETCH);
   });
   // SAFETY: our own live placeholder.
   if unsafe { focus_text(free.as_mut_ptr()) } {
      style_div(&mut free, |s| s.set(s.at.mouse_cursor, I_BEAM));
   }
   Some(free)
}

/// Has a press on `div` give the text the focus, for whether it can.
///
/// # Safety
/// `div` is a live `Div` no one else touches.
unsafe fn focus_text(div: *mut u8) -> bool {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   let focuses = crate::ctrl_enter::focuses();
   // Linux arm64 has no rich text focus to give.
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   let focuses = false;
   let editor = EDITOR.get();
   focuses
      && editor != 0
      // SAFETY: forwarded from the caller.
      && unsafe {
         modal::interactivity_at(div)
            .is_some_and(|at| modal::listen_mouse_down_at(at, editor as *mut u8, &PRESS))
      }
}

/// As wide as the scrollbar, in its place.
fn edge() -> Option<RawDiv> {
   let mut edge = raw_div()?;
   style_div(&mut edge, |s| {
      s.length(s.at.size[0], gpui_rems(SCROLLBAR_REMS));
   });
   Some(edge)
}

/// A press in the free space, which carries the editor's ID.
static PRESS: RcFnVtbl = RcFnVtbl::zst(press as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      // Linux arm64 never gets here, see [`free`].
      #[cfg(any(x86_desktop, target_os = "macos"))]
      // SAFETY: the live Window and App the press is dispatched with.
      unsafe {
         if crate::ctrl_enter::focus(window.cast_mut().cast(), data as u64) {
            modal::stop_propagation(app);
            // The focus shows with the next draw.
            super::buttons::invalidate_composers();
         }
      }
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      let _ = (data, app);
   });
}

#[test]
fn only_plugin_buttons_placed_away_from_the_text_move_it() {
   let choices = [
      ComposerButtons::Beside,
      ComposerButtons::Under,
      ComposerButtons::Above,
   ];
   assert_eq!(choices.map(|choice| placed(choice, true)), [
      BESIDE, UNDER, ABOVE
   ]);
   assert_eq!(
      choices.map(|choice| placed(choice, false)),
      [BESIDE; 3],
      "Discord's own buttons leave the row as it is"
   );
}

#[test]
fn the_text_clears_what_discord_puts_under_the_buttons() {
   let hung = |row, buttons| hung(gpui_px(row), gpui_px(buttons));
   assert_eq!(hung(56.0, 56.0), None, "no count");
   assert_eq!(hung(88.0, 56.0), Some([32.0, 2.0]), "count alone");
   assert_eq!(hung(168.0, 84.0), Some([84.0, 3.5]), "with Nitro at 150%");
   let nitro = hung(112.0, 56.0).unwrap();
   for (chat_font, room) in [(0.0, 56.0), (12.0, 56.0), (16.0, 56.0), (24.0, 84.0)] {
      assert_eq!(high(nitro, chat_font), room, "chat font {chat_font}");
   }
}

//! Holding Discord's Send, for the `send-hold` slot.
//!
//! GPUI presses Send when the left button comes up over it. Once the button has
//! been down on Send for [`HOLD`], the plugin's button is pressed instead and
//! the hold is taken: its release reaches GPUI outside the window, which ends
//! the press without a click. A taken hold needs neither the plugin nor Send
//! any more, so nothing is sent when one of them goes away first.

use std::{
   ffi::c_void,
   mem,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread,
   time::Duration,
};

use phoenix_sigs::locate::{
   composer,
   gpui::POINTER_INPUT,
   scroll,
};

use crate::{
   gpui::{
      RawDiv,
      RcFnVtbl,
   },
   modal,
};

/// How long Send is held down before that is a hold.
const HOLD: Duration = Duration::from_millis(500);
/// Where a taken hold is released, off everything a window draws.
const OUTSIDE: [f32; 2] = [-1.0e6; 2];

/// `x`, `y`, width and height in the window.
type Bounds = [f32; 4];

/// What the left button is doing.
#[derive(Default)]
enum Press {
   #[default]
   Up,
   /// Down, and not known to be on Send.
   Down,
   /// Down on Send. `number` tells its timer from an earlier press's.
   OnSend { number: u64, bounds: Bounds },
   /// Still down in a hold a plugin took.
   Taken,
}

#[derive(Default)]
struct Hold {
   /// The buttons in the slot, oldest first. The first one has the hold.
   buttons: Vec<u64>,
   press:   Press,
   pointer: [f32; 2],
   presses: u64,
}

impl Hold {
   /// The left button goes down. A taken hold whose release never came, as
   /// when the window closed under it, ends here.
   const fn down(&mut self, pointer: [f32; 2]) {
      self.press = Press::Down;
      self.pointer = pointer;
   }

   /// The button going down is on Send. Returns the press to time, unless
   /// nothing is in the slot or it is another mouse button's.
   const fn on_send(&mut self, bounds: Bounds) -> Option<u64> {
      if self.buttons.is_empty() || !matches!(self.press, Press::Down) {
         return None;
      }
      self.presses += 1;
      self.press = Press::OnSend {
         number: self.presses,
         bounds,
      };
      Some(self.presses)
   }

   /// Takes the hold press `pressed` became, when it is still down with the
   /// pointer on Send. Returns the button to press in place of Send.
   fn take(&mut self, pressed: u64) -> Option<u64> {
      let Press::OnSend {
         number,
         bounds: [left, top, width, height],
      } = self.press
      else {
         return None;
      };
      let [x, y] = self.pointer;
      let inside = (left..=left + width).contains(&x) && (top..=top + height).contains(&y);
      let button = *self.buttons.first()?;
      if number != pressed || !inside {
         return None;
      }
      self.press = Press::Taken;
      Some(button)
   }

   /// The left button comes up. Returns whether that ends a taken hold.
   fn up(&mut self) -> bool {
      matches!(mem::take(&mut self.press), Press::Taken)
   }
}

static HELD: Mutex<Hold> = Mutex::new(Hold {
   buttons: Vec::new(),
   press:   Press::Up,
   pointer: [0.0; 2],
   presses: 0,
});
/// Set with the first button in the slot and left on, since a hold outlives
/// its plugin.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Where a `Hitbox` keeps its [`Bounds`].
static HITBOX_BOUNDS: OnceLock<usize> = OnceLock::new();

fn held() -> MutexGuard<'static, Hold> {
   HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Finds Send from [`crate::prepare`], where the hooks it relies on are in.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   let found =
      crate::located::get("composer::send_button", || composer::send_button(ix)).and_then(|send| {
         crate::located::get("scroll::mouse_move", || scroll::mouse_move(ix))
            .map(|moves| (send, moves.hitbox_bounds))
      });
   match found {
      Ok((send, bounds)) => {
         let _ = HITBOX_BOUNDS.set(bounds);
         log::info!("send hold: found Send @ {send:#x}");
      },
      Err(err) => log::warn!("send hold: {err}, plugins get no hold on Send"),
   }
}

/// Whether this build tells a hold on Send from a click.
pub fn ready() -> bool {
   HITBOX_BOUNDS.get().is_some()
      && crate::gpui_shortcuts::ready()
      && crate::composer::buttons::ids_hooked()
      && modal::listens()
}

/// Puts `button` in the slot, behind the ones already there.
pub fn set(button: u64) {
   let mut held = held();
   if held.buttons.contains(&button) {
      return;
   }
   held.buttons.push(button);
   drop(held);
   WATCHING.store(true, Ordering::Release);
   // A Send drawn earlier has no listener yet.
   crate::accessories::invalidate_discord_windows();
}

pub fn remove(button: u64) {
   held().buttons.retain(|known| *known != button);
}

/// Listens to `send`, the div Discord just named Send, once a plugin wants its
/// holds.
pub fn listen(send: &mut RawDiv) {
   static PRESSED: RcFnVtbl = RcFnVtbl::zst(pressed as *const c_void);
   if WATCHING.load(Ordering::Acquire) {
      modal::listen_mouse_down(send, std::ptr::dangling_mut(), &PRESSED);
   }
}

/// A press on Send. Rust ABI like the `Fn::call` slot it fills, see
/// `modal::scrim_press`.
unsafe fn pressed(
   _data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE
         && modal::hovered(hitbox, window)
         && let Some(&at) = HITBOX_BOUNDS.get()
      {
         // SAFETY: the live `&Hitbox` GPUI passes, with its bounds where
         // `sigs` saw Discord's own listeners read them.
         time(unsafe {
            hitbox
               .cast::<u8>()
               .add(at)
               .cast::<Bounds>()
               .read_unaligned()
         });
      }
   });
}

/// Presses the slot's button when this press on Send turns out a hold.
fn time(bounds: Bounds) {
   let Some(number) = held().on_send(bounds) else {
      return;
   };
   let timer = thread::Builder::new()
      .name("sunbird-send-hold".to_owned())
      .spawn(move || {
         thread::sleep(HOLD);
         let taken = held().take(number);
         if let Some(button) = taken {
            phoenix_runtime::wasm_button_pressed(button);
         }
      });
   if let Err(err) = timer {
      log::warn!("send hold: {err}");
   }
}

/// Follows the left button and the pointer ahead of GPUI, and moves the
/// release of a taken hold outside the window.
///
/// # Safety
///
/// `event` is the live `PlatformInput` GPUI's dispatcher was given.
pub unsafe fn input(event: *mut u8) {
   if event.is_null() || !WATCHING.load(Ordering::Acquire) {
      return;
   }
   let layout = POINTER_INPUT;
   // SAFETY: every `PlatformInput` starts with its `u32` tag.
   let tag = unsafe { event.cast::<u32>().read_unaligned() };
   if tag == layout.moved {
      // SAFETY: a mouse move, with its position here.
      let pointer = unsafe {
         event
            .add(layout.move_position)
            .cast::<[f32; 2]>()
            .read_unaligned()
      };
      held().pointer = pointer;
      return;
   }
   // SAFETY: a mouse down or up, with its button byte here.
   if (tag != layout.down && tag != layout.up)
      || unsafe { event.add(layout.button).read() } != layout.left
   {
      return;
   }
   if tag == layout.down {
      // SAFETY: a mouse down, with its position here.
      let pointer = unsafe {
         event
            .add(layout.press_position)
            .cast::<[f32; 2]>()
            .read_unaligned()
      };
      held().down(pointer);
   } else if held().up() {
      // SAFETY: a mouse up this dispatch owns, with its position here.
      unsafe {
         event
            .add(layout.press_position)
            .cast::<[f32; 2]>()
            .write_unaligned(OUTSIDE);
      };
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   const SEND: Bounds = [100.0, 50.0, 32.0, 32.0];
   const ON_SEND: [f32; 2] = [116.0, 66.0];

   fn mounted(buttons: &[u64]) -> Hold {
      Hold {
         buttons: buttons.to_vec(),
         ..Hold::default()
      }
   }

   /// Puts the left button down on Send and returns the press to time.
   fn press(hold: &mut Hold) -> u64 {
      hold.down(ON_SEND);
      hold.on_send(SEND).expect("a press on Send is timed")
   }

   #[test]
   fn a_hold_presses_the_plugin_and_its_release_sends_nothing() {
      let mut hold = mounted(&[7]);
      let first = press(&mut hold);
      assert_eq!(hold.take(first), Some(7));
      assert!(hold.up());

      // The click after it is Discord's again.
      press(&mut hold);
      assert!(!hold.up());
   }

   #[test]
   fn a_click_sends_whenever_its_timer_rings() {
      let mut hold = mounted(&[7]);
      let click = press(&mut hold);
      assert!(!hold.up());
      assert_eq!(hold.take(click), None);

      let second = press(&mut hold);
      assert_eq!(hold.take(click), None, "the first click's timer");
      assert_eq!(hold.take(second), Some(7));
   }

   #[test]
   fn a_taken_hold_sends_nothing_after_its_plugin_unloads() {
      let mut hold = mounted(&[7]);
      let number = press(&mut hold);
      assert_eq!(hold.take(number), Some(7));
      hold.buttons.clear();
      assert!(hold.up());
   }

   #[test]
   fn a_press_no_plugin_takes_is_discords() {
      let mut hold = mounted(&[]);
      hold.down(ON_SEND);
      assert_eq!(hold.on_send(SEND), None);
      assert!(!hold.up());

      // The plugin unloads before the half second is over.
      let mut hold = mounted(&[7]);
      let number = press(&mut hold);
      hold.buttons.clear();
      assert_eq!(hold.take(number), None);
      assert!(!hold.up());
   }

   #[test]
   fn the_button_mounted_first_has_the_hold_until_it_goes() {
      let mut hold = mounted(&[7, 9]);
      let number = press(&mut hold);
      assert_eq!(hold.take(number), Some(7));
      assert!(hold.up());

      hold.buttons.remove(0);
      let number = press(&mut hold);
      assert_eq!(hold.take(number), Some(9));
   }

   #[test]
   fn a_press_dragged_off_send_is_discords() {
      let mut hold = mounted(&[7]);
      let number = press(&mut hold);
      hold.pointer = [ON_SEND[0], SEND[1] - 1.0];
      assert_eq!(hold.take(number), None);
      assert!(!hold.up());
   }

   #[test]
   fn another_mouse_button_on_send_starts_no_hold() {
      let mut hold = mounted(&[7]);
      assert_eq!(hold.on_send(SEND), None);

      // Nor does it restart one the left button is in.
      let number = press(&mut hold);
      assert_eq!(hold.on_send(SEND), None);
      assert_eq!(hold.take(number), Some(7));
   }

   #[test]
   fn a_release_that_never_came_swallows_no_later_click() {
      let mut hold = mounted(&[7]);
      let number = press(&mut hold);
      assert_eq!(hold.take(number), Some(7));
      hold.down([0.0, 0.0]);
      assert!(!hold.up());
   }

   /// A `PlatformInput` holding `position` at `at`, by `button`.
   fn event(tag: u32, at: usize, position: [f32; 2], button: u8) -> [u8; 0x40] {
      let mut event = [0; 0x40];
      event[..4].copy_from_slice(&tag.to_ne_bytes());
      event[POINTER_INPUT.button] = button;
      for (part, value) in position.into_iter().enumerate() {
         event[at + 4 * part..][..4].copy_from_slice(&value.to_ne_bytes());
      }
      event
   }

   /// The one test of the state the input dispatcher shares.
   #[test]
   fn only_the_release_of_a_taken_hold_is_moved() {
      let layout = POINTER_INPUT;
      let pass = |tag: u32, at: usize, position: [f32; 2], button: u8| {
         let mut input = event(tag, at, position, button);
         // SAFETY: laid out as the dispatcher's own events are.
         unsafe { super::input(input.as_mut_ptr()) };
         (input != event(tag, at, position, button)).then_some(input)
      };
      let moved = event(layout.up, layout.press_position, OUTSIDE, layout.left);
      let (down, up, at) = (layout.down, layout.up, layout.press_position);

      WATCHING.store(true, Ordering::Release);
      held().buttons.push(7);
      assert_eq!(pass(down, at, ON_SEND, layout.left), None);
      let number = held().on_send(SEND).expect("the left button is down");
      let drift = [ON_SEND[0] + 5.0, ON_SEND[1]];
      assert_eq!(pass(layout.moved, layout.move_position, drift, 0), None);
      assert_eq!(held().pointer, drift);
      assert_eq!(held().take(number), Some(7));
      assert_eq!(pass(up, at, drift, layout.middle), None);
      assert_eq!(pass(up, at, drift, layout.left), Some(moved));
      assert_eq!(pass(up, at, drift, layout.left), None);
   }
}

//! Uploading with one click on the message box's + button, for the
//! `upload-click` tweak.
//!
//! A left press on the button gets Discord's own action for its upload
//! shortcut and goes no further. A right press turns into the left one that
//! opens the button's menu. The element layout hook adds the listener.

use std::{
   ffi::c_void,
   ptr,
   sync::atomic::{
      AtomicBool,
      Ordering,
   },
};

use crate::{
   double_click::{
      BUTTON as PRESSED,
      LEFT,
      RIGHT,
   },
   gpui::RcFnVtbl,
   modal,
};

/// Discord's IDs for the button and the box it is in.
pub const BUTTON: &[u8] = b"attach";
pub const BOX: &[u8] = b"composer-scroller";
const UPLOAD: &str = "nav::UploadFile";

static ON: AtomicBool = AtomicBool::new(false);
static PRESS: RcFnVtbl = RcFnVtbl::zst(press as *const c_void);

pub fn ready() -> bool {
   crate::elements::supported() && modal::listens() && crate::gpui_actions::has(UPLOAD)
}

pub fn wanted() -> bool {
   ON.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   if ON.swap(on, Ordering::AcqRel) != on {
      // A plain redraw keeps the layout of a message box that is already open.
      crate::mana_theme::repaint();
   }
}

/// Listens for presses on the button.
///
/// # Safety
/// `interactivity` is that of the live `Div` being laid out.
pub unsafe fn listen(interactivity: *mut u8) {
   // SAFETY: the caller's live interactivity and a zero-sized listener.
   unsafe { modal::listen_mouse_down_at(interactivity, ptr::dangling_mut(), &PRESS) };
}

/// `(self, &MouseDownEvent, phase, &Hitbox, &mut Window, &mut App)`. The
/// capture phase comes before the button's own listeners.
unsafe fn press(
   _data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *mut c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_CAPTURE
         || event.is_null()
         || !wanted()
         || !modal::hovered(hitbox, window)
      {
         return;
      }
      // SAFETY: GPUI passes the live `MouseDownEvent`, and hands the same one
      // to every listener in turn.
      let button = unsafe { event.add(PRESSED) };
      // SAFETY: as above.
      match unsafe { button.read() } {
         // SAFETY: the listener's live window and app.
         LEFT if unsafe { crate::gpui_actions::dispatch_in(UPLOAD, window, app.cast()) } => {
            // SAFETY: as above.
            unsafe { modal::stop_propagation(app) };
         },
         // SAFETY: as above.
         RIGHT => unsafe { button.write(LEFT) },
         _ => {},
      }
   });
}

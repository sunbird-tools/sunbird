//! Messages that arrive without a sound, a desktop notification or a taskbar
//! flash, for the `silence-alert-<message>` tweak
//! ([`phoenix_sigs::locate::message_alert`]).
//!
//! The detour answers for a held message what Discord writes for one that
//! doesn't alert, so everything after it, like the unread badge, stays as it
//! is.

use std::{
   collections::HashSet,
   ffi::c_void,
   sync::{
      LazyLock,
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::message_alert::{
   self,
   FLAGS,
};

/// `message_alert(out, client, channel, message, settings, away) -> out`.
type AlertFn =
   unsafe extern "C" fn(*mut u8, *const c_void, u64, u64, *const c_void, usize) -> *mut u8;

static ALERT: OnceLock<AlertFn> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
/// The held messages' ids.
static SILENT: LazyLock<RwLock<HashSet<u64>>> = LazyLock::new(RwLock::default);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let func = match crate::located::get("message_alert::message_alert", || {
      message_alert::message_alert(ix)
   }) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("message alerts: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour has the function's
   // ABI.
   let Some(orig) = (unsafe {
      crate::hook_sret::<AlertFn>(
         image,
         func,
         alert_detour as *const () as usize,
         "message alerts",
      )
   }) else {
      return;
   };
   let _ = ALERT.set(orig);
   READY.store(true, Ordering::Release);
   log::info!("message alerts: hooked @ {func:#x}");
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

/// Lets only the messages in `held` arrive without an alert.
pub fn silence(held: impl IntoIterator<Item = u64>) {
   let mut silent = SILENT.write().unwrap_or_else(PoisonError::into_inner);
   silent.clear();
   silent.extend(held);
}

fn silent(message: u64) -> bool {
   SILENT
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .contains(&message)
}

unsafe extern "C" fn alert_detour(
   out: *mut u8,
   client: *const c_void,
   channel: u64,
   message: u64,
   settings: *const c_void,
   away: usize,
) -> *mut u8 {
   // Either id, since a private channel's is never a message's.
   if !out.is_null() && (silent(message) || silent(channel)) {
      // SAFETY: the caller's return slot, written as Discord does for a
      // message that doesn't alert.
      unsafe {
         out.cast::<u64>().write_unaligned(0);
         out.add(FLAGS).cast::<u32>().write_unaligned(0);
      }
      return out;
   }
   // SAFETY: forwards Discord's own arguments.
   unsafe { ALERT.wait()(out, client, channel, message, settings, away) }
}

#[cfg(test)]
mod tests {
   use std::ptr;

   use super::{
      FLAGS,
      alert_detour,
      silence,
      silent,
   };

   #[test]
   fn answers_a_held_message_with_no_alert() {
      silence([7, 9]);
      let mut out = [0xAA_u8; 24];

      // SAFETY: a held message never reaches Discord's function.
      let back = unsafe { alert_detour(out.as_mut_ptr(), ptr::null(), 1, 9, ptr::null(), 0) };

      assert_eq!(back, out.as_mut_ptr());
      assert_eq!(out[..8], [0; 8]);
      assert_eq!(out[FLAGS..FLAGS + 4], [0; 4]);
      assert!(silent(7));
      silence([7]);
      assert!(!silent(9));
   }
}

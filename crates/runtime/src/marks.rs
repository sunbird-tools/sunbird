//! Keeps a message only this device has from marking its channel, and off the
//! disk.
//!
//! `MESSAGE_CREATE`'s handler makes any message its channel's last one, and one
//! of your own the last you read there. The client saves both and names them to
//! Discord later: as it connects, for a forum's unread posts, and when it marks
//! a server read.
//!
//! It saves the messages of a channel too, as they come and all it holds each
//! time it has loaded older ones.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_sigs::locate::marks::{
   Marks,
   Row,
};

use crate::local::made_up;

type LastFn = unsafe extern "C" fn(*mut c_void, *const c_void);
/// `(state, channel, tag, message)`, the last two an `Option<u64>`.
type ReadFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64);

/// An `Option<Vec<u8>>`, a `None` by its first word alone.
#[repr(C)]
struct Saved([u64; 3]);
/// `(row, message)`, returning `row`.
type RowFn = unsafe extern "C" fn(*mut Saved, *const c_void) -> *mut Saved;
/// The same where the row goes to `x8`, as C has it.
type SlotRowFn = unsafe extern "C" fn(*const c_void) -> Saved;

/// The original, and where a message holds its id.
static LAST: OnceLock<(LastFn, usize)> = OnceLock::new();
static READ: OnceLock<ReadFn> = OnceLock::new();
/// The original, and what was located.
static ROW: OnceLock<(usize, Row)> = OnceLock::new();

/// Hooks what `found` holds through `attach`, which points a function at a
/// detour and returns its trampoline, or logs why it could not.
///
/// # Safety
///
/// `found` is of the running 64-bit client, and `attach` returns code that
/// runs its target's original body.
pub unsafe fn install(found: Marks, attach: impl Fn(usize, usize) -> Option<usize>) {
   if let Some(last) = attach(found.last, last_detour as *const () as usize) {
      // SAFETY: the trampoline runs the located function, which has this ABI.
      let last = unsafe { std::mem::transmute::<usize, LastFn>(last) };
      let _ = LAST.set((last, found.id));
   }
   if let Some(read) = attach(found.read, read_detour as *const () as usize) {
      // SAFETY: as above.
      let _ = READ.set(unsafe { std::mem::transmute::<usize, ReadFn>(read) });
   }
   log::info!(
      "channel marks: hooked last @ {:#x} ({}) and read @ {:#x} ({})",
      found.last,
      LAST.get().is_some(),
      found.read,
      READ.get().is_some()
   );
}

/// Hooks the function `found` holds through `attach`, as [`install`] does, so
/// that no message only this device has is saved.
///
/// # Safety
///
/// As [`install`].
pub unsafe fn install_row(found: Row, attach: impl Fn(usize, usize) -> Option<usize>) {
   let detour = if found.to {
      row_detour as *const () as usize
   } else {
      slot_row_detour as *const () as usize
   };
   if let Some(original) = attach(found.func, detour) {
      let _ = ROW.set((original, found));
   }
   log::info!(
      "saved messages: hooked @ {:#x} ({})",
      found.func,
      ROW.get().is_some()
   );
}

/// Whether a message only this device has leaves its channel as it was, and
/// nothing on the disk.
#[must_use]
pub fn kept() -> bool {
   LAST.get().is_some() && READ.get().is_some() && ROW.get().is_some()
}

/// Whether `message`, which holds its id at `id`, is one only this device has.
///
/// # Safety
///
/// `message` is live, and `id` where the client's code reads its id from.
const unsafe fn only_here(message: *const c_void, id: usize) -> bool {
   // SAFETY: the caller's.
   made_up(unsafe { message.byte_add(id).cast::<u64>().read() })
}

unsafe extern "C" fn last_detour(state: *mut c_void, message: *const c_void) {
   let &(last, id) = LAST.wait();
   // SAFETY: `message` is the caller's live message, and `id` was located.
   if !unsafe { only_here(message, id) } {
      // SAFETY: forwards the function's own arguments.
      unsafe { last(state, message) }
   }
}

unsafe extern "C" fn row_detour(row: *mut Saved, message: *const c_void) -> *mut Saved {
   let &(original, Row { id, none, .. }) = ROW.wait();
   // SAFETY: as in `last_detour`.
   if unsafe { only_here(message, id) } {
      // SAFETY: the caller's place for its answer, which holds none yet.
      unsafe { row.cast::<u64>().write(none) };
      return row;
   }
   // SAFETY: the trampoline runs the located function, which has this ABI, on
   // its own arguments.
   unsafe { std::mem::transmute::<usize, RowFn>(original)(row, message) }
}

unsafe extern "C" fn slot_row_detour(message: *const c_void) -> Saved {
   let &(original, Row { id, none, .. }) = ROW.wait();
   // SAFETY: as in `last_detour`.
   if unsafe { only_here(message, id) } {
      return Saved([none, 0, 0]);
   }
   // SAFETY: as in `row_detour`.
   unsafe { std::mem::transmute::<usize, SlotRowFn>(original)(message) }
}

unsafe extern "C" fn read_detour(state: *mut c_void, channel: u64, tag: u64, message: u64) {
   if !made_up(message) {
      // SAFETY: forwards the function's own arguments.
      unsafe { READ.wait()(state, channel, tag, message) }
   }
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::{
      AtomicU64,
      Ordering,
   };

   use super::*;

   /// The last id each stand-in for the client's own function was called with.
   static LATEST: AtomicU64 = AtomicU64::new(0);
   static ACKED: AtomicU64 = AtomicU64::new(0);

   #[repr(C)]
   struct Message {
      before: u64,
      id:     u64,
   }

   unsafe extern "C" fn last(_state: *mut c_void, message: *const c_void) {
      // SAFETY: the test passes a live `Message`.
      LATEST.store(
         unsafe { (*message.cast::<Message>()).id },
         Ordering::Relaxed,
      );
   }

   unsafe extern "C" fn read(_state: *mut c_void, _channel: u64, _tag: u64, message: u64) {
      ACKED.store(message, Ordering::Relaxed);
   }

   const NONE: u64 = u64::MAX;

   unsafe extern "C" fn row(row: *mut Saved, _message: *const c_void) -> *mut Saved {
      // SAFETY: the test passes a live place.
      unsafe { row.write(Saved([2, 8, 2])) };
      row
   }

   #[test]
   fn nothing_is_saved_of_a_message_shown_here() {
      let found = Row {
         func: row as *const () as usize,
         id:   std::mem::offset_of!(Message, id),
         none: NONE,
         to:   true,
      };
      // SAFETY: the original is the stand-in itself.
      unsafe { install_row(found, |target, _| Some(target)) };

      // As the client saves all it holds of a channel, after older ones came.
      let saved = |held: &[u64]| {
         held
            .iter()
            .copied()
            .filter(|&id| {
               let message = Message { before: 7, id };
               let mut row = Saved([0; 3]);
               // SAFETY: the detour gets what the stand-in takes.
               unsafe { row_detour(&raw mut row, (&raw const message).cast()) };
               row.0[0] != NONE
            })
            .collect::<Vec<_>>()
      };
      let (real, here) = (1_585_254_734_418_149_376, crate::local::next_id(0));
      assert_eq!(saved(&[real, here, real + 1]), [real, real + 1]);

      let message = Message {
         before: 7,
         id:     here,
      };
      // SAFETY: as above.
      let row = unsafe { slot_row_detour((&raw const message).cast()) };
      assert_eq!(row.0[0], NONE);
   }

   #[test]
   fn a_message_shown_here_leaves_its_channel_as_it_was() {
      let found = Marks {
         last: last as *const () as usize,
         id:   std::mem::offset_of!(Message, id),
         read: read as *const () as usize,
      };
      // SAFETY: each original is the stand-in itself.
      unsafe { install(found, |target, _| Some(target)) };

      let mark = |id| {
         let message = Message { before: 7, id };
         // SAFETY: the detours get what the stand-ins take.
         unsafe {
            last_detour(std::ptr::null_mut(), (&raw const message).cast());
            read_detour(std::ptr::null_mut(), 1, 1, id);
         }
         (
            LATEST.load(Ordering::Relaxed),
            ACKED.load(Ordering::Relaxed),
         )
      };
      let real = 1_585_254_734_418_149_376;
      assert_eq!(mark(real), (real, real));
      assert_eq!(mark(crate::local::next_id(0)), (real, real));
      assert_eq!(mark(real + 1), (real + 1, real + 1));
   }
}

//! The go-idle timeout the `idle-timeout-<minutes>` tweak sets, on Windows.
//!
//! Discord's input watcher asks `GetLastInputInfo` every 10 seconds whether
//! there was input since it last looked, and goes idle 10 minutes after the
//! last time there was. The detour reports the last input later than it was:
//! by the held timeout less those 10 minutes, so the watcher still sees input
//! until then, or as just now for 0, so it never stops seeing it.

use std::sync::atomic::{
   AtomicBool,
   AtomicU32,
   Ordering,
};

/// How long Discord waits after the last input before it goes idle.
pub const DISCORD_MINUTES: u16 = 10;
const MINUTE_MS: u32 = 60_000;

/// What the detour takes off the time since the last input, in milliseconds:
/// the held timeout less Discord's own, all of it for a timeout of 0, and
/// nothing while no plugin holds one.
static EXTRA_MS: AtomicU32 = AtomicU32::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)] pub use self::windows::install;

pub fn ready() -> bool {
   HOOKED.load(Ordering::Acquire)
}

/// Goes idle after the longest of `held`, each in minutes and 0 meaning
/// never, or after Discord's own 10 minutes when it is empty.
pub fn set(held: impl IntoIterator<Item = u16>) {
   let longest = held.into_iter().max_by_key(|&minutes| {
      if minutes == 0 {
         u32::MAX
      } else {
         u32::from(minutes)
      }
   });
   EXTRA_MS.store(extra_ms(longest), Ordering::Release);
}

/// [`EXTRA_MS`] for the timeout `minutes`, or none held.
fn extra_ms(minutes: Option<u16>) -> u32 {
   match minutes {
      None => 0,
      Some(0) => u32::MAX,
      Some(minutes) => u32::from(minutes.saturating_sub(DISCORD_MINUTES)) * MINUTE_MS,
   }
}

#[cfg(windows)]
mod windows {
   use std::{
      ffi::{
         OsStr,
         c_void,
      },
      os::windows::ffi::OsStrExt as _,
      ptr::{
         NonNull,
         null_mut,
      },
      sync::atomic::{
         AtomicPtr,
         Ordering,
      },
   };

   use phoenix_hook::Inline;

   use super::{
      EXTRA_MS,
      HOOKED,
   };

   static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

   /// `LASTINPUTINFO`.
   #[repr(C)]
   struct LastInputInfo {
      size: u32,
      time: u32,
   }

   type GetLastInputInfo = unsafe extern "system" fn(info: *mut LastInputInfo) -> i32;

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn GetModuleHandleW(name: *const u16) -> *mut c_void;
      fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
      fn GetTickCount() -> u32;
   }

   /// Hooks `GetLastInputInfo` from [`crate::prepare`], before Discord's
   /// threads run.
   pub fn install() {
      let user32 = OsStr::new("user32.dll")
         .encode_wide()
         .chain([0])
         .collect::<Vec<u16>>();
      // SAFETY: a NUL-terminated name. Discord imports user32, so it is
      // loaded.
      let module = unsafe { GetModuleHandleW(user32.as_ptr()) };
      if module.is_null() {
         log::warn!("idle timeout: user32 is not loaded, Discord keeps its own");
         return;
      }
      // SAFETY: a live module and a NUL-terminated name.
      let target =
         NonNull::new(unsafe { GetProcAddress(module, c"GetLastInputInfo".as_ptr().cast()) });
      let detour = NonNull::new((detour as *const ()).cast_mut().cast());
      let (Some(target), Some(detour)) = (target, detour) else {
         log::warn!("idle timeout: no GetLastInputInfo in user32, Discord keeps its own");
         return;
      };
      // SAFETY: before Discord's threads run; the detour has
      // GetLastInputInfo's signature and reads the original from the slot
      // sunhook fills first.
      match unsafe { Inline::attach_into(target, detour, &ORIGINAL) } {
         Ok(_) => {
            HOOKED.store(true, Ordering::Release);
            log::info!("idle timeout: hooked GetLastInputInfo");
         },
         Err(err) => log::warn!("idle timeout: {err}, Discord keeps its own"),
      }
   }

   /// The time since the last input to report for `idle_ms` of it.
   const fn reported(idle_ms: u32, extra_ms: u32) -> u32 {
      idle_ms.saturating_sub(extra_ms)
   }

   unsafe extern "system" fn detour(info: *mut LastInputInfo) -> i32 {
      // SAFETY: sunhook stores the original before the jump goes in.
      let original = unsafe {
         std::mem::transmute::<*mut c_void, GetLastInputInfo>(ORIGINAL.load(Ordering::Acquire))
      };
      // SAFETY: the caller's argument, as GetLastInputInfo takes it.
      let got = unsafe { original(info) };
      let extra = EXTRA_MS.load(Ordering::Acquire);
      if got != 0 && extra != 0 {
         // SAFETY: GetLastInputInfo succeeded, so `info` is a valid
         // `LASTINPUTINFO`. Both are tick counts, which wrap after 49.7 days.
         unsafe {
            let now = GetTickCount();
            let idle = now.wrapping_sub((*info).time);
            (*info).time = now.wrapping_sub(reported(idle, extra));
         }
      }
      got
   }

   #[cfg(test)]
   mod tests {
      use super::{
         super::{
            MINUTE_MS,
            extra_ms,
         },
         reported,
      };

      #[test]
      fn input_stays_recent_until_the_extra_time_passes() {
         let extra = extra_ms(Some(25));
         assert_eq!(reported(5 * MINUTE_MS, extra), 0);
         assert_eq!(reported(15 * MINUTE_MS, extra), 0);
         assert_eq!(reported(20 * MINUTE_MS, extra), 5 * MINUTE_MS);
         assert_eq!(reported(7 * MINUTE_MS, extra_ms(None)), 7 * MINUTE_MS);
         assert_eq!(reported(7 * MINUTE_MS, extra_ms(Some(10))), 7 * MINUTE_MS);
         assert_eq!(reported(u32::MAX - 1, extra_ms(Some(0))), 0);
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn the_longest_timeout_wins_and_never_beats_all() {
      set([15, 30]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), 20 * MINUTE_MS);
      set([30, 0, 15]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), u32::MAX);
      set([0, u16::MAX]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), u32::MAX);
      set([u16::MAX, 0]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), u32::MAX);
      set([10]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), 0);
      set([]);
      assert_eq!(EXTRA_MS.load(Ordering::Acquire), 0);
   }
}

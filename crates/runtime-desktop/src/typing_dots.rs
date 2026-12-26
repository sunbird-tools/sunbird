//! Still typing dots for the `no-animation-typing-dots` tweak
//! ([`phoenix_sigs::locate::typing_dots`]).
//!
//! Redirects only the typing indicator's call to the check that lets its dots
//! pulse. While enabled the detour answers with the value the locator worked
//! out keeps the dots still on this build, so they draw at full opacity, and
//! every other caller of the check stays as it is. The answer differs by build
//! because one encoding reads the call's `al` directly and the other inverts
//! it with `test eax, eax`, `sete al` before the gate; the locator reports
//! which, so the detour forwards the right constant.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      AtomicU32,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::typing_dots;

/// The check, with every argument register passed through. Its `int` answer
/// comes back in `eax`, wide enough that forwarding it when disabled keeps the
/// gate's `test eax, eax` exact.
type CheckFn = unsafe extern "C" fn(usize, usize, usize, usize) -> u32;

static CHECK: OnceLock<CheckFn> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);
/// What to answer while enabled so the dots stay still on this build.
static STILL: AtomicU32 = AtomicU32::new(0);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found =
      match crate::located::get("typing_dots::typing_dots", || typing_dots::typing_dots(ix)) {
         Ok(found) => found,
         Err(err) => {
            log::warn!("typing dots: {err}");
            return;
         },
      };
   STILL.store(found.still, Ordering::Release);
   let detour = check_detour as *const () as usize;
   // SAFETY: runs before Discord's threads; `detour` passes the check's
   // argument registers through and answers in `eax` as it does.
   let Some(orig) =
      (unsafe { crate::hook_call::<CheckFn>(image, found.call, detour, "typing dots") })
   else {
      return;
   };
   let _ = CHECK.set(orig);
   READY.store(true, Ordering::Release);
   log::info!(
      "typing dots: hooked the animate check @ {:#x} (still answer {})",
      found.call,
      found.still
   );
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

extern "C" fn check_detour(a: usize, b: usize, c: usize, d: usize) -> u32 {
   if ON.load(Ordering::Acquire) {
      return STILL.load(Ordering::Acquire);
   }
   // SAFETY: forwards to the original check with its argument registers.
   unsafe { CHECK.wait()(a, b, c, d) }
}

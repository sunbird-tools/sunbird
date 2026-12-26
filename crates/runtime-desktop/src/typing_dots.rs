//! Hold the native typing indicator in its non-pulsing pose. Forward the
//! original call even while enabled: Mana consumes the element id and
//! manages its own per-window animation state.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;

// Rust ABI on Win64 returns the discriminant in EAX and phase in XMM0.
type Pulse = unsafe fn(*mut u8, *mut u8, *mut u8, *mut u8) -> Option<f32>;

static ORIGINAL: OnceLock<Pulse> = OnceLock::new();
static STILL: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = match crate::located::get("typing_dots::pulse", || {
      phoenix_sigs::locate::typing_dots::pulse(ix)
   }) {
      Ok(site) => site,
      Err(err) => {
         log::warn!("typing dots: {err}");
         return;
      },
   };
   // SAFETY: before render threads start, at the one call where the
   // locator checked the four register arguments and optional phase ABI.
   if let Some(original) =
      unsafe { crate::hook_call::<Pulse>(image, site, pulse as *const () as usize, "typing dots") }
   {
      let _ = ORIGINAL.set(original);
   }
}

pub fn ready() -> bool {
   ORIGINAL.get().is_some()
}

pub fn enable(still: bool) {
   STILL.store(still, Ordering::Release);
}

fn pulse(id: *mut u8, motion: *mut u8, window: *mut u8, app: *mut u8) -> Option<f32> {
   // SAFETY: forward all four arguments once, without inspecting or retaining
   // them.
   let phase = unsafe { ORIGINAL.wait()(id, motion, window, app) };
   if STILL.load(Ordering::Acquire) {
      None
   } else {
      phase
   }
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::AtomicUsize;

   use super::{
      ORIGINAL,
      Ordering,
      enable,
      pulse,
   };

   #[test]
   fn still_pose_keeps_consuming_motion_and_releases_cleanly() {
      static INPUT: [u8; 4] = [1, 2, 3, 4];
      static CALLS: AtomicUsize = AtomicUsize::new(0);
      fn original(id: *mut u8, motion: *mut u8, window: *mut u8, app: *mut u8) -> Option<f32> {
         assert_eq!(
            [id, motion, window, app],
            INPUT.each_ref().map(|b| std::ptr::from_ref(b).cast_mut())
         );
         (CALLS.fetch_add(1, Ordering::Relaxed) < 3).then_some(0.25)
      }
      assert!(ORIGINAL.set(original).is_ok());
      let [id, motion, window, app] = INPUT.each_ref().map(|b| std::ptr::from_ref(b).cast_mut());
      let draw = || pulse(id, motion, window, app);
      assert_eq!(draw(), Some(0.25));
      enable(true);
      assert_eq!(draw(), None);
      enable(false);
      assert_eq!(draw(), Some(0.25));
      assert_eq!(draw(), None);
      assert_eq!(CALLS.load(Ordering::Relaxed), 4);
   }
}

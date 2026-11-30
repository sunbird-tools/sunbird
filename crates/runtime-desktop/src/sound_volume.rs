//! The in-app sound volume `phoenix.ui.setSoundVolume` sets. The sound
//! player's entry goes through a shim that multiplies the volume argument
//! (`xmm3` on Win64) by the lowest volume any plugin holds, then jumps to the
//! player with every other register as Discord passed it. Voice, video and
//! the media engine's sounds keep their level.

#[cfg(all(windows, target_arch = "x86_64"))] use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{
   AtomicBool,
   AtomicU32,
   Ordering,
};

use phoenix_hook::image::Image;

/// The factor as `f32` bits, which the shim reads. 1.0 while no plugin holds
/// one.
static FACTOR: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
#[cfg(all(windows, target_arch = "x86_64"))]
static PLAY: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Hooks the sound player from [`crate::prepare`], before Discord's threads
/// run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   #[cfg(all(windows, target_arch = "x86_64"))]
   match crate::located::get("sounds::play", || phoenix_sigs::locate::sounds::play(ix)) {
      Ok(play) => {
         // SAFETY: runs before Discord's threads, and the shim keeps the
         // player's ABI.
         let hooked = unsafe { crate::hook::<usize>(image, play, shim as *const () as usize, "sounds") };
         if let Some(trampoline) = hooked {
            PLAY.store(trampoline, Ordering::Release);
            HOOKED.store(true, Ordering::Release);
            log::info!("sound volume: hooked @ {play:#x}");
         }
      },
      Err(err) => log::warn!("sound volume: {err}, sounds keep their volume"),
   }
   #[cfg(not(all(windows, target_arch = "x86_64")))]
   {
      let _ = (image, ix);
      log::warn!("sound volume: Windows only for now, sounds keep their volume");
   }
}

/// Whether the player is hooked, so `setSoundVolume` has an effect.
pub fn hooked() -> bool {
   HOOKED.load(Ordering::Acquire)
}

/// Plays sounds at the lowest of `held` (each 0 to 1), or as Discord does
/// when it is empty.
pub fn set(held: impl IntoIterator<Item = f32>) {
   let lowest = held.into_iter().fold(1.0_f32, f32::min).clamp(0.0, 1.0);
   FACTOR.store(lowest.to_bits(), Ordering::Release);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "mulss xmm3, dword ptr [rip + {factor}]",
      "jmp qword ptr [rip + {play}]",
      factor = sym FACTOR,
      play = sym PLAY,
   );
}

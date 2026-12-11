//! The in-app sound volume the `sound-volume-<n>` tweak sets. The sound
//! player's entry goes through a shim that multiplies the volume argument by
//! the lowest volume any plugin holds, then jumps to the player with every
//! other register as Discord passed it. Voice, video and the media engine's
//! sounds keep their level.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
   atomic::{
      AtomicBool,
      AtomicU32,
      AtomicUsize,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::{
   apply_all,
   sounds::SecretRingtone,
};

/// The factor as `f32` bits, which the shim reads. 1.0 while no plugin holds
/// one, which leaves every volume exact.
static FACTOR: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static PLAY: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static RINGTONE: OnceLock<SecretRingtone> = OnceLock::new();
static RINGTONE_STATE: Mutex<(bool, bool)> = Mutex::new((false, false));

/// Hooks the sound player from [`crate::prepare`], before Discord's threads
/// run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("sounds::secret_ringtone", || {
      phoenix_sigs::locate::sounds::secret_ringtone(ix)
   }) {
      Ok(ringtone) => {
         let _ = RINGTONE.set(ringtone);
      },
      Err(err) => log::warn!("secret ringtone: {err}, call ringtone roll stays as shipped"),
   }
   match crate::located::get("sounds::play", || phoenix_sigs::locate::sounds::play(ix)) {
      Ok(play) => {
         // SAFETY: runs before Discord's threads, and the shim keeps the
         // player's ABI.
         let hooked =
            unsafe { crate::hook::<usize>(image, play, shim as *const () as usize, "sounds") };
         if let Some(trampoline) = hooked {
            PLAY.store(trampoline, Ordering::Release);
            HOOKED.store(true, Ordering::Release);
            log::info!("sound volume: hooked @ {play:#x}");
         }
      },
      Err(err) => log::warn!("sound volume: {err}, sounds keep their volume"),
   }
}

pub fn ready() -> bool {
   HOOKED.load(Ordering::Acquire)
}

pub fn ringtone_ready() -> bool {
   RINGTONE.get().is_some()
}

/// Forces Discord's 1-in-1000 secret call ringtone roll on or off, and when
/// `only_snow` is set on x86-64, forces the coin flip to Snow Halation.
pub fn set_ringtone(always: bool, only_snow: bool) {
   let (Some(found), Some(state)) = (RINGTONE.get(), phoenix_runtime::state()) else {
      return;
   };
   let snow = always && only_snow;
   let mut current = RINGTONE_STATE
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
   if current.0 != always {
      // SAFETY: the locator patches one x86 opcode byte or one aligned arm64
      // instruction, so any thread at the roll executes the branch whole.
      match unsafe { apply_all(&state.image, std::slice::from_ref(&found.always), always) } {
         Ok(()) => current.0 = always,
         Err(err) => log::error!("secret ringtone: {err}"),
      }
   }
   if current.1 != snow {
      if let Some(patch) = &found.only_snow {
         // SAFETY: single x86 opcode byte inside one aligned word.
         match unsafe { apply_all(&state.image, std::slice::from_ref(patch), snow) } {
            Ok(()) => current.1 = snow,
            Err(err) => log::error!("secret ringtone snow: {err}"),
         }
      } else {
         current.1 = snow;
      }
   }
}

/// Plays sounds at the lowest of `held`, each a percentage, or as Discord
/// does when it is empty.
pub fn set(held: impl IntoIterator<Item = u8>) {
   let lowest = held
      .into_iter()
      .min()
      .map_or(1.0, |percent| f32::from(percent.min(100)) / 100.0);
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

#[cfg(all(not(windows), target_arch = "x86_64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "mulss xmm0, dword ptr [rip + {factor}]",
      "jmp qword ptr [rip + {play}]",
      factor = sym FACTOR,
      play = sym PLAY,
   );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "adrp x16, {factor}@PAGE",
      "ldr s16, [x16, {factor}@PAGEOFF]",
      "fmul s0, s0, s16",
      "adrp x16, {play}@PAGE",
      "ldr x16, [x16, {play}@PAGEOFF]",
      "br x16",
      factor = sym FACTOR,
      play = sym PLAY,
   );
}

#[cfg(all(any(target_os = "linux", windows), target_arch = "aarch64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "adrp x16, {factor}",
      "ldr s16, [x16, :lo12:{factor}]",
      "fmul s0, s0, s16",
      "adrp x16, {play}",
      "ldr x16, [x16, :lo12:{play}]",
      "br x16",
      factor = sym FACTOR,
      play = sym PLAY,
   );
}

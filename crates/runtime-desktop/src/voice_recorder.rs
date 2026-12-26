//! Hands what Discord's voice message recorder hears to [`voice_message`],
//! which draws it. The thread that writes a recording passes each block to its
//! encoder in calls that [`encode`] stands in for.

use std::{
   slice,
   sync::{
      Once,
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread,
   time::Duration,
};

use phoenix_hook::image::Image;
use phoenix_sigs::{
   index::{
      Index,
      Isa,
   },
   locate::sounds,
};

use crate::elements::voice_message;

/// Names the media engine, a library Discord loads a second after its start.
const ENGINE: &str = "discord_media_core.";
const WAIT: Duration = Duration::from_millis(500);
/// 20 ms of 48 kHz mono. Only the last block of a recording is shorter.
const BLOCK: usize = 960;

type EncodeFn = unsafe extern "C" fn(usize, usize, *const f32, usize, usize, usize) -> usize;

static ENCODE: OnceLock<EncodeFn> = OnceLock::new();
/// Set each time the recorder is painted.
pub static OPEN: AtomicBool = AtomicBool::new(false);

/// Has a thread hook the media engine once it is there.
pub fn tap() {
   static TAPPED: Once = Once::new();
   TAPPED.call_once(|| {
      let thread = thread::Builder::new().name("sunbird-recorder".to_owned());
      let _ = thread.spawn(hook);
   });
}

/// Puts [`encode`] in the calls that encode a recording.
fn hook() {
   let mut wait = WAIT;
   let engine = loop {
      thread::sleep(wait);
      wait *= 2;
      // SAFETY: Discord keeps its media engine loaded, and what is read of it
      // is code and constants.
      let mut images = unsafe { Image::loaded() }.into_iter();
      if let Some(engine) = images.find(|image| image.path.contains(ENGINE)) {
         break engine;
      }
   };
   // A library is listed before the pointers in it are filled in, and `dlopen`
   // waits until another thread's is done.
   #[cfg(target_os = "linux")]
   // SAFETY: opens the program itself.
   unsafe {
      libc::dlopen(std::ptr::null(), libc::RTLD_LAZY);
   }
   let sites = sounds::voice_encodes(&Index::new(&engine, Isa::HOST));
   let Ok(sites) = sites.inspect_err(|err| log::warn!("voice recorder: {err}")) else {
      return;
   };
   // An open recorder is painted many times in this while.
   while {
      thread::sleep(WAIT);
      OPEN.swap(false, Ordering::Relaxed)
   } {}
   let detour = encode as *const () as usize;
   for site in sites {
      // SAFETY: only a recording runs these calls, and the recorder is closed.
      // `encode` takes the encoder's arguments.
      let original = unsafe { crate::hook_call(&engine, site, detour, "voice recorder") };
      if let Some(original) = original {
         let _ = ENCODE.set(original);
      }
   }
}

/// Keeps a copy of a recording's next block to draw, and encodes it.
unsafe extern "C" fn encode(
   out: usize,
   encoder: usize,
   samples: *const f32,
   count: usize,
   packet: usize,
   room: usize,
) -> usize {
   if count == BLOCK && voice_message::wanted() {
      // SAFETY: Discord's own `samples`, `count` of them.
      voice_message::record(unsafe { slice::from_raw_parts(samples, count) });
   }
   // SAFETY: Discord's own arguments.
   unsafe { ENCODE.wait()(out, encoder, samples, count, packet, room) }
}

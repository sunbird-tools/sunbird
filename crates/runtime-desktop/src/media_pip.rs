//! Turns on Discord's own floating player for the `media-pip` tweak, which keeps
//! a chat video or sound playing once it is scrolled away or its channel left
//! ([`phoenix_sigs::locate::media_pip`]).
//!
//! What Discord answers for an account its experiment leaves out is changed, a
//! constant in its data, and the setting that comes with it reads as on.
//! Discord looks at both each time it draws.
//!
//! The player skips media in a forwarded message, which Discord gives no name
//! as the message lists no attachments of its own. Its namer is then handed a
//! message that lists the one playing.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::media_pip::{
   LINK_AT,
   Namer,
};

/// `fn(cx: &App) -> u64`.
type SettingFn = unsafe extern "C" fn(usize) -> u64;
/// `fn(out: &mut Option<Source>, message: &Message, item: &Item)`.
type NamerFn = unsafe extern "C" fn(usize, usize, usize) -> usize;

/// The bit of the packed setting that says it is on.
const ENABLED: u64 = 1 << 40;

static SETTING: OnceLock<SettingFn> = OnceLock::new();
static ANSWER_AT: OnceLock<usize> = OnceLock::new();
static NAMER: OnceLock<(NamerFn, Namer)> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("media_pip::media_pip", || {
      phoenix_sigs::locate::media_pip::media_pip(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("media picture in picture: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the reader's ABI
   // and forwards its argument.
   if let Some(setting) = unsafe {
      crate::hook::<SettingFn>(
         image,
         found.setting,
         setting_detour as *const () as usize,
         "media picture in picture: hook failed",
      )
   } {
      let _ = SETTING.set(setting);
      let _ = ANSWER_AT.set(found.answer);
   }
   // SAFETY: as above.
   if let Some(original) = unsafe {
      crate::hook::<NamerFn>(
         image,
         found.namer.entry,
         namer_detour as *const () as usize,
         "media picture in picture: forwarded media hook failed",
      )
   } {
      let _ = NAMER.set((original, found.namer));
   }
}

pub fn ready() -> bool {
   ANSWER_AT.get().is_some()
}

pub fn enable(on: bool) {
   let Some(&at) = ANSWER_AT.get() else {
      return;
   };
   if ON.swap(on, Ordering::AcqRel) == on {
      return;
   }
   // SAFETY: the located word is aligned and mapped for the process's life,
   // and Discord reads its lowest byte as a bool, which both values are.
   if let Err(err) = unsafe { phoenix_hook::image::swap_words(&[(at, usize::from(on))]) } {
      ON.store(!on, Ordering::Release);
      log::error!("media picture in picture: {err}");
   }
}

unsafe extern "C" fn setting_detour(app: usize) -> u64 {
   // SAFETY: forwards the reader's own argument.
   let setting = unsafe { SETTING.wait()(app) };
   if ON.load(Ordering::Relaxed) {
      setting | ENABLED
   } else {
      setting
   }
}

unsafe extern "C" fn namer_detour(out: usize, message: usize, item: usize) -> usize {
   let &(original, at) = NAMER.wait();
   // SAFETY: Discord reads these bytes of the item before anything else.
   let [forwarded, attached, linked] =
      [at.forwarded, 0, LINK_AT].map(|field| unsafe { ((item + field) as *const u8).read() } != 0);
   if !ON.load(Ordering::Relaxed) || !forwarded || !attached || linked {
      // SAFETY: forwards the namer's own arguments.
      return unsafe { original(out, message, item) };
   }
   // SAFETY: an attached item keeps its id in the word after its tag.
   let id = unsafe { ((item + 8) as *const usize).read() };
   let words = |bytes: usize| vec![0_usize; bytes.div_ceil(8)];
   let mut listed = words(at.stride);
   listed[at.id / 8] = id;
   let mut lister = words(at.attachments + 16);
   lister[at.attachments / 8] = listed.as_ptr() as usize;
   lister[at.attachments / 8 + 1] = 1;
   // Its place stays 0, and it is neither forwarded nor linked.
   let mut plain = words(at.forwarded.max(at.place) + 8);
   plain[0] = 1;
   plain[1] = id;
   // SAFETY: for an attached item the namer reads only the fields set here, and
   // it writes the id as a string of its own to `out`.
   unsafe { original(out, lister.as_ptr() as usize, plain.as_ptr() as usize) }
}

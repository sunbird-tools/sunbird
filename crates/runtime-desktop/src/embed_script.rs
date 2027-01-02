//! Lets plugins add to the script Phoenix runs in its embeds' web views, for
//! the `youtube-embed-ads`, `youtube-embed-unblock` and
//! `spotify-embed-volume-<n>` tweaks.
//!
//! Phoenix plays `YouTube` and Spotify embeds in a `WebView2` on Windows and in CEF on
//! Linux, and both run its own script before each page's ([`phoenix_sigs::locate::embed_script`]). The
//! one call that adds it is pointed here, which passes Discord's script with
//! ours after it while a tweak is held. The builder keeps the `&'static str`,
//! so each combination is leaked once. A change reaches the next embed that
//! opens, except Spotify's volume, which the open ones are told too: the script
//! in each frame listens for it, and Discord's page around the frame is made to
//! post it ([`phoenix_sigs::locate::embed_script::EmbedPage`]).

use std::{
   collections::BTreeMap,
   ffi::c_void,
   mem,
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::embed_script::{
   self,
   EmbedPage,
   EmbedScript,
};

/// `with_initialization_script(out, builder, script, len) -> out`.
type AddFn = unsafe extern "C" fn(usize, usize, *const u8, usize) -> usize;

/// `run(&entity id, script, len, app)`.
type RunFn = unsafe extern "C" fn(*const EntityId, *const u8, usize, *mut c_void);
/// `Any::type_id`, `type_id(out, value) -> out`.
type TypeIdFn = unsafe extern "C" fn(*mut [u8; 16], *const c_void) -> *mut [u8; 16];

/// GPUI's id of an entity, as its map reads it.
#[repr(C)]
#[derive(Clone, Copy)]
struct EntityId {
   generation: u32,
   index:      u32,
}

/// `Any::type_id` in a `dyn Any` vtable, after its drop, size and align.
const TYPE_ID_AT: usize = 0x18;

static FOUND: OnceLock<EmbedScript> = OnceLock::new();
static PAGE: OnceLock<Page> = OnceLock::new();
static ORIG: OnceLock<AddFn> = OnceLock::new();
static HELD: Mutex<Held> = Mutex::new(Held {
   ads:     false,
   unblock: false,
   spotify: None,
});
/// Discord's script with ours after it, by what was held.
static SCRIPTS: Mutex<BTreeMap<Held, &'static str>> = Mutex::new(BTreeMap::new());

/// An open web view's page, with the addresses resolved.
struct Page {
   found:     EmbedPage,
   run:       RunFn,
   view_type: [u8; 16],
}

/// The tweaks held.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Held {
   pub ads:     bool,
   pub unblock: bool,
   /// Spotify's volume, as a percentage.
   pub spotify: Option<u8>,
}

/// Moves an embed `YouTube` refuses to play on other sites, such as a label's
/// music video, to `youtube-nocookie.com`, which plays it.
const UNBLOCK_SCRIPT: &str = r"
(function () {
  if (location.hostname !== 'www.youtube.com') return;
  if (location.pathname.indexOf('/embed/') !== 0) return;
  addEventListener('DOMContentLoaded', function () {
    var vars = window.ytcfg && typeof window.ytcfg.get === 'function' && window.ytcfg.get('PLAYER_VARS');
    var raw = vars && vars.embedded_player_response;
    if (typeof raw !== 'string') return;
    var status;
    try { status = JSON.parse(raw).previewPlayabilityStatus; } catch (_) { return; }
    if (!status) return;
    var denied = status.errorCode === 'PLAYABILITY_ERROR_CODE_EMBEDDER_IDENTITY_DENIED';
    var refused = status.status === 'UNPLAYABLE' && JSON.stringify(status).indexOf('emb_err_woyt') >= 0;
    if (!denied && !refused) return;
    var url = new URL(location.href);
    url.hostname = 'www.youtube-nocookie.com';
    location.replace(url.href);
  });
})();";

/// Plays Spotify's embeds at `VOLUME`, which starts each at full volume and has
/// no control for it. Spotify sets the volume it wants itself, so that is
/// scaled, as is what it plays without an element. The page around the frame
/// posts a new volume as `sunbirdVolume`.
const SPOTIFY_SCRIPT: &str = r"
(function () {
  if (!/(^|\.)(spotify\.com|spotifycdn\.com|scdn\.co)$/.test(location.hostname)) return;
  var volume = VOLUME;
  var media = HTMLMediaElement.prototype;
  var native = Object.getOwnPropertyDescriptor(media, 'volume');
  var wanted = new Map(), routed = new WeakSet(), gains = new Map();
  function apply(el) {
    if (!wanted.has(el)) wanted.set(el, native.get.call(el));
    native.set.call(el, routed.has(el) ? wanted.get(el) : wanted.get(el) * volume);
  }
  Object.defineProperty(media, 'volume', {
    configurable: true,
    enumerable: native.enumerable,
    get: function () { return wanted.has(this) ? wanted.get(this) : native.get.call(this); },
    set: function (value) {
      native.set.call(this, value);
      wanted.set(this, native.get.call(this));
      apply(this);
    }
  });
  var play = media.play;
  media.play = function () {
    apply(this);
    return play.apply(this, arguments);
  };
  addEventListener('play', function (e) { if (e.target instanceof HTMLMediaElement) apply(e.target); }, true);
  if (window.AudioNode && window.AudioContext) {
    var node = AudioNode.prototype, connect = node.connect, disconnect = node.disconnect;
    var output = function (to) {
      if (!(to instanceof AudioDestinationNode) || to.context instanceof OfflineAudioContext) return to;
      var gain = gains.get(to.context);
      if (!gain) {
        gain = to.context.createGain();
        gain.gain.value = volume;
        connect.call(gain, to);
        gains.set(to.context, gain);
      }
      return gain;
    };
    node.connect = function (to) {
      var args = Array.prototype.slice.call(arguments);
      args[0] = output(to);
      connect.apply(this, args);
      return to;
    };
    node.disconnect = function (to) {
      var args = Array.prototype.slice.call(arguments);
      if (args.length) args[0] = output(to);
      return disconnect.apply(this, args);
    };
    var source = AudioContext.prototype.createMediaElementSource;
    AudioContext.prototype.createMediaElementSource = function (el) {
      var made = source.apply(this, arguments);
      routed.add(el);
      apply(el);
      return made;
    };
  }
  function set(value) {
    volume = value;
    wanted.forEach(function (_, el) { apply(el); });
    gains.forEach(function (gain) { gain.gain.value = volume; });
    for (var i = 0; i < frames.length; i++) frames[i].postMessage({sunbirdVolume: volume}, '*');
  }
  addEventListener('message', function (e) {
    var value = e.data && e.data.sunbirdVolume;
    if (e.source === parent && value >= 0 && value <= 1) set(value);
  });
})();";

/// Posts `VOLUME` to the Spotify embed in Discord's page around it.
const SPOTIFY_POST: &str = r"
(function () {
  var f = document.getElementById('p');
  if (!f || f.tagName !== 'IFRAME' || !/^https:\/\/open\.spotify\.com\//.test(f.src)) return;
  f.contentWindow.postMessage({sunbirdVolume: VOLUME}, 'https://open.spotify.com');
})();";

/// `script` with a percentage as the fraction a player takes.
fn at_volume(script: &str, percent: u8) -> String {
   script.replace("VOLUME", &(f32::from(percent.min(100)) / 100.0).to_string())
}

impl Held {
   /// `discord`'s script with what is held after it.
   fn script(self, discord: &str) -> String {
      let mut combined = discord.to_owned();
      if self.ads {
         combined.push_str(phoenix_runtime::YOUTUBE_EMBED_ADS);
      }
      if self.unblock {
         combined.push_str(UNBLOCK_SCRIPT);
      }
      if let Some(percent) = self.spotify {
         combined.push_str(&at_volume(SPOTIFY_SCRIPT, percent));
      }
      combined
   }
}

/// Points the call adding the embed script here. x86-64 only, where the
/// locator reads the script's arguments.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("embed_script::embed_script", || {
      embed_script::embed_script(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("embed script: {err}, YouTube embeds keep Discord's script");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and the locator
   // checked that the call at `site` takes the builder method's four
   // arguments, with the script's pointer and length last.
   let Some(orig) = (unsafe {
      crate::hook_call::<AddFn>(
         image,
         found.site,
         add as *const () as usize,
         "embed script: hook failed",
      )
   }) else {
      return;
   };
   let _ = ORIG.set(orig);
   let _ = FOUND.set(found);
   log::info!("embed script: hooked the call @ {:#x}", found.site);
   install_page(image, ix);
}

fn install_page(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("embed_script::embed_page", || embed_script::embed_page(ix))
   {
      Ok(found) => found,
      Err(err) => {
         log::warn!("embed page: {err}, open Spotify embeds keep their volume");
         return;
      },
   };
   let Some(view_type) = image
      .read(found.view_type, 16)
      .and_then(|bytes| bytes.try_into().ok())
   else {
      return;
   };
   let _ = PAGE.set(Page {
      found,
      // SAFETY: the located function, whose ABI is `RunFn`'s.
      run: unsafe { mem::transmute::<usize, RunFn>(found.run) },
      view_type,
   });
}

/// Whether the call is hooked.
pub fn hooked() -> bool {
   FOUND.get().is_some()
}

/// Which tweaks are held, for the next embed that opens, and Spotify's volume
/// for the open ones.
pub fn set(held: Held) {
   let before = mem::replace(
      &mut *HELD.lock().unwrap_or_else(PoisonError::into_inner),
      held,
   );
   if before.spotify == held.spotify {
      return;
   }
   if let Some(page) = PAGE.get() {
      let script = at_volume(SPOTIFY_POST, held.spotify.unwrap_or(100));
      // Before Discord has drawn anything, no embed is open.
      // SAFETY: `with_app` hands over the live App on GPUI's UI thread.
      crate::redraw::with_app(Box::new(move |app| unsafe { page.run_all(app, &script) }));
   }
}

impl Page {
   /// Runs `script` in the page of every open web view.
   ///
   /// # Safety
   ///
   /// `app` is the live `App`, exclusively borrowed on GPUI's UI thread.
   unsafe fn run_all(&self, app: *mut c_void, script: &str) {
      // SAFETY: forwarded from the caller.
      for view in unsafe { self.views(app) } {
         // SAFETY: `view` is a live web view in this App, and the function
         // copies the script.
         unsafe { (self.run)(&raw const view, script.as_ptr(), script.len(), app) };
      }
   }

   /// # Safety
   ///
   /// As for [`Self::run_all`].
   unsafe fn views(&self, app: *mut c_void) -> Vec<EntityId> {
      let slots = &self.found.entities;
      // SAFETY: the located layout of the App's entity map, whose slots up to
      // its length are initialized.
      let (data, len) = unsafe {
         let map = app.cast::<usize>().byte_add(slots.app_entities);
         (
            map.byte_add(slots.ptr).cast::<*const u8>().read(),
            map.byte_add(slots.len).read(),
         )
      };
      if data.is_null() {
         return Vec::new();
      }
      (0..len)
         .filter_map(|index| {
            // SAFETY: slot `index` is one of the map's, and one that is not
            // vacant holds a `Box<dyn Any>`.
            unsafe {
               let slot = data.add(index * slots.stride);
               if slot.add(slots.vacant).read() & slots.vacant_mask != 0 {
                  return None;
               }
               let [value, vtable] = slot.add(self.found.value).cast::<[usize; 2]>().read();
               if value == 0 || vtable == 0 {
                  return None;
               }
               let type_id = ptr::with_exposed_provenance::<TypeIdFn>(vtable + TYPE_ID_AT).read();
               let mut id = [0; 16];
               type_id(&raw mut id, ptr::with_exposed_provenance(value));
               (id == self.view_type).then_some(EntityId {
                  generation: slot.add(slots.generation).cast::<u32>().read(),
                  index:      u32::try_from(index).ok()?,
               })
            }
         })
         .collect()
   }
}

unsafe extern "C" fn add(out: usize, builder: usize, script: *const u8, len: usize) -> usize {
   let orig = *ORIG.wait();
   let held = *HELD.lock().unwrap_or_else(PoisonError::into_inner);
   let ours = FOUND
      .get()
      .filter(|found| {
         held != Held::default() && script.addr() == found.script && len == found.len
      })
      .and_then(|_| {
         // SAFETY: the located script's text, `len` bytes in the image.
         let discord = unsafe { std::slice::from_raw_parts(script, len) };
         let discord = std::str::from_utf8(discord).ok()?;
         let mut scripts = SCRIPTS.lock().unwrap_or_else(PoisonError::into_inner);
         Some(
            *scripts
               .entry(held)
               .or_insert_with(|| Box::leak(held.script(discord).into_boxed_str())),
         )
      });
   let (script, len) = ours.map_or((script, len), |ours| (ours.as_ptr(), ours.len()));
   // SAFETY: Discord's own arguments, or ours in place of its script, which
   // is leaked, so the builder can borrow it for good.
   unsafe { orig(out, builder, script, len) }
}

#[cfg(test)]
mod tests {
   use super::{
      Held,
      SPOTIFY_POST,
      at_volume,
   };

   #[test]
   fn posts_the_volume_as_a_fraction() {
      let script = at_volume(SPOTIFY_POST, 40);
      assert!(script.contains("{sunbirdVolume: 0.4}"));
      assert!(!script.contains("VOLUME"));
   }

   #[test]
   fn adds_only_what_is_held() {
      let spotify = Held {
         spotify: Some(5),
         ..Held::default()
      };
      let script = spotify.script("discord();");
      assert!(script.starts_with("discord();"));
      assert!(script.contains("var volume = 0.05;"));
      assert!(!script.contains("youtube"));

      let ads = Held {
         ads: true,
         ..Held::default()
      };
      assert!(!ads.script("").contains("spotify"));
   }
}

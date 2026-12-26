//! Links Discord hands to Windows, for the `links-in-*` tweaks.
//!
//! GPUI opens every link by calling `ShellExecuteW` from a background task, so
//! the import slot Discord calls it through is pointed at [`win::open`]. A link
//! a held tweak knows goes to its app as that app's own link, when Windows has
//! an app for it. Everything else, and anything that fails, goes on as Discord
//! asked. Sunbird has an import of its own and is never sent here.

#![cfg_attr(not(windows), allow(dead_code))]

use phoenix_runtime::LinkApp;

/// What `url` is in the apps `on` holds, best first, or nothing where it stays
/// a web link.
#[must_use]
pub fn in_app(url: &str, on: impl Fn(LinkApp) -> bool) -> Vec<String> {
   let Some((host, path)) = parts(url) else {
      return Vec::new();
   };
   let bare = path.split(['?', '#']).next().unwrap_or_default();
   let steps = bare.split('/').filter(|step| !step.is_empty()).collect::<Vec<_>>();
   match host {
      "open.spotify.com" if on(LinkApp::Spotify) => {
         let steps = match steps.split_first() {
            Some((first, rest)) if first.starts_with("intl-") => rest,
            _ => &steps[..],
         };
         match steps {
            [
               kind @ ("track" | "album" | "artist" | "playlist" | "user" | "episode" | "show"
               | "prerelease"),
               id,
            ] => vec![format!("spotify://{kind}/{id}")],
            _ => Vec::new(),
         }
      },
      // Signing in with Steam, as linking an account to Discord does, only
      // works in the browser that asked.
      "steamcommunity.com" | "store.steampowered.com" | "help.steampowered.com"
         if on(LinkApp::Steam)
            && steps.first().is_some_and(|first| !matches!(*first, "openid" | "login")) =>
      {
         vec![format!("steam://openurl/{url}")]
      },
      "s.team" if on(LinkApp::Steam) && !steps.is_empty() => {
         vec![format!("steam://openurl/{url}")]
      },
      "store.epicgames.com" if on(LinkApp::Epic) && !steps.is_empty() => {
         vec![format!("com.epicgames.launcher://store/{}", steps.join("/"))]
      },
      "tidal.com" | "listen.tidal.com" if on(LinkApp::Tidal) => {
         let steps = steps.strip_prefix(&["browse"]).unwrap_or(&steps);
         match steps {
            [kind @ ("track" | "album" | "artist" | "playlist" | "user" | "video" | "mix"), id, ..] => {
               vec![format!("tidal://{kind}/{id}")]
            },
            _ => Vec::new(),
         }
      },
      "music.apple.com" | "geo.music.apple.com" if on(LinkApp::AppleMusic) => {
         let known = steps.iter().any(|step| {
            matches!(*step, "album" | "artist" | "playlist" | "song" | "curator")
         });
         if known {
            // The query names the song of an album.
            vec![format!("itunes://music.apple.com{path}"), format!("music://music.apple.com{path}")]
         } else {
            Vec::new()
         }
      },
      _ => Vec::new(),
   }
}

/// The host and path of an `https` URL without a user or port.
fn parts(url: &str) -> Option<(&str, &str)> {
   let rest = url.strip_prefix("https://")?;
   let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
   let (host, path) = rest.split_at(end);
   (!url.contains(|c: char| c.is_whitespace() || c.is_control() || c == '"')).then_some((host, path))
}

#[cfg(windows)]
pub use win::{
   ready,
   set,
};

#[cfg(not(windows))]
pub const fn ready() -> bool {
   false
}

#[cfg(not(windows))]
pub fn set(_apps: impl Iterator<Item = LinkApp>) {}

#[cfg(windows)]
mod win {
   use std::{
      ffi::c_void,
      os::windows::ffi::OsStrExt as _,
      ptr,
      sync::{
         OnceLock,
         atomic::{
            AtomicU8,
            Ordering,
         },
      },
   };

   use phoenix_runtime::{
      LinkApp,
      fetch::{
         self,
         Request,
      },
   };

   use super::{
      in_app,
      parts,
   };

   type ShellExecuteFn = unsafe extern "system" fn(
      *mut c_void,
      *const u16,
      *const u16,
      *const u16,
      *const u16,
      i32,
   ) -> isize;
   /// `ShellExecuteW` answers anything above 32 for a success.
   const OPENED: isize = 33;
   /// `RRF_RT_ANY`.
   const ANY: u32 = 0xFFFF;
   /// `HKEY_CLASSES_ROOT`, which Windows sign-extends.
   const CLASSES: isize = 0x8000_0000_u32.cast_signed() as isize;
   /// Longer than any link Discord opens.
   const LONGEST: usize = 8192;

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn GetModuleHandleW(name: *const u16) -> *mut c_void;
      fn LoadLibraryA(name: *const u8) -> *mut c_void;
      fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   }

   #[link(name = "advapi32")]
   unsafe extern "system" {
      fn RegGetValueW(
         key: isize,
         path: *const u16,
         value: *const u16,
         flags: u32,
         kind: *mut u32,
         data: *mut c_void,
         len: *mut u32,
      ) -> i32;
   }

   static ORIGINAL: OnceLock<Option<ShellExecuteFn>> = OnceLock::new();
   static APPS: AtomicU8 = AtomicU8::new(0);

   const fn bit(app: LinkApp) -> u8 {
      1 << app as u8
   }

   fn on(app: LinkApp) -> bool {
      APPS.load(Ordering::Acquire) & bit(app) != 0
   }

   /// Opens links in `apps`.
   pub fn set(apps: impl Iterator<Item = LinkApp>) {
      APPS.store(apps.fold(0, |all, app| all | bit(app)), Ordering::Release);
   }

   /// Points Discord's import at [`open`], once.
   pub fn ready() -> bool {
      ORIGINAL
         .get_or_init(|| {
            // SAFETY: a system library, which stays loaded, and NUL-terminated
            // names.
            let real = unsafe {
               let shell = LoadLibraryA(c"shell32.dll".as_ptr().cast());
               if shell.is_null() {
                  return None;
               }
               GetProcAddress(shell, c"ShellExecuteW".as_ptr().cast()).cast_const()
            };
            if real.is_null() {
               return None;
            }
            let Some(slot) = import_slot(real as usize) else {
               log::warn!("links: Discord's import of ShellExecuteW was not found");
               return None;
            };
            // SAFETY: the slot is a pointer-aligned word of Discord's import
            // table that held this function, and `open` has its signature. A
            // thread that reads it gets one or the other.
            let swapped = unsafe {
               phoenix_hook::image::swap_words(&[(slot, open as ShellExecuteFn as usize)])
            };
            if let Err(err) = swapped {
               log::warn!("links: {err}");
               return None;
            }
            log::info!("links: hooked Discord's import @ {slot:#x}");
            // SAFETY: the export's own signature.
            Some(unsafe { std::mem::transmute::<*const c_void, ShellExecuteFn>(real) })
         })
         .is_some()
   }

   /// The slot of the running program's import table that holds `real`.
   fn import_slot(real: usize) -> Option<usize> {
      /// Where a PE64 header keeps the import address table's place and size:
      /// the thirteenth directory.
      const TABLE: usize = 24 + 112 + 12 * 8;
      // SAFETY: the program's own headers and import table, mapped for as long
      // as it runs.
      unsafe {
         let base = GetModuleHandleW(ptr::null()).cast::<u8>();
         if base.is_null() {
            return None;
         }
         let read = |at: usize| base.add(at).cast::<u32>().read_unaligned() as usize;
         let headers = read(0x3C);
         let (table, len) = (read(headers + TABLE), read(headers + TABLE + 4));
         (0..len / size_of::<usize>())
            .map(|index| base.addr() + table + index * size_of::<usize>())
            .find(|&slot| ptr::with_exposed_provenance::<usize>(slot).read_unaligned() == real)
      }
   }

   fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
      text.as_ref().encode_wide().chain([0]).collect()
   }

   /// The text at `text`, `None` when it is null, too long or not text.
   ///
   /// # Safety
   ///
   /// `text` is null or a NUL-terminated string.
   unsafe fn read(text: *const u16) -> Option<String> {
      if text.is_null() {
         return None;
      }
      // SAFETY: each word up to the NUL is readable.
      let len = (0..LONGEST).find(|&at| unsafe { text.add(at).read_unaligned() } == 0)?;
      // SAFETY: as above.
      let words = (0..len).map(|at| unsafe { text.add(at).read_unaligned() }).collect::<Vec<_>>();
      String::from_utf16(&words).ok()
   }

   unsafe extern "system" fn open(
      hwnd: *mut c_void,
      operation: *const u16,
      file: *const u16,
      parameters: *const u16,
      directory: *const u16,
      show: i32,
   ) -> isize {
      let Some(&Some(original)) = ORIGINAL.get() else {
         // Swapped in a moment ago on another thread, which sets it next.
         return match *ORIGINAL.wait() {
            // SAFETY: forwards Discord's own arguments.
            Some(original) => unsafe {
               original(hwnd, operation, file, parameters, directory, show)
            },
            None => 0,
         };
      };
      // SAFETY: Discord passes `ShellExecuteW` a NUL-terminated string.
      if let Some(url) = unsafe { read(file) } {
         let handled = std::panic::catch_unwind(|| {
            app_links(&url).iter().any(|link| {
               let link = wide(link);
               // SAFETY: Discord's own arguments with another link, which
               // lives through the call.
               let opened = unsafe {
                  original(hwnd, operation, link.as_ptr(), ptr::null(), ptr::null(), show)
               };
               opened >= OPENED
            })
         });
         if handled.unwrap_or(false) {
            return OPENED;
         }
      }
      // SAFETY: forwards Discord's own arguments.
      unsafe { original(hwnd, operation, file, parameters, directory, show) }
   }

   /// `url` as the links of installed apps.
   fn app_links(url: &str) -> Vec<String> {
      if APPS.load(Ordering::Acquire) == 0 {
         return Vec::new();
      }
      let url = if on(LinkApp::Spotify) { unshortened(url) } else { url.to_owned() };
      in_app(&url, on)
         .into_iter()
         .filter(|link| link.split_once(':').is_some_and(|(scheme, _)| registered(scheme)))
         .collect()
   }

   /// Where a `spotify.link` leads. Runs on the background thread GPUI opens
   /// links from.
   fn unshortened(url: &str) -> String {
      const HOPS: usize = 5;
      let mut at = url.to_owned();
      for _ in 0..HOPS {
         if !matches!(parts(&at), Some(("spotify.link" | "spotify.app.link", _))) {
            return at;
         }
         let answer = fetch::send(&Request {
            url:              at.clone(),
            method:           "GET".to_owned(),
            headers:          Vec::new(),
            body:             None,
            follow_redirects: false,
         });
         let next = answer.ok().and_then(|answer| {
            answer
               .headers
               .into_iter()
               .find(|(name, _)| name.eq_ignore_ascii_case("location"))
               .map(|(_, to)| to)
         });
         match next {
            Some(next) => at = next,
            None => break,
         }
      }
      url.to_owned()
   }

   /// Whether an app takes `scheme` links. Windows would offer its store for
   /// one that no app takes.
   fn registered(scheme: &str) -> bool {
      let (path, value) = (wide(scheme), wide("URL Protocol"));
      // SAFETY: NUL-terminated names, and nothing asked for but whether the
      // value is there.
      unsafe {
         RegGetValueW(
            CLASSES,
            path.as_ptr(),
            value.as_ptr(),
            ANY,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
         ) == 0
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn app(url: &str) -> Vec<String> {
      in_app(url, |_| true)
   }

   #[test]
   fn links_become_their_apps_own() {
      for (url, link) in [
         ("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc", "spotify://track/4uLU6hMCjMI75M1A2tKUQC"),
         ("https://open.spotify.com/intl-de/album/1", "spotify://album/1"),
         ("https://store.steampowered.com/app/620/Portal_2/", "steam://openurl/https://store.steampowered.com/app/620/Portal_2/"),
         ("https://s.team/a/620", "steam://openurl/https://s.team/a/620"),
         ("https://store.epicgames.com/en-US/p/fortnite?lang=en", "com.epicgames.launcher://store/en-US/p/fortnite"),
         ("https://tidal.com/browse/track/77646169", "tidal://track/77646169"),
         ("https://listen.tidal.com/album/1", "tidal://album/1"),
         ("https://music.apple.com/us/album/x/1?i=2", "itunes://music.apple.com/us/album/x/1?i=2"),
      ] {
         assert_eq!(app(url).first().map(String::as_str), Some(link), "{url}");
      }
   }

   #[test]
   fn other_links_stay_in_the_browser() {
      for url in [
         "https://example.com/track/1",
         "http://open.spotify.com/track/1",
         "https://open.spotify.com/",
         "https://accounts.spotify.com/authorize?client_id=1",
         "https://open.spotify.com.example.com/track/1",
         "https://user@open.spotify.com/track/1",
         "https://store.steampowered.com/",
         // Linking a Steam account.
         "https://steamcommunity.com/openid/login?openid.mode=checkid_setup",
         "https://store.steampowered.com/login/",
         "https://store.epicgames.com/",
         "https://store.steampowered.com/app/1 \" --bad",
      ] {
         assert_eq!(app(url), Vec::<String>::new(), "{url}");
      }
   }

   #[test]
   fn an_app_that_is_off_gets_no_link() {
      let url = "https://open.spotify.com/track/1";
      assert!(in_app(url, |app| app != LinkApp::Spotify).is_empty());
   }
}

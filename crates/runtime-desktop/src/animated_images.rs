//! Avatars, icons and other pictures that move all the time for the
//! `animate-images` tweak, where Discord moves them only under the pointer.
//!
//! Some ask whether the pointer has been on them long enough, and are told so.
//! The ones in messages are handed a still picture's address, which is turned
//! into the moving one's while the picture renders
//! ([`phoenix_sigs::locate::animated_images`]). The server list gets a moving
//! icon's address where it asks for a still one's. Discord still stops them all
//! while its window is in the background, and where its performance settings
//! freeze them.

use std::{
   ffi::c_void,
   mem,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   slice,
   str,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::animated_images::ADDRESS_AT;

use crate::gpui::{
   SharedString,
   intern_str,
};

/// `plays(state, delay, played by, window, app)`.
type PlaysFn =
   unsafe extern "C" fn(*const c_void, *const c_void, u8, *mut c_void, *mut c_void) -> bool;
/// `render(out, &picture, bool, ...)`.
type RenderFn =
   unsafe extern "C" fn(usize, *mut u8, usize, usize, usize, usize, usize, usize) -> usize;

/// `icon(out, server, size, scale, moving, app)`, where `out` is an
/// `Option<String>` whose first word is [`NO_ICON`] for none.
type IconFn = unsafe extern "C" fn(*mut usize, usize, f32, f32, bool, usize) -> *mut usize;

/// `picture(picture, kind) -> picture`.
type PictureFn = unsafe extern "C" fn(*mut c_void, u8) -> *mut c_void;
/// `moves(picture, moves) -> picture`.
type MovesFn = unsafe extern "C" fn(*mut c_void, bool) -> *mut c_void;

const NO_ICON: usize = usize::MAX;

static PLAYS: OnceLock<PlaysFn> = OnceLock::new();
static RENDER: OnceLock<RenderFn> = OnceLock::new();
/// Where a picture keeps whether it moves.
static MOVES_AT: OnceLock<usize> = OnceLock::new();
static ICON: OnceLock<IconFn> = OnceLock::new();
static PICTURE: OnceLock<PictureFn> = OnceLock::new();
static MOVES: OnceLock<MovesFn> = OnceLock::new();
/// Whether the server whose icon is being drawn got a moving address.
static ICON_MOVES: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);

const CDN: &str = "https://cdn.discordapp.com/";
const MOVING: &str = "&animated=true";
/// Where avatar decorations and nameplates are, each a `static` and an
/// `animated` file.
const SHOP: &str = "media/v1/collectibles-shop/";

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("animated_images::animated_images", || {
      phoenix_sigs::locate::animated_images::animated_images(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("animated images: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the function's ABI
   // and forwards every argument.
   if let Some(plays) = unsafe {
      crate::hook::<PlaysFn>(
         image,
         found.hover_plays,
         plays_detour as *const () as usize,
         "animated images: hover hook failed",
      )
   } {
      let _ = PLAYS.set(plays);
   }
   let _ = MOVES_AT.set(found.moves_at);
   // SAFETY: as above.
   if let Some(render) = unsafe {
      crate::hook::<RenderFn>(
         image,
         found.render,
         render_detour as *const () as usize,
         "animated images: render hook failed",
      )
   } {
      let _ = RENDER.set(render);
   }
   let icon = match crate::located::get("animated_images::server_icon", || {
      phoenix_sigs::locate::animated_images::server_icon(ix)
   }) {
      Ok(icon) => icon,
      Err(err) => {
         log::warn!("animated server icons: {err}");
         return;
      },
   };
   // SAFETY: the function's ABI is `MovesFn`'s.
   let _ = MOVES.set(unsafe { mem::transmute::<usize, MovesFn>(icon.moves) });
   // SAFETY: as above, for the one call.
   if let Some(picture) = unsafe {
      crate::hook_call::<PictureFn>(
         image,
         icon.picture,
         picture_detour as *const () as usize,
         "animated images: server picture hook failed",
      )
   } {
      let _ = PICTURE.set(picture);
   } else {
      return;
   }
   // SAFETY: as above.
   if let Some(address) = unsafe {
      crate::hook_call::<IconFn>(
         image,
         icon.address,
         icon_detour as *const () as usize,
         "animated images: server icon hook failed",
      )
   } {
      let _ = ICON.set(address);
   }
}

pub fn ready() -> bool {
   PLAYS.get().is_some() && RENDER.get().is_some()
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Relaxed);
}

unsafe extern "C" fn plays_detour(
   state: *const c_void,
   delay: *const c_void,
   by: u8,
   window: *mut c_void,
   app: *mut c_void,
) -> bool {
   if ON.load(Ordering::Relaxed) {
      return true;
   }
   // SAFETY: forwards the function's own arguments.
   unsafe { PLAYS.wait()(state, delay, by, window, app) }
}

unsafe extern "C" fn icon_detour(
   out: *mut usize,
   server: usize,
   size: f32,
   scale: f32,
   moving: bool,
   app: usize,
) -> *mut usize {
   let icon = ICON.wait();
   let mut moves = false;
   if ON.load(Ordering::Relaxed) {
      // SAFETY: the same call Discord makes while the pointer is on the server.
      // It always writes `out`, and none has nothing to drop.
      moves = unsafe {
         icon(out, server, size, scale, true, app);
         out.read() != NO_ICON
      };
   }
   ICON_MOVES.store(moves, Ordering::Relaxed);
   if moves {
      return out;
   }
   // SAFETY: forwards the function's own arguments.
   unsafe { icon(out, server, size, scale, moving, app) }
}

unsafe extern "C" fn picture_detour(picture: *mut c_void, kind: u8) -> *mut c_void {
   // SAFETY: forwards the function's own arguments, and marks the picture the
   // way Discord does while the pointer is on the server.
   unsafe {
      let picture = PICTURE.wait()(picture, kind);
      if ICON_MOVES.load(Ordering::Relaxed) {
         MOVES.wait()(picture, true)
      } else {
         picture
      }
   }
}

unsafe extern "C" fn render_detour(
   out: usize,
   picture: *mut u8,
   a: usize,
   b: usize,
   c: usize,
   d: usize,
   e: usize,
   f: usize,
) -> usize {
   let render = RENDER.wait();
   let moves_at = *MOVES_AT.wait();
   let moving = if ON.load(Ordering::Relaxed) {
      // SAFETY: Discord's own picture, live for the call.
      panic::catch_unwind(AssertUnwindSafe(|| unsafe { moving(picture, moves_at) }))
         .ok()
         .flatten()
   } else {
      None
   };
   let Some(address) = moving else {
      // SAFETY: forwards the render's own arguments.
      return unsafe { render(out, picture, a, b, c, d, e, f) };
   };
   // SAFETY: only the UI thread touches a picture, and its render only reads
   // it. The still address goes back before anything could drop it, and the
   // moving one is static, so a copy the render keeps outlives this.
   unsafe {
      let at = picture.add(ADDRESS_AT).cast::<SharedString>();
      let still = ptr::replace(at, SharedString::from_static(address));
      picture.add(moves_at).write(1);
      let result = render(out, picture, a, b, c, d, e, f);
      picture.add(moves_at).write(0);
      at.write(still);
      result
   }
}

/// The moving address of a still picture that has one.
///
/// # Safety
/// `picture` is a live picture as its render takes one, with whether it moves
/// at `moves_at`.
unsafe fn moving(picture: *const u8, moves_at: usize) -> Option<&'static str> {
   // SAFETY: the located bool and string are within the picture.
   let address = unsafe {
      if picture.add(moves_at).read() != 0 {
         return None;
      }
      let (text, len) = SharedString::text_at(picture.add(ADDRESS_AT))?;
      str::from_utf8(slice::from_raw_parts(text, len)).ok()?
   };
   moving_address(address).map(|address| intern_str(&address))
}

/// Discord names an asset that moves with a hash that starts with `a_`. What
/// its shop sells has both files whether it moves or not.
fn moving_address(still: &str) -> Option<String> {
   let path = still.strip_prefix(CDN)?;
   if let Some(item) = path.strip_prefix(SHOP) {
      let item = item.strip_suffix("/static")?;
      return Some(format!("{CDN}{SHOP}{item}/animated"));
   }
   let (path, query) = path.split_once('?')?;
   let (_, file) = path.rsplit_once('/')?;
   (file.starts_with("a_") && file.ends_with(".webp") && !query.contains("animated="))
      .then(|| format!("{still}{MOVING}"))
}

#[cfg(test)]
mod tests {
   use super::moving_address;

   #[test]
   fn only_moving_assets_get_a_moving_address() {
      let still = "https://cdn.discordapp.com/avatars/1/a_2f.webp?size=80";
      assert_eq!(
         moving_address(still),
         Some(format!("{still}&animated=true"))
      );
      assert_eq!(
         moving_address("https://cdn.discordapp.com/media/v1/collectibles-shop/1/static").as_deref(),
         Some("https://cdn.discordapp.com/media/v1/collectibles-shop/1/animated")
      );
      for other in [
         "https://cdn.discordapp.com/media/v1/collectibles-shop/1/animated",
         "https://cdn.discordapp.com/avatars/1/2f.webp?size=80",
         "https://cdn.discordapp.com/avatars/1/a_2f.webp?size=80&animated=true",
         "https://cdn.discordapp.com/icons/1/a_2f.png?size=80",
         "https://media.discordapp.net/attachments/1/2/a_photo.webp?ex=1",
         "emoji/1f4af.svg",
      ] {
         assert_eq!(moving_address(other), None, "{other}");
      }
   }
}

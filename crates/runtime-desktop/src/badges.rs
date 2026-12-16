//! Native custom image URL unwrapping for Desktop Phoenix.
//!
//! Plugins like `global-badges` inject custom badges into `/users/{id}/profile`
//! (as `icon: "phx_u_<hex>"`, which Desktop Phoenix turns into
//! `{cdn}/badge-icons/phx_u_<hex>.png`) and `/users/{id}/badges` (as
//! `simple_icon_url: "https://cdn.discordapp.com/badge-icons/phx_u_<hex>.png"`).
//! `usrbg` does the same for a profile's `banner`, which Phoenix turns into
//! `{cdn}/banners/{id}/phx_u_<hex>.png`.
//!
//! On Desktop Phoenix, image fetches run through `libdiscord_media::fetch`
//! (building its own `reqwest::RequestBuilder`, separate from
//! `ReqwestTransport::send`). Hooking `libdiscord_media::fetch` and unwrapping
//! `phx_u_<hex>` in the badge and banner paths back to the real `https://` URL
//! makes those images render natively.

use std::{
   collections::HashMap,
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   slice,
   str,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::image::{
   MARKER,
   unwrap_marker,
};
use phoenix_sigs::locate;

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPinnedFuture {
   data:   *mut c_void,
   vtable: *const c_void,
}

/// A `dyn Future` vtable: drop, size, align and poll.
#[repr(C)]
#[derive(Clone, Copy)]
struct FutureVtable {
   drop:  usize,
   size:  usize,
   align: usize,
   /// The inner future's poll slot, whose output type is not this module's.
   poll:  usize,
}

/// The patched vtable and the inner future's own drop.
struct PatchedVtable {
   vtable: &'static FutureVtable,
   drop:   Option<unsafe fn(*mut c_void)>,
}

/// A URL held for the lifetime of the future that borrows it.
struct GuardedUrl {
   url:  Box<str>,
   drop: Option<unsafe fn(*mut c_void)>,
}

static GUARDED_URLS: LazyLock<Mutex<HashMap<usize, GuardedUrl>>> =
   LazyLock::new(|| Mutex::new(HashMap::new()));
/// One patched vtable per future type, not per URL.
static PATCHED_VTABLES: LazyLock<Mutex<HashMap<usize, &'static FutureVtable>>> =
   LazyLock::new(|| Mutex::new(HashMap::new()));

/// Drops the future, then the URL it borrowed.
unsafe fn drop_guarded(data: *mut c_void) {
   let guard = {
      let mut urls = GUARDED_URLS.lock().unwrap_or_else(PoisonError::into_inner);
      urls.remove(&(data as usize))
   };
   let Some(guard) = guard else {
      return;
   };
   if let Some(drop) = guard.drop {
      // SAFETY: `drop` is the inner future's own drop glue.
      unsafe { drop(data) };
   }
   drop(guard.url);
}

/// The vtable to hand back for `original`, with its drop replaced.
unsafe fn patch_vtable(original: *const c_void) -> PatchedVtable {
   // SAFETY: `original` is the vtable of the boxed future
   // `libdiscord_media::fetch` returned.
   let original_vtable = unsafe { &*original.cast::<FutureVtable>() };
   let vtable = {
      let mut vtables = PATCHED_VTABLES
         .lock()
         .unwrap_or_else(PoisonError::into_inner);
      if let Some(&vtable) = vtables.get(&(original as usize)) {
         vtable
      } else {
         let vtable: &'static FutureVtable = Box::leak(Box::new(FutureVtable {
            drop:  drop_guarded as *const () as usize,
            size:  original_vtable.size,
            align: original_vtable.align,
            poll:  original_vtable.poll,
         }));
         vtables.insert(original as usize, vtable);
         vtable
      }
   };
   let drop = (original_vtable.drop != 0).then(|| {
      // SAFETY: a non-zero vtable drop slot is the inner future's drop glue.
      unsafe { std::mem::transmute::<usize, unsafe fn(*mut c_void)>(original_vtable.drop) }
   });
   PatchedVtable { vtable, drop }
}

/// Makes `url` live until the boxed future `inner` is dropped.
///
/// # Safety
///
/// `inner` is a live `Pin<Box<dyn Future>>` that borrows `url`.
unsafe fn hold_url(inner: RawPinnedFuture, url: Box<str>) -> RawPinnedFuture {
   if inner.data.is_null() || inner.vtable.is_null() {
      // No future to tie the URL to, so keep it alive.
      std::mem::forget(url);
      return inner;
   }
   // SAFETY: `inner.vtable` is the boxed future's vtable.
   let patched = unsafe { patch_vtable(inner.vtable) };
   {
      let mut urls = GUARDED_URLS.lock().unwrap_or_else(PoisonError::into_inner);
      urls.insert(inner.data as usize, GuardedUrl {
         url,
         drop: patched.drop,
      });
   }
   RawPinnedFuture {
      data:   inner.data,
      vtable: std::ptr::from_ref(patched.vtable).cast(),
   }
}

/// Rust-ABI signature of `libdiscord_media::fetch`:
/// `fn(this, url_ptr, url_len, max_bytes) -> Pin<Box<dyn Future>>` in
/// `RAX:RDX`. The Linux build takes two more words in `R8`/`R9` (8 and 0 at
/// its one call site) and returns the box in `RAX` alone, and from 2.0.101557
/// a seventh on the stack that the future keeps, so the detour forwards seven
/// words. Where the original takes fewer, the rest are caller stack slots it
/// ignores.
type MediaFetchFn =
   unsafe fn(*const c_void, *const u8, usize, usize, usize, usize, usize) -> RawPinnedFuture;

static ORIG_MEDIA_FETCH: OnceLock<MediaFetchFn> = OnceLock::new();

/// Locates and inline-hooks `libdiscord_media::fetch` during
/// [`crate::prepare`].
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let func = match crate::located::get("locate::media_fetch", || {
      locate::media_fetch(ix).map(|func| func.start)
   }) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("desktop badges: {err}, custom badge icons disabled");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute;
   // `media_fetch_detour` matches `libdiscord_media::fetch`'s exact Rust ABI
   // (`this, url.ptr, url.len, max_bytes -> Pin<Box<dyn Future>>`).
   let trampoline =
      match unsafe { image.hook_entry(func, media_fetch_detour as *const () as usize) } {
         Ok(trampoline) => trampoline,
         Err(err) => {
            log::warn!("desktop badges: media_fetch hook failed: {err}");
            return;
         },
      };
   // SAFETY: `trampoline` replays the 15-byte prologue and jumps to `func +
   // 15`.
   let orig = unsafe { std::mem::transmute::<usize, MediaFetchFn>(trampoline) };
   let _ = ORIG_MEDIA_FETCH.set(orig);
   log::info!("desktop badges: hooked libdiscord_media::fetch @ {func:#x}");
}

unsafe fn media_fetch_detour(
   this: *const c_void,
   url_ptr: *const u8,
   url_len: usize,
   max_bytes: usize,
   extra0: usize,
   extra1: usize,
   extra2: usize,
) -> RawPinnedFuture {
   let orig = ORIG_MEDIA_FETCH
      .get()
      .copied()
      .expect("media_fetch_detour only runs after install");

   let rewritten = if !url_ptr.is_null() && url_len > MARKER.len() && url_len <= 8192 {
      panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: `url_ptr..url_ptr + url_len` is a valid `&str` passed by
         // `libdiscord_media`.
         let bytes = unsafe { slice::from_raw_parts(url_ptr, url_len) };
         let url = str::from_utf8(bytes).ok()?;
         Some(unwrap_marker(url)?.url.into_boxed_str())
      }))
      .ok()
      .flatten()
   } else {
      None
   };

   if let Some(url) = rewritten {
      // SAFETY: `url` stays alive through this call and is then held by the
      // returned future's drop guard.
      let inner = unsafe {
         orig(
            this,
            url.as_ptr(),
            url.len(),
            max_bytes,
            extra0,
            extra1,
            extra2,
         )
      };
      // SAFETY: `inner` is the boxed future and borrows `url`.
      return unsafe { hold_url(inner, url) };
   }
   // SAFETY: forward untouched arguments to original `libdiscord_media::fetch`.
   unsafe { orig(this, url_ptr, url_len, max_bytes, extra0, extra1, extra2) }
}

#[cfg(test)]
mod tests {
   use std::{
      future::Future,
      pin::Pin,
      sync::Arc,
      task::{
         Context,
         Poll,
         Waker,
      },
   };

   use super::*;

   #[expect(
      clippy::transmute_undefined_repr,
      reason = "a boxed trait object is its data and vtable pointers"
   )]
   fn raw<F: Future<Output = usize> + 'static>(future: F) -> RawPinnedFuture {
      let boxed: Box<dyn Future<Output = usize>> = Box::new(future);
      let raw: *mut dyn Future<Output = usize> = Box::into_raw(boxed);
      // SAFETY: a boxed trait object is its data and vtable pointers.
      let (data, vtable) = unsafe {
         std::mem::transmute::<*mut dyn Future<Output = usize>, (*mut c_void, *const c_void)>(raw)
      };
      RawPinnedFuture { data, vtable }
   }

   fn pinned(inner: RawPinnedFuture) -> Pin<Box<dyn Future<Output = usize>>> {
      // SAFETY: `inner` is a boxed future with its own or a patched vtable.
      unsafe {
         Pin::new_unchecked(Box::from_raw(std::mem::transmute::<
            RawPinnedFuture,
            *mut dyn Future<Output = usize>,
         >(inner)))
      }
   }

   struct Borrowed<'a> {
      url: &'a str,
   }

   impl Future for Borrowed<'_> {
      type Output = usize;

      fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
         Poll::Ready(self.url.len())
      }
   }

   struct Holds<'a> {
      url:    &'a str,
      _token: Arc<()>,
   }

   impl Future for Holds<'_> {
      type Output = usize;

      fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
         Poll::Ready(self.url.len())
      }
   }

   #[test]
   fn keeps_the_url_until_the_future_drops() {
      let url = Box::<str>::from("https://example.com/image.png");
      let len = url.len();
      // SAFETY: the guard below owns `url` and the future is dropped before it.
      let borrowed: &'static str = unsafe { &*std::ptr::from_ref::<str>(url.as_ref()) };
      let inner = raw(Borrowed { url: borrowed });
      let key = inner.data as usize;
      // SAFETY: the future borrows `url`.
      let mut future = pinned(unsafe { hold_url(inner, url) });

      let waker = Waker::noop();
      let mut cx = Context::from_waker(waker);
      assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(len));
      assert!(
         GUARDED_URLS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key)
      );
      drop(future);
      assert!(
         !GUARDED_URLS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key)
      );
   }

   #[test]
   fn still_drops_the_wrapped_future() {
      let url = Box::<str>::from("https://example.com/image.png");
      // SAFETY: the guard below owns `url` and the future is dropped before it.
      let borrowed: &'static str = unsafe { &*std::ptr::from_ref::<str>(url.as_ref()) };
      let token = Arc::new(());
      let inner = raw(Holds {
         url:    borrowed,
         _token: Arc::clone(&token),
      });
      let key = inner.data as usize;
      // SAFETY: the future borrows `url`.
      let future = pinned(unsafe { hold_url(inner, url) });

      assert_eq!(Arc::strong_count(&token), 2);
      drop(future);
      assert_eq!(Arc::strong_count(&token), 1);
      assert!(
         !GUARDED_URLS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&key)
      );
   }
}

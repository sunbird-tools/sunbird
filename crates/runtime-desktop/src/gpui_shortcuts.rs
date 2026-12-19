//! Intercepts GPUI's translated key-down events for plugin shortcuts.

use std::{
   cell::Cell,
   ffi::c_void,
   mem,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::gpui::KeyDown;

use crate::shortcuts::{self, Modifiers};

type Dispatch = unsafe fn(*mut c_void, *mut u8, *mut c_void) -> (bool, bool);
type DropEvent = unsafe fn(*mut u8);

static ORIGINAL: OnceLock<Dispatch> = OnceLock::new();
static DROP_EVENT: OnceLock<DropEvent> = OnceLock::new();
static KEY_DOWN: OnceLock<KeyDown> = OnceLock::new();
static WINDOW_SHIFT: OnceLock<usize> = OnceLock::new();
static AFTER: Mutex<&[&[u8; 1]]> = Mutex::new(&[]);

thread_local! {
   static INPUT_WINDOW: Cell<*const c_void> = const { Cell::new(std::ptr::null()) };
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::KEYSTROKE_DISPATCH.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("gpui shortcuts: {err}");
         return;
      },
   };
   let _ = KEY_DOWN.set(found.key_down);
   if let Some(offset) = found.window_shift {
      let _ = WINDOW_SHIFT.set(offset);
   } else if cfg!(all(target_os = "linux", x86_desktop)) {
      log::warn!("gpui shortcuts: Window Shift field unavailable, using native reply mentions");
   }
   // SAFETY: the locator checked the dispatcher and its matching event destructor.
   let _ = DROP_EVENT.set(unsafe { std::mem::transmute::<usize, DropEvent>(found.drop_event) });
   // SAFETY: installed before Discord runs, with its own dispatcher ABI.
   if let Some(original) = unsafe {
      crate::hook::<Dispatch>(
         image,
         found.dispatch,
         detour as *const () as usize,
         "GPUI shortcuts",
      )
   } {
      let _ = ORIGINAL.set(original);
      log::info!("gpui shortcuts: installed translated dispatch");
   }
}

pub fn window_shift(window: *const c_void) -> Option<usize> {
   WINDOW_SHIFT
      .get()
      .copied()
      .filter(|_| !window.is_null() && INPUT_WINDOW.get() == window)
}

fn with_input_window<T>(window: *const c_void, dispatch: impl FnOnce() -> T) -> T {
   struct Guard(*const c_void);
   impl Drop for Guard {
      fn drop(&mut self) {
         INPUT_WINDOW.set(self.0);
      }
   }
   let _guard = Guard(INPUT_WINDOW.replace(window));
   dispatch()
}

pub fn ready() -> bool {
   ORIGINAL.get().is_some()
}

/// Presses Discord's shortcut for `key` (one ASCII character) with Ctrl, or
/// Command on macOS, as if typed into `window`: what its keymap binds to it
/// runs. Returns whether GPUI took the key-down.
///
/// # Safety
///
/// `window` and `app` are the live `&mut Window` and `&mut App` of a GPUI
/// listener running on the UI thread.
pub unsafe fn press(window: *mut c_void, app: *mut c_void, key: &'static [u8; 1]) -> bool {
   /// `Option<String>::None`: a capacity past `isize::MAX`.
   const NONE: usize = 1 << 63;
   let (Some(&original), Some(layout)) = (ORIGINAL.get(), KEY_DOWN.get()) else {
      return false;
   };
   let mut event = [0u8; 0x100];
   let mut put = |at: usize, word: usize| {
      event[at..at + 8].copy_from_slice(&word.to_ne_bytes());
   };
   put(0, layout.tag as usize);
   // Capacity 0: dropping the event frees nothing of ours.
   put(layout.key, 0);
   put(layout.key + 8, key.as_ptr().addr());
   put(layout.key + 16, 1);
   put(layout.key_char, NONE);
   event[if cfg!(target_os = "macos") {
      layout.platform
   } else {
      layout.control
   }] = 1;
   // SAFETY: a key-down laid out as the locator verified, which the
   // dispatcher takes and drops; the caller vouches for `window` and `app`.
   let (_, handled) = unsafe { original(window, event.as_mut_ptr(), app) };
   handled
}

#[cfg_attr(not(windows), expect(clippy::missing_const_for_fn, reason = "Windows checks the live keyboard state"))]
fn alt_gr() -> bool {
   #[cfg(windows)]
   {
      phoenix_ui_desktop::alt_gr_down()
   }
   #[cfg(not(windows))]
   false
}

/// Presses `keys` in turn as [`press`] does once the input GPUI is dispatching
/// now returns. A key-down inside a mouse listener redraws a dirty window while
/// GPUI holds that frame's mouse listeners, and the redraw panics.
pub fn press_after_input(keys: &'static [&'static [u8; 1]]) {
   *AFTER.lock().unwrap_or_else(PoisonError::into_inner) = keys;
}

unsafe fn detour(window: *mut c_void, event: *mut u8, app: *mut c_void) -> (bool, bool) {
   let original = *ORIGINAL.wait();
   let layout = KEY_DOWN.wait();
   let mut copy = false;
   // SAFETY: the locator validated the live PlatformInput tag and key-down fields.
   if !event.is_null() && unsafe { event.cast::<u32>().read_unaligned() } == layout.tag {
      // SAFETY: key-down owns the string and five modifier bytes at these offsets.
      let (ptr, len, control, alt, shift, platform, held) = unsafe {
         (
            event
               .add(layout.key + 8)
               .cast::<*const u8>()
               .read_unaligned(),
            event.add(layout.key + 16).cast::<usize>().read_unaligned(),
            event.add(layout.control).read(),
            event.add(layout.alt).read(),
            event.add(layout.shift).read(),
            event.add(layout.platform).read(),
            event.add(layout.held).read(),
         )
      };
      let (ctrl, extra_modifier) = if cfg!(target_os = "macos") {
         (platform == 1, control != 0)
      } else {
         (control == 1, platform != 0)
      };
      let bare = !ctrl && alt == 0 && shift == 0 && !extra_modifier;
      // SAFETY: the key string owns len live bytes until the event is dropped.
      let enter =
         len == 5 && !ptr.is_null() && unsafe { std::slice::from_raw_parts(ptr, len) } == b"enter";
      // SAFETY: as above.
      copy = ctrl
         && alt == 0
         && shift == 0
         && !extra_modifier
         && len == 1
         && !ptr.is_null()
         && unsafe { ptr.read() } == b'c';
      if bare && enter && crate::modal::submit_on_enter(app) {
         // SAFETY: this call takes ownership of the same input the original would drop.
         unsafe { (DROP_EVENT.wait())(event) };
         return (false, true);
      }
      // SAFETY: the dispatcher's live window.
      if enter
         && (bare || (ctrl && alt == 0 && shift == 0 && !extra_modifier))
         && unsafe { crate::ctrl_enter::swaps(window) }
      {
         let (at, value) = match (bare, cfg!(target_os = "macos")) {
            (true, _) => (layout.shift, 1),
            (false, true) => (layout.platform, 0),
            (false, false) => (layout.control, 0),
         };
         // SAFETY: a modifier byte of the key-down this call owns.
         unsafe { event.add(at).write(value) };
         // SAFETY: forwards the host's live window, owned event, and app.
         return unsafe { original(window, event, app) };
      }
      if (ctrl || alt == 1) && !extra_modifier && !alt_gr()
         && (1..=32).contains(&len) && !ptr.is_null()
      {
         // SAFETY: the key string owns len live bytes until the event is dropped.
         let key = unsafe { std::slice::from_raw_parts(ptr, len) };
         if std::str::from_utf8(key).is_ok_and(|key| {
            shortcuts::take(key, Modifiers {
               ctrl,
               shift: shift == 1,
               alt: alt == 1,
            }, held != 0)
         }) {
            // SAFETY: this call takes ownership of the same input the original would drop.
            unsafe { (DROP_EVENT.wait())(event) };
            return (false, true);
         }
      }
   }
   let mut result = with_input_window(window, || {
      // SAFETY: forwards the live window, event and app unchanged.
      unsafe { original(window, event, app) }
   });
   // SAFETY: this dispatcher's app stays live until it returns.
   if copy && !result.1 && unsafe { crate::selectable::copy(app) } {
      result.1 = true;
   }
   let after = mem::take(&mut *AFTER.lock().unwrap_or_else(PoisonError::into_inner));
   for key in after {
      // SAFETY: this dispatcher's window and app stay live until it returns.
      unsafe { press(window, app, key) };
   }
   result
}

#[cfg(test)]
pub fn with_test_window(window: *const c_void, dispatch: impl FnOnce()) {
   WINDOW_SHIFT.get_or_init(|| 2);
   with_input_window(window, dispatch);
}

#[test]
fn shift_offset_only_applies_to_the_dispatching_window() {
   let windows = [0u8, 0];
   let first = std::ptr::from_ref(&windows[0]).cast();
   let second = std::ptr::from_ref(&windows[1]).cast();
   with_test_window(first, || {
      assert_eq!(window_shift(first), Some(2));
      assert_eq!(window_shift(second), None);
      with_input_window(second, || assert_eq!(window_shift(first), None));
      assert_eq!(window_shift(first), Some(2));
   });
   assert_eq!(window_shift(first), None);
}

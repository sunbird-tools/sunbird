//! Screenshots of Discord's window and input posted into its own message
//! queue, for driving it from the debug shell.
//!
//! The window stays behind whatever is in front, and the user's pointer and
//! keyboard are never touched. Positions are client pixels.

use std::{
   cell::Cell,
   collections::VecDeque,
   ffi::c_void,
   io,
   ptr,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
   },
   thread,
   time::Duration,
};

use super::{
   Point,
   wide,
};
use crate::{
   Key,
   webview::{
      Rect,
      discord_hwnd,
      window_hooked,
   },
};

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;

/// The held keys `press` takes, as bits in the order `VkKeyScanExW` has them.
pub mod modifier {
   pub const SHIFT: u64 = 1;
   pub const CONTROL: u64 = 1 << 1;
   pub const OPTION: u64 = 1 << 2;
   /// Ctrl, which stands for Command in Discord's Windows shortcuts.
   pub const COMMAND: u64 = CONTROL;
   /// Right Alt, which the layout holds with Ctrl for a character.
   pub(super) const ALT_GR: u64 = 1 << 3;
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

/// GDI+'s PNG encoder.
static PNG: Guid = Guid(0x557C_F406, 0x1A04, 0x11D3, [
   0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E,
]);

#[repr(C)]
struct GdiplusStartupInput {
   version:         u32,
   debug_callback:  *const c_void,
   no_thread:       i32,
   no_other_codecs: i32,
}

/// The `IStream` methods a finished PNG is read back with.
#[repr(C)]
struct StreamMethods {
   query_interface: *const c_void,
   add_ref:         *const c_void,
   release:         unsafe extern "system" fn(*mut c_void) -> u32,
   read:            unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32) -> i32,
   write:           *const c_void,
   seek:            unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> i32,
}

#[link(name = "user32")]
unsafe extern "system" {
   fn PostMessageW(hwnd: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
   fn PostThreadMessageW(thread: u32, message: u32, wparam: usize, lparam: isize) -> i32;
   fn RegisterWindowMessageW(name: *const u16) -> u32;
   fn ClientToScreen(hwnd: *mut c_void, point: *mut Point) -> i32;
   fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
   fn GetAsyncKeyState(key: i32) -> i16;
   fn GetForegroundWindow() -> *mut c_void;
   fn GetKeyboardState(state: *mut u8) -> i32;
   fn SetKeyboardState(state: *const u8) -> i32;
   fn GetWindowThreadProcessId(hwnd: *mut c_void, process: *mut u32) -> u32;
   fn GetKeyboardLayout(thread: u32) -> *mut c_void;
   fn MapVirtualKeyExW(code: u32, kind: u32, layout: *mut c_void) -> u32;
   fn VkKeyScanExW(unit: u16, layout: *mut c_void) -> i16;
   fn IsIconic(hwnd: *mut c_void) -> i32;
   fn GetDC(hwnd: *mut c_void) -> *mut c_void;
   fn ReleaseDC(hwnd: *mut c_void, dc: *mut c_void) -> i32;
   fn PrintWindow(hwnd: *mut c_void, dc: *mut c_void, flags: u32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetCurrentThreadId() -> u32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
   fn CreateCompatibleDC(dc: *mut c_void) -> *mut c_void;
   fn CreateCompatibleBitmap(dc: *mut c_void, width: i32, height: i32) -> *mut c_void;
   fn SelectObject(dc: *mut c_void, object: *mut c_void) -> *mut c_void;
   fn DeleteDC(dc: *mut c_void) -> i32;
   fn DeleteObject(object: *mut c_void) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
   fn CreateStreamOnHGlobal(
      memory: *mut c_void,
      free_on_release: i32,
      stream: *mut *mut c_void,
   ) -> i32;
}

#[link(name = "gdiplus")]
unsafe extern "system" {
   fn GdiplusStartup(
      token: *mut usize,
      input: *const GdiplusStartupInput,
      output: *mut c_void,
   ) -> i32;
   fn GdipCreateBitmapFromHBITMAP(
      bitmap: *mut c_void,
      palette: *mut c_void,
      image: *mut *mut c_void,
   ) -> i32;
   fn GdipSaveImageToStream(
      image: *mut c_void,
      stream: *mut c_void,
      encoder: *const Guid,
      parameters: *const c_void,
   ) -> i32;
   fn GdipDisposeImage(image: *mut c_void) -> i32;
}

fn window() -> Option<*mut c_void> {
   let hwnd = discord_hwnd();
   (!hwnd.is_null()).then_some(hwnd)
}

/// The window's client area as a PNG, also while other windows cover it.
#[must_use]
pub fn screenshot() -> Option<Vec<u8>> {
   const PW_CLIENTONLY: u32 = 1;
   const PW_RENDERFULLCONTENT: u32 = 2;

   let hwnd = window()?;
   let mut area = Rect {
      left:   0,
      top:    0,
      right:  0,
      bottom: 0,
   };
   // SAFETY: writes `area` for a live window.
   unsafe { GetClientRect(hwnd, &raw mut area) };
   // SAFETY: asks after a window, gone or not.
   let minimized = unsafe { IsIconic(hwnd) } != 0;
   if minimized || area.right == 0 || area.bottom == 0 {
      return None;
   }
   // SAFETY: GDI calls on a live window, with each object released once and
   // the bitmap out of its DC before it is read.
   unsafe {
      let screen = GetDC(ptr::null_mut());
      let dc = CreateCompatibleDC(screen);
      let bitmap = CreateCompatibleBitmap(screen, area.right, area.bottom);
      ReleaseDC(ptr::null_mut(), screen);
      let before = SelectObject(dc, bitmap);
      let drawn = PrintWindow(hwnd, dc, PW_CLIENTONLY | PW_RENDERFULLCONTENT) != 0;
      SelectObject(dc, before);
      DeleteDC(dc);
      let png = if drawn { encode(bitmap) } else { None };
      DeleteObject(bitmap);
      png
   }
}

/// Starts GDI+ for the life of the process.
fn start_gdiplus() -> bool {
   static STARTED: Mutex<bool> = Mutex::new(false);

   let mut started = STARTED.lock().unwrap_or_else(PoisonError::into_inner);
   if !*started {
      let input = GdiplusStartupInput {
         version:         1,
         debug_callback:  ptr::null(),
         no_thread:       0,
         no_other_codecs: 0,
      };
      let mut token = 0;
      // SAFETY: both pointers are to locals, and output is only needed
      // without GDI+'s own thread.
      let status = unsafe { GdiplusStartup(&raw mut token, &raw const input, ptr::null_mut()) };
      if status != 0 {
         log::warn!("screenshot: GDI+ did not start: {status}");
      }
      *started = status == 0;
   }
   *started
}

/// # Safety
///
/// `bitmap` is a live GDI bitmap that no DC has selected.
unsafe fn encode(bitmap: *mut c_void) -> Option<Vec<u8>> {
   if !start_gdiplus() {
      return None;
   }
   // SAFETY: GDI+ has started and the caller passes a live bitmap; the image
   // and the stream are each released once, the stream after its last use.
   unsafe {
      let mut image = ptr::null_mut();
      if GdipCreateBitmapFromHBITMAP(bitmap, ptr::null_mut(), &raw mut image) != 0 {
         return None;
      }
      let mut stream = ptr::null_mut();
      let png = if CreateStreamOnHGlobal(ptr::null_mut(), 1, &raw mut stream) == 0 {
         let saved = GdipSaveImageToStream(image, stream, &raw const PNG, ptr::null()) == 0;
         let png = if saved { read_stream(stream) } else { None };
         ((**stream.cast::<*const StreamMethods>()).release)(stream);
         png
      } else {
         None
      };
      GdipDisposeImage(image);
      png
   }
}

/// Everything written to `stream`.
///
/// # Safety
///
/// `stream` is a live `IStream`.
unsafe fn read_stream(stream: *mut c_void) -> Option<Vec<u8>> {
   const FROM_START: u32 = 0;
   const FROM_END: u32 = 2;

   // SAFETY: the caller passes a live stream, and it is read into a buffer of
   // the length given.
   unsafe {
      let methods = &**stream.cast::<*const StreamMethods>();
      let mut len = 0u64;
      if (methods.seek)(stream, 0, FROM_END, &raw mut len) != 0
         || (methods.seek)(stream, 0, FROM_START, ptr::null_mut()) != 0
      {
         return None;
      }
      let len = u32::try_from(len).ok()?;
      let mut bytes = vec![0; len as usize];
      let mut read = 0;
      let status = (methods.read)(stream, bytes.as_mut_ptr(), len, &raw mut read);
      (status == 0 && read == len).then_some(bytes)
   }
}

/// Clicks `count` times at `(x, y)`, with the right button if `right`.
#[must_use]
pub fn click(x: f64, y: f64, count: u8, right: bool) -> bool {
   let (down, up, held) = if right {
      (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON)
   } else {
      (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON)
   };
   let at = pack(x, y);
   Sender::new().is_some_and(|mut to| {
      to.hover(at) && (0..count.max(1)).all(|_| to.post(down, held, at) && to.release(up, 0, at))
   })
}

/// Turns the wheel over `(x, y)`, 120 a notch. Positive `dy` scrolls content
/// down, toward older messages.
#[must_use]
pub fn scroll(x: f64, y: f64, dx: i32, dy: i32) -> bool {
   let Some(to) = Sender::new() else {
      return false;
   };
   let mut point = Point {
      x: whole(x),
      y: whole(y),
   };
   // SAFETY: converts `point` in place for a live window.
   unsafe { ClientToScreen(to.hwnd, &raw mut point) };
   let over = pack(point.x.into(), point.y.into());
   to.hover(pack(x, y))
      && [(WM_MOUSEWHEEL, dy), (WM_MOUSEHWHEEL, dx.saturating_neg())]
         .into_iter()
         .filter(|&(_, travel)| travel != 0)
         .all(|(message, travel)| {
            to.post(message, pack(0.0, travel.into()), over)
         })
}

/// Types `text` into whatever has Discord's focus.
#[must_use]
pub fn type_text(text: &str) -> bool {
   Sender::new().is_some_and(|to| text.encode_utf16().all(|unit| to.post(WM_CHAR, unit.into(), 1)))
}

/// Presses and releases `key` with `modifiers` held.
#[must_use]
pub fn press(key: Key, modifiers: u64) -> bool {
   let Some(mut to) = Sender::new() else {
      return false;
   };
   // This thread's own layout can be another one.
   // SAFETY: a lookup for a thread, gone or not.
   let layout = unsafe { GetKeyboardLayout(to.thread) };
   let Some((code, own)) = code(key, layout) else {
      return false;
   };
   let modifiers = modifiers | own;
   // Only the hook can hold them, or let go of what the owner holds, so the
   // key alone could be a different press.
   if !window_hooked() {
      return false;
   }
   // SAFETY: a lookup in a keyboard layout.
   let scan = unsafe { MapVirtualKeyExW(code, 0, layout) } & 0xFF;
   // Without the extended bit, arrows and the keys above them are the number
   // pad's.
   let extended = u32::from(matches!(code, 0x21..=0x28 | 0x2E)) << 24;
   let alt = modifiers & (modifier::OPTION | modifier::CONTROL) == modifier::OPTION;
   let (down, up) = if alt { (WM_SYSKEYDOWN, WM_SYSKEYUP) } else { (WM_KEYDOWN, WM_KEYUP) };
   let bits = 1 | scan << 16 | extended | u32::from(alt) << 29;
   let Ok(held) = usize::try_from(modifiers) else {
      return false;
   };
   let Some(message) = held_message() else {
      return false;
   };
   if !to.hold(message, held) {
      return false;
   }
   let pressed = to.post(down, code as usize, bits as usize)
      && to.release(up, code as usize, (bits | 0xC000_0000) as usize);
   to.let_go(message) && pressed
}

/// The virtual key for `key` and the modifiers its character takes.
fn code(key: Key, layout: *mut c_void) -> Option<(u32, u64)> {
   let named = match key {
      Key::Char(char) => {
         let unit = u16::try_from(u32::from(char)).ok()?;
         // SAFETY: a lookup in a keyboard layout.
         let found = unsafe { VkKeyScanExW(unit, layout) };
         let [code, modifiers] = found.to_le_bytes();
         return (found != -1).then_some((code.into(), typed_with(modifiers.into())));
      },
      Key::Return => 0x0D,
      Key::Tab => 0x09,
      Key::Escape => 0x1B,
      Key::Backspace => 0x08,
      Key::Delete => 0x2E,
      Key::Left => 0x25,
      Key::Right => 0x27,
      Key::Down => 0x28,
      Key::Up => 0x26,
      Key::Home => 0x24,
      Key::End => 0x23,
      Key::PageUp => 0x21,
      Key::PageDown => 0x22,
   };
   Some((named, 0))
}

/// The modifiers a layout asks for, with `AltGr` for its Ctrl+Alt, which would
/// otherwise set off a plugin's Ctrl+Alt shortcut.
const fn typed_with(modifiers: u64) -> u64 {
   const CONTROL_ALT: u64 = modifier::CONTROL | modifier::OPTION;

   let modifiers = modifiers & (modifier::SHIFT | CONTROL_ALT);
   if modifiers & CONTROL_ALT == CONTROL_ALT {
      modifiers & !modifier::OPTION | modifier::ALT_GR
   } else {
      modifiers
   }
}

/// The message that sets which modifiers Discord's window thread sees held,
/// posted so it takes effect in order with the keys around it.
static HELD: OnceLock<u32> = OnceLock::new();

fn held_message() -> Option<u32> {
   if let Some(&message) = HELD.get() {
      return Some(message);
   }
   // SAFETY: the name is NUL-terminated.
   let message = unsafe { RegisterWindowMessageW(wide("Sunbird.HeldKeys").as_ptr()) };
   if message == 0 {
      log::warn!("input: could not register the held keys' message");
      return None;
   }
   Some(*HELD.get_or_init(|| message))
}

/// Set in a `HELD` that starts a press, beside the modifiers it holds. The one
/// without it that ends the press puts back what was held before.
const HOLD: usize = 1 << 8;

/// Shift, Ctrl and Alt and the sides of them, with the modifiers that hold each.
/// Right Ctrl is never held, or `AltGr`'s Ctrl+Alt would count as a shortcut's.
const HELD_KEYS: [(usize, u64); 8] = [
   (0x10, modifier::SHIFT),
   (0xA0, modifier::SHIFT),
   (0x11, modifier::CONTROL),
   (0xA2, modifier::CONTROL),
   (0xA3, 0),
   (0x12, modifier::OPTION | modifier::ALT_GR),
   (0xA4, modifier::OPTION),
   (0xA5, modifier::ALT_GR),
];

thread_local! {
   /// `HELD_KEYS` as the owner had them when the press under way started, each
   /// with what the press set it to.
   static BEFORE: Cell<Option<[(u8, u8); HELD_KEYS.len()]>> = const { Cell::new(None) };
}

/// What a key goes back to after a press that `set` it, given its state `now`
/// and `before` the press. The owner may have pressed or let go of it since: a
/// changed state is theirs to keep. Letting go of a key set to up changes
/// nothing, and neither does pressing one set to down, so those two go by
/// whether the key `is_down`.
fn given_back(before: u8, set: u8, now: u8, is_down: impl FnOnce() -> bool) -> u8 {
   const DOWN: u8 = 0x80;

   if now != set {
      now
   } else if (before | set) & DOWN != 0 && is_down() {
      before | DOWN
   } else {
      before & !DOWN
   }
}

/// Takes `HELD` on the window's thread, from its message hook. Only that
/// thread's keyboard state changes, so no other program sees a key down.
pub(crate) fn take_held(message: u32, modifiers: usize) -> bool {
   if HELD.get() != Some(&message) {
      return false;
   }
   let mut state = [0u8; 256];
   // SAFETY: the call is given the 256 bytes it takes.
   unsafe { GetKeyboardState(state.as_mut_ptr()) };
   if modifiers & HOLD == 0 {
      let Some(before) = BEFORE.take() else {
         return true;
      };
      // A key held in another program isn't down for Discord, which wouldn't see
      // it let go.
      // SAFETY: queries on the calling thread and a window handle, gone or not.
      let in_front = unsafe {
         GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut()) == GetCurrentThreadId()
      };
      for ((key, _), (before, set)) in HELD_KEYS.into_iter().zip(before) {
         let is_down = || {
            in_front
               // SAFETY: reads whether a key is down.
               && i32::try_from(key).is_ok_and(|key| unsafe { GetAsyncKeyState(key) } < 0)
         };
         state[key] = given_back(before, set, state[key], is_down);
      }
   } else {
      BEFORE.set(Some(HELD_KEYS.map(|(key, by)| {
         let set = if modifiers as u64 & by == 0 { 0 } else { 0x80 };
         (std::mem::replace(&mut state[key], set), set)
      })));
   }
   // SAFETY: the call is given the 256 bytes it takes.
   unsafe { SetKeyboardState(state.as_ptr()) };
   true
}

#[derive(Clone, Copy)]
enum Target {
   Window(isize),
   Thread(u32),
}

#[derive(Clone, Copy)]
struct Message {
   to:     Target,
   id:     u32,
   wparam: usize,
   lparam: usize,
}

impl Message {
   fn post(self) -> bool {
      let lparam = self.lparam.cast_signed();
      // SAFETY: posts plain values; a window or thread gone since answers 0.
      let posted = unsafe {
         match self.to {
            Target::Window(hwnd) => PostMessageW(hwnd as *mut c_void, self.id, self.wparam, lparam),
            Target::Thread(thread) => PostThreadMessageW(thread, self.id, self.wparam, lparam),
         }
      };
      posted != 0
   }

   /// Posts it, or finds nothing left that it could reach.
   fn settle(self) -> bool {
      const ERROR_INVALID_WINDOW_HANDLE: i32 = 1400;
      const ERROR_INVALID_THREAD_ID: i32 = 1444;

      self.post()
         || matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(ERROR_INVALID_WINDOW_HANDLE | ERROR_INVALID_THREAD_ID)
         )
   }
}

/// Releases that a full queue refused, oldest first. Nothing else is posted
/// until they are through, or a key or button would stay down.
static OWED: Mutex<VecDeque<Message>> = Mutex::new(VecDeque::new());

fn owed() -> MutexGuard<'static, VecDeque<Message>> {
   OWED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Posts what is owed, as far as there is room, and answers whether that was
/// all of it.
fn settle(owed: &mut VecDeque<Message>) -> bool {
   while owed.front().is_some_and(|message| message.settle()) {
      owed.pop_front();
   }
   owed.is_empty()
}

/// The thread that settles what is owed, waiting between releases.
static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

/// The settling thread, started the first time, or again if it ever ended.
fn worker() -> Result<thread::Thread, io::Error> {
   let mut worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(running) = worker.as_ref().filter(|worker| !worker.is_finished()) {
      return Ok(running.thread().clone());
   }
   let started = thread::Builder::new()
      .name("sunbird-input".to_owned())
      .spawn(work)?;
   let thread = started.thread().clone();
   *worker = Some(started);
   drop(worker);
   Ok(thread)
}

/// Settles whatever is owed when woken, for as long as Discord runs.
fn work() {
   loop {
      let settled = settle(&mut owed());
      if settled {
         thread::park();
      } else {
         thread::sleep(Duration::from_millis(50));
      }
   }
}

/// Posts one request's messages to the window it started with. Only one exists
/// at a time, or two requests mix up their held keys.
struct Sender {
   hwnd:   *mut c_void,
   thread: u32,
   owed:   MutexGuard<'static, VecDeque<Message>>,
   worker: thread::Thread,
}

impl Sender {
   /// `None` without a window, while an earlier release waits for room, or
   /// without the thread that finishes a release: nothing is pressed that
   /// might stay down.
   fn new() -> Option<Self> {
      let worker = worker()
         .inspect_err(|error| log::warn!("input: could not start its thread: {error}"))
         .ok()?;
      let mut owed = owed();
      if !settle(&mut owed) {
         worker.unpark();
         return None;
      }
      let hwnd = window()?;
      // SAFETY: a lookup for a window, which answers 0 once it is gone.
      let thread = unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) };
      (thread != 0).then_some(Self {
         hwnd,
         thread,
         owed,
         worker,
      })
   }

   fn to_window(&self, id: u32, wparam: usize, lparam: usize) -> Message {
      Message {
         to: Target::Window(self.hwnd as isize),
         id,
         wparam,
         lparam,
      }
   }

   /// `HELD` goes to the thread, whose state it changes, so it still arrives
   /// after the window is gone.
   const fn to_thread(&self, id: u32, wparam: usize) -> Message {
      Message {
         to: Target::Thread(self.thread),
         id,
         wparam,
         lparam: 0,
      }
   }

   fn post(&self, id: u32, wparam: usize, lparam: usize) -> bool {
      self.to_window(id, wparam, lparam).post()
   }

   /// Posts the end of a press that was accepted.
   fn release(&mut self, id: u32, wparam: usize, lparam: usize) -> bool {
      let message = self.to_window(id, wparam, lparam);
      self.finish(message)
   }

   fn hold(&self, message: u32, modifiers: usize) -> bool {
      self.to_thread(message, modifiers | HOLD).post()
   }

   fn let_go(&mut self, message: u32) -> bool {
      let message = self.to_thread(message, 0);
      self.finish(message)
   }

   fn finish(&mut self, message: Message) -> bool {
      if self.owed.is_empty() && message.post() {
         return true;
      }
      self.owed.push_back(message);
      self.worker.unpark();
      false
   }

   /// Moves the pointer Discord sees to `at` and gives it a frame to react.
   fn hover(&self, at: usize) -> bool {
      let moved = self.post(WM_MOUSEMOVE, 0, at);
      thread::sleep(Duration::from_millis(20));
      moved
   }
}

#[expect(clippy::cast_possible_truncation, reason = "a cast saturates, off the window")]
const fn whole(value: f64) -> i32 {
   value as i32
}

/// Two signed 16-bit halves in one message parameter.
#[expect(clippy::cast_possible_truncation, reason = "a cast saturates, off the window")]
const fn pack(low: f64, high: f64) -> usize {
   let (low, high) = ((low as i16).cast_unsigned(), (high as i16).cast_unsigned());
   (high as usize) << 16 | low as usize
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn the_settling_thread_stays_for_the_next_release() {
      let first = worker().expect("a thread");
      // A thread ID no thread has: nothing left to reach, so it settles.
      let gone = Message {
         to:     Target::Thread(u32::MAX),
         id:     WM_KEYUP,
         wparam: 0,
         lparam: 0,
      };
      for _ in 0..2 {
         owed().push_back(gone);
         first.unpark();
         let settled = (0..100).any(|_| {
            thread::sleep(Duration::from_millis(10));
            owed().is_empty()
         });
         assert!(settled);
      }
      assert_eq!(worker().expect("a thread").id(), first.id());
   }

   #[test]
   fn packs_negative_and_far_positions() {
      assert_eq!(pack(-1.0, 2.0), 0x0002_FFFF);
      assert_eq!(pack(3.0, 1e9), 0x7FFF_0003);
   }

   #[test]
   fn a_press_gives_back_only_what_it_changed() {
      // Untouched since: as before, and still down only while it is.
      assert_eq!(given_back(0x01, 0x80, 0x80, || false), 0x01);
      assert_eq!(given_back(0x81, 0, 0, || true), 0x81);
      assert_eq!(given_back(0x81, 0, 0, || false), 0x01);
      // Pressed by the owner while the press already held it.
      assert_eq!(given_back(0, 0x80, 0x80, || true), 0x80);
      // Pressed or let go of during the press.
      assert_eq!(given_back(0, 0, 0x81, || true), 0x81);
      assert_eq!(given_back(0x81, 0x80, 0, || false), 0);
   }

   #[test]
   fn a_characters_control_alt_is_alt_gr() {
      use modifier::{ALT_GR, CONTROL, OPTION, SHIFT};

      assert_eq!(typed_with(CONTROL | OPTION | SHIFT), CONTROL | ALT_GR | SHIFT);
      assert_eq!(typed_with(CONTROL), CONTROL);
      assert_eq!(typed_with(OPTION), OPTION);
   }
}

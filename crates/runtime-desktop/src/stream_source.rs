//! Go Live through Discord's own functions
//! ([`phoenix_sigs::locate::stream_source`]): a share starts the way the Go
//! Live window's source tiles start one, and stops the way a stream tile's
//! stop does. The tiles' start takes the window it closes the Go Live window
//! on, so a start waits for the main window's next overlay render, the way
//! [`crate::gpui_actions`] does. It takes its settings from the window's
//! state, which the window's open fills from the account's settings, and
//! saves them back to the account, the stream preview among them. So every
//! start opens the window and starts in the render after, or it does nothing
//! before the window was ever opened and undoes a preview change made since.
//!
//! On Windows x86-64 a shim on the op every share starts through notes what
//! each share captures, and sets the sound of the one a plugin starts.

use std::{
   ffi::c_void,
   mem,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
   time::Duration,
};

use phoenix_runtime::discord::DiscordError;
use phoenix_sigs::locate::stream_source::StreamControls;

/// `go_live::open(window: &mut Window, cx: &mut App)`.
type OpenFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
/// `go_live::start(source: String, window: &mut Window, cx: &mut App)`, which
/// takes the `String` by pointer and owns it.
type StartFn = unsafe extern "C" fn(*mut [usize; 3], *mut c_void, *mut c_void);
/// `stop_stream_tile(key: String, cx: &mut App)`.
type StopFn = unsafe extern "C" fn(*mut [usize; 3], *mut c_void);

static CONTROLS: OnceLock<StreamControls> = OnceLock::new();

/// A start waiting for the main window's next overlay render.
struct Pending {
   id:     u64,
   source: String,
   /// The Go Live window opened for it, a render before its start.
   opened: bool,
   done:   mpsc::Sender<Result<(), DiscordError>>,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// How long a start or stop waits for Discord's UI thread to take it.
const WAIT: Duration = Duration::from_secs(5);
/// How long a start waits on a targeted redraw before redrawing every window.
const NUDGE: Duration = Duration::from_millis(500);

const PREFIXES: [&str; 3] = ["screen-handle:", "window:", "camera:"];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::GO_LIVE_CONTROLS.get(ix) {
      Ok(found) => drop(CONTROLS.set(found)),
      Err(err) => log::warn!("go live controls: {err}"),
   }
}

fn controls() -> Result<StreamControls, DiscordError> {
   CONTROLS.get().copied().ok_or(DiscordError::NotInBuild {
      what: "Go Live's start and stop",
   })
}

/// Starts Go Live on `source`, or switches the running share to it, and
/// returns once Discord's start ran. `sound` overrides the saved Go Live
/// sound for this start.
pub fn share(source: &str, sound: Option<bool>) -> Result<(), DiscordError> {
   controls()?;
   if !PREFIXES.iter().any(|prefix| source.starts_with(prefix)) {
      return Err(DiscordError::UnknownSource {
         id: source.to_owned(),
      });
   }
   if let Some(sound) = sound {
      sound::arm(source, sound)?;
   }
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   let (done, ran) = mpsc::channel();
   lock(&PENDING).push(Pending {
      id,
      source: source.to_owned(),
      opened: false,
      done,
   });
   let asked = crate::redraw::invalidate(&[crate::redraw::Target::Overlays]);
   let started = if asked {
      ran.recv_timeout(NUDGE).ok()
   } else {
      None
   }
   .or_else(|| {
      crate::accessories::invalidate_discord_windows();
      ran.recv_timeout(WAIT).ok()
   });
   if started.is_none() {
      lock(&PENDING).retain(|waiting| waiting.id != id);
      sound::disarm(source);
   }
   started.unwrap_or(Err(DiscordError::NoWindow))
}

/// Runs the starts waiting for the main window.
///
/// # Safety
///
/// `window` and `app` are the main window's live `&mut Window` and `&mut App`
/// in its overlay render, on GPUI's UI thread.
pub unsafe fn deliver(window: *mut c_void, app: *mut c_void) {
   let Some(found) = CONTROLS.get() else { return };
   if window.is_null() || app.is_null() {
      return;
   }
   let waiting = {
      let mut pending = lock(&PENDING);
      if pending.is_empty() {
         return;
      }
      if pending.iter().any(|waiting| !waiting.opened) {
         for waiting in pending.iter_mut() {
            waiting.opened = true;
         }
         drop(pending);
         // SAFETY: the located open, whose signature `OpenFn` spells, with the
         // caller's live Window and App.
         unsafe { mem::transmute::<usize, OpenFn>(found.open)(window, app) };
         crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Overlays]);
         return;
      }
      mem::take(&mut *pending)
   };
   // SAFETY: the located start, whose signature `StartFn` spells.
   let start = unsafe { mem::transmute::<usize, StartFn>(found.start) };
   for Pending { source, done, .. } in waiting {
      let Some(mut owned) = crate::builtins::host_string(&source) else {
         sound::disarm(&source);
         let _ = done.send(Err(DiscordError::NotInBuild {
            what: "Discord's allocator",
         }));
         continue;
      };
      // SAFETY: the caller's live Window and App, and a `String` on Discord's
      // heap, which the start takes over and frees.
      unsafe { start(&raw mut owned, window, app) };
      let _ = done.send(Ok(()));
   }
}

/// Stops stream `key` the way its tile's stop does, on Discord's UI thread.
pub fn stop(key: &str) -> Result<(), DiscordError> {
   let found = controls()?;
   // Discord sends any key to the gateway as a stream delete.
   if !stream_key(key) {
      return Err(DiscordError::UnknownStream {
         key: key.to_owned(),
      });
   }
   let key = key.to_owned();
   // The task claims this to start and a caller giving up claims it to cancel,
   // so exactly one of them wins.
   let claimed = Arc::new(AtomicBool::new(false));
   let (done, ran) = mpsc::channel();
   let started = Arc::clone(&claimed);
   let task = Box::new(move |app: *mut c_void| {
      if started.swap(true, Ordering::AcqRel) {
         return;
      }
      let Some(mut owned) = crate::builtins::host_string(&key) else {
         let _ = done.send(Err(DiscordError::NotInBuild {
            what: "Discord's allocator",
         }));
         return;
      };
      // SAFETY: the located stop, whose signature `StopFn` spells, called
      // with the live App inside an update and a `String` on Discord's heap,
      // which it takes over and frees.
      unsafe {
         let stop = mem::transmute::<usize, StopFn>(found.stop);
         stop(&raw mut owned, app);
      }
      let _ = done.send(Ok(()));
   });
   if !crate::redraw::with_app(task) {
      return Err(DiscordError::NoWindow);
   }
   match ran.recv_timeout(WAIT) {
      Ok(stopped) => stopped,
      Err(_) if claimed.swap(true, Ordering::AcqRel) => {
         ran.recv().unwrap_or(Err(DiscordError::NoWindow))
      },
      Err(_) => Err(DiscordError::NoWindow),
   }
}

fn stream_key(key: &str) -> bool {
   let ids = |ids: &[&str]| {
      ids.iter()
         .all(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
   };
   match key.split(':').collect::<Vec<_>>().as_slice() {
      ["guild", rest @ ..] if rest.len() == 3 => ids(rest),
      ["call", rest @ ..] if rest.len() == 2 => ids(rest),
      _ => false,
   }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub use sound::install as install_sound;
pub use sound::last as last_share;

#[cfg(all(windows, target_arch = "x86_64"))]
mod sound {
   //! The op every share starts through, behind a shim that notes what each
   //! share captures and sets the sound of the share a plugin starts. A
   //! plugin's start reaches the op on Discord's own threads, so the share it
   //! armed is the next one of its source.

   use std::{
      sync::{
         Mutex,
         atomic::{
            AtomicBool,
            AtomicUsize,
            Ordering,
         },
      },
      time::{
         Duration,
         Instant,
      },
   };

   use phoenix_hook::image::Image;
   use phoenix_runtime::{
      Share,
      discord::DiscordError,
   };

   use super::lock;

   static OP: AtomicUsize = AtomicUsize::new(0);
   static HOOKED: AtomicBool = AtomicBool::new(false);
   /// The sound a plugin's start of a source asks for.
   static ARMED: Mutex<Option<Armed>> = Mutex::new(None);
   /// What the share Discord started last captures, from any path.
   static LAST: Mutex<Option<Share>> = Mutex::new(None);

   /// How long an armed sound waits for its start, which reaches the op
   /// within milliseconds.
   const ARMED_FOR: Duration = Duration::from_secs(10);

   struct Armed {
      source: String,
      sound:  bool,
      until:  Instant,
   }

   /// Hooks the op from [`crate::prepare`], before Discord's threads run.
   pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let op = crate::located::get("stream_source::op", || {
         phoenix_sigs::locate::stream_source::op(ix)
      });
      match op {
         Ok(op) => {
            // SAFETY: runs before Discord's threads, and the shim keeps the
            // op's ABI.
            let hooked =
               unsafe { crate::hook::<usize>(image, op, shim as *const () as usize, "go live") };
            if let Some(trampoline) = hooked {
               OP.store(trampoline, Ordering::Release);
               HOOKED.store(true, Ordering::Release);
            }
         },
         Err(err) => log::warn!("stream source: {err}, plugins can't set a share's sound"),
      }
   }

   pub fn arm(source: &str, sound: bool) -> Result<(), DiscordError> {
      if !HOOKED.load(Ordering::Acquire) {
         return Err(DiscordError::NotInBuild {
            what: "Go Live's sound flag",
         });
      }
      *lock(&ARMED) = Some(Armed {
         source: source.to_owned(),
         sound,
         until: Instant::now() + ARMED_FOR,
      });
      Ok(())
   }

   pub fn disarm(source: &str) {
      let mut armed = lock(&ARMED);
      if armed.as_ref().is_some_and(|armed| armed.source == source) {
         *armed = None;
      }
   }

   pub fn last() -> Option<Share> {
      lock(&LAST).clone()
   }

   /// The text of Discord's `String` at `at`.
   ///
   /// # Safety
   ///
   /// `at` is a live `String` of Discord's: capacity, pointer and length words.
   unsafe fn read_string(at: *const u8) -> Option<String> {
      // SAFETY: the caller's `String`, whose words are readable.
      let [capacity, ptr, len] = unsafe { at.cast::<[usize; 3]>().read_unaligned() };
      if ptr == 0 || len > capacity || len > 4096 {
         return None;
      }
      // SAFETY: a `String` owns `len` initialized bytes at `ptr`.
      let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
      std::str::from_utf8(bytes).ok().map(str::to_owned)
   }

   /// Called by the shim with the op's source `String` and its stack
   /// arguments: sets the sound a plugin armed for this source, and notes
   /// what the share captures. A source it can't read forgets the last one,
   /// since this share replaces it either way.
   extern "C" fn take(source: *const u8, stack: *mut u64) {
      // SAFETY: the op's third stack slot holds its sound flag byte (the
      // locator checks it), and the callee owns its argument slots.
      let flag = unsafe { stack.add(2).cast::<u8>() };
      // SAFETY: the op's `String` argument.
      let id = unsafe { read_string(source) };
      let mut armed = lock(&ARMED);
      if let (Some(id), Some(wanted)) = (&id, armed.as_ref())
         && wanted.source == *id
         && Instant::now() < wanted.until
      {
         // SAFETY: the sound flag byte, as above.
         unsafe { flag.write(u8::from(wanted.sound)) };
         *armed = None;
      }
      drop(armed);
      // SAFETY: as above.
      let sound = unsafe { flag.read() } != 0;
      *lock(&LAST) = id.map(|source| Share { source, sound });
   }

   #[unsafe(naked)]
   extern "C" fn shim() {
      // Four pushes and 0x28 keep the call aligned and give `take` its shadow
      // space, so the stack arguments from entry rsp + 0x28 sit at rsp + 0x70.
      core::arch::naked_asm!(
         "push rcx",
         "push rdx",
         "push r8",
         "push r9",
         "sub rsp, 0x28",
         "mov rcx, r8",
         "lea rdx, [rsp + 0x70]",
         "call {take}",
         "add rsp, 0x28",
         "pop r9",
         "pop r8",
         "pop rdx",
         "pop rcx",
         "jmp qword ptr [rip + {op}]",
         take = sym take,
         op = sym OP,
      );
   }
}

/// Without the shim Discord's saved sound applies and nothing notes a share.
#[cfg(not(all(windows, target_arch = "x86_64")))]
mod sound {
   use phoenix_runtime::{
      Share,
      discord::DiscordError,
   };

   pub const fn arm(_source: &str, _sound: bool) -> Result<(), DiscordError> {
      Err(DiscordError::NotInBuild {
         what: "Go Live's sound flag",
      })
   }

   pub const fn disarm(_source: &str) {}

   pub const fn last() -> Option<Share> {
      None
   }
}

#[cfg(windows)] pub use sources::sources;

#[cfg(windows)]
mod sources {
   //! What Go Live can share, from Windows itself: Discord lists displays as
   //! `screen-handle:<HMONITOR>`, cameras as `camera:<device interface
   //! path>` and windows as `window:<HWND>`, all in decimal.

   use std::ffi::c_void;

   use phoenix_runtime::{
      ShareSource,
      ShareSources,
   };

   /// `KSCATEGORY_VIDEO_CAMERA`, the interface class of the cameras Discord
   /// lists.
   const VIDEO_CAMERA: Guid = Guid {
      data1: 0xE532_3777,
      data2: 0xF976,
      data3: 0x4F5B,
      data4: [0x9B, 0x55, 0xB9, 0x46, 0x99, 0xC4, 0x6E, 0x44],
   };
   /// `DEVPKEY_DeviceInterface_FriendlyName`.
   const FRIENDLY_NAME: PropertyKey = PropertyKey {
      fmtid: Guid {
         data1: 0x026E_516E,
         data2: 0xB814,
         data3: 0x414B,
         data4: [0x83, 0xCD, 0x85, 0x6D, 0x6F, 0xEF, 0x48, 0x22],
      },
      pid:   2,
   };
   const DEVICE_INTERFACE_LIST_PRESENT: u32 = 0;
   const CR_SUCCESS: u32 = 0;
   const DEVPROP_TYPE_STRING: u32 = 0x12;

   #[repr(C)]
   struct Guid {
      data1: u32,
      data2: u16,
      data3: u16,
      data4: [u8; 8],
   }

   #[repr(C)]
   struct PropertyKey {
      fmtid: Guid,
      pid:   u32,
   }

   #[link(name = "user32")]
   unsafe extern "system" {
      fn EnumDisplayMonitors(
         dc: isize,
         clip: *const c_void,
         each: unsafe extern "system" fn(isize, isize, *const c_void, isize) -> i32,
         data: isize,
      ) -> i32;
      fn GetForegroundWindow() -> isize;
      fn GetWindowThreadProcessId(window: isize, pid: *mut u32) -> u32;
      fn GetWindowTextW(window: isize, text: *mut u16, len: i32) -> i32;
   }

   #[link(name = "cfgmgr32")]
   unsafe extern "system" {
      fn CM_Get_Device_Interface_List_SizeW(
         len: *mut u32,
         class: *const Guid,
         device: *const u16,
         flags: u32,
      ) -> u32;
      fn CM_Get_Device_Interface_ListW(
         class: *const Guid,
         device: *const u16,
         list: *mut u16,
         len: u32,
         flags: u32,
      ) -> u32;
      fn CM_Get_Device_Interface_PropertyW(
         path: *const u16,
         key: *const PropertyKey,
         kind: *mut u32,
         buffer: *mut u8,
         size: *mut u32,
         flags: u32,
      ) -> u32;
   }

   pub fn sources() -> ShareSources {
      ShareSources {
         screens:      screens(),
         cameras:      cameras(),
         front_window: front_window(),
      }
   }

   fn screens() -> Vec<ShareSource> {
      unsafe extern "system" fn each(
         monitor: isize,
         _: isize,
         _: *const c_void,
         data: isize,
      ) -> i32 {
         // SAFETY: `data` is the `Vec` `screens` passes, alive for the call.
         let found = unsafe { &mut *(data as *mut Vec<isize>) };
         found.push(monitor);
         1
      }
      let mut found = Vec::<isize>::new();
      // SAFETY: the callback only pushes into `found`, which outlives the call.
      unsafe { EnumDisplayMonitors(0, std::ptr::null(), each, (&raw mut found) as isize) };
      found
         .into_iter()
         .enumerate()
         .map(|(at, monitor)| {
            ShareSource {
               id:   format!("screen-handle:{monitor}"),
               name: format!("Screen {}", at + 1),
            }
         })
         .collect()
   }

   fn cameras() -> Vec<ShareSource> {
      let mut len = 0;
      // SAFETY: an out length and a valid class GUID.
      let sized = unsafe {
         CM_Get_Device_Interface_List_SizeW(
            &raw mut len,
            &VIDEO_CAMERA,
            std::ptr::null(),
            DEVICE_INTERFACE_LIST_PRESENT,
         )
      };
      if sized != CR_SUCCESS || len == 0 {
         return Vec::new();
      }
      let mut list = vec![0u16; len as usize];
      // SAFETY: `list` holds the `len` units the size call asked for.
      let listed = unsafe {
         CM_Get_Device_Interface_ListW(
            &VIDEO_CAMERA,
            std::ptr::null(),
            list.as_mut_ptr(),
            len,
            DEVICE_INTERFACE_LIST_PRESENT,
         )
      };
      if listed != CR_SUCCESS {
         return Vec::new();
      }
      list
         .split(|&unit| unit == 0)
         .filter(|path| !path.is_empty())
         .map(|path| {
            let id = String::from_utf16_lossy(path);
            let name = friendly_name(path).unwrap_or_else(|| id.clone());
            ShareSource {
               id: format!("camera:{id}"),
               name,
            }
         })
         .collect()
   }

   fn friendly_name(path: &[u16]) -> Option<String> {
      let path = path.iter().copied().chain([0]).collect::<Vec<_>>();
      let mut buffer = [0u16; 256];
      let mut size = u32::try_from(size_of_val(&buffer)).ok()?;
      let mut kind = 0;
      // SAFETY: a NUL-terminated path and a buffer of `size` bytes.
      let read = unsafe {
         CM_Get_Device_Interface_PropertyW(
            path.as_ptr(),
            &FRIENDLY_NAME,
            &raw mut kind,
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            0,
         )
      };
      if read != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
         return None;
      }
      let units = (size as usize / 2).min(buffer.len());
      let name = &buffer[..units];
      let end = name.iter().position(|&unit| unit == 0).unwrap_or(units);
      Some(String::from_utf16_lossy(&name[..end]))
   }

   fn front_window() -> Option<ShareSource> {
      // SAFETY: no arguments.
      let window = unsafe { GetForegroundWindow() };
      if window == 0 {
         return None;
      }
      let mut pid = 0;
      // SAFETY: a window handle and an out pid.
      unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
      if pid == std::process::id() {
         return None;
      }
      let mut title = [0u16; 256];
      // SAFETY: `title` holds 256 units.
      let len = unsafe { GetWindowTextW(window, title.as_mut_ptr(), 256) };
      let len = usize::try_from(len).unwrap_or(0).min(title.len());
      Some(ShareSource {
         id:   format!("window:{window}"),
         name: String::from_utf16_lossy(&title[..len]),
      })
   }
}

#[cfg(test)]
mod tests {
   #[test]
   fn takes_only_stream_keys() {
      assert!(super::stream_key("guild:1:2:3"));
      assert!(super::stream_key("call:2:3"));
      for key in [
         "guild:1:2:",
         "guild:1:2",
         "call:2:3:4",
         "guild:1:2:x",
         "screen-handle:1",
         "",
      ] {
         assert!(!super::stream_key(key), "{key}");
      }
   }
}

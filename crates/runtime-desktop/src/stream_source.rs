//! Go Live shares of a source a plugin picks. The start every share goes
//! through ([`phoenix_sigs::locate::stream_source`]) runs behind a shim that,
//! while a plugin's request is armed, swaps the source's id, kind and sound
//! flag before jumping to it with every other argument as Discord passed it.
//! Discord then builds the share as it does for its own picker, so Change
//! Stream and the self preview behave the same, and a running share switches
//! its source or sound without stopping. The shim also notes the source of
//! every share Discord starts, so a plugin can change a running share's sound
//! without knowing how it started.

use std::{
   cell::RefCell,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;

static START: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Held by [`start`] from reading [`LAST`] to noting what the start did, so
/// two starts can't interleave.
static STARTING: Mutex<()> = Mutex::new(());
/// The source of the share Discord started last, from any path: a plugin,
/// its own picker or Change Stream.
static LAST: Mutex<Option<Source>> = Mutex::new(None);

thread_local! {
   /// What a start on this thread does with its source, set only while
   /// [`start`] runs the `start_stream` command here. The command's future is
   /// polled on the calling thread and reaches the start within that poll,
   /// so a start Discord's picker or Change Stream runs on its own threads
   /// meanwhile never sees it.
   static ARMED: RefCell<Armed> = const { RefCell::new(Armed::Idle) };
}

/// What the start did with the source [`start`] armed.
enum Armed {
   Idle,
   /// Not reached yet.
   Waiting(Source),
   /// Swapped in, and noted in [`LAST`] once Discord says the share started.
   Applied(Source),
   /// Reached, but the source couldn't be swapped in.
   Failed,
}

/// What a share captures, by the id Discord lists it under.
#[derive(Clone, Debug)]
struct Source {
   id:    String,
   kind:  Kind,
   sound: bool,
}

#[derive(Clone, Copy, Debug)]
#[repr(u8)]
enum Kind {
   Screen = 0,
   Window = 1,
   Camera = 2,
}

impl Kind {
   const fn of(raw: u8) -> Option<Self> {
      match raw {
         0 => Some(Self::Screen),
         1 => Some(Self::Window),
         2 => Some(Self::Camera),
         _ => None,
      }
   }
}

impl Source {
   fn parse(id: &str, sound: bool) -> Option<Self> {
      let kind = if id.starts_with("screen-handle:") {
         Kind::Screen
      } else if id.starts_with("window:") {
         Kind::Window
      } else if id.starts_with("camera:") {
         Kind::Camera
      } else {
         return None;
      };
      Some(Self {
         id: id.to_owned(),
         kind,
         sound,
      })
   }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub enum Error {
   /// This build's start wasn't located or hooked.
   NotHooked,
   /// Not a `screen-handle:`, `window:` or `camera:` id.
   UnknownSource,
   /// No share is running, so there is no sound to change.
   NoShare,
   Command(crate::client_commands::Error),
   /// Discord started a share of its own pick: the command never reached the
   /// start, or the source couldn't be swapped in. `stopped` tells whether
   /// that share was stopped again.
   Missed {
      stopped: bool,
   },
   /// The source couldn't be swapped in, and Discord's reply says neither
   /// what it shared nor why it refused.
   Unconfirmed,
}

/// Hooks the start from [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let start = crate::located::get("stream_source::start", || {
      phoenix_sigs::locate::stream_source::start(ix)
   });
   match start {
      Ok(start) => {
         // SAFETY: runs before Discord's threads, and the shim keeps the
         // start's ABI.
         let hooked =
            unsafe { crate::hook::<usize>(image, start, shim as *const () as usize, "go live") };
         if let Some(trampoline) = hooked {
            START.store(trampoline, Ordering::Release);
            HOOKED.store(true, Ordering::Release);
            log::info!("stream source: hooked @ {start:#x}");
         }
      },
      Err(err) => log::warn!("stream source: {err}, plugins can't pick a share's source"),
   }
}

/// Starts a share of `id` (`screen-handle:…`, `window:<hwnd>` or `camera:…`,
/// as `voice_screens` and `voice_devices` list them) in the voice call, or
/// switches the running one to it, through Discord's `start_stream` command.
/// Without `id` it changes only the running share's sound and keeps its
/// source, however that share started. `sound` turns the share's sound on or
/// off. Returns the command's reply.
pub fn start(id: Option<&str>, sound: bool) -> Result<String, Error> {
   if !HOOKED.load(Ordering::Acquire) {
      return Err(Error::NotHooked);
   }
   // Arm only once the command can run, so a share the user starts while
   // `run` waits for sign-in keeps its own source.
   crate::client_commands::wait_for_client()
      .ok_or(Error::Command(crate::client_commands::Error::Unavailable))?;
   let _starting = lock(&STARTING);
   let source = if let Some(id) = id {
      Source::parse(id, sound).ok_or(Error::UnknownSource)?
   } else {
      // A share stopped since then must not start again for a sound change.
      if !streaming()? {
         return Err(Error::NoShare);
      }
      Source {
         sound,
         ..lock(&LAST).clone().ok_or(Error::NoShare)?
      }
   };
   ARMED.set(Armed::Waiting(source));
   let ran = crate::client_commands::run(r#"{"type":"start_stream"}"#);
   // The command reaches the start within its first poll, so anything still
   // armed never got there and must not steer this thread's next start.
   let done = ARMED.replace(Armed::Idle);
   let reply = ran.map_err(Error::Command)?;
   match (done, serde_json::from_str::<StartReply>(&reply).ok()) {
      (Armed::Applied(source), Some(StartReply::Shared { .. })) => {
         *lock(&LAST) = Some(source);
         Ok(reply)
      },
      // Discord refused the start, shared nothing, and the reply says why.
      (_, Some(StartReply::Refused { .. }))
      | (Armed::Applied(_) | Armed::Waiting(_) | Armed::Idle, None) => Ok(reply),
      (Armed::Failed | Armed::Waiting(_) | Armed::Idle, Some(StartReply::Shared { ok })) => {
         Err(Error::Missed {
            stopped: stop(&ok.stream_key),
         })
      },
      (Armed::Failed, None) => Err(Error::Unconfirmed),
   }
}

/// The source and sound of the running share, as Discord last started it,
/// while `streaming` says one runs. `None` when this build's start isn't
/// hooked, since then nothing notes it.
pub fn shared(streaming: bool) -> Option<(String, bool)> {
   if !streaming || !HOOKED.load(Ordering::Acquire) {
      return None;
   }
   lock(&LAST)
      .as_ref()
      .map(|source| (source.id.clone(), source.sound))
}

/// Whether the account streams, from `voice_state`.
fn streaming() -> Result<bool, Error> {
   #[derive(serde::Deserialize)]
   struct Reply {
      ok: Voice,
   }
   #[derive(serde::Deserialize)]
   struct Voice {
      streaming: bool,
   }
   let reply = crate::client_commands::run(r#"{"type":"voice_state"}"#).map_err(Error::Command)?;
   Ok(serde_json::from_str::<Reply>(&reply).is_ok_and(|reply| reply.ok.streaming))
}

/// Stops share `stream_key`, and whether Discord said it did.
fn stop(stream_key: &str) -> bool {
   #[derive(serde::Deserialize)]
   struct Stopped {
      #[serde(rename = "ok")]
      _ok: serde::de::IgnoredAny,
   }
   let request = serde_json::json!({ "type": "stop_stream", "stream_key": stream_key });
   match crate::client_commands::run(&request.to_string()) {
      Ok(reply) if serde_json::from_str::<Stopped>(&reply).is_ok() => true,
      Ok(reply) => {
         log::warn!("stream source: Discord refused to stop the share it picked: {reply}");
         false
      },
      Err(err) => {
         log::warn!("stream source: couldn't stop the share Discord picked: {err:?}");
         false
      },
   }
}

/// `start_stream`'s reply.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum StartReply {
   Shared {
      ok: Stream,
   },
   Refused {
      #[serde(rename = "error")]
      _error: serde::de::IgnoredAny,
   },
}

#[derive(serde::Deserialize)]
struct Stream {
   stream_key: String,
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

/// Called by the shim with the start's source `String`, its stack arguments
/// and its kind: swaps in the armed source and sound, notes what the share
/// captures, and returns the source's kind, or `u32::MAX` to leave the call
/// as it is.
extern "C" fn take(source: *mut u8, stack: *mut u64, kind: u64) -> u32 {
   // SAFETY: the start's third stack slot holds its sound flag byte (the
   // locator checks it), and the callee owns its argument slots.
   let sound = unsafe { stack.add(2).cast::<u8>() };
   let Armed::Waiting(wanted) = ARMED.replace(Armed::Idle) else {
      // SAFETY: the start's own arguments, as above.
      unsafe { note_own(source, sound, kind) };
      return u32::MAX;
   };
   // SAFETY: the start's `String` argument, which it owns and frees with
   // Discord's allocator.
   if unsafe { crate::builtins::replace_string(source, &wanted.id) } {
      // SAFETY: the sound flag byte, as above.
      unsafe { sound.write(u8::from(wanted.sound)) };
      let kind = wanted.kind as u8;
      ARMED.set(Armed::Applied(wanted));
      u32::from(kind)
   } else {
      ARMED.set(Armed::Failed);
      log::warn!(
         "stream source: couldn't allocate {:?}, Discord's source stays",
         wanted.id
      );
      // SAFETY: as above.
      unsafe { note_own(source, sound, kind) };
      u32::MAX
   }
}

/// Notes the source a start shares as Discord passed it, or forgets the last
/// one when it can't read it, since the new start replaces it either way.
///
/// # Safety
///
/// `source` and `sound` are the running start's `String` argument and sound
/// flag byte.
unsafe fn note_own(source: *const u8, sound: *const u8, kind: u64) {
   // SAFETY: the caller's `String`.
   let id = unsafe { read_string(source) };
   let kind = Kind::of(kind.to_le_bytes()[0]);
   // SAFETY: the caller's sound flag byte.
   let sound = unsafe { sound.read() } != 0;
   *lock(&LAST) = id.zip(kind).map(|(id, kind)| Source { id, kind, sound });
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
      "mov r8, r9",
      "call {take}",
      "add rsp, 0x28",
      "pop r9",
      "pop r8",
      "pop rdx",
      "pop rcx",
      "cmp eax, 0xff",
      "ja 2f",
      "mov r9b, al",
      "2:",
      "jmp qword ptr [rip + {start}]",
      take = sym take,
      start = sym START,
   );
}

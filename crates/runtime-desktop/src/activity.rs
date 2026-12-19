//! Discord's local RPC server, which shows an activity on the user's profile
//! the way a game's or music service's own client does.
//!
//! Discord's RPC transport is a local socket, `discord-ipc-N` in the temp
//! folder on Unix and a named pipe on Windows. Each plugin with an activity
//! keeps one connection open under the handshake for its application, because
//! Discord drops the activity when the connection closes. Updates go over that
//! connection, and clearing or unloading closes it.
//!
//! Discord's local RPC protocol has no server authentication, so a same-user
//! process that owns a candidate socket can answer the handshake. On Unix the
//! socket must be owned by this user; on Windows the pipe is opened with
//! `SECURITY_IDENTIFICATION` so its server can identify the client but cannot
//! impersonate it. The activity JSON carries no secrets (the Last.fm API key
//! never appears in it).

use std::{
   collections::BTreeMap,
   io::ErrorKind,
   process,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::discord::DiscordError;
use serde_json::{
   Value,
   json,
};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;
/// Discord's RPC frames carry a few hundred bytes of JSON; anything this large
/// is not a reply from Discord.
const MAX_FRAME: usize = 1 << 20;
/// Long enough for Discord to answer on a busy machine, short enough that a
/// plugin stop or settings change does not hang on a dead socket.
const TIMEOUT: Duration = Duration::from_secs(5);
/// One candidate socket's share of a request deadline, so a silent endpoint
/// does not consume the whole budget before the next candidate is tried.
const CANDIDATE_TIMEOUT: Duration = Duration::from_secs(1);
/// How long one blocking socket read or write waits before checking for a
/// deadline or a stopped plugin.
const IO_SLICE: Duration = Duration::from_millis(100);
const NO_ANSWER: &str = "Discord's RPC server did not answer";
const STOPPED: &str = "the plugin stopped";

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;

#[cfg(unix)]
fn set_timeouts(stream: &Stream) {
   let _ = stream.set_read_timeout(Some(IO_SLICE));
   let _ = stream.set_write_timeout(Some(IO_SLICE));
}

#[cfg(unix)]
fn wait_ready(
   stream: &Stream,
   events: i16,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<bool, String> {
   use std::os::unix::io::AsRawFd;

   loop {
      if cancelled.load(Ordering::Acquire) {
         return Err(STOPPED.to_owned());
      }
      let now = Instant::now();
      if now >= deadline {
         return Ok(false);
      }
      let remaining = deadline.saturating_duration_since(now).min(IO_SLICE);
      let timeout = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
      let mut pollfd = libc::pollfd {
         fd: stream.as_raw_fd(),
         events,
         revents: 0,
      };
      // SAFETY: pollfd is valid for one entry.
      let ready = unsafe { libc::poll(&raw mut pollfd, 1, timeout) };
      if ready < 0 {
         let err = std::io::Error::last_os_error();
         if err.kind() == ErrorKind::Interrupted {
            continue;
         }
         return Err(io_message(&err));
      }
      if ready > 0 {
         return Ok(true);
      }
   }
}

#[cfg(unix)]
fn read_some(
   stream: &mut Stream,
   buf: &mut [u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Option<usize>, String> {
   use std::io::Read;

   if !wait_ready(stream, libc::POLLIN, deadline, cancelled)? {
      return Ok(None);
   }
   match stream.read(buf) {
      Ok(read) => Ok(Some(read)),
      Err(err)
         if matches!(
            err.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
         ) =>
      {
         Ok(None)
      },
      Err(err) => Err(io_message(&err)),
   }
}

#[cfg(unix)]
fn write_some(
   stream: &mut Stream,
   buf: &[u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Option<usize>, String> {
   use std::io::Write;

   if !wait_ready(stream, libc::POLLOUT, deadline, cancelled)? {
      return Ok(None);
   }
   match stream.write(buf) {
      Ok(wrote) if wrote > 0 => Ok(Some(wrote)),
      Ok(_) => Err("could not write to Discord's RPC server".to_owned()),
      Err(err)
         if matches!(
            err.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
         ) =>
      {
         Ok(None)
      },
      Err(err) => Err(io_message(&err)),
   }
}

#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 1;
#[cfg(windows)]
const FILE_SHARE_WRITE: u32 = 2;
#[cfg(windows)]
const FILE_SHARE_DELETE: u32 = 4;
#[cfg(windows)]
const OPEN_EXISTING: u32 = 3;
#[cfg(windows)]
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
#[cfg(windows)]
const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
#[cfg(windows)]
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
#[cfg(windows)]
const INVALID_HANDLE_VALUE: isize = -1;
#[cfg(windows)]
const ERROR_IO_PENDING: i32 = 997;
#[cfg(windows)]
const WAIT_OBJECT_0: u32 = 0;
#[cfg(windows)]
const WAIT_TIMEOUT: u32 = 0x102;

#[cfg(windows)]
#[repr(C)]
struct Overlapped {
   internal:      usize,
   internal_high: usize,
   offset:        u32,
   offset_high:   u32,
   event:         isize,
}

#[cfg(windows)]
impl Overlapped {
   const fn new(event: isize) -> Self {
      Self {
         internal: 0,
         internal_high: 0,
         offset: 0,
         offset_high: 0,
         event,
      }
   }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
   fn CreateFileW(
      name: *const u16,
      access: u32,
      share: u32,
      security: *const std::ffi::c_void,
      creation: u32,
      flags: u32,
      template: isize,
   ) -> isize;
   fn CreateEventW(
      attributes: *const std::ffi::c_void,
      manual_reset: i32,
      initial: i32,
      name: *const u16,
   ) -> isize;
   fn CloseHandle(handle: isize) -> i32;
   fn ReadFile(
      handle: isize,
      buf: *mut std::ffi::c_void,
      len: u32,
      read: *mut u32,
      overlapped: *mut Overlapped,
   ) -> i32;
   fn WriteFile(
      handle: isize,
      buf: *const std::ffi::c_void,
      len: u32,
      written: *mut u32,
      overlapped: *mut Overlapped,
   ) -> i32;
   fn ResetEvent(handle: isize) -> i32;
   fn WaitForSingleObject(handle: isize, millis: u32) -> u32;
   fn GetOverlappedResult(
      handle: isize,
      overlapped: *mut Overlapped,
      transferred: *mut u32,
      wait: i32,
   ) -> i32;
   fn CancelIoEx(handle: isize, overlapped: *mut Overlapped) -> i32;
}

#[cfg(windows)]
struct Stream {
   handle: isize,
   event:  isize,
}

#[cfg(windows)]
impl Drop for Stream {
   fn drop(&mut self) {
      // SAFETY: both handles were opened for this stream and are not used
      // after the stream is dropped.
      unsafe {
         CloseHandle(self.handle);
         CloseHandle(self.event);
      }
   }
}

#[cfg(windows)]
const fn set_timeouts(_stream: &Stream) {}

#[cfg(windows)]
fn wait_overlapped(
   stream: &Stream,
   overlapped: &mut Overlapped,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Option<usize>, String> {
   loop {
      if cancelled.load(Ordering::Acquire) {
         cancel_overlapped(stream, overlapped);
         return Err(STOPPED.to_owned());
      }
      let now = Instant::now();
      if now >= deadline {
         cancel_overlapped(stream, overlapped);
         return Err(NO_ANSWER.to_owned());
      }
      let remaining = deadline.saturating_duration_since(now).min(IO_SLICE);
      let wait = u32::try_from(remaining.as_millis().max(1)).unwrap_or(u32::MAX);
      // SAFETY: `stream.event` is a valid manual-reset event for this pipe.
      let status = unsafe { WaitForSingleObject(stream.event, wait) };
      if status == WAIT_OBJECT_0 {
         let mut done = 0u32;
         // SAFETY: the event signaled, so the overlapped operation completed.
         let ok = unsafe { GetOverlappedResult(stream.handle, overlapped, &raw mut done, 0) };
         if ok != 0 {
            return Ok(Some(done as usize));
         }
         return Err(io_message(&std::io::Error::last_os_error()));
      }
      if status == WAIT_TIMEOUT {
         continue;
      }
      let err = std::io::Error::last_os_error();
      cancel_overlapped(stream, overlapped);
      return Err(io_message(&err));
   }
}

#[cfg(windows)]
fn cancel_overlapped(stream: &Stream, overlapped: &mut Overlapped) {
   // SAFETY: `overlapped` belongs to an operation pending on `stream`.
   let _ = unsafe { CancelIoEx(stream.handle, overlapped) };
   let mut done = 0u32;
   // Wait for the cancellation to finish before the stack's OVERLAPPED goes.
   // SAFETY: `overlapped` stays live until the kernel releases it.
   let _ = unsafe { GetOverlappedResult(stream.handle, overlapped, &raw mut done, 1) };
}

#[cfg(windows)]
fn read_some(
   stream: &mut Stream,
   buf: &mut [u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Option<usize>, String> {
   let len = u32::try_from(buf.len()).map_err(|_| "frame too large".to_owned())?;
   if len == 0 {
      return Ok(Some(0));
   }
   // SAFETY: resetting the event owned by this stream.
   unsafe { ResetEvent(stream.event) };
   let mut overlapped = Overlapped::new(stream.event);
   let mut read = 0u32;
   // SAFETY: `buf` and `overlapped` stay live until the operation completes.
   let started = unsafe {
      ReadFile(
         stream.handle,
         buf.as_mut_ptr().cast(),
         len,
         &raw mut read,
         &raw mut overlapped,
      )
   };
   if started != 0 {
      return Ok(Some(read as usize));
   }
   let err = std::io::Error::last_os_error();
   if err.raw_os_error() != Some(ERROR_IO_PENDING) {
      return Err(io_message(&err));
   }
   wait_overlapped(stream, &mut overlapped, deadline, cancelled)
}

#[cfg(windows)]
fn write_some(
   stream: &mut Stream,
   buf: &[u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Option<usize>, String> {
   let len = u32::try_from(buf.len()).map_err(|_| "frame too large".to_owned())?;
   if len == 0 {
      return Err("could not write to Discord's RPC server".to_owned());
   }
   // SAFETY: resetting the event owned by this stream.
   unsafe { ResetEvent(stream.event) };
   let mut overlapped = Overlapped::new(stream.event);
   let mut written = 0u32;
   // SAFETY: `buf` and `overlapped` stay live until the operation completes.
   let started = unsafe {
      WriteFile(
         stream.handle,
         buf.as_ptr().cast(),
         len,
         &raw mut written,
         &raw mut overlapped,
      )
   };
   if started != 0 {
      return Ok(Some(written as usize));
   }
   let err = std::io::Error::last_os_error();
   if err.raw_os_error() != Some(ERROR_IO_PENDING) {
      return Err(io_message(&err));
   }
   wait_overlapped(stream, &mut overlapped, deadline, cancelled)
}

struct Connection {
   client_id: u64,
   stream:    Stream,
}

struct Slot {
   session:    u64,
   revoked:    AtomicBool,
   /// Serializes updates and explicit clears for this plugin session.
   op:         Mutex<()>,
   connection: Mutex<Option<Connection>>,
}

impl Slot {
   const fn new(session: u64) -> Self {
      Self {
         session,
         revoked: AtomicBool::new(false),
         op: Mutex::new(()),
         connection: Mutex::new(None),
      }
   }
}

#[derive(Default)]
struct State {
   /// The session that owns each plugin's activity and its open connection.
   slots: BTreeMap<String, Arc<Slot>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
std::thread_local! {
   static READ_HOOK: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> =
      const { std::cell::RefCell::new(None) };
}

fn lock() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fail(message: impl Into<String>) -> DiscordError {
   DiscordError::Activity {
      message: message.into(),
   }
}

fn slot_for(plugin: &str, session: u64) -> Result<Arc<Slot>, DiscordError> {
   if session == 0 {
      return Err(fail(STOPPED));
   }
   let (slot, previous) = {
      let mut state = lock();
      if let Some(slot) = state.slots.get(plugin) {
         if slot.session == session {
            return Ok(Arc::clone(slot));
         }
         if slot.session > session {
            return Err(fail(STOPPED));
         }
      }
      let slot = Arc::new(Slot::new(session));
      let previous = state.slots.insert(plugin.to_owned(), Arc::clone(&slot));
      drop(state);
      (slot, previous)
   };
   if let Some(previous) = previous {
      revoke(&previous);
   }
   Ok(slot)
}

fn current_slot(plugin: &str, session: u64) -> Result<Option<Arc<Slot>>, DiscordError> {
   if session == 0 {
      return Err(fail(STOPPED));
   }
   let existing = {
      let state = lock();
      state
         .slots
         .get(plugin)
         .map(|slot| (slot.session, Arc::clone(slot)))
   };
   match existing {
      Some((owner, slot)) if owner == session => Ok(Some(slot)),
      Some((owner, _)) if owner > session => Err(fail(STOPPED)),
      _ => Ok(None),
   }
}

fn revoke(slot: &Slot) {
   slot.revoked.store(true, Ordering::Release);
   let connection = lock_mutex(&slot.connection).take();
   drop(connection);
}

enum SendError {
   /// The socket broke, so a fresh connection may work.
   Transport(String),
   /// The server closed this connection, so a fresh connection may work.
   Closed(String),
   /// Discord answered with an error, so sending again will not help.
   Refused(String),
}

/// Shows `activity`, a Discord activity as JSON, for `plugin`'s session
/// `session` under the app `client_id`, or clears it with `None`.
pub fn set(
   plugin: &str,
   session: u64,
   closed: &AtomicBool,
   client_id: u64,
   activity: Option<&str>,
) -> Result<(), DiscordError> {
   if client_id == 0 {
      return Err(fail("the application id is zero"));
   }
   if closed.load(Ordering::Acquire) {
      return Err(fail(STOPPED));
   }
   let Some(activity) = activity else {
      return clear_app(plugin, session, closed, client_id);
   };
   let value: Value =
      serde_json::from_str(activity).map_err(|err| fail(format!("not JSON: {err}")))?;
   if !value.is_object() {
      return Err(fail("an activity must be a JSON object"));
   }

   let slot = slot_for(plugin, session)?;
   if closed.load(Ordering::Acquire) {
      clear(plugin, session);
      return Err(fail(STOPPED));
   }
   let _op = lock_mutex(&slot.op);
   if slot.revoked.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
      return Err(fail(STOPPED));
   }
   let request_deadline = Instant::now() + TIMEOUT;
   let mut last = None;
   // Only take the slot's connection when this request updates the same app.
   // Another app's connection stays in place until a replacement is accepted,
   // so a failed switch does not clear the old activity.
   let existing = {
      let mut active = lock_mutex(&slot.connection);
      match active.as_ref() {
         Some(connection) if connection.client_id == client_id => active.take(),
         _ => None,
      }
   };
   if let Some(mut connection) = existing {
      match send_activity(
         &mut connection.stream,
         &value,
         request_deadline,
         &slot.revoked,
      ) {
         Ok(()) => {
            commit(&slot, connection)?;
            return Ok(());
         },
         Err(SendError::Refused(message)) => {
            commit(&slot, connection)?;
            return Err(fail(message));
         },
         Err(SendError::Transport(message) | SendError::Closed(message)) => {
            last = Some(message);
         },
      }
   }

   // Do not hold the map lock while connecting or waiting on Discord.
   for _ in 0..2 {
      if slot.revoked.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
         return Err(fail(STOPPED));
      }
      let mut connection = match connect(client_id, request_deadline, &slot.revoked) {
         Ok(connection) => connection,
         Err(err) => return Err(preserve_reason(&mut last, err)),
      };
      if slot.revoked.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
         return Err(fail(STOPPED));
      }
      match send_activity(
         &mut connection.stream,
         &value,
         request_deadline,
         &slot.revoked,
      ) {
         Ok(()) => {
            commit(&slot, connection)?;
            return Ok(());
         },
         Err(SendError::Refused(message)) => return Err(fail(message)),
         Err(SendError::Transport(message) | SendError::Closed(message)) => {
            if slot.revoked.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
               return Err(fail(STOPPED));
            }
            last = Some(message);
         },
      }
   }
   Err(fail(last.unwrap_or_else(|| "connection failed".to_owned())))
}

fn preserve_reason(last: &mut Option<String>, err: DiscordError) -> DiscordError {
   last.take().map_or(err, fail)
}

fn commit(slot: &Slot, connection: Connection) -> Result<(), DiscordError> {
   let mut active = lock_mutex(&slot.connection);
   if slot.revoked.load(Ordering::Acquire) {
      drop(active);
      drop(connection);
      return Err(fail(STOPPED));
   }
   let previous = active.replace(connection);
   drop(active);
   drop(previous);
   Ok(())
}

/// Clears `plugin`'s activity for the app `client_id` if that app owns the
/// connection, returning success when another app's activity is showing.
fn clear_app(
   plugin: &str,
   session: u64,
   closed: &AtomicBool,
   client_id: u64,
) -> Result<(), DiscordError> {
   if closed.load(Ordering::Acquire) {
      return Err(fail(STOPPED));
   }
   let Some(slot) = current_slot(plugin, session)? else {
      return Ok(());
   };
   let _op = lock_mutex(&slot.op);
   if slot.revoked.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
      return Err(fail(STOPPED));
   }
   let Some(mut connection) = lock_mutex(&slot.connection).take() else {
      return Ok(());
   };
   if connection.client_id != client_id {
      return commit(&slot, connection);
   }
   let deadline = Instant::now() + TIMEOUT;
   let result = match send_activity(
      &mut connection.stream,
      &Value::Null,
      deadline,
      &slot.revoked,
   ) {
      Ok(()) => Ok(()),
      Err(
         SendError::Transport(message) | SendError::Closed(message) | SendError::Refused(message),
      ) => Err(fail(message)),
   };
   drop(connection);
   result
}

/// Clears `plugin`'s activity and closes its connection when its session
/// `session` stops or is replaced. Closing the connection alone makes Discord
/// drop the activity, and this never waits on a reply.
pub fn clear(plugin: &str, session: u64) {
   if session == 0 {
      return;
   }
   let slot = {
      let mut state = lock();
      match state.slots.get(plugin) {
         Some(slot) if slot.session <= session => state.slots.remove(plugin),
         _ => None,
      }
   };
   if let Some(slot) = slot {
      revoke(&slot);
   }
}

fn connect(
   client_id: u64,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<Connection, DiscordError> {
   let candidates = socket_paths();
   let mut last = None;
   for path in &candidates {
      if cancelled.load(Ordering::Acquire) {
         return Err(fail(STOPPED));
      }
      let now = Instant::now();
      if now >= deadline {
         last.get_or_insert_with(|| NO_ANSWER.to_owned());
         break;
      }
      let attempt = deadline.min(now + CANDIDATE_TIMEOUT);
      match open(path, attempt, cancelled) {
         Ok(mut stream) => {
            set_timeouts(&stream);
            match handshake(&mut stream, client_id, attempt, cancelled) {
               Ok(()) => return Ok(Connection { client_id, stream }),
               Err(err) => {
                  if cancelled.load(Ordering::Acquire) {
                     return Err(fail(STOPPED));
                  }
                  last = Some(err.to_string());
               },
            }
         },
         Err(err) => {
            if cancelled.load(Ordering::Acquire) {
               return Err(fail(STOPPED));
            }
            last = Some(format!("{path}: {err}"));
         },
      }
   }
   Err(fail(last.map_or_else(
      || "Discord's RPC socket was not found".to_owned(),
      |detail| format!("could not reach Discord's RPC socket ({detail})"),
   )))
}

#[cfg(unix)]
fn open(path: &str, deadline: Instant, cancelled: &AtomicBool) -> std::io::Result<Stream> {
   use std::{
      io::{
         Error,
         ErrorKind,
      },
      os::unix::{
         fs::MetadataExt,
         io::{
            AsRawFd,
            FromRawFd,
         },
      },
   };

   let meta = std::fs::metadata(path)?;
   // SAFETY: geteuid takes no pointers and cannot fail.
   if meta.uid() != unsafe { libc::geteuid() } {
      return Err(Error::new(
         ErrorKind::PermissionDenied,
         "not owned by this user",
      ));
   }
   let bytes = path.as_bytes();
   // SAFETY: all-zero bytes are valid for sockaddr_un; sun_family and
   // sun_path are initialized before connect.
   let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
   if bytes.len() >= addr.sun_path.len() {
      return Err(Error::new(ErrorKind::InvalidInput, "socket path too long"));
   }
   addr.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX)
      .map_err(|_| Error::new(ErrorKind::InvalidInput, "unsupported socket family"))?;
   // SAFETY: `addr` is zeroed, so sun_path fits `bytes` plus a NUL terminator.
   unsafe {
      std::ptr::copy_nonoverlapping(
         bytes.as_ptr(),
         addr.sun_path.as_mut_ptr().cast::<u8>(),
         bytes.len(),
      );
   }
   #[cfg(any(target_os = "linux", target_os = "android"))]
   let socket_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
   #[cfg(not(any(target_os = "linux", target_os = "android")))]
   let socket_type = libc::SOCK_STREAM;
   // SAFETY: AF_UNIX stream socket with no extra protocol.
   let fd = unsafe { libc::socket(libc::AF_UNIX, socket_type, 0) };
   if fd < 0 {
      return Err(Error::last_os_error());
   }
   // SAFETY: fd was just returned by socket() and is owned from here.
   let stream = unsafe { Stream::from_raw_fd(fd) };
   #[cfg(not(any(target_os = "linux", target_os = "android")))]
   {
      // SAFETY: fd is an open socket descriptor; F_SETFD takes an int flag.
      if unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
         return Err(Error::last_os_error());
      }
   }
   stream.set_nonblocking(true)?;
   let len = libc::socklen_t::try_from(
      std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1,
   )
   .map_err(|_| Error::new(ErrorKind::InvalidInput, "socket path too long"))?;
   // SAFETY: addr holds the NUL-terminated path bytes and len covers them.
   let connected = unsafe { libc::connect(stream.as_raw_fd(), (&raw const addr).cast(), len) };
   if connected != 0 {
      let err = Error::last_os_error();
      if err.raw_os_error() != Some(libc::EINPROGRESS) {
         return Err(err);
      }
      wait_connect(&stream, deadline, cancelled)?;
   }
   stream.set_nonblocking(false)?;
   Ok(stream)
}

#[cfg(unix)]
fn wait_connect(stream: &Stream, deadline: Instant, cancelled: &AtomicBool) -> std::io::Result<()> {
   use std::{
      io::{
         Error,
         ErrorKind,
      },
      os::unix::io::AsRawFd,
   };

   loop {
      if cancelled.load(Ordering::Acquire) {
         return Err(Error::new(ErrorKind::Interrupted, STOPPED));
      }
      let now = Instant::now();
      if now >= deadline {
         return Err(Error::new(ErrorKind::TimedOut, NO_ANSWER));
      }
      let remaining = deadline.saturating_duration_since(now).min(IO_SLICE);
      let timeout = i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX);
      let mut pollfd = libc::pollfd {
         fd:      stream.as_raw_fd(),
         events:  libc::POLLOUT,
         revents: 0,
      };
      // SAFETY: pollfd is valid for one entry.
      let ready = unsafe { libc::poll(&raw mut pollfd, 1, timeout) };
      if ready < 0 {
         let err = Error::last_os_error();
         if err.kind() == ErrorKind::Interrupted {
            continue;
         }
         return Err(err);
      }
      if ready == 0 {
         continue;
      }
      let mut pending: libc::c_int = 0;
      let Ok(mut pending_len) = libc::socklen_t::try_from(std::mem::size_of::<libc::c_int>())
      else {
         return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid socket option length",
         ));
      };
      // SAFETY: pending and pending_len are valid for SO_ERROR.
      let queried = unsafe {
         libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&raw mut pending).cast(),
            &raw mut pending_len,
         )
      };
      if queried != 0 {
         return Err(Error::last_os_error());
      }
      if pending != 0 {
         return Err(Error::from_raw_os_error(pending));
      }
      return Ok(());
   }
}

#[cfg(windows)]
fn open(path: &str, _deadline: Instant, _cancelled: &AtomicBool) -> std::io::Result<Stream> {
   let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
   // SAFETY: `wide` is NUL-terminated and the remaining arguments are valid
   // flags or null.
   let handle = unsafe {
      CreateFileW(
         wide.as_ptr(),
         GENERIC_READ | GENERIC_WRITE,
         FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
         std::ptr::null(),
         OPEN_EXISTING,
         FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
         0,
      )
   };
   if handle == INVALID_HANDLE_VALUE {
      return Err(std::io::Error::last_os_error());
   }
   // SAFETY: an unnamed manual-reset event with the default security
   // attributes.
   let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
   if event == 0 {
      let err = std::io::Error::last_os_error();
      // SAFETY: `handle` was opened above and is not used again.
      unsafe { CloseHandle(handle) };
      return Err(err);
   }
   Ok(Stream { handle, event })
}

#[cfg(unix)]
fn socket_paths() -> Vec<String> {
   use std::{
      collections::BTreeSet,
      env,
      path::PathBuf,
   };

   let mut dirs = Vec::new();
   if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
      let dir = PathBuf::from(dir);
      // Flatpak, Snap and Vesktop keep Discord's socket beside their other
      // runtime files rather than at the runtime directory's root.
      for extra in [
         "app/com.discordapp.Discord",
         "snap.discord",
         ".flatpak/com.discordapp.Discord/xdg-run",
         "app/dev.vencord.Vesktop",
      ] {
         dirs.push(dir.join(extra));
      }
      dirs.push(dir);
   }
   if let Some(dir) = env::var_os("TMPDIR") {
      dirs.push(PathBuf::from(dir));
   }
   for name in ["TMP", "TEMP"] {
      if let Some(dir) = env::var_os(name) {
         dirs.push(PathBuf::from(dir));
      }
   }
   dirs.push(PathBuf::from("/tmp"));

   let mut seen = BTreeSet::new();
   let mut paths = Vec::new();
   for dir in dirs {
      for index in 0..=9 {
         let path = dir.join(format!("discord-ipc-{index}"));
         if seen.insert(path.clone()) {
            paths.push(path.to_string_lossy().into_owned());
         }
      }
   }
   paths
}

#[cfg(windows)]
fn socket_paths() -> Vec<String> {
   (0..=9)
      .map(|index| format!(r"\\.\pipe\discord-ipc-{index}"))
      .collect()
}

fn read_exact_until(
   stream: &mut Stream,
   mut buf: &mut [u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(), String> {
   while !buf.is_empty() {
      if cancelled.load(Ordering::Acquire) {
         return Err(STOPPED.to_owned());
      }
      if Instant::now() >= deadline {
         return Err(NO_ANSWER.to_owned());
      }
      #[cfg(test)]
      READ_HOOK.with(|hook| {
         if let Some(tx) = hook.borrow_mut().take() {
            let _ = tx.send(());
         }
      });
      match read_some(stream, buf, deadline, cancelled)? {
         Some(0) => return Err("Discord's RPC server closed the connection".to_owned()),
         Some(read) => buf = &mut buf[read..],
         None => {},
      }
   }
   if Instant::now() >= deadline {
      return Err(NO_ANSWER.to_owned());
   }
   Ok(())
}

fn write_all_until(
   stream: &mut Stream,
   mut buf: &[u8],
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(), String> {
   while !buf.is_empty() {
      if cancelled.load(Ordering::Acquire) {
         return Err(STOPPED.to_owned());
      }
      if Instant::now() >= deadline {
         return Err(NO_ANSWER.to_owned());
      }
      match write_some(stream, buf, deadline, cancelled)? {
         Some(0) => return Err("could not write to Discord's RPC server".to_owned()),
         Some(wrote) => buf = &buf[wrote..],
         None => {},
      }
   }
   if Instant::now() >= deadline {
      return Err(NO_ANSWER.to_owned());
   }
   Ok(())
}

fn handshake(
   stream: &mut Stream,
   client_id: u64,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(), DiscordError> {
   write_frame(
      stream,
      OP_HANDSHAKE,
      &json!({ "v": 1, "client_id": client_id.to_string() }),
      deadline,
      cancelled,
   )
   .map_err(fail)?;
   loop {
      let (op, value) = read_frame(stream, deadline, cancelled).map_err(fail)?;
      match op {
         OP_PING => {
            write_frame(stream, OP_PONG, &value, deadline, cancelled).map_err(fail)?;
         },
         OP_CLOSE => return Err(fail(describe_close(&value))),
         OP_FRAME => {
            match value.get("evt").and_then(Value::as_str) {
               Some("READY") => return Ok(()),
               Some("ERROR") => return Err(fail(describe_error(&value))),
               _ => {},
            }
         },
         _ => {},
      }
   }
}

fn send_activity(
   stream: &mut Stream,
   activity: &Value,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(), SendError> {
   let nonce = NEXT_NONCE.fetch_add(1, Ordering::Relaxed).to_string();
   let request = json!({
      "cmd": "SET_ACTIVITY",
      "args": {
         "pid": process::id(),
         "activity": activity,
      },
      "nonce": nonce,
   });
   write_frame(stream, OP_FRAME, &request, deadline, cancelled).map_err(SendError::Transport)?;
   loop {
      let (op, value) = read_frame(stream, deadline, cancelled).map_err(SendError::Transport)?;
      match op {
         OP_PING => {
            write_frame(stream, OP_PONG, &value, deadline, cancelled)
               .map_err(SendError::Transport)?;
         },
         OP_CLOSE => return Err(SendError::Closed(describe_close(&value))),
         OP_FRAME if value.get("nonce").and_then(Value::as_str) == Some(nonce.as_str()) => {
            if value.get("evt").and_then(Value::as_str) == Some("ERROR") {
               return Err(SendError::Refused(describe_error(&value)));
            }
            if value.get("cmd").and_then(Value::as_str) == Some("SET_ACTIVITY") {
               return Ok(());
            }
         },
         _ => {},
      }
   }
}

/// Writes one length-prefixed JSON frame, reporting broken or unreadable
/// streams as a plain message.
fn write_frame(
   stream: &mut Stream,
   op: u32,
   payload: &Value,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(), String> {
   let data = serde_json::to_vec(payload).map_err(|err| err.to_string())?;
   let len = u32::try_from(data.len()).map_err(|_| "payload too large".to_owned())?;
   let mut frame = Vec::with_capacity(8 + data.len());
   frame.extend_from_slice(&op.to_le_bytes());
   frame.extend_from_slice(&len.to_le_bytes());
   frame.extend_from_slice(&data);
   write_all_until(stream, &frame, deadline, cancelled)
}

fn read_frame(
   stream: &mut Stream,
   deadline: Instant,
   cancelled: &AtomicBool,
) -> Result<(u32, Value), String> {
   let mut header = [0u8; 8];
   read_exact_until(stream, &mut header, deadline, cancelled)?;
   let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
   let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
   if len > MAX_FRAME {
      return Err("Discord sent a frame that is too large".to_owned());
   }
   let mut data = vec![0u8; len];
   read_exact_until(stream, &mut data, deadline, cancelled)?;
   let value = if data.is_empty() {
      Value::Null
   } else {
      serde_json::from_slice(&data)
         .map_err(|err| format!("Discord sent unreadable JSON ({err})"))?
   };
   Ok((op, value))
}

fn io_message(err: &std::io::Error) -> String {
   if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
      NO_ANSWER.to_owned()
   } else {
      err.to_string()
   }
}

fn describe_close(value: &Value) -> String {
   let code = value.get("code").and_then(Value::as_i64);
   let message = value.get("message").and_then(Value::as_str);
   match (code, message) {
      (Some(code), Some(message)) => {
         format!("Discord closed the RPC connection ({code}: {message})")
      },
      _ => "Discord closed the RPC connection".to_owned(),
   }
}

fn describe_error(value: &Value) -> String {
   let data = value.get("data");
   let code = data
      .and_then(|data| data.get("code"))
      .and_then(Value::as_i64);
   let message = data
      .and_then(|data| data.get("message"))
      .and_then(Value::as_str);
   match (code, message) {
      (Some(code), Some(message)) => format!("Discord refused the activity ({code}: {message})"),
      _ => "Discord refused the activity".to_owned(),
   }
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::AtomicBool;
   #[cfg(unix)]
   use std::{
      process,
      sync::{
         Arc,
         atomic::Ordering,
      },
      time::{
         Duration,
         Instant,
      },
   };

   #[cfg(unix)] use serde_json::Value;
   use serde_json::json;

   #[cfg(unix)]
   use super::{
      Connection,
      NO_ANSWER,
      OP_CLOSE,
      OP_FRAME,
      OP_HANDSHAKE,
      OP_PING,
      OP_PONG,
      READ_HOOK,
      SendError,
      Slot,
      TIMEOUT,
      clear,
      handshake,
      lock,
      lock_mutex,
      open,
      read_frame,
      send_activity,
      set_timeouts,
      write_frame,
   };
   use super::{
      STOPPED,
      describe_error,
      fail,
      preserve_reason,
      set,
   };

   #[test]
   fn refuses_activity_that_is_not_an_object() {
      let closed = AtomicBool::new(false);
      let err = set("demo", 1, &closed, 1, Some("[]")).unwrap_err();
      assert!(err.to_string().contains("JSON object"));
      assert!(set("demo", 1, &closed, 0, None).is_err());
      let stopped = AtomicBool::new(true);
      assert!(
         set("demo", 1, &stopped, 1, Some("{}"))
            .unwrap_err()
            .to_string()
            .contains(STOPPED)
      );
      let mut last = Some("Discord closed the RPC connection".to_owned());
      let err = preserve_reason(&mut last, fail("could not reach Discord"));
      assert!(err.to_string().contains("closed the RPC connection"));
      assert!(last.is_none());
   }

   #[test]
   fn describes_a_refusal_with_its_message() {
      let refusal = json!({
         "cmd": "SET_ACTIVITY",
         "evt": "ERROR",
         "data": { "code": 4000, "message": "child \"details\" was not of type string" }
      });
      assert_eq!(
         describe_error(&refusal),
         "Discord refused the activity (4000: child \"details\" was not of type string)"
      );
   }

   #[cfg(unix)]
   #[test]
   fn connects_to_a_unix_socket_before_the_deadline() {
      use std::os::unix::net::UnixListener;

      let path =
         std::env::temp_dir().join(format!("sunbird-activity-connect-test-{}", process::id()));
      let _ = std::fs::remove_file(&path);
      let listener = UnixListener::bind(&path).expect("bind listener");
      let deadline = Instant::now() + TIMEOUT;
      let cancelled = AtomicBool::new(false);
      let connected = open(path.to_str().expect("socket path"), deadline, &cancelled);
      let _ = std::fs::remove_file(&path);
      assert!(connected.is_ok());
      drop(listener);
   }

   #[cfg(unix)]
   #[test]
   fn speaks_the_rpc_handshake_and_activity_protocol() {
      use std::os::unix::net::UnixStream;

      let (mut client, mut server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = AtomicBool::new(false);
      let activity = json!({
         "type": 2,
         "details": "Song",
         "state": "Artist",
         "flags": 1,
      });
      let expected = activity.clone();
      let server_thread = std::thread::spawn(move || {
         let server_cancelled = AtomicBool::new(false);
         let server_deadline = || Instant::now() + TIMEOUT;
         let (op, message) =
            read_frame(&mut server, server_deadline(), &server_cancelled).expect("handshake frame");
         assert_eq!(op, OP_HANDSHAKE);
         assert_eq!(message["v"], 1);
         assert_eq!(message["client_id"], "42");
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({ "cmd": "DISPATCH", "evt": "READY", "data": {} }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("READY");

         let (op, message) =
            read_frame(&mut server, server_deadline(), &server_cancelled).expect("activity frame");
         assert_eq!(op, OP_FRAME);
         assert_eq!(message["cmd"], "SET_ACTIVITY");
         assert_eq!(message["args"]["pid"], process::id());
         assert_eq!(message["args"]["activity"], expected);
         let nonce = message["nonce"].as_str().expect("nonce").to_owned();

         write_frame(
            &mut server,
            OP_PING,
            &json!({ "nonce": "server-ping" }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("ping");
         let (op, pong) =
            read_frame(&mut server, server_deadline(), &server_cancelled).expect("pong");
         assert_eq!(op, OP_PONG);
         assert_eq!(pong["nonce"], "server-ping");

         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "SET_ACTIVITY",
               "evt": "DISPATCH",
               "nonce": "someone-else",
               "data": null,
            }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("other reply");
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "OTHER_COMMAND",
               "evt": "DISPATCH",
               "nonce": nonce,
               "data": null,
            }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("same nonce, other command");
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "SET_ACTIVITY",
               "evt": "DISPATCH",
               "nonce": nonce,
               "data": expected,
            }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("reply");
      });

      let deadline = || Instant::now() + TIMEOUT;
      handshake(&mut client, 42, deadline(), &cancelled).expect("handshake");
      assert!(send_activity(&mut client, &activity, deadline(), &cancelled).is_ok());
      server_thread.join().expect("server thread");
   }

   #[cfg(unix)]
   #[test]
   fn reports_discord_error_replies() {
      use std::os::unix::net::UnixStream;

      let (mut client, mut server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = AtomicBool::new(false);
      let server_thread = std::thread::spawn(move || {
         let server_cancelled = AtomicBool::new(false);
         let server_deadline = || Instant::now() + TIMEOUT;
         let _ =
            read_frame(&mut server, server_deadline(), &server_cancelled).expect("handshake frame");
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({ "cmd": "DISPATCH", "evt": "READY", "data": {} }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("READY");
         let (_, message) =
            read_frame(&mut server, server_deadline(), &server_cancelled).expect("activity frame");
         let nonce = message["nonce"].as_str().expect("nonce").to_owned();
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "SET_ACTIVITY",
               "evt": "ERROR",
               "nonce": nonce,
               "data": { "code": 4000, "message": "bad state" },
            }),
            server_deadline(),
            &server_cancelled,
         )
         .expect("error reply");
      });

      let deadline = || Instant::now() + TIMEOUT;
      handshake(&mut client, 42, deadline(), &cancelled).expect("handshake");
      match send_activity(&mut client, &json!({ "type": 2 }), deadline(), &cancelled) {
         Err(SendError::Refused(message)) => {
            assert!(message.contains("4000: bad state"));
         },
         _ => panic!("expected Discord to refuse the activity"),
      }
      server_thread.join().expect("server thread");
   }

   #[cfg(unix)]
   #[test]
   fn reports_a_terminal_close_as_a_connection_failure() {
      use std::os::unix::net::UnixStream;

      let (mut client, mut server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = AtomicBool::new(false);
      let server_thread = std::thread::spawn(move || {
         let server_cancelled = AtomicBool::new(false);
         let deadline = Instant::now() + TIMEOUT;
         let (op, _) =
            read_frame(&mut server, deadline, &server_cancelled).expect("activity frame");
         assert_eq!(op, OP_FRAME);
         write_frame(
            &mut server,
            OP_CLOSE,
            &json!({ "code": 4002, "message": "closed" }),
            deadline,
            &server_cancelled,
         )
         .expect("close frame");
      });

      let deadline = Instant::now() + TIMEOUT;
      match send_activity(&mut client, &json!({ "type": 2 }), deadline, &cancelled) {
         Err(SendError::Closed(message)) => {
            assert!(message.contains("4002: closed"));
         },
         Err(other) => {
            panic!("expected a terminal close: {}", match other {
               SendError::Transport(message)
               | SendError::Closed(message)
               | SendError::Refused(message) => message,
            })
         },
         Ok(()) => panic!("expected a terminal close, got success"),
      }
      server_thread.join().expect("server thread");
   }

   #[cfg(unix)]
   #[test]
   fn ignores_a_same_nonce_other_command_and_reports_the_close() {
      use std::os::unix::net::UnixStream;

      let (mut client, mut server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = AtomicBool::new(false);
      let server_thread = std::thread::spawn(move || {
         let server_cancelled = AtomicBool::new(false);
         let deadline = Instant::now() + TIMEOUT;
         let (_, message) =
            read_frame(&mut server, deadline, &server_cancelled).expect("activity frame");
         let nonce = message["nonce"].as_str().expect("nonce").to_owned();
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "OTHER_COMMAND",
               "evt": "DISPATCH",
               "nonce": nonce,
               "data": null,
            }),
            deadline,
            &server_cancelled,
         )
         .expect("other command reply");
      });

      let deadline = Instant::now() + TIMEOUT;
      match send_activity(&mut client, &json!({ "type": 2 }), deadline, &cancelled) {
         Err(SendError::Transport(_)) => {},
         _ => panic!("a same-nonce non-SET_ACTIVITY reply is not an acknowledgement"),
      }
      server_thread.join().expect("server thread");
   }

   #[cfg(unix)]
   #[test]
   fn clear_sends_null_and_closes_the_connection() {
      use std::{
         io::Read,
         os::unix::net::UnixStream,
      };

      let (client, mut server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let plugin = "test-clear";
      let slot = Arc::new(Slot::new(7));
      *lock_mutex(&slot.connection) = Some(Connection {
         client_id: 7,
         stream:    client,
      });
      lock().slots.insert(plugin.to_owned(), Arc::clone(&slot));
      let server_thread = std::thread::spawn(move || {
         let cancelled = AtomicBool::new(false);
         let deadline = Instant::now() + TIMEOUT;
         let (op, message) = read_frame(&mut server, deadline, &cancelled).expect("clear frame");
         assert_eq!(op, OP_FRAME);
         assert_eq!(message["cmd"], "SET_ACTIVITY");
         assert_eq!(message["args"]["activity"], Value::Null);
         let nonce = message["nonce"].as_str().expect("nonce");
         write_frame(
            &mut server,
            OP_FRAME,
            &json!({
               "cmd": "SET_ACTIVITY",
               "evt": "DISPATCH",
               "nonce": nonce,
               "data": Value::Null,
            }),
            deadline,
            &cancelled,
         )
         .expect("clear reply");
         let mut byte = [0u8; 1];
         assert_eq!(server.read(&mut byte).expect("read after clear"), 0);
      });
      set(plugin, 7, &AtomicBool::new(false), 7, None).expect("clear");
      assert!(lock_mutex(&slot.connection).is_none());
      assert!(lock().slots.contains_key(plugin));
      server_thread.join().expect("server thread");
   }

   #[cfg(unix)]
   #[test]
   fn clears_without_waiting_for_a_reply_and_revokes_the_session() {
      use std::{
         io::Read,
         os::unix::net::UnixStream,
      };

      let (client, mut server) = UnixStream::pair().expect("socket pair");
      let plugin = "test-stop";
      let slot = Arc::new(Slot::new(9));
      *lock_mutex(&slot.connection) = Some(Connection {
         client_id: 3,
         stream:    client,
      });
      lock().slots.insert(plugin.to_owned(), Arc::clone(&slot));
      let server_thread = std::thread::spawn(move || {
         let mut byte = [0u8; 1];
         assert_eq!(server.read(&mut byte).expect("read after stop"), 0);
      });
      let started = Instant::now();
      clear(plugin, 9);
      assert!(started.elapsed() < Duration::from_secs(1));
      assert!(slot.revoked.load(Ordering::Acquire));
      assert!(!lock().slots.contains_key(plugin));
      assert!(lock_mutex(&slot.connection).is_none());
      server_thread.join().expect("server thread");

      // A worker from the stopped session cannot open a new connection later.
      let err = set(plugin, 9, &AtomicBool::new(true), 3, Some("{}")).unwrap_err();
      assert!(err.to_string().contains(STOPPED));
   }

   #[cfg(unix)]
   #[test]
   fn clear_ignores_another_app_on_the_same_plugin() {
      use std::os::unix::net::UnixStream;

      let (client, _server) = UnixStream::pair().expect("socket pair");
      let plugin = "test-other-app";
      let slot = Arc::new(Slot::new(11));
      *lock_mutex(&slot.connection) = Some(Connection {
         client_id: 7,
         stream:    client,
      });
      lock().slots.insert(plugin.to_owned(), Arc::clone(&slot));
      set(plugin, 11, &AtomicBool::new(false), 8, None).expect("clearing another app is a no-op");
      let active = lock_mutex(&slot.connection);
      assert_eq!(
         active.as_ref().map(|connection| connection.client_id),
         Some(7)
      );
      drop(active);
      clear(plugin, 11);
   }

   #[cfg(unix)]
   #[test]
   fn clear_from_a_newer_session_leaves_the_older_slot_alone() {
      use std::os::unix::net::UnixStream;

      let (client, _server) = UnixStream::pair().expect("socket pair");
      let plugin = "test-newer-clear";
      let slot = Arc::new(Slot::new(11));
      *lock_mutex(&slot.connection) = Some(Connection {
         client_id: 7,
         stream:    client,
      });
      lock().slots.insert(plugin.to_owned(), Arc::clone(&slot));
      set(plugin, 12, &AtomicBool::new(false), 8, None)
         .expect("another session's clear is a no-op");
      assert!(!slot.revoked.load(Ordering::Acquire));
      let active = lock_mutex(&slot.connection);
      assert_eq!(
         active.as_ref().map(|connection| connection.client_id),
         Some(7)
      );
      drop(active);
      assert!(lock().slots.contains_key(plugin));
      clear(plugin, 11);
   }

   #[cfg(unix)]
   #[test]
   fn read_times_out_without_a_reply() {
      use std::os::unix::net::UnixStream;

      let (mut client, _server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = AtomicBool::new(false);
      let started = Instant::now();
      let err = read_frame(
         &mut client,
         Instant::now() + Duration::from_millis(250),
         &cancelled,
      )
      .expect_err("deadline");
      assert_eq!(err, NO_ANSWER);
      assert!(started.elapsed() < Duration::from_secs(2));
   }

   #[cfg(unix)]
   #[test]
   fn stopping_cancels_a_blocked_read() {
      use std::{
         os::unix::net::UnixStream,
         sync::mpsc,
         thread,
      };

      let (mut client, _server) = UnixStream::pair().expect("socket pair");
      set_timeouts(&client);
      let cancelled = Arc::new(AtomicBool::new(false));
      let flag = Arc::clone(&cancelled);
      let (entered, started) = mpsc::channel();
      let reader = thread::spawn(move || {
         READ_HOOK.with(|hook| *hook.borrow_mut() = Some(entered));
         let started = Instant::now();
         let err = read_frame(&mut client, Instant::now() + TIMEOUT, &flag).expect_err("stopped");
         (err, started.elapsed())
      });
      started
         .recv_timeout(Duration::from_secs(2))
         .expect("reader entered a read");
      cancelled.store(true, Ordering::Release);
      let (err, elapsed) = reader.join().expect("reader thread");
      assert_eq!(err, STOPPED);
      assert!(elapsed < Duration::from_secs(2));
   }
}

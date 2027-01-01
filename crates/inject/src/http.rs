//! Downloads through `WinHTTP`, which follows the system proxy and TLS store.
//! A hidden `curl.exe` child is one of the dropper patterns Defender flags.

use std::{
   cell::UnsafeCell,
   ffi::c_void,
   io,
   ptr,
   slice,
   sync::{
      Arc,
      Condvar,
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use super::{
   Error,
   Error::{
      Invalid,
      Transport,
   },
};

type Result<T> = std::result::Result<T, Error>;

const ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const FLAG_SECURE: u32 = 0x0080_0000;
const FLAG_ASYNC: u32 = 0x1000_0000;
const QUERY_STATUS_CODE_NUMBER: u32 = 0x13 | 0x2000_0000;
const QUERY_CONTENT_LENGTH_NUMBER: u32 = 0x5 | 0x2000_0000;
const QUERY_CUSTOM: u32 = 0xFFFF;
const OPTION_IPV6_FAST_FALLBACK: u32 = 140;
const CALLBACK_SEND_COMPLETE: u32 = 0x0040_0000;
const OPTION_CONTEXT_VALUE: u32 = 45;
const CALLBACK_HEADERS_AVAILABLE: u32 = 0x0002_0000;
const CALLBACK_READ_COMPLETE: u32 = 0x0008_0000;
const CALLBACK_REQUEST_ERROR: u32 = 0x0020_0000;
const CALLBACK_HANDLE_CLOSING: u32 = 0x0000_0800;
const NOTIFICATIONS: u32 = CALLBACK_SEND_COMPLETE
   | CALLBACK_HEADERS_AVAILABLE
   | CALLBACK_READ_COMPLETE
   | CALLBACK_REQUEST_ERROR
   | CALLBACK_HANDLE_CLOSING;
const READ_CHUNK: usize = 64 << 10;

#[link(name = "winhttp")]
unsafe extern "system" {
   fn WinHttpOpen(
      agent: *const u16,
      access: u32,
      proxy: *const u16,
      bypass: *const u16,
      flags: u32,
   ) -> *mut c_void;
   fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
   fn WinHttpSetTimeouts(
      handle: *mut c_void,
      resolve: i32,
      connect: i32,
      send: i32,
      receive: i32,
   ) -> i32;
   fn WinHttpSetOption(handle: *mut c_void, option: u32, buffer: *const c_void, len: u32) -> i32;
   fn WinHttpConnect(
      session: *mut c_void,
      host: *const u16,
      port: u16,
      reserved: u32,
   ) -> *mut c_void;
   fn WinHttpOpenRequest(
      connect: *mut c_void,
      verb: *const u16,
      object: *const u16,
      version: *const u16,
      referrer: *const u16,
      accept: *const *const u16,
      flags: u32,
   ) -> *mut c_void;
   fn WinHttpSendRequest(
      request: *mut c_void,
      headers: *const u16,
      headers_len: u32,
      body: *const c_void,
      body_len: u32,
      total_len: u32,
      context: usize,
   ) -> i32;
   fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
   fn WinHttpQueryHeaders(
      request: *mut c_void,
      level: u32,
      name: *const u16,
      buffer: *mut c_void,
      len: *mut u32,
      index: *mut u32,
   ) -> i32;
   fn WinHttpReadData(request: *mut c_void, buffer: *mut c_void, len: u32, read: *mut u32) -> i32;
   fn WinHttpSetStatusCallback(
      session: *mut c_void,
      callback: Option<StatusCallback>,
      flags: u32,
      reserved: usize,
   ) -> usize;
}

#[repr(C)]
struct AsyncResult {
   result: usize,
   error:  u32,
}

type StatusCallback = unsafe extern "system" fn(*mut c_void, usize, u32, *mut c_void, u32);

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn FormatMessageW(
      flags: u32,
      source: *const c_void,
      id: u32,
      language: u32,
      buffer: *mut u16,
      size: u32,
      args: *const c_void,
   ) -> u32;
}

struct Handle(*mut c_void);

impl Handle {
   fn new(raw: *mut c_void, call: &str) -> Result<Self> {
      if raw.is_null() {
         return Err(Transport(format!("{call}: {}", last_error())));
      }
      Ok(Self(raw))
   }
}

impl Drop for Handle {
   fn drop(&mut self) {
      // SAFETY: a live handle this guard owns.
      unsafe { WinHttpCloseHandle(self.0) };
   }
}

fn check(ok: i32, call: &str) -> Result<()> {
   if ok == 0 {
      return Err(Transport(format!("{call}: {}", last_error())));
   }
   Ok(())
}

/// The thread's last error. `WinHTTP` words its codes (12000 to 12999) in the
/// message table of `winhttp.dll`, which `io::Error` never reads.
fn last_error() -> String {
   const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0200;
   const FORMAT_MESSAGE_FROM_HMODULE: u32 = 0x0800;

   let err = io::Error::last_os_error();
   let Some(code) = err
      .raw_os_error()
      .filter(|code| (12000..13000).contains(code))
   else {
      return err.to_string();
   };
   let module = wide("winhttp.dll");
   let mut text = [0u16; 512];
   // SAFETY: winhttp.dll is linked so the module handle is live, and `text` holds
   // the 512 units passed as its size.
   let len = unsafe {
      FormatMessageW(
         FORMAT_MESSAGE_FROM_HMODULE | FORMAT_MESSAGE_IGNORE_INSERTS,
         GetModuleHandleW(module.as_ptr()),
         code.cast_unsigned(),
         0,
         text.as_mut_ptr(),
         512,
         ptr::null(),
      )
   };
   text
      .get(..len as usize)
      .filter(|words| !words.is_empty())
      .map_or_else(
         || err.to_string(),
         |words| {
            format!(
               "{} (os error {code})",
               String::from_utf16_lossy(words).trim_end()
            )
         },
      )
}

fn wide(text: &str) -> Vec<u16> {
   text.encode_utf16().chain([0]).collect()
}

struct CallbackState {
   inner:  Mutex<CallbackInner>,
   done:   Condvar,
   buffer: UnsafeCell<Box<[u8]>>,
}

struct CallbackInner {
   /// Completions received and not yet consumed by their phase, as a bitmask.
   seen:  u32,
   error: Option<u32>,
   read:  usize,
}

// SAFETY: WinHTTP writes `buffer` before the callback publishes `seen` under
// `inner`, and `get` reads it only after acquiring `inner`.
unsafe impl Sync for CallbackState {}

impl CallbackState {
   fn new() -> Self {
      Self {
         inner:  Mutex::new(CallbackInner {
            seen:  0,
            error: None,
            read:  0,
         }),
         done:   Condvar::new(),
         buffer: UnsafeCell::new(vec![0; READ_CHUNK].into_boxed_slice()),
      }
   }

   fn wait(
      &self,
      expected: u32,
      limit: Duration,
      cancel: Option<&AtomicBool>,
      url: &str,
      what: &str,
   ) -> Result<usize> {
      let started = Instant::now();
      let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
      loop {
         if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(Error::Canceled);
         }
         let left = limit.saturating_sub(started.elapsed());
         if left.is_zero() {
            return Err(Transport(format!(
               "{url} took over {} s in {what}",
               limit.as_secs()
            )));
         }
         if let Some(code) = inner.error {
            return Err(Transport(format!(
               "{url}: {what} failed with WinHTTP error {code}"
            )));
         }
         if inner.seen & expected != 0 {
            inner.seen &= !expected;
            return Ok(inner.read);
         }
         inner = self
            .done
            .wait_timeout(inner, left.min(Duration::from_millis(100)))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
      }
   }
}

fn note_status(state: &CallbackState, status: u32, info: *mut c_void, len: u32) {
   let mut inner = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
   match status {
      CALLBACK_SEND_COMPLETE | CALLBACK_HEADERS_AVAILABLE | CALLBACK_READ_COMPLETE => {
         if status == CALLBACK_READ_COMPLETE {
            // READ_COMPLETE reports the byte count in `len`; the bytes are
            // already in the buffer handed to WinHttpReadData.
            inner.read = len as usize;
         }
         inner.seen |= status;
      },
      CALLBACK_REQUEST_ERROR => {
         // SAFETY: REQUEST_ERROR supplies an `AsyncResult` in `info`.
         let result = unsafe { &*info.cast::<AsyncResult>() };
         inner.error = Some(result.error);
      },
      _ => {},
   }
   drop(inner);
   state.done.notify_all();
}

unsafe extern "system" fn on_status(
   _handle: *mut c_void,
   context: usize,
   status: u32,
   info: *mut c_void,
   len: u32,
) {
   if context == 0 {
      return;
   }
   // SAFETY: the context comes from an `Arc::into_raw` held by the request
   // until HANDLE_CLOSING. Increment before using it so this callback keeps
   // the state alive even if `get` has already returned.
   unsafe { Arc::increment_strong_count(context as *const CallbackState) };
   // SAFETY: the increment above gives this callback its own reference.
   let state = unsafe { Arc::from_raw(context as *const CallbackState) };
   note_status(&state, status, info, len);
   if status == CALLBACK_HANDLE_CLOSING {
      // SAFETY: release the reference the request held for its callbacks.
      // No callback follows HANDLE_CLOSING.
      unsafe { drop(Arc::from_raw(context as *const CallbackState)) };
   }
}

/// A worker downloads every range from the same URL. Drop its connection
/// before closing the session.
pub struct Client<'a> {
   target:   Target<'a>,
   connect:  Handle,
   _session: Handle,
   limit:    Duration,
}

impl<'a> Client<'a> {
   pub fn new(url: &'a str, limit: Duration) -> Result<Self> {
      let target = Target::parse(url)?;
      let agent = wide("Sunbird");
      // SAFETY: `agent` is NUL-terminated.
      let session = Handle::new(
         unsafe {
            WinHttpOpen(
               agent.as_ptr(),
               ACCESS_TYPE_AUTOMATIC_PROXY,
               ptr::null(),
               ptr::null(),
               FLAG_ASYNC,
            )
         },
         "WinHttpOpen",
      )?;
      // SAFETY: a live session and a callback with the documented signature.
      if unsafe { WinHttpSetStatusCallback(session.0, Some(on_status), NOTIFICATIONS, 0) }
         == usize::MAX
      {
         return Err(Transport(format!(
            "WinHttpSetStatusCallback: {}",
            last_error()
         )));
      }
      let timeout_ms = i32::try_from(limit.as_millis()).unwrap_or(i32::MAX);
      // SAFETY: the session is live, with millisecond timeouts.
      check(
         unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) },
         "WinHttpSetTimeouts",
      )?;
      let fast_fallback = 1u32;
      // Older Windows rejects the option, so the result is ignored.
      // SAFETY: a live session and a 4-byte BOOL.
      unsafe {
         WinHttpSetOption(
            session.0,
            OPTION_IPV6_FAST_FALLBACK,
            (&raw const fast_fallback).cast(),
            4,
         );
      }
      let host = wide(target.host);
      // SAFETY: the session is live and host is NUL-terminated.
      let connect = Handle::new(
         unsafe { WinHttpConnect(session.0, host.as_ptr(), target.port, 0) },
         "WinHttpConnect",
      )?;
      Ok(Self {
         target,
         connect,
         _session: session,
         limit,
      })
   }
}

struct Target<'url> {
   secure: bool,
   host:   &'url str,
   port:   u16,
   path:   &'url str,
   url:    &'url str,
}

impl<'url> Target<'url> {
   fn parse(url: &'url str) -> Result<Self> {
      let (secure, rest) = match url.split_once("://") {
         Some(("https", rest)) => (true, rest),
         Some(("http", rest)) => (false, rest),
         _ => return Err(Invalid(format!("{url} is not an http(s) URL"))),
      };
      let (authority, path) = rest.find('/').map_or((rest, "/"), |at| rest.split_at(at));
      // WinHTTP connects to a bare host and port. A query with no path, a
      // user, or an empty authority is refused here instead of handed to it.
      if authority.is_empty() || authority.contains(['?', '#', '@']) {
         return Err(Invalid(format!("{url} has no plain host")));
      }
      // Bracketed IPv6 must be split at ']' before looking for a port:
      // its address itself contains colons.
      let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
         let Some(close) = bracketed.find(']') else {
            return Err(Invalid(format!("{url} has an invalid bracketed IPv6 host")));
         };
         let host = &bracketed[..close];
         let suffix = &bracketed[close + 1..];
         let port = if suffix.is_empty() {
            if secure { 443 } else { 80 }
         } else if let Some(port) = suffix.strip_prefix(':') {
            port
               .parse::<u16>()
               .map_err(|_| Invalid("invalid URL port".to_owned()))?
         } else {
            return Err(Invalid(format!("{url} has an invalid authority suffix")));
         };
         (host, port)
      } else {
         match authority.rsplit_once(':') {
            Some((host, port)) => {
               if host.contains(':') {
                  return Err(Invalid(format!("{url} has an unbracketed IPv6 host")));
               }
               (
                  host,
                  port
                     .parse::<u16>()
                     .map_err(|_| Invalid("invalid URL port".to_owned()))?,
               )
            },
            None => (authority, if secure { 443 } else { 80 }),
         }
      };
      if host.is_empty() {
         return Err(Invalid(format!("{url} has no host")));
      }
      Ok(Self {
         secure,
         host,
         port,
         path,
         url,
      })
   }
}

/// Each send, response and read gets its own timeout, so a transfer that
/// keeps receiving data has no whole-file deadline.
#[expect(
   clippy::too_many_lines,
   reason = "one WinHTTP request, opened to closed"
)]
pub fn get(
   client: &Client<'_>,
   cancel: Option<&AtomicBool>,
   cap: usize,
   range: Option<(u64, u64)>,
   mut sink: impl FnMut(&[u8], Option<u64>) -> Result<()>,
) -> Result<()> {
   if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
      return Err(Error::Canceled);
   }
   let target = &client.target;
   let url = target.url;
   let limit = client.limit;
   let connect = &client.connect;
   let (verb, path) = (wide("GET"), wide(target.path));
   // SAFETY: a live connection and NUL-terminated strings.
   let raw_request = unsafe {
      WinHttpOpenRequest(
         connect.0,
         verb.as_ptr(),
         path.as_ptr(),
         ptr::null(),
         ptr::null(),
         ptr::null(),
         if target.secure { FLAG_SECURE } else { 0 },
      )
   };
   if raw_request.is_null() {
      return Err(Transport(format!("WinHttpOpenRequest: {}", last_error())));
   }
   let state = Arc::new(CallbackState::new());
   // SAFETY: `context` belongs to the callbacks and is released at
   // HANDLE_CLOSING; `request` keeps its own reference until the request closes.
   let context = Arc::into_raw(Arc::clone(&state)) as usize;
   let request = Handle(raw_request);
   // Completion callbacks use the handle's context value, so set it on the
   // request as well as passing it to WinHttpSendRequest.
   // SAFETY: a live request and a buffer holding one DWORD_PTR.
   let context_set = unsafe {
      WinHttpSetOption(
         request.0,
         OPTION_CONTEXT_VALUE,
         (&raw const context).cast(),
         u32::try_from(size_of::<usize>()).unwrap_or(u32::MAX),
      )
   };
   if context_set == 0 {
      // WinHTTP did not accept the context, so no HANDLE_CLOSING callback
      // owns this reference. Reclaim it before dropping the request.
      // SAFETY: this is the raw Arc reference created immediately above; it
      // has not been transferred to WinHTTP because setting the option failed.
      unsafe { drop(Arc::from_raw(context as *const CallbackState)) };
      return Err(Transport(format!("WinHttpSetOption: {}", last_error())));
   }
   let headers = range.map(|(from, to)| wide(&format!("Range: bytes={from}-{to}")));
   // SAFETY: a live request, no body, headers NUL-terminated (a length of -1
   // says so) or none, and a live callback context.
   check(
      unsafe {
         WinHttpSendRequest(
            request.0,
            headers.as_ref().map_or(ptr::null(), Vec::as_ptr),
            if headers.is_some() { u32::MAX } else { 0 },
            ptr::null(),
            0,
            0,
            context,
         )
      },
      "WinHttpSendRequest",
   )?;
   state.wait(
      CALLBACK_SEND_COMPLETE,
      limit,
      cancel,
      url,
      "WinHttpSendRequest",
   )?;
   // SAFETY: the request was sent.
   check(
      unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) },
      "WinHttpReceiveResponse",
   )?;
   state.wait(
      CALLBACK_HEADERS_AVAILABLE,
      limit,
      cancel,
      url,
      "WinHttpReceiveResponse",
   )?;

   let mut status = 0u32;
   let mut len = 4u32;
   // SAFETY: `status` holds the `len` bytes the numeric query writes.
   check(
      unsafe {
         WinHttpQueryHeaders(
            request.0,
            QUERY_STATUS_CODE_NUMBER,
            ptr::null(),
            (&raw mut status).cast(),
            &raw mut len,
            ptr::null_mut(),
         )
      },
      "WinHttpQueryHeaders",
   )?;
   // A server that ignores the range answers 200 with the whole file.
   if (range.is_some() && status != 206) || !(200..300).contains(&status) {
      return Err(Error::Status {
         url: url.to_owned(),
         status,
      });
   }
   let size = if let Some((from, to)) = range {
      let name = wide("Content-Range");
      let mut text = [0u16; 128];
      let mut len = u32::try_from(size_of_val(&text)).unwrap_or(0);
      // SAFETY: `name` is NUL-terminated and `text` holds the `len` bytes the
      // query may write.
      let found = unsafe {
         WinHttpQueryHeaders(
            request.0,
            QUERY_CUSTOM,
            name.as_ptr(),
            text.as_mut_ptr().cast(),
            &raw mut len,
            ptr::null_mut(),
         )
      };
      if found == 0 {
         return Err(Invalid(format!("{url} sent no Content-Range")));
      }
      let text = String::from_utf16_lossy(&text[..len as usize / 2]);
      Some(
         super::range_size(&text, from, to)
            .ok_or_else(|| Invalid(format!("{url}: Content-Range {text}")))?,
      )
   } else {
      let mut content_length = 0u32;
      let mut len = 4u32;
      // SAFETY: `content_length` holds the `len` bytes the numeric query writes.
      let found = unsafe {
         WinHttpQueryHeaders(
            request.0,
            QUERY_CONTENT_LENGTH_NUMBER,
            ptr::null(),
            (&raw mut content_length).cast(),
            &raw mut len,
            ptr::null_mut(),
         )
      };
      (found != 0).then_some(u64::from(content_length))
   };

   sink(&[], size)?;
   let mut total = 0usize;
   loop {
      // SAFETY: the boxed buffer lives in `state` through HANDLE_CLOSING.
      let buffer = unsafe { (*state.buffer.get()).as_mut_ptr() };
      // SAFETY: a live request with a buffer that outlives the read. An async
      // read reports its length through READ_COMPLETE, not an out parameter.
      check(
         unsafe {
            WinHttpReadData(
               request.0,
               buffer.cast(),
               u32::try_from(READ_CHUNK).unwrap_or(u32::MAX),
               ptr::null_mut(),
            )
         },
         "WinHttpReadData",
      )?;
      let read = state.wait(
         CALLBACK_READ_COMPLETE,
         limit,
         cancel,
         url,
         "WinHttpReadData",
      )?;

      // SAFETY: WinHTTP wrote `read` bytes into `buffer` before publishing
      // READ_COMPLETE, which `wait` synchronized with.
      let chunk = unsafe { slice::from_raw_parts(buffer, read) };
      if read == 0 {
         return Ok(());
      }
      total = total.saturating_add(read);
      if total > cap {
         return Err(Invalid(format!("{url} is larger than {cap} bytes")));
      }
      sink(chunk, size)?;
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   #[test]
   fn parses_the_urls_the_launcher_fetches() {
      let loader =
         Target::parse("https://assets.sunbird.tools/plugins/phoenix-windows-x86_64.dll").unwrap();
      assert!(loader.secure);
      assert_eq!(loader.host, "assets.sunbird.tools");
      assert_eq!(loader.port, 443);
      assert_eq!(loader.path, "/plugins/phoenix-windows-x86_64.dll");

      let local = Target::parse("http://127.0.0.1:8765/version.json").unwrap();
      assert!(!local.secure);
      assert_eq!((local.host, local.port), ("127.0.0.1", 8765));
      assert_eq!(local.path, "/version.json");

      let bare = Target::parse("https://127.0.0.1").unwrap();
      assert_eq!((bare.host, bare.port, bare.path), ("127.0.0.1", 443, "/"));

      let v6 = Target::parse("https://[::1]:8443/x").unwrap();
      assert_eq!((v6.host, v6.port), ("::1", 8443));

      let bare_v6 = Target::parse("https://[::1]/version.json").unwrap();
      assert_eq!((bare_v6.host, bare_v6.port), ("::1", 443));
      assert_eq!(bare_v6.path, "/version.json");
   }

   #[test]
   fn refuses_urls_winhttp_cannot_connect_to() {
      for bad in [
         "ftp://assets.sunbird.tools/version.json",
         "https:///version.json",
         "https://assets.sunbird.tools?x=1",
         "https://user@assets.sunbird.tools/version.json",
         "https://[]/x",
         "https://[::1]junk/x",
         "https://2001:db8::1/x",
      ] {
         assert!(Target::parse(bad).is_err(), "{bad}");
      }
   }
}

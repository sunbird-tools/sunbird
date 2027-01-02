//! HTTP through Windows' native `WinHTTP` stack (`winhttp.dll`), using the
//! system's TLS certificates, proxy, and VPN without bundling TLS libraries.

use std::{
   ffi::c_void,
   io,
   ptr,
};

use phoenix_runtime::fetch::{
   FetchError,
   LIMIT,
   Request,
   Response,
   TIMEOUT_MS,
};

const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_ADDREQ_FLAG_ADD: u32 = 0x2000_0000;
const WINHTTP_ADDREQ_FLAG_REPLACE: u32 = 0x8000_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
const WINHTTP_OPTION_IPV6_FAST_FALLBACK: u32 = 140;
const INTERNET_SCHEME_HTTP: i32 = 1;
const INTERNET_SCHEME_HTTPS: i32 = 2;
const UPLOAD_CHUNK_LEN: u32 = 256 << 10;
const UPLOAD_TIMEOUT_MS: i32 = 60_000;

#[repr(C)]
struct UrlComponents {
   struct_size:    u32,
   scheme:         *mut u16,
   scheme_len:     u32,
   scheme_kind:    i32,
   host_name:      *mut u16,
   host_name_len:  u32,
   port:           u16,
   user_name:      *mut u16,
   user_name_len:  u32,
   password:       *mut u16,
   password_len:   u32,
   url_path:       *mut u16,
   url_path_len:   u32,
   extra_info:     *mut u16,
   extra_info_len: u32,
}

#[link(name = "winhttp")]
unsafe extern "system" {
   fn WinHttpOpen(
      agent: *const u16,
      access_type: u32,
      proxy: *const u16,
      proxy_bypass: *const u16,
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
   fn WinHttpCrackUrl(
      url: *const u16,
      url_len: u32,
      flags: u32,
      components: *mut UrlComponents,
   ) -> i32;
   fn WinHttpConnect(
      session: *mut c_void,
      server_name: *const u16,
      port: u16,
      reserved: u32,
   ) -> *mut c_void;
   fn WinHttpOpenRequest(
      connect: *mut c_void,
      verb: *const u16,
      object_name: *const u16,
      version: *const u16,
      referrer: *const u16,
      accept_types: *const *const u16,
      flags: u32,
   ) -> *mut c_void;
   fn WinHttpAddRequestHeaders(
      request: *mut c_void,
      headers: *const u16,
      headers_len: u32,
      modifiers: u32,
   ) -> i32;
   fn WinHttpSendRequest(
      request: *mut c_void,
      headers: *const u16,
      headers_len: u32,
      optional: *const c_void,
      optional_len: u32,
      total_len: u32,
      context: usize,
   ) -> i32;
   fn WinHttpWriteData(
      request: *mut c_void,
      buffer: *const c_void,
      to_write: u32,
      written: *mut u32,
   ) -> i32;
   fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
   fn WinHttpQueryHeaders(
      request: *mut c_void,
      info_level: u32,
      name: *const u16,
      buffer: *mut c_void,
      buffer_len: *mut u32,
      index: *mut u32,
   ) -> i32;
   fn WinHttpQueryDataAvailable(request: *mut c_void, available: *mut u32) -> i32;
   fn WinHttpReadData(
      request: *mut c_void,
      buffer: *mut c_void,
      to_read: u32,
      read: *mut u32,
   ) -> i32;
}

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

impl Drop for Handle {
   fn drop(&mut self) {
      if !self.0.is_null() {
         // SAFETY: `self.0` is a valid WinHTTP handle owned by this guard.
         unsafe { WinHttpCloseHandle(self.0) };
      }
   }
}

fn wide(text: &str) -> Vec<u16> {
   text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn os_err(url: &str, context: &str) -> FetchError {
   FetchError::Platform {
      url:     url.to_owned(),
      message: format!("{context}: {}", last_error()),
   }
}

/// The thread's last error. `WinHTTP` words its codes (12000 to 12999) in the message table of
/// `winhttp.dll`, which `io::Error` never reads.
fn last_error() -> String {
   const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0200;
   const FORMAT_MESSAGE_FROM_HMODULE: u32 = 0x0800;

   let err = io::Error::last_os_error();
   let Some(code) = err.raw_os_error().filter(|code| (12000..13000).contains(code)) else {
      return err.to_string();
   };
   let module = wide("winhttp.dll");
   let mut text = [0u16; 512];
   // SAFETY: winhttp.dll is linked so the module handle is live, and `text` holds the 512 units
   // passed as its size.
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
         |words| format!("{} (os error {code})", String::from_utf16_lossy(words).trim_end()),
      )
}

fn write_upload_chunks(
   url: &str,
   body: &[u8],
   mut write: impl FnMut(&[u8]) -> Result<usize, FetchError>,
   mut progress: impl FnMut(usize, usize),
) -> Result<(), FetchError> {
   let mut sent = 0;
   for chunk in body.chunks(UPLOAD_CHUNK_LEN as usize) {
      let mut remaining = chunk;
      while !remaining.is_empty() {
         let written = write(remaining)?;
         if written == 0 || written > remaining.len() {
            return Err(FetchError::Platform {
               url:     url.to_owned(),
               message: format!("WinHttpWriteData: invalid write count {written}"),
            });
         }
         remaining = &remaining[written..];
         sent += written;
         progress(sent, body.len());
      }
   }
   Ok(())
}

fn send_body(req: &Handle, request: &Request) -> Result<(), FetchError> {
   let url = request.url.as_str();
   let body = request.body.as_deref().unwrap_or_default();
   let body_len = u32::try_from(body.len()).map_err(|_| {
      FetchError::TooLarge {
         url: url.to_owned(),
      }
   })?;
   // Request bodies passed directly to WinHTTP can be replayed on redirects.
   #[cfg(target_arch = "x86_64")]
   let progress: Option<fn(usize, usize)> = (!request.follow_redirects
      && request.method.eq_ignore_ascii_case("PUT")
      && crate::clip_uploader::upload_active())
   .then_some(crate::clip_uploader::progress);
   #[cfg(not(target_arch = "x86_64"))]
   let progress: Option<fn(usize, usize)> = None;

   let stream = progress.is_some() && body_len > UPLOAD_CHUNK_LEN;
   let (initial_ptr, initial_len) = if stream {
      // SAFETY: `req.0` is a live request handle.
      if unsafe {
         WinHttpSetTimeouts(
            req.0,
            TIMEOUT_MS,
            TIMEOUT_MS,
            UPLOAD_TIMEOUT_MS,
            UPLOAD_TIMEOUT_MS,
         )
      } == 0
      {
         return Err(os_err(url, "WinHttpSetTimeouts"));
      }
      (ptr::null(), 0)
   } else {
      (body.as_ptr().cast(), body_len)
   };
   // SAFETY: `initial_ptr` is null or points to `initial_len` bytes held by the
   // caller through response receipt. `body_len` gives WinHTTP the full
   // Content-Length.
   if unsafe { WinHttpSendRequest(req.0, ptr::null(), 0, initial_ptr, initial_len, body_len, 0) }
      == 0
   {
      return Err(os_err(url, "WinHttpSendRequest"));
   }
   if let Some(progress) = progress {
      if stream {
         write_upload_chunks(
            url,
            body,
            |chunk| {
               let mut written = 0u32;
               let len = u32::try_from(chunk.len()).unwrap_or(UPLOAD_CHUNK_LEN);
               // SAFETY: `req.0` is synchronous with a sent request, and
               // `chunk` holds `len` readable bytes throughout the call.
               if unsafe { WinHttpWriteData(req.0, chunk.as_ptr().cast(), len, &raw mut written) }
                  == 0
               {
                  return Err(os_err(url, "WinHttpWriteData"));
               }
               Ok(written as usize)
            },
            progress,
         )?;
      } else if body_len != 0 {
         progress(body.len(), body.len());
      }
   }
   Ok(())
}

#[expect(
   clippy::too_many_lines,
   reason = "one WinHTTP request, opened to closed"
)]
pub fn send(request: &Request) -> Result<Response, FetchError> {
   let url = request.url.as_str();
   let wide_url = wide(url);
   let mut host_buf = vec![0u16; 256];
   let mut path_buf = vec![0u16; wide_url.len().max(256)];
   let mut extra_buf = vec![0u16; wide_url.len().max(256)];

   let mut parts = UrlComponents {
      struct_size:    u32::try_from(size_of::<UrlComponents>()).unwrap_or(0),
      scheme:         ptr::null_mut(),
      scheme_len:     0,
      scheme_kind:    0,
      host_name:      host_buf.as_mut_ptr(),
      host_name_len:  u32::try_from(host_buf.len()).unwrap_or(0),
      port:           0,
      user_name:      ptr::null_mut(),
      user_name_len:  0,
      password:       ptr::null_mut(),
      password_len:   0,
      url_path:       path_buf.as_mut_ptr(),
      url_path_len:   u32::try_from(path_buf.len()).unwrap_or(0),
      extra_info:     extra_buf.as_mut_ptr(),
      extra_info_len: u32::try_from(extra_buf.len()).unwrap_or(0),
   };

   // SAFETY: `wide_url` is NUL-terminated and all output buffers are valid.
   if unsafe { WinHttpCrackUrl(wide_url.as_ptr(), 0, 0, &raw mut parts) } == 0 {
      return Err(FetchError::NotHttp {
         url: url.to_owned(),
      });
   }
   let secure = match parts.scheme_kind {
      INTERNET_SCHEME_HTTPS => true,
      INTERNET_SCHEME_HTTP => false,
      _ => {
         return Err(FetchError::NotHttp {
            url: url.to_owned(),
         });
      },
   };
   host_buf.truncate(parts.host_name_len as usize);
   host_buf.push(0);

   let mut full_path =
      Vec::with_capacity(parts.url_path_len as usize + parts.extra_info_len as usize + 2);
   if parts.url_path_len == 0 {
      full_path.push(u16::from(b'/'));
   } else {
      full_path.extend_from_slice(&path_buf[..parts.url_path_len as usize]);
   }
   full_path.extend_from_slice(&extra_buf[..parts.extra_info_len as usize]);
   full_path.push(0);

   let agent = wide("Sunbird");
   // SAFETY: WinHTTP session lifecycle managed by RAII `Handle`.
   let session = Handle(unsafe {
      WinHttpOpen(
         agent.as_ptr(),
         WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
         ptr::null(),
         ptr::null(),
         0,
      )
   });
   if session.0.is_null() {
      return Err(os_err(url, "WinHttpOpen"));
   }
   // SAFETY: `session.0` is a live session handle.
   if unsafe { WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS) } == 0
   {
      return Err(os_err(url, "WinHttpSetTimeouts"));
   }
   let fast_fallback = 1u32;
   // Older Windows rejects the option, so the result is ignored.
   // SAFETY: `session.0` is a live session handle and `fast_fallback` is a 4-byte BOOL.
   unsafe {
      WinHttpSetOption(
         session.0,
         WINHTTP_OPTION_IPV6_FAST_FALLBACK,
         (&raw const fast_fallback).cast(),
         4,
      );
   }

   // SAFETY: `host_buf` is NUL-terminated UTF-16.
   let conn = Handle(unsafe { WinHttpConnect(session.0, host_buf.as_ptr(), parts.port, 0) });
   if conn.0.is_null() {
      return Err(os_err(url, "WinHttpConnect"));
   }

   let verb = wide(&request.method);
   let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
   // SAFETY: `verb` and `full_path` are NUL-terminated UTF-16.
   let req = Handle(unsafe {
      WinHttpOpenRequest(
         conn.0,
         verb.as_ptr(),
         full_path.as_ptr(),
         ptr::null(),
         ptr::null(),
         ptr::null(),
         flags,
      )
   });
   if req.0.is_null() {
      return Err(os_err(url, "WinHttpOpenRequest"));
   }
   if !request.follow_redirects {
      let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
      // SAFETY: `req.0` is a live request handle and `policy` is a DWORD.
      let set = unsafe {
         WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const policy).cast(),
            4,
         )
      };
      if set == 0 {
         return Err(os_err(url, "WinHttpSetOption"));
      }
   }

   for (name, value) in &request.headers {
      let line = wide(&format!("{name}: {value}\r\n"));
      let len = u32::try_from(line.len().saturating_sub(1)).unwrap_or(0);
      // SAFETY: `req.0` is valid and `line` has `len` UTF-16 code units.
      if unsafe {
         WinHttpAddRequestHeaders(
            req.0,
            line.as_ptr(),
            len,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
         )
      } == 0
      {
         return Err(os_err(url, "WinHttpAddRequestHeaders"));
      }
   }

   send_body(&req, request)?;
   // SAFETY: `req.0` has a sent request.
   if unsafe { WinHttpReceiveResponse(req.0, ptr::null_mut()) } == 0 {
      return Err(os_err(url, "WinHttpReceiveResponse"));
   }

   let mut status = 0u32;
   let mut status_size = u32::try_from(size_of::<u32>()).unwrap_or(4);
   // SAFETY: `status` is 4 bytes matching `status_size`.
   if unsafe {
      WinHttpQueryHeaders(
         req.0,
         WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
         ptr::null(),
         (&raw mut status).cast(),
         &raw mut status_size,
         ptr::null_mut(),
      )
   } == 0
   {
      return Err(os_err(url, "WinHttpQueryHeaders"));
   }

   let mut raw_size = 0u32;
   // SAFETY: a null buffer asks only for the size in bytes, and fails with
   // `ERROR_INSUFFICIENT_BUFFER`.
   unsafe {
      WinHttpQueryHeaders(
         req.0,
         WINHTTP_QUERY_RAW_HEADERS_CRLF,
         ptr::null(),
         ptr::null_mut(),
         &raw mut raw_size,
         ptr::null_mut(),
      );
   }
   if raw_size == 0 {
      return Err(os_err(url, "WinHttpQueryHeaders"));
   }
   let mut raw = vec![0u16; (raw_size as usize).div_ceil(2)];
   // SAFETY: `raw` holds `raw_size` writable bytes.
   if unsafe {
      WinHttpQueryHeaders(
         req.0,
         WINHTTP_QUERY_RAW_HEADERS_CRLF,
         ptr::null(),
         raw.as_mut_ptr().cast(),
         &raw mut raw_size,
         ptr::null_mut(),
      )
   } == 0
   {
      return Err(os_err(url, "WinHttpQueryHeaders"));
   }
   raw.truncate(raw_size as usize / 2);
   let headers: Vec<_> = String::from_utf16_lossy(&raw)
      .split("\r\n")
      .skip(1)
      .filter_map(|line| line.split_once(':'))
      .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
      .collect();

   let mut body = Vec::new();
   loop {
      let mut available = 0u32;
      // SAFETY: `req.0` has a received response.
      if unsafe { WinHttpQueryDataAvailable(req.0, &raw mut available) } == 0 {
         return Err(os_err(url, "WinHttpQueryDataAvailable"));
      }
      if available == 0 {
         break;
      }
      let chunk_len = (available as usize).min(64 << 10);
      let start = body.len();
      if start.saturating_add(chunk_len) > LIMIT {
         return Err(FetchError::TooLarge {
            url: url.to_owned(),
         });
      }
      body.resize(start + chunk_len, 0);
      let mut read = 0u32;
      // SAFETY: `body[start..]` has `chunk_len` writable bytes.
      if unsafe {
         WinHttpReadData(
            req.0,
            body[start..].as_mut_ptr().cast(),
            u32::try_from(chunk_len).unwrap_or(64 << 10),
            &raw mut read,
         )
      } == 0
      {
         return Err(os_err(url, "WinHttpReadData"));
      }
      body.truncate(start + read as usize);
      if read == 0 {
         break;
      }
   }

   if !request.method.eq_ignore_ascii_case("HEAD")
      && !matches!(status, 204 | 304)
      && !headers.iter().any(|(name, _)| {
         name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("content-encoding")
      })
      && let Some((_, length)) = headers
         .iter()
         .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
      && let Ok(expected) = length.parse::<u64>()
      && expected != body.len() as u64
   {
      return Err(FetchError::Platform {
         url:     url.to_owned(),
         message: format!("expected {expected} bytes, received {}", body.len()),
      });
   }

   Ok(Response {
      status: i32::try_from(status).unwrap_or(0),
      headers,
      body,
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn upload_chunks_resume_after_partial_writes() {
      let chunk_len = UPLOAD_CHUNK_LEN as usize;
      let total = chunk_len + 11;
      let mut body = vec![3; total];
      body[2..chunk_len].fill(5);
      body[chunk_len..].fill(7);
      let mut sent = Vec::new();
      let mut writes = Vec::new();
      let mut progress = Vec::new();
      write_upload_chunks(
         "",
         &body,
         |chunk| {
            writes.push(chunk.len());
            let written = if writes.len() == 1 { 2 } else { chunk.len() };
            sent.extend_from_slice(&chunk[..written]);
            Ok(written)
         },
         |sent, total| progress.push((sent, total)),
      )
      .unwrap();
      assert_eq!(sent, body);
      assert_eq!(writes, [chunk_len, chunk_len - 2, 11]);
      assert_eq!(progress, [(2, total), (chunk_len, total), (total, total)]);
   }

   #[test]
   fn upload_chunks_stop_on_write_error() {
      let mut calls = 0;
      let mut progress = Vec::new();
      let result = write_upload_chunks(
         "",
         &[1, 2, 3],
         |_| {
            calls += 1;
            if calls == 1 {
               Ok(2)
            } else {
               Err(FetchError::Platform {
                  url:     String::new(),
                  message: "connection reset".to_owned(),
               })
            }
         },
         |sent, total| progress.push((sent, total)),
      );
      assert!(
         matches!(result, Err(FetchError::Platform { message, .. }) if message == "connection reset")
      );
      assert_eq!(calls, 2);
      assert_eq!(progress, [(2, 3)]);
   }

   #[test]
   fn upload_chunks_reject_invalid_write_counts() {
      for written in [0, 2] {
         let result = write_upload_chunks("", &[1], |_| Ok(written), |_, _| panic!("no progress"));
         assert!(
            matches!(result, Err(FetchError::Platform { message, .. }) if message.contains("invalid write count"))
         );
      }
   }

   #[cfg(target_arch = "x86_64")]
   #[test]
   fn sends_large_put_to_loopback() {
      use std::{
         io::{
            BufRead,
            BufReader,
            Read,
            Write,
         },
         net::{
            Ipv4Addr,
            TcpListener,
         },
         thread,
         time::Duration,
      };

      let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
      let addr = listener.local_addr().unwrap();
      let chunk_len = UPLOAD_CHUNK_LEN as usize;
      let mut body = vec![1; 2 * chunk_len + 17];
      body[chunk_len..2 * chunk_len].fill(2);
      body[2 * chunk_len..].fill(3);
      let total = body.len();
      let server = thread::spawn(move || {
         let (socket, _) = listener.accept().unwrap();
         socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
         let mut stream = BufReader::new(socket);
         let mut line = String::new();
         stream.read_line(&mut line).unwrap();
         assert_eq!(line, "PUT /clip HTTP/1.1\r\n");
         let mut content_len = None;
         loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
               break;
            }
            if let Some((name, value)) = line.split_once(':')
               && name.eq_ignore_ascii_case("content-length")
            {
               content_len = Some(value.trim().parse::<usize>().unwrap());
            }
         }
         assert_eq!(content_len, Some(total));
         let mut received = vec![0; total];
         stream.read_exact(&mut received).unwrap();
         stream
            .get_mut()
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .unwrap();
         received
      });
      let request = Request {
         url:              format!("http://{addr}/clip"),
         method:           "PUT".to_owned(),
         headers:          vec![("Content-Length".to_owned(), total.to_string())],
         body:             Some(body),
         follow_redirects: false,
      };
      let response = crate::clip_uploader::track(total, false, || send(&request)).unwrap();
      assert_eq!(response.status, 204);
      assert_eq!(server.join().unwrap(), request.body.unwrap());
   }
}

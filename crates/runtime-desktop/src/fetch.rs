//! `send` for the platform's HTTP stack, with the OS's TLS certificates
//! instead of a bundled TLS library. `WinHTTP` follows the system proxy,
//! libcurl (the system's own on macOS) the `*_proxy` environment variables.

#[cfg(unix)] pub mod curl;
#[cfg(windows)] mod winhttp;

use std::io::Read;

use phoenix_runtime::fetch::{
   FetchError,
   Request,
   Response,
};

pub fn send(request: &Request) -> Result<Response, FetchError> {
   send_with(request, None)
}

/// [`send`] with `len` bytes read from `body` while they go out, in place of
/// `request.body`.
pub fn upload(request: &Request, body: &mut dyn Read, len: u64) -> Result<Response, FetchError> {
   send_with(request, Some((body, len)))
}

fn send_with(
   request: &Request,
   upload: Option<(&mut dyn Read, u64)>,
) -> Result<Response, FetchError> {
   // A line break would smuggle extra headers in. The value is never echoed,
   // it may be a token.
   if let Some((name, _)) = request.headers.iter().find(|(name, value)| {
      [name, value]
         .iter()
         .any(|part| part.contains(['\r', '\n', '\0']))
   }) {
      return Err(FetchError::Platform {
         url:     request.url.clone(),
         message: format!("header {name} has a line break or NUL"),
      });
   }
   #[cfg(unix)]
   return curl::send(request, upload);
   #[cfg(windows)]
   return winhttp::send(request, upload);
}

#[cfg(test)]
mod tests {
   use std::{
      io::{
         self,
         Write as _,
      },
      net::TcpListener,
      thread,
   };

   use super::*;

   /// Reads one request off `listener` and answers it once its body is there,
   /// or `None` when the body never ends.
   fn receive(listener: &TcpListener) -> Option<(String, Vec<u8>)> {
      let (mut stream, _) = listener.accept().unwrap();
      let mut got = Vec::new();
      let mut chunk = vec![0; 1 << 16];
      loop {
         let read = stream.read(&mut chunk).ok().filter(|&read| read > 0)?;
         got.extend_from_slice(&chunk[..read]);
         let Some(end) = got.windows(4).position(|at| at == b"\r\n\r\n") else {
            continue;
         };
         let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
         let (_, len) = head.split_once("content-length: ")?;
         let len = len.lines().next()?.parse::<usize>().ok()?;
         if got.len() >= end + 4 + len {
            stream
               .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok")
               .unwrap();
            return Some((head, got.split_off(end + 4)));
         }
      }
   }

   #[test]
   fn an_upload_is_what_it_reads_and_ends_when_that_fails() {
      struct Broken;
      impl Read for Broken {
         fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("the file is closed"))
         }
      }

      let listener = TcpListener::bind("127.0.0.1:0").unwrap();
      let request = Request {
         url:              format!("http://{}/clip", listener.local_addr().unwrap()),
         method:           "PUT".to_owned(),
         headers:          vec![("Content-Type".to_owned(), "video/mp4".to_owned())],
         body:             None,
         follow_redirects: false,
      };
      let server = thread::spawn(move || [receive(&listener), receive(&listener)]);
      let body = (0..300_007u32)
         .map(|at| at.to_le_bytes()[at as usize % 3])
         .collect::<Vec<_>>();
      let len = body.len() as u64;

      let answer = upload(&request, &mut &body[..], len).unwrap();
      assert_eq!((answer.status, &answer.body[..]), (201, &b"ok"[..]));
      let Err(err) = upload(&request, &mut (&body[..9]).chain(Broken), len) else {
         panic!("an upload cut short passed");
      };
      assert!(
         err.to_string()
            .ends_with("reading the body: the file is closed"),
         "{err}"
      );

      let [whole, cut] = server.join().unwrap();
      let (head, sent) = whole.unwrap();
      assert!(head.starts_with("put /clip http/1.1"), "{head}");
      assert!(head.contains("content-type: video/mp4"), "{head}");
      assert!(sent == body, "the body changed on its way");
      assert!(
         cut.is_none(),
         "the server took part of a body for all of it"
      );
   }
}

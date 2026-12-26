//! Bounded, ordered Discord package downloads for the launcher and Updater.

use std::{
   collections::BTreeMap,
   fs::File,
   io::{
      self,
      BufWriter,
      Write as _,
   },
   path::Path,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
      mpsc::{
         self,
         RecvTimeoutError,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use sha2::{
   Digest as _,
   Sha256,
};

#[cfg(windows)]
#[path = "http.rs"]
pub mod winhttp;

const CHUNK: u64 = 4 << 20;
const WORKERS: u64 = 4;

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("{url}: HTTP {status}")]
   Status { url: String, status: u32 },
   #[error("{0}")]
   Transport(String),
   #[error("{0}")]
   Invalid(String),
   #[error("canceled")]
   Canceled,
   #[error(transparent)]
   Io(#[from] io::Error),
}

pub fn retry<T>(
   tries: u32,
   cancel: &AtomicBool,
   mut attempt: impl FnMut(u32) -> Result<T, Error>,
) -> Result<T, Error> {
   let mut n = 1;
   loop {
      if cancel.load(Ordering::Relaxed) {
         return Err(Error::Canceled);
      }
      match attempt(n) {
         Err(
            Error::Transport(_)
            | Error::Status {
               status: 408 | 429 | 500..=599,
               ..
            },
         ) if n < tries => {
            let until = Instant::now() + Duration::from_secs(u64::from(n) * 2);
            while Instant::now() < until {
               if cancel.load(Ordering::Relaxed) {
                  return Err(Error::Canceled);
               }
               thread::sleep(
                  until
                     .saturating_duration_since(Instant::now())
                     .min(Duration::from_millis(100)),
               );
            }
            n += 1;
         },
         result => return result,
      }
   }
}

struct Chunk {
   start: u64,
   bytes: Vec<u8>,
}

struct Transfer<'a> {
   url:      &'a str,
   total:    AtomicU64,
   received: AtomicU64,
   stop:     AtomicBool,
}

impl Transfer<'_> {
   fn range(
      &self,
      start: u64,
      #[cfg(windows)] client: &winhttp::Client<'_>,
   ) -> Result<Chunk, Error> {
      let total = self.total.load(Ordering::Relaxed);
      let end = if total == 0 {
         CHUNK
      } else {
         (start + CHUNK).min(total)
      } - 1;
      let mut bytes = Vec::new();
      let sink = |part: &[u8], size: Option<u64>| {
         let size = size.ok_or_else(|| Error::Invalid("missing Content-Range".to_owned()))?;
         if size == 0 || size > super::MAX_SIZE || (total != 0 && total != size) {
            return Err(Error::Invalid(format!(
               "Discord's server says the package is {size} bytes"
            )));
         }
         if total == 0 {
            self.total.store(size, Ordering::Relaxed);
         }
         bytes.extend_from_slice(part);
         self
            .received
            .fetch_add(part.len() as u64, Ordering::Relaxed);
         Ok(())
      };
      #[cfg(windows)]
      let result = winhttp::get(
         client,
         Some(&self.stop),
         usize::try_from(end - start + 1).unwrap_or(usize::MAX),
         Some((start, end)),
         sink,
      );
      #[cfg(target_os = "linux")]
      let result = linux_range(self.url, start, end, &self.stop, sink);
      if let Err(err) = result {
         self
            .received
            .fetch_sub(bytes.len() as u64, Ordering::Relaxed);
         return Err(err);
      }
      if bytes.len() as u64
         != self
            .total
            .load(Ordering::Relaxed)
            .saturating_sub(start)
            .min(CHUNK)
      {
         return Err(Error::Invalid(format!(
            "Discord's server sent {} bytes at {start}",
            bytes.len()
         )));
      }
      Ok(Chunk { start, bytes })
   }
}

#[cfg(target_os = "linux")]
fn linux_range(
   url: &str,
   start: u64,
   end: u64,
   stop: &AtomicBool,
   mut sink: impl FnMut(&[u8], Option<u64>) -> Result<(), Error>,
) -> Result<(), Error> {
   use phoenix_runtime::fetch::{
      FetchError,
      Request,
   };
   let request = Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          vec![("Range".to_owned(), format!("bytes={start}-{end}"))],
      body:             None,
      follow_redirects: true,
   };
   let reply = crate::fetch::curl::send(&request, Some(stop)).map_err(|err| {
      match err {
         FetchError::Platform { .. } => Error::Transport(err.to_string()),
         _ => Error::Invalid(err.to_string()),
      }
   })?;
   if reply.status != 206 {
      return Err(Error::Status {
         url:    request.url,
         status: reply.status.cast_unsigned(),
      });
   }
   let size = reply
      .headers
      .iter()
      .find(|(key, _)| key.eq_ignore_ascii_case("content-range"))
      .and_then(|(_, header)| range_size(header, start, end));
   sink(&reply.body, size)
}

pub fn range_size(header: &str, from: u64, to: u64) -> Option<u64> {
   let (span, size) = header.trim().strip_prefix("bytes ")?.split_once('/')?;
   let (start, end) = span.split_once('-')?;
   let size = size.parse::<u64>().ok()?;
   (start.parse::<u64>().ok()? == from
      && end.parse::<u64>().ok()? == to.min(size.checked_sub(1)?)
      && from < size)
      .then_some(size)
}

/// Keep at most four ranges in flight, including those waiting for an earlier
/// range to finish. Only range zero may discover an unknown package size.
pub fn download(
   url: &str,
   to: &Path,
   size: Option<u64>,
   sha256: Option<&str>,
   cancel: &AtomicBool,
   mut progress: impl FnMut(u64, u64),
) -> Result<(), Error> {
   if size.is_some_and(|n| n == 0 || n > super::MAX_SIZE) {
      return Err(Error::Invalid("invalid Discord package size".to_owned()));
   }
   let transfer = Transfer {
      url,
      total: AtomicU64::new(size.unwrap_or(0)),
      received: AtomicU64::new(0),
      stop: AtomicBool::new(false),
   };
   let mut file = BufWriter::new(File::create(to)?);
   let mut hash = Sha256::new();
   let (jobs, receiver) = mpsc::channel();
   let queue = Mutex::new(receiver);
   thread::scope(|scope| {
      let (results, replies) = mpsc::channel();
      for _ in 0..WORKERS.min(size.unwrap_or(super::MAX_SIZE).div_ceil(CHUNK)) {
         let send = results.clone();
         let work = &queue;
         let task = &transfer;
         scope.spawn(move || {
            #[cfg(windows)]
            let client = match winhttp::Client::new(task.url, Duration::from_secs(60)) {
               Ok(client) => client,
               Err(err) => {
                  let _ = send.send(Err(err));
                  return;
               },
            };
            loop {
               let job = work.lock().unwrap_or_else(PoisonError::into_inner).recv();
               let Ok(start) = job else { return };
               let result = retry(3, &task.stop, |_| {
                  task.range(
                     start,
                     #[cfg(windows)]
                     &client,
                  )
               });
               let failed = result.is_err();
               if send.send(result).is_err() || failed {
                  return;
               }
            }
         });
      }
      drop(results);
      let outcome = (|| {
         let mut next = 0;
         let mut done = 0;
         let mut pending = BTreeMap::new();
         let mut shown = Instant::now();
         let mut high = 0;
         loop {
            if cancel.load(Ordering::Relaxed) {
               return Err(Error::Canceled);
            }
            let total = transfer.total.load(Ordering::Relaxed);
            if total > 0 && done == total {
               progress(total, total);
               return Ok(());
            }
            while (next == 0 || next < total) && next < done + WORKERS * CHUNK {
               jobs
                  .send(next)
                  .map_err(|_| Error::Invalid("download stopped".to_owned()))?;
               next += CHUNK;
            }
            if total > 0 && shown.elapsed() >= Duration::from_millis(100) {
               high = high.max(transfer.received.load(Ordering::Relaxed));
               progress(high, total);
               shown = Instant::now();
            }
            match replies.recv_timeout(Duration::from_millis(100)) {
               Ok(result) => {
                  let chunk = result?;
                  pending.insert(chunk.start, chunk.bytes);
                  while let Some(bytes) = pending.remove(&done) {
                     file.write_all(&bytes)?;
                     hash.update(&bytes);
                     done += bytes.len() as u64;
                  }
               },
               Err(RecvTimeoutError::Timeout) => {},
               Err(RecvTimeoutError::Disconnected) => {
                  return Err(Error::Invalid("download stopped".to_owned()));
               },
            }
         }
      })();
      transfer.stop.store(true, Ordering::Relaxed);
      drop(jobs);
      outcome
   })?;
   file.flush()?;
   if sha256.is_some_and(|expected| !super::hex(&hash.finalize()).eq_ignore_ascii_case(expected)) {
      return Err(Error::Invalid(
         "Discord's package doesn't match its SHA-256".to_owned(),
      ));
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn cancel_interrupts_backoff_and_bad_ranges_never_retry() {
      let flag = AtomicBool::new(false);
      let start = Instant::now();
      let result = retry(3, &flag, |n| {
         assert_eq!(n, 1);
         flag.store(true, Ordering::Relaxed);
         Err::<(), _>(Error::Transport("offline".to_owned()))
      });
      assert!(matches!(result, Err(Error::Canceled)));
      assert!(start.elapsed() < Duration::from_secs(1));
      flag.store(false, Ordering::Relaxed);
      let err = retry(3, &flag, |n| {
         assert_eq!(n, 1);
         Err::<(), _>(Error::Status {
            url:    String::new(),
            status: 416,
         })
      })
      .unwrap_err();
      assert!(matches!(err, Error::Status { status: 416, .. }));
   }

   #[test]
   fn validates_the_full_content_range() {
      assert_eq!(range_size("bytes 0-3/4", 0, 99), Some(4));
      assert_eq!(range_size("bytes 4-7/12", 4, 7), Some(12));
      for bad in [
         "bytes 1-3/4",
         "bytes 0-2/4",
         "bytes 0-3/*",
         "bytes */4",
         "bytes 0-0/0",
      ] {
         assert_eq!(range_size(bad, 0, 3), None);
      }
   }

   #[cfg(windows)]
   #[test]
   fn writes_parallel_ranges_in_order_and_checks_the_pinned_total() {
      use std::{
         fs,
         io::{
            BufRead as _,
            BufReader,
         },
         net::TcpListener,
      };
      let listener = TcpListener::bind("127.0.0.1:0").unwrap();
      let url = format!("http://{}/full.distro", listener.local_addr().unwrap());
      let path = std::env::temp_dir().join(format!("sunbird-range-{}", std::process::id()));
      let server = thread::spawn(move || {
         // Hold range zero until another request arrives.
         let mut held = Vec::new();
         for _ in 0..2 {
            let (socket, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&socket);
            let mut start = 0;
            loop {
               let mut line = String::new();
               assert!(input.read_line(&mut line).unwrap() > 0);
               if line == "\r\n" {
                  break;
               }
               if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                  start = range.split_once('-').unwrap().0.parse::<u64>().unwrap();
               }
            }
            held.push((start, socket));
         }
         held.sort_by_key(|entry| std::cmp::Reverse(entry.0));
         for (start, mut socket) in held {
            let size = CHUNK + 4;
            let len = (size - start).min(CHUNK);
            write!(
               socket,
               "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes \
                {start}-{}/{size}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
               start + len - 1
            )
            .unwrap();
            socket
               .write_all(&vec![u8::from(start != 0); usize::try_from(len).unwrap()])
               .unwrap();
         }
         let (mut socket, _) = listener.accept().unwrap();
         let mut reader = BufReader::new(&socket);
         let mut line = String::new();
         while !line.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
         }
         socket.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/8\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd").unwrap();
      });
      let mut expected = vec![0; usize::try_from(CHUNK).unwrap()];
      expected.extend_from_slice(&[1; 4]);
      let hash = crate::distro::hex(&Sha256::digest(&expected));
      let cancel = AtomicBool::new(false);
      let mut high = 0;
      download(
         &url,
         &path,
         Some(CHUNK + 4),
         Some(&hash),
         &cancel,
         |done, size| {
            assert!(done >= high && done <= size);
            high = done;
         },
      )
      .unwrap();
      assert_eq!(high, CHUNK + 4);
      assert_eq!(fs::read(&path).unwrap(), expected);
      let err = download(&url, &path, Some(4), None, &cancel, |_, _| {}).unwrap_err();
      assert!(err.to_string().contains("8 bytes"));
      server.join().unwrap();
      fs::remove_file(path).unwrap();
   }
}

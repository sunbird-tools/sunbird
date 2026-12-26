//! Launcher metadata and binary downloads.
use std::{
   fs::File,
   io::{
      BufWriter,
      Write as _,
   },
   path::Path,
   sync::atomic::AtomicBool,
   time::Duration,
};

use crate::distro::ranges::{
   Error,
   winhttp,
};

pub fn text(url: &str, limit: Duration) -> Result<String, Error> {
   let mut body = Vec::new();
   winhttp::get(
      &winhttp::Client::new(url, limit)?,
      None,
      4 << 20,
      None,
      |chunk, _| {
         body.extend_from_slice(chunk);
         Ok(())
      },
   )?;
   String::from_utf8(body).map_err(|_| Error::Invalid("the response is not UTF-8".to_owned()))
}

pub fn file(
   url: &str,
   dest: &Path,
   limit: Duration,
   cancel: &AtomicBool,
   mut progress: impl FnMut(u64, Option<u64>) -> Result<(), Error>,
) -> Result<(), Error> {
   let mut file = BufWriter::new(File::create(dest)?);
   let mut received = 0;
   winhttp::get(
      &winhttp::Client::new(url, limit)?,
      Some(cancel),
      64 << 20,
      None,
      |chunk, size| {
         file.write_all(chunk)?;
         received += chunk.len() as u64;
         progress(received, size)
      },
   )?;
   Ok(file.flush()?)
}

#[cfg(test)]
mod tests {
   use std::{
      fs,
      io::{
         Read as _,
         Write as _,
      },
      net::TcpListener,
      sync::atomic::{
         AtomicBool,
         Ordering,
      },
      thread,
      time::{
         Duration,
         Instant,
      },
   };

   fn start_server(
      body: Vec<u8>,
      pause: Duration,
      tail: Duration,
      length: Option<usize>,
   ) -> (String, thread::JoinHandle<()>) {
      let listener = TcpListener::bind("127.0.0.1:0").unwrap();
      let url = format!("http://{}/phoenix.dll", listener.local_addr().unwrap());
      let server = thread::spawn(move || {
         let (mut stream, _) = listener.accept().unwrap();
         let mut head = Vec::new();
         let mut buf = [0u8; 1024];
         while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buf).unwrap();
            assert!(read > 0);
            head.extend_from_slice(&buf[..read]);
         }
         write!(
            &mut stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            length.unwrap_or(body.len())
         )
         .unwrap();
         for chunk in body.chunks(64 << 10) {
            thread::sleep(pause);
            stream.write_all(chunk).unwrap();
            stream.flush().unwrap();
         }
         thread::sleep(tail);
      });
      (url, server)
   }

   #[test]
   fn download_survives_a_whole_file_deadline_when_chunks_keep_arriving() {
      // Six pauses outlast the limit, which each read stays well under.
      let body = vec![7u8; (64 << 10) * 6];
      let (url, server) = start_server(
         body.clone(),
         Duration::from_millis(200),
         Duration::ZERO,
         None,
      );
      let dir = std::env::temp_dir().join(format!("sunbird-http-slow-{}", std::process::id()));
      fs::create_dir_all(&dir).unwrap();
      let dest = dir.join("phoenix.dll");
      let mut seen = Vec::new();
      let cancel = AtomicBool::new(false);
      super::file(
         &url,
         &dest,
         Duration::from_secs(1),
         &cancel,
         |received, total| {
            seen.push((received, total));
            Ok(())
         },
      )
      .unwrap();
      server.join().unwrap();

      assert_eq!(fs::read(&dest).unwrap(), body);
      let size = Some(body.len() as u64);
      assert_eq!(seen.first(), Some(&(0, size)));
      assert!(seen.windows(2).all(|pair| pair[0].0 <= pair[1].0));
      assert!(seen.iter().all(|(_, total)| *total == size));
      assert_eq!(seen.last(), Some(&(body.len() as u64, size)));
      fs::remove_file(&dest).unwrap();
      fs::remove_dir_all(&dir).unwrap();
   }

   #[test]
   fn download_fails_when_a_read_stalls() {
      // The limit also covers connecting, which a busy builder can take over
      // 100 ms to do.
      let (url, server) = start_server(Vec::new(), Duration::ZERO, Duration::from_secs(3), Some(4));
      let dir = std::env::temp_dir().join(format!("sunbird-http-stalled-{}", std::process::id()));
      fs::create_dir_all(&dir).unwrap();
      let dest = dir.join("phoenix.dll");
      let cancel = AtomicBool::new(false);
      let err = super::file(&url, &dest, Duration::from_secs(2), &cancel, |_, _| Ok(()))
         .unwrap_err()
         .to_string();
      // Checked before the join, which never returns when the download gave up
      // before it connected.
      assert!(err.contains("WinHttpReadData"), "{err}");
      server.join().unwrap();
      fs::remove_file(&dest).ok();
      fs::remove_dir_all(&dir).unwrap();
   }

   #[test]
   fn a_cancel_stops_a_stalled_download_before_its_timeout() {
      let (url, server) = start_server(Vec::new(), Duration::ZERO, Duration::from_secs(2), Some(4));
      let dir = std::env::temp_dir().join(format!("sunbird-http-cancel-{}", std::process::id()));
      fs::create_dir_all(&dir).unwrap();
      let dest = dir.join("phoenix.dll");
      let cancel = AtomicBool::new(false);
      let started = Instant::now();
      let result = thread::scope(|scope| {
         scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::Relaxed);
         });
         super::file(&url, &dest, Duration::from_secs(60), &cancel, |_, _| Ok(()))
      });
      assert!(matches!(result, Err(super::Error::Canceled)));
      assert!(started.elapsed() < Duration::from_secs(2));
      server.join().unwrap();
      fs::remove_file(&dest).ok();
      fs::remove_dir_all(&dir).unwrap();
   }
}

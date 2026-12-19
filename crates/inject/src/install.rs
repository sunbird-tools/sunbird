//! Installs Discord Phoenix into the official installer's folder when the
//! launcher finds none, or with `--install-discord`. Discord publishes no
//! Phoenix setup newer than the one build each embeds, but its updater CDN
//! serves every build's package: the one the channel's `discord.json` pins,
//! and the newest on each of Discord's channels. The package comes in ranges,
//! is checked against its size and SHA-256, and is unpacked beside `app`,
//! which it then replaces in one rename, so a failed or canceled install
//! leaves nothing half-written.

use std::{
   collections::BTreeMap,
   fs::{
      self,
      File,
   },
   io::{
      self,
      BufWriter,
      Read,
      Write as _,
   },
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Arc,
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         AtomicU64,
         Ordering,
      },
      mpsc::{
         RecvTimeoutError,
         sync_channel,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use misstep::ResultExt as _;
use sha2::{
   Digest as _,
   Sha256,
};

use crate::loaders::Package;

/// Discord's manifest arch for this launcher.
const ARCH: &str = if cfg!(target_arch = "aarch64") {
   "arm64"
} else {
   "x64"
};
/// Discord's own release channels, kept apart from Sunbird's.
const CHANNELS: [&str; 4] = ["development", "canary", "ptb", "stable"];
const CHUNK: u64 = 4 << 20;
const WORKERS: usize = 4;
const TRIES: u32 = 3;

/// A build the picker offers.
pub struct Build {
   pub package: Package,
   pub source:  Source,
}

/// Why a build is offered.
pub enum Source {
   /// The channel's `discord.json` pins it, so Sunbird is tested with it.
   Pinned,
   /// The newest on this Discord channel.
   Latest(&'static str),
}

/// How an install is going, which the progress dialog shows.
#[derive(Default)]
pub struct Progress {
   pub text:     Mutex<String>,
   /// Out of 1000.
   pub permille: AtomicU32,
   pub cancel:   AtomicBool,
}

impl Progress {
   pub(crate) fn show(&self, text: String, permille: u32) {
      *self.text.lock().unwrap_or_else(PoisonError::into_inner) = text;
      self.permille.store(permille, Ordering::Relaxed);
   }

   /// Shows `received` of `total` bytes in MB after `prefix`, and fills the
   /// bar when `total` is known.
   pub(crate) fn downloading(&self, prefix: &str, received: u64, total: Option<u64>) {
      let permille = total.filter(|size| *size > 0).map_or(0, |size| {
         u32::try_from(received.saturating_mul(1000) / size)
            .unwrap_or(1000)
            .min(1000)
      });
      let detail = total.map_or_else(
         || format!("{} MB", received >> 20),
         |size| format!("{} of {} MB", received >> 20, size >> 20),
      );
      self.show(format!("{prefix}{detail}"), permille);
   }

   pub(crate) fn canceled(&self) -> bool {
      self.cancel.load(Ordering::Relaxed)
   }
}

/// The build the channel's `discord.json` at `pins` pins for `platform`, then
/// the newest on each of Discord's channels whose version isn't listed yet.
/// Only Discord's own packages for this computer with a SHA-256 are listed.
pub fn builds(pins: Option<&str>, platform: &str) -> Vec<Build> {
   let (pinned, latest) = thread::scope(|scope| {
      let pinned = scope.spawn(|| {
         let pins = crate::http::text(pins?, Duration::from_secs(10)).ok()?;
         crate::loaders::pin(&pins, platform)
      });
      let latest = CHANNELS.map(|channel| {
         scope.spawn(move || {
            let url = format!(
               "https://discord.com/api/updates/distributions/phoenix/manifests/latest?channel={channel}&platform=win&arch={ARCH}"
            );
            crate::loaders::latest(&crate::http::text(&url, Duration::from_secs(10)).ok()?)
         })
      });
      (
         pinned.join().ok().flatten(),
         latest.map(|latest| latest.join().ok().flatten()),
      )
   });
   let found = pinned
      .map(|package| (package, Source::Pinned))
      .into_iter()
      .chain(
         latest
            .into_iter()
            .zip(CHANNELS)
            .filter_map(|(package, channel)| Some((package?, Source::Latest(channel)))),
      );
   let mut builds: Vec<Build> = Vec::new();
   for (package, source) in found {
      if usable(&package)
         && !builds
            .iter()
            .any(|build| build.package.version == package.version)
      {
         builds.push(Build { package, source });
      }
   }
   builds
}

/// Whether `package` is Discord's own, for this computer, with a SHA-256 to
/// check it by.
fn usable(package: &Package) -> bool {
   crate::distro::allowed_url(&package.url)
      && package.url.contains(&format!("/win/{ARCH}/"))
      && package.sha256.len() == 64
      && package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Downloads `package` into `work` and unpacks it there, returning the folder
/// holding Discord.
pub fn stage(package: &Package, work: &Path, progress: &Progress) -> misstep::Result<PathBuf> {
   let _ = fs::remove_dir_all(work);
   fs::create_dir_all(work).with_context(|| format!("creating {}", work.display()))?;
   let file = work.join("full.distro");
   download(package, &file, progress)?;
   progress.show(format!("Unpacking Discord {}...", package.version), 1000);
   let app = work.join("app");
   let unpacked = File::open(&file)
      .and_then(|file| crate::distro::unpack(Cancelable(file, &progress.cancel), &app));
   let _ = fs::remove_file(&file);
   unpacked.context("unpacking Discord's package")?;
   if crate::discord::phoenix(&app).is_none() {
      misstep::bail!("Discord's package holds no Discord Phoenix");
   }
   Ok(app)
}

/// Puts the unpacked `staged` in place of `app`, moving one already there
/// aside to `aside`, and back when `staged` can't take its place.
pub fn replace(staged: &Path, app: &Path, aside: &Path) -> io::Result<()> {
   let moved = app.exists();
   if moved {
      fs::rename(app, aside)?;
   }
   if let Err(err) = fs::rename(staged, app) {
      if moved {
         let _ = fs::rename(aside, app);
      }
      return Err(err);
   }
   Ok(())
}

/// Downloads `package` to `to` in ranges, each within one response's cap,
/// and checks its size and SHA-256.
fn download(package: &Package, to: &Path, progress: &Progress) -> misstep::Result<()> {
   let mut file = BufWriter::new(File::create(to).context("creating the download")?);
   let mut hash = Sha256::new();
   let label = format!("Downloading Discord {}: ", package.version);
   let (first, total) = if let Some(size) = package.size {
      (None, size)
   } else {
      let (chunk, size) = fetch_first(&package.url, progress, &label)?;
      (Some(chunk), size)
   };
   // A pin's size is the one its hash was taken over.
   if total == 0
      || total > crate::distro::MAX_SIZE
      || package.size.is_some_and(|want| want != total)
   {
      misstep::bail!("Discord's server says the package is {total} bytes");
   }
   let mut done = 0;
   if let Some(chunk) = first {
      let want = total.min(CHUNK);
      if chunk.len() as u64 != want {
         misstep::bail!("Discord's server sent {} bytes at 0", chunk.len());
      }
      hash.update(&chunk);
      file.write_all(&chunk).context("writing the download")?;
      done = want;
      progress.downloading(&label, done, Some(total));
   }
   if done < total {
      fetch_ranges(
         package,
         total,
         done,
         &mut file,
         &mut hash,
         progress,
         &label,
      )?;
   }
   file.flush().context("writing the download")?;
   if !crate::distro::hex(&hash.finalize()).eq_ignore_ascii_case(&package.sha256) {
      misstep::bail!("Discord's package doesn't match its SHA-256");
   }
   Ok(())
}

fn fetch_first(url: &str, progress: &Progress, label: &str) -> misstep::Result<(Vec<u8>, u64)> {
   let mut client = crate::http::Client::new(Duration::from_secs(60))?;
   let mut tries = 1;
   loop {
      let mut chunk = Vec::new();
      let got = client.range(
         url,
         0,
         CHUNK - 1,
         &progress.cancel,
         |bytes, size| {
            chunk.extend_from_slice(bytes);
            if let Some(size) = size {
               progress.downloading(label, chunk.len() as u64, Some(size));
            }
            Ok(())
         },
      );
      match got {
         Ok(size) => return Ok((chunk, size)),
         Err(err) if crate::http::retryable(&err) && tries < TRIES => {
            if !crate::http::sleep(Duration::from_secs(u64::from(tries) * 2), &progress.cancel) {
               return Err(err);
            }
            tries += 1;
         },
         Err(err) => return Err(err),
      }
   }
}

#[expect(clippy::too_many_lines, reason = "range workers and ordered writes")]
fn fetch_ranges(
   package: &Package,
   total: u64,
   done: u64,
   file: &mut BufWriter<File>,
   hash: &mut Sha256,
   progress: &Progress,
   label: &str,
) -> misstep::Result<()> {
   let base = done;
   let ranges = usize::try_from((total - base).div_ceil(CHUNK)).unwrap_or(usize::MAX);
   let workers = WORKERS.min(ranges);
   let stop = AtomicBool::new(false);
   let received = AtomicU64::new(0);
   let (job_tx, job_rx) = sync_channel::<(usize, u64)>(workers);
   let job_rx = Arc::new(Mutex::new(job_rx));
   let (res_tx, res_rx) = sync_channel(workers);
   let url = package.url.as_str();
   thread::scope(|scope| {
      for _ in 0..workers {
         let job_rx = Arc::clone(&job_rx);
         let res_tx = res_tx.clone();
         let stop = &stop;
         let received = &received;
         scope.spawn(move || {
            let mut client = match crate::http::Client::new(Duration::from_secs(60)) {
               Ok(client) => client,
               Err(err) => {
                  stop.store(true, Ordering::Relaxed);
                  let _ = res_tx.send(Err(err));
                  return;
               },
            };
            loop {
               let job = job_rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
               let Ok(job) = job else { return };
               if stop.load(Ordering::Relaxed) {
                  return;
               }
               let (index, start) = job;
               let end = (start + CHUNK).min(total) - 1;
               let got = fetch_range(&mut client, url, start, end, stop, received, total);
               let failed = got.is_err();
               if failed {
                  stop.store(true, Ordering::Relaxed);
               }
               if res_tx.send(got.map(|bytes| (index, bytes))).is_err() || failed {
                  return;
               }
            }
         });
      }
      drop(res_tx);

      let mut next = 0usize;
      let mut next_write = 0usize;
      let mut pending: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
      let mut failure = None;
      let mut canceled = false;
      let mut shown = Instant::now();
      let mut published = 0;
      while next_write < ranges {
         if progress.canceled() {
            stop.store(true, Ordering::Relaxed);
            canceled = true;
            break;
         }
         while next - next_write < WORKERS && next < ranges {
            let start = base + next as u64 * CHUNK;
            if job_tx.send((next, start)).is_err() {
               break;
            }
            next += 1;
         }
         match res_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok((index, chunk))) => {
               let start = base + index as u64 * CHUNK;
               let want = (start + CHUNK).min(total) - start;
               if chunk.len() as u64 != want {
                  failure = Some(misstep::Report::msg(format!(
                     "Discord's server sent {} bytes at {start}",
                     chunk.len()
                  )));
                  break;
               }
               pending.insert(index, chunk);
               while let Some(chunk) = pending.remove(&next_write) {
                  hash.update(&chunk);
                  if let Err(err) = file.write_all(&chunk).context("writing the download") {
                     failure = Some(err.into());
                     break;
                  }
                  next_write += 1;
               }
               if failure.is_some() {
                  break;
               }
            },
            Ok(Err(err)) => {
               if progress.canceled() || crate::http::is_canceled(&err) {
                  canceled = true;
               } else {
                  failure = Some(err);
               }
               break;
            },
            Err(RecvTimeoutError::Timeout) => {
               let now = Instant::now();
               if now.duration_since(shown) >= Duration::from_millis(100) {
                  shown = now;
                  let got = received.load(Ordering::Relaxed);
                  let downloaded = published.max(base + got.min(total - base));
                  published = downloaded;
                  progress.downloading(label, downloaded, Some(total));
               }
               if progress.canceled() {
                  canceled = true;
                  break;
               }
            },
            Err(RecvTimeoutError::Disconnected) => {
               failure = Some(misstep::Report::msg("the download stopped"));
               break;
            },
         }
      }
      stop.store(true, Ordering::Relaxed);
      drop(job_tx);
      drop(res_rx);
      if canceled {
         misstep::bail!("canceled");
      }
      if let Some(err) = failure {
         return Err(err);
      }
      progress.downloading(label, total, Some(total));
      Ok(())
   })
}

fn fetch_range(
   client: &mut crate::http::Client,
   url: &str,
   start: u64,
   end: u64,
   cancel: &AtomicBool,
   received: &AtomicU64,
   total: u64,
) -> misstep::Result<Vec<u8>> {
   let mut tries = 1;
   loop {
      let mut chunk = Vec::new();
      let got = client.range(url, start, end, cancel, |bytes, size| {
         if let Some(size) = size
            && size != total
         {
            return Err(misstep::Report::msg(format!(
               "Discord's server says the package is {size} bytes"
            )));
         }
         if !bytes.is_empty() {
            chunk.extend_from_slice(bytes);
            received.fetch_add(bytes.len() as u64, Ordering::Relaxed);
         }
         Ok(())
      });
      match got {
         Ok(_) => return Ok(chunk),
         Err(err) => {
            let attempt = chunk.len() as u64;
            if attempt > 0 {
               received.fetch_sub(attempt, Ordering::Relaxed);
            }
            if crate::http::retryable(&err) && tries < TRIES {
               if !crate::http::sleep(Duration::from_secs(u64::from(tries) * 2), cancel) {
                  return Err(err);
               }
               tries += 1;
            } else {
               return Err(err);
            }
         },
      }
   }
}

/// A reader that fails once the install is canceled, so unpacking stops too.
struct Cancelable<'a, R>(R, &'a AtomicBool);

impl<R: Read> Read for Cancelable<'_, R> {
   fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
      if self.1.load(Ordering::Relaxed) {
         return Err(io::Error::other("canceled"));
      }
      self.0.read(buf)
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn installs_where_the_launcher_finds_discord() {
      let local = std::env::temp_dir().join(format!("sunbird-install-{}", std::process::id()));
      let app = local.join(r"DiscordPhoenix\app");
      let work = local.join(r"DiscordPhoenix\app.sunbird-install");
      let staged = work.join("app");
      fs::create_dir_all(&staged).unwrap();
      fs::write(staged.join("DiscordDevelopment.exe"), "new").unwrap();
      fs::write(staged.join("discord_media.exe"), "").unwrap();
      // Discord's data beside `app` stays.
      fs::create_dir_all(local.join(r"DiscordPhoenix\store")).unwrap();
      replace(&staged, &app, &work.join("old")).unwrap();
      assert_eq!(crate::discord::installs(&local), std::slice::from_ref(&app));
      assert_eq!(
         crate::discord::app_in(&local.join("DiscordPhoenix")),
         Some(app.clone())
      );

      // Replacing one moves it aside, and back when the new one is missing.
      fs::create_dir_all(&staged).unwrap();
      fs::write(staged.join("DiscordCanary.exe"), "canary").unwrap();
      fs::write(staged.join("discord_media.exe"), "").unwrap();
      replace(&staged, &app, &work.join("old")).unwrap();
      assert!(!app.join("DiscordDevelopment.exe").exists());
      assert_eq!(
         crate::discord::client(&app),
         Some(app.join("DiscordCanary.exe"))
      );
      fs::remove_dir_all(work.join("old")).unwrap();
      assert!(replace(&staged, &app, &work.join("old")).is_err());
      assert_eq!(
         crate::discord::client(&app),
         Some(app.join("DiscordCanary.exe"))
      );
      assert!(local.join(r"DiscordPhoenix\store").is_dir());
      fs::remove_dir_all(local).unwrap();
   }

   #[test]
   fn lists_only_discords_packages_for_this_computer() {
      let package = |url: &str, sha256: &str| {
         Package {
            version: "2.0.1".to_owned(),
            url:     url.to_owned(),
            sha256:  sha256.to_owned(),
            size:    None,
         }
      };
      let hash = "a".repeat(64);
      let url = format!(
         "https://development.dl2.discordapp.net/distro/phoenix/development/win/{ARCH}/2.0.1/full.distro"
      );
      assert!(usable(&package(&url, &hash)));
      assert!(!usable(&package(&url, "abc")));
      assert!(!usable(&package(&url.replace("/win/", "/linux/"), &hash)));
      assert!(!usable(&package(
         &url.replace("discordapp.net", "example.com"),
         &hash
      )));
   }

   #[test]
   fn a_range_checks_the_total_it_reports() {
      let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
      let url = format!("http://{}/full.distro", listener.local_addr().unwrap());
      let server = thread::spawn(move || {
         let (mut stream, _) = listener.accept().unwrap();
         let mut head = Vec::new();
         let mut buf = [0u8; 1024];
         while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buf).unwrap();
            assert!(read > 0);
            head.extend_from_slice(&buf[..read]);
         }
         stream
            .write_all(
               b"HTTP/1.1 206 Partial Content\r\n\
                 Content-Range: bytes 0-3/8\r\n\
                 Content-Length: 4\r\n\
                 Connection: close\r\n\r\n\
                 abcd",
            )
            .unwrap();
      });
      let mut client = crate::http::Client::new(Duration::from_secs(5)).unwrap();
      let received = AtomicU64::new(0);
      let err = fetch_range(&mut client, &url, 0, 3, &AtomicBool::new(false), &received, 4)
         .unwrap_err();
      assert!(!crate::http::retryable(&err));
      assert!(err.to_string().contains("says the package is 8 bytes"));
      assert_eq!(received.load(Ordering::Relaxed), 0);
      server.join().unwrap();
   }
}

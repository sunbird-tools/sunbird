//! Local video/audio preparation. The caller supplies trusted `FFmpeg`
//! executables with seekable `fd:` support and runs this on a worker.

use std::{
   fmt::Display,
   fs::{
      self,
      DirBuilder,
      File,
      OpenOptions,
   },
   io::{
      self,
      Read,
      Seek,
      SeekFrom,
   },
   os::windows::fs::OpenOptionsExt,
   path::{
      Path,
      PathBuf,
   },
   process::{
      Command,
      Stdio,
   },
   sync::{
      Mutex,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
      SystemTime,
      UNIX_EPOCH,
   },
};

use super::{
   ActiveReader,
   check_active,
   preparing_text,
};

const MIB: u64 = 1024 * 1024;
const MAX_VIDEO: u64 = 300 * MIB;
const MAX_AUDIO: u64 = 100 * MIB;
const MAX_PAYLOAD: u64 = 100 * MIB - 24;
const TARGET: u32 = 95 << 20;
const AUDIO_KBPS: u32 = 128;
const MIN_VIDEO_KBPS: u32 = 100;
const DEMUXERS: &str = concat!(
   "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,mpegts,mpeg,flv,asf,rm,ogg,",
   "mp3,aac,flac,wav,aiff,amr"
);
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const ENCODE_TIMEOUT: Duration = Duration::from_mins(10);
const LOG_LIMIT: usize = 16 * 1024;
static MEDIA_JOB: Mutex<()> = Mutex::new(());
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn error_detail(english: &str, turkish: &str, detail: impl Display) -> String {
   let message = preparing_text(english, turkish);
   format!("{message}: {detail}")
}

/// Returns the MP4 name and bytes, with 24 bytes left for the caller's clip
/// tag. Inputs above 100 MiB are eligible only when they contain video and
/// `compress` is enabled. Audio gets a black video track for clip playback.
pub fn prepare(
   path: &Path,
   ffmpeg: &Path,
   ffprobe: &Path,
   compress: bool,
   active: &dyn Fn() -> bool,
) -> Result<(String, Vec<u8>), String> {
   let limit = if compress { MAX_VIDEO } else { MAX_AUDIO };
   let mut input = open_input(path, limit)?;
   let _job = MEDIA_JOB.lock().map_err(|_| {
      preparing_text(
         "Could not start media processing.",
         "Medya işlemi başlatılamadı.",
      )
   })?;
   let workspace = Workspace::create()?;
   let len = input
      .metadata()
      .map_err(|_| preparing_text("Could not read the file size.", "Dosya boyutu okunamadı."))?
      .len();
   let output = workspace.0.join("output.mp4");
   let media = probe(ffprobe, &mut input, active)?;
   if media.video.is_none() && len > MAX_AUDIO {
      return Err(
         preparing_text(
            "The audio file exceeds the 100 MiB limit.",
            "Ses dosyası 100 MiB sınırını aşıyor.",
         )
         .into(),
      );
   }

   let use_budget = len > MAX_AUDIO;
   if !use_budget {
      let mode = if media.can_remux() {
         Mode::Copy
      } else {
         Mode::Quality
      };
      let result = encode(ffmpeg, &mut input, &output, &media, mode, active);
      let result = if matches!(mode, Mode::Copy) && result.is_err() {
         encode(ffmpeg, &mut input, &output, &media, Mode::Quality, active)
      } else {
         result
      }?;
      if result <= MAX_PAYLOAD {
         return read_output(path, &output, active);
      }
      if !compress || media.video.is_none() {
         return Err(
            preparing_text(
               "The prepared clip exceeds the 100 MiB limit.",
               "Hazırlanan klip 100 MiB sınırını aşıyor.",
            )
            .into(),
         );
      }
   }

   let mut kbps = video_budget(media.duration, media.audio.is_some())?;
   for _ in 0..3 {
      if encode(
         ffmpeg,
         &mut input,
         &output,
         &media,
         Mode::Budget(kbps),
         active,
      )? <= MAX_PAYLOAD
      {
         return read_output(path, &output, active);
      }
      let next = (kbps * 85 / 100).max(MIN_VIDEO_KBPS);
      if next == kbps {
         break;
      }
      kbps = next;
   }
   Err(
      preparing_text(
         "The compressed video still exceeds the 100 MiB limit.",
         "Sıkıştırılan video 100 MiB sınırına sığmadı.",
      )
      .into(),
   )
}

pub(super) struct Workspace(pub(super) PathBuf);

impl Workspace {
   pub(super) fn create() -> Result<Self, String> {
      let base = std::env::temp_dir();
      local_path(&base)?;
      let nonce = SystemTime::now()
         .duration_since(UNIX_EPOCH)
         .unwrap_or_default()
         .as_nanos();
      let builder = DirBuilder::new();
      #[cfg(unix)]
      let builder = {
         use std::os::unix::fs::DirBuilderExt;
         let mut builder = builder;
         builder.mode(0o700);
         builder
      };
      for _ in 0..16 {
         let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
         let path = base.join(format!(
            "sunbird-clip-{}-{nonce:x}-{id:x}",
            std::process::id()
         ));
         match builder.create(&path) {
            Ok(()) => return Ok(Self(path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
            Err(error) => {
               return Err(error_detail(
                  "Could not create a temporary clip directory",
                  "Geçici klip klasörü oluşturulamadı",
                  error,
               ));
            },
         }
      }
      Err(
         preparing_text(
            "Could not create a temporary clip directory.",
            "Geçici klip klasörü oluşturulamadı.",
         )
         .into(),
      )
   }
}

impl Drop for Workspace {
   fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
   }
}

pub(super) fn local_path(path: &Path) -> Result<(), String> {
   #[cfg(windows)]
   {
      use std::path::{
         Component,
         Prefix,
      };
      if let Some(Component::Prefix(prefix)) = path.components().next()
         && !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
      {
         return Err(
            preparing_text(
               "Clip preparation requires a local drive.",
               "Klip hazırlamak için yerel disk kullanın.",
            )
            .into(),
         );
      }
   }
   #[cfg(not(windows))]
   let _ = path;
   Ok(())
}

fn open_input(path: &Path, limit: u64) -> Result<File, String> {
   local_path(path)?;
   let path = fs::canonicalize(path)
      .map_err(|error| error_detail("Could not find the file", "Dosya bulunamadı", error))?;
   local_path(&path)?;
   let info = fs::metadata(&path).map_err(|error| {
      error_detail(
         "Could not read file metadata",
         "Dosya bilgileri okunamadı",
         error,
      )
   })?;
   if !info.is_file() || info.len() == 0 {
      return Err(
         preparing_text(
            "Choose a non-empty media file.",
            "Boş olmayan bir medya dosyası seçin.",
         )
         .into(),
      );
   }
   if info.len() > limit {
      return Err(error_detail(
         "The file exceeds the size limit",
         "Dosya boyut sınırını aşıyor",
         format_args!("{} MiB", limit / MIB),
      ));
   }
   // Keep a read-only handle through both passes. Windows denies concurrent
   // writes and deletion, so we need no second copy of the entire input.
   let input = OpenOptions::new()
      .read(true)
      .share_mode(1)
      .open(path)
      .map_err(|error| error_detail("Could not open the file", "Dosya açılamadı", error))?;
   let opened = input.metadata().map_err(|_| {
      preparing_text(
         "Could not read file metadata.",
         "Dosya bilgileri okunamadı.",
      )
   })?;
   if !opened.is_file() || !(1..=limit).contains(&opened.len()) {
      return Err(
         preparing_text(
            "The file changed during selection.",
            "Dosya seçim sırasında değişti.",
         )
         .into(),
      );
   }
   Ok(input)
}

#[derive(Default)]
struct Media {
   video:    Option<u32>,
   audio:    Option<u32>,
   duration: Option<f64>,
   h264_420: bool,
   aac:      bool,
}

impl Media {
   const fn can_remux(&self) -> bool {
      self.h264_420 && (self.audio.is_none() || self.aac)
   }
}

fn parse_probe(output: &str) -> Result<Media, String> {
   let mut media = Media::default();
   for line in output.lines() {
      let mut fields = line.split('|');
      let section = fields.next();
      let get = |key: &str| {
         fields
            .clone()
            .filter_map(|field| field.split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
      };
      if section == Some("format") {
         media.duration = get("duration")
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|duration| duration.is_finite() && *duration > 0.0);
      } else if section == Some("stream") {
         let Some(index) = get("index").and_then(|value| value.parse::<u32>().ok()) else {
            continue;
         };
         match get("codec_type") {
            Some("video")
               if media.video.is_none() && get("disposition:attached_pic") == Some("0") =>
            {
               media.video = Some(index);
               media.h264_420 =
                  get("codec_name") == Some("h264") && get("pix_fmt") == Some("yuv420p");
            },
            Some("audio") if media.audio.is_none() => {
               media.audio = Some(index);
               media.aac = get("codec_name") == Some("aac");
            },
            _ => {},
         }
      }
   }
   if media.video.is_none() && media.audio.is_none() {
      return Err(
         preparing_text(
            "The file has no supported video or audio stream.",
            "Dosyada desteklenen video veya ses akışı bulunamadı.",
         )
         .into(),
      );
   }
   Ok(media)
}

pub(super) fn command(program: &Path) -> Result<Command, String> {
   local_path(program)?;
   if !program.is_absolute() || !program.is_file() {
      return Err(
         preparing_text(
            "Absolute paths to the local FFmpeg and FFprobe executables are required.",
            "Yerel FFmpeg ve FFprobe yürütülebilir dosyalarının tam yolları gerekli.",
         )
         .into(),
      );
   }
   let mut command = Command::new(program);
   #[cfg(windows)]
   {
      use std::os::windows::process::CommandExt;
      command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
   }
   command.args(["-hide_banner", "-v", "error", "-max_alloc", "134217728"]);
   Ok(command)
}

fn media_input(command: &mut Command, input: &mut File) -> Result<(), String> {
   input.seek(SeekFrom::Start(0)).map_err(|error| {
      error_detail(
         "Could not read the media file",
         "Medya dosyası okunamadı",
         error,
      )
   })?;
   let handle = input.try_clone().map_err(|error| {
      error_detail(
         "Could not open the media file",
         "Medya dosyası açılamadı",
         error,
      )
   })?;
   // fd: reads the seekable stdin handle. The original path is never a URL.
   // The whitelist denies file, network and nested playlist protocols.
   command.stdin(Stdio::from(handle)).args([
      "-protocol_whitelist",
      "fd",
      "-format_whitelist",
      DEMUXERS,
      "-max_streams",
      "32",
      "-threads",
      "2",
      "-max_pixels",
      "35389440",
      "-i",
      "fd:",
   ]);
   Ok(())
}

fn probe(program: &Path, input: &mut File, active: &dyn Fn() -> bool) -> Result<Media, String> {
   let mut command = command(program)?;
   command.args([
      "-show_entries",
      "stream=index,codec_name,codec_type,pix_fmt:stream_disposition=attached_pic:format=duration",
      "-of",
      "compact=p=1:nk=0",
   ]);
   media_input(&mut command, input)?;
   let output = run(&mut command, PROBE_TIMEOUT, true, "FFprobe", active)?;
   parse_probe(&String::from_utf8_lossy(&output))
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "the bit rate is rounded down to a whole, nonnegative number of kilobits per second"
)]
fn video_budget(duration: Option<f64>, audio: bool) -> Result<u32, String> {
   let duration = duration.ok_or_else(|| {
      preparing_text(
         "Could not determine the video duration for compression.",
         "Sıkıştırma için video süresi belirlenemedi.",
      )
   })?;
   let total = f64::from(TARGET * 8) / 1000.0 / duration.max(1.0);
   let video = (total.floor() as u32).saturating_sub(AUDIO_KBPS * u32::from(audio));
   if video < MIN_VIDEO_KBPS {
      return Err(
         preparing_text(
            "The video is too long to fit within the size limit.",
            "Video, boyut sınırına sığdırılamayacak kadar uzun.",
         )
         .into(),
      );
   }
   Ok(video.min(25_000))
}

#[derive(Clone, Copy)]
enum Mode {
   Copy,
   Quality,
   Budget(u32),
}

#[expect(
   clippy::too_many_lines,
   reason = "input mapping, codecs, and output options describe one FFmpeg command"
)]
fn encode(
   program: &Path,
   input: &mut File,
   output: &Path,
   media: &Media,
   mode: Mode,
   active: &dyn Fn() -> bool,
) -> Result<u64, String> {
   let mut command = command(program)?;
   command.args([
      "-nostdin",
      "-y",
      "-xerror",
      "-progress",
      "pipe:1",
      "-stats_period",
      "0.5",
      "-abort_on",
      "empty_output+empty_output_stream",
      "-filter_threads",
      "2",
   ]);
   media_input(&mut command, input)?;
   if let Some(video) = media.video {
      command.args(["-map", &format!("0:{video}")]);
   } else if let Some(audio) = media.audio {
      // Drive the black video from the selected audio stream so both tracks
      // end together. Start the preview at zero even when showwaves timestamps
      // the first frame one interval into the stream.
      command.args([
         "-filter_complex_threads",
         "2",
         "-filter_complex",
         &format!("[0:{audio}]showwaves=s=300x100:r=25:colors=black,setpts=PTS-STARTPTS[v]"),
         "-map",
         "[v]",
      ]);
   }
   if let Some(audio) = media.audio {
      command.args(["-map", &format!("0:{audio}")]);
   }

   if matches!(mode, Mode::Copy) {
      command.args(["-c", "copy"]);
   } else {
      command.args([
         "-c:v",
         "libx264",
         "-preset",
         "veryfast",
         "-pix_fmt",
         "yuv420p",
         "-threads:v",
         "2",
      ]);
      let (width, height) = match mode {
         Mode::Budget(0..=1199) => (854, 480),
         Mode::Budget(1200..=2599) => (1280, 720),
         _ => (1920, 1080),
      };
      if media.video.is_some() {
         command.args([
            "-vf",
            &format!(
               "scale=w='max(2,min(iw,{width}))':h='max(2,min(ih,{height}))':\
                force_original_aspect_ratio=decrease:force_divisible_by=2"
            ),
         ]);
      }
      if let Mode::Budget(kbps) = mode {
         command.args([
            "-b:v",
            &format!("{kbps}k"),
            "-maxrate",
            &format!("{}k", kbps * 13 / 10),
            "-bufsize",
            &format!("{}k", kbps * 2),
         ]);
      } else {
         command.args(["-crf", "21"]);
      }
      command.args([
         "-c:a",
         "aac",
         "-profile:a",
         "aac_low",
         "-b:a",
         "128k",
         "-ac",
         "2",
      ]);
   }
   command
      .args([
         "-map_metadata",
         "-1",
         "-map_chapters",
         "-1",
         "-movflags",
         "+faststart",
         "-brand",
         "isom",
         "-f",
         "mp4",
         // FFmpeg may exit successfully after hitting -fs. Its stop threshold
         // exceeds the accepted length so such a partial clip is rejected.
         "-fs",
         &(MAX_PAYLOAD + MIB).to_string(),
      ])
      .arg(output);
   let _panel = super::transfer::Preparing;
   run_with_progress(
      &mut command,
      ENCODE_TIMEOUT,
      false,
      "FFmpeg",
      media.duration,
      active,
   )?;
   fs::metadata(output)
      .map(|info| info.len())
      .map_err(|error| error_detail("Could not open the MP4", "MP4 açılamadı", error))
}

fn collect(mut reader: impl Read) -> io::Result<Vec<u8>> {
   let mut saved = Vec::new();
   (&mut reader)
      .take(LOG_LIMIT as u64)
      .read_to_end(&mut saved)?;
   io::copy(&mut reader, &mut io::sink())?;
   Ok(saved)
}

pub(super) fn run(
   command: &mut Command,
   timeout: Duration,
   capture_stdout: bool,
   label: &str,
   active: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
   run_with_progress(command, timeout, capture_stdout, label, None, active)
}

fn run_with_progress(
   command: &mut Command,
   timeout: Duration,
   capture_stdout: bool,
   label: &str,
   duration: Option<f64>,
   active: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
   check_active(active)?;
   let mut child = command
      .stdout(if capture_stdout || duration.is_some() {
         Stdio::piped()
      } else {
         Stdio::null()
      })
      .stderr(Stdio::piped())
      .spawn()
      .map_err(|error| {
         error_detail(
            "Could not start",
            "Başlatılamadı",
            format_args!("{label}: {error}"),
         )
      })?;
   let stdout = child.stdout.take().map(|pipe| {
      thread::spawn(move || {
         if let Some(total) = duration {
            use std::io::BufRead;
            let start = Instant::now();
            for line in io::BufReader::new(pipe).lines().map_while(Result::ok) {
               if let Some(us) = line
                  .strip_prefix("out_time_us=")
                  .and_then(|v| v.parse::<u64>().ok())
               {
                  #[expect(
                     clippy::cast_precision_loss,
                     reason = "progress only needs an approximate number of seconds"
                  )]
                  super::transfer::preparing(
                     us as f64 / 1_000_000.0,
                     total,
                     start.elapsed().as_secs_f64(),
                  );
               }
            }
            return Ok(Vec::new());
         }
         collect(pipe)
      })
   });
   let stderr = child
      .stderr
      .take()
      .map(|pipe| thread::spawn(move || collect(pipe)));
   let start = Instant::now();
   let status = loop {
      if let Err(error) = check_active(active) {
         break Err(error);
      }
      match child.try_wait() {
         Ok(Some(status)) => break Ok(status),
         Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(25)),
         Ok(None) => break Err(error_detail("Timed out", "Zaman sınırı aşıldı", label)),
         Err(error) => {
            break Err(error_detail(
               "Error while waiting",
               "Beklenirken hata oluştu",
               format_args!("{label}: {error}"),
            ));
         },
      }
   };
   if status.is_err() {
      let _ = child.kill();
      let _ = child.wait();
   }
   let output = stdout
      .and_then(|reader| reader.join().ok())
      .and_then(Result::ok);
   let errors = stderr
      .and_then(|reader| reader.join().ok())
      .and_then(Result::ok);
   let status = status?;
   if !status.success() {
      let errors = errors.unwrap_or_default();
      let details = String::from_utf8_lossy(&errors);
      return Err(error_detail(
         "Process failed",
         "İşlem başarısız",
         format_args!(
            "{label} ({status}): {}",
            details.trim().chars().take(800).collect::<String>()
         ),
      ));
   }
   if capture_stdout {
      output.ok_or_else(|| {
         error_detail(
            "Could not read process output",
            "İşlem çıktısı okunamadı",
            label,
         )
      })
   } else {
      Ok(Vec::new())
   }
}

fn read_output(
   source: &Path,
   output: &Path,
   active: &dyn Fn() -> bool,
) -> Result<(String, Vec<u8>), String> {
   let file = File::open(output)
      .map_err(|error| error_detail("Could not open the MP4", "MP4 açılamadı", error))?;
   let size = file
      .metadata()
      .map_err(|error| error_detail("Could not read the MP4 size", "MP4 boyutu okunamadı", error))?
      .len();
   if size > MAX_PAYLOAD {
      return Err(
         preparing_text(
            "The prepared clip exceeds the 100 MiB limit.",
            "Hazırlanan klip 100 MiB sınırını aşıyor.",
         )
         .into(),
      );
   }
   let capacity = usize::try_from(size).map_err(|_| {
      preparing_text(
         "The prepared clip is too large.",
         "Hazırlanan klip çok büyük.",
      )
   })?;
   let mut bytes = Vec::with_capacity(capacity);
   ActiveReader(file, active)
      .take(MAX_PAYLOAD + 1)
      .read_to_end(&mut bytes)
      .map_err(|error| error_detail("Could not read the MP4", "MP4 okunamadı", error))?;
   if bytes.len() as u64 != size || bytes.get(4..8) != Some(b"ftyp") {
      return Err(
         preparing_text(
            "FFmpeg did not produce a valid MP4.",
            "FFmpeg geçerli bir MP4 üretmedi.",
         )
         .into(),
      );
   }
   let stem = source.file_stem().unwrap_or_default().to_string_lossy();
   let name: String = stem
      .trim()
      .trim_matches('.')
      .chars()
      .take(160)
      .map(|ch| {
         if ch.is_control() || r#"<>:"/\|?*"#.contains(ch) {
            '_'
         } else {
            ch
         }
      })
      .collect();
   Ok((
      format!(
         "{}.mp4",
         if name.is_empty() {
            preparing_text("clip", "klip")
         } else {
            &name
         }
      ),
      bytes,
   ))
}

#[cfg(test)]
mod tests {
   use std::io::Write;

   use super::*;

   #[test]
   fn ignores_cover_art_and_accepts_first_real_tracks() {
      let audio = parse_probe(concat!(
         "stream|index=0|codec_name=mjpeg|codec_type=video|disposition:attached_pic=1\n",
         "stream|index=1|codec_name=mp3|codec_type=audio\n",
         "stream|index=2|codec_name=aac|codec_type=audio\n",
         "format|duration=8.125\n",
      ))
      .unwrap();
      assert_eq!(audio.video, None);
      assert_eq!(audio.audio, Some(1));
      assert_eq!(audio.duration, Some(8.125));
      assert!(!audio.can_remux());
      assert!(parse_probe("stream|index=0|codec_type=subtitle\nformat|duration=1").is_err());
   }

   #[test]
   fn computes_budget_and_reserves_clip_tag() {
      assert_eq!(MAX_PAYLOAD + 24, 100 * MIB);
      assert_eq!(video_budget(Some(600.0), true), Ok(1200));
      assert_eq!(video_budget(Some(600.0), false), Ok(1328));
      assert!(video_budget(Some(3600.0), true).is_err());
      assert!(video_budget(None, true).is_err());
   }

   #[test]
   fn enforces_input_and_output_sizes_before_reading() {
      let workspace = Workspace::create().unwrap();
      let path = workspace.0.join("limit.mp4");
      let file = File::create(&path).unwrap();
      file.set_len(MAX_AUDIO + 1).unwrap();
      assert!(open_input(&path, MAX_AUDIO).is_err());
      assert!(open_input(&path, MAX_VIDEO).is_err()); // Still open for writing.
      drop(file);
      assert!(open_input(&path, MAX_VIDEO).is_ok());
      assert!(read_output(&path, &path, &|| true).is_err());
      OpenOptions::new()
         .write(true)
         .open(&path)
         .unwrap()
         .set_len(MAX_VIDEO + 1)
         .unwrap();
      assert!(open_input(&path, MAX_VIDEO).is_err());
   }

   #[test]
   #[ignore = "requires absolute SUNBIRD_TEST_FFMPEG and SUNBIRD_TEST_FFPROBE paths"]
   fn prepares_video_and_audio_with_local_ffmpeg() {
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let ffprobe = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFPROBE").unwrap());
      let workspace = Workspace::create().unwrap();
      let video = workspace.0.join("Türkçe video.mkv");
      let audio = workspace.0.join("Ses.wav");
      let mp4 = workspace.0.join("Hazır.mp4");
      for (path, source, args) in [
         (&video, "testsrc2=s=160x90:r=12:d=1", &["-c:v", "ffv1"][..]),
         (&audio, "sine=duration=1", &["-c:a", "pcm_s16le"][..]),
         (&mp4, "testsrc2=s=160x90:r=12:d=1", &["-c:v", "libx264"][..]),
      ] {
         let mut generator = command(&ffmpeg).unwrap();
         generator
            .stdin(Stdio::null())
            .args(["-f", "lavfi", "-i", source])
            .args(args)
            .arg(path);
         run(
            &mut generator,
            PROBE_TIMEOUT,
            false,
            "FFmpeg fixture",
            &|| true,
         )
         .unwrap();
      }
      for (path, name, has_audio) in [
         (&video, "Türkçe video.mp4", false),
         (&audio, "Ses.mp4", true),
         (&mp4, "Hazır.mp4", false),
      ] {
         let (filename, bytes) = prepare(path, &ffmpeg, &ffprobe, false, &|| true).unwrap();
         assert_eq!(filename, name);
         assert!(bytes.len() as u64 <= MAX_PAYLOAD);
         let exported = workspace.0.join("exported.mp4");
         fs::write(&exported, bytes).unwrap();
         let rendered = probe(&ffprobe, &mut File::open(exported).unwrap(), &|| true).unwrap();
         assert!(rendered.h264_420);
         assert_eq!(rendered.audio.is_some(), has_audio);
         if has_audio {
            assert!(rendered.aac);
            assert!((0.9..=1.3).contains(&rendered.duration.unwrap()));
         }
      }

      let mut padded = OpenOptions::new().append(true).open(&mp4).unwrap();
      let free_size = MAX_AUDIO + 1 - padded.metadata().unwrap().len();
      padded
         .write_all(&(u32::try_from(free_size).unwrap()).to_be_bytes())
         .unwrap();
      padded.write_all(b"free").unwrap();
      drop(padded);
      OpenOptions::new()
         .write(true)
         .open(&mp4)
         .unwrap()
         .set_len(MAX_AUDIO + 1)
         .unwrap();
      assert!(prepare(&mp4, &ffmpeg, &ffprobe, false, &|| true).is_err());
      let (_, compressed) = prepare(&mp4, &ffmpeg, &ffprobe, true, &|| true).unwrap();
      assert!(compressed.len() as u64 <= u64::from(TARGET));
   }

   #[test]
   #[ignore = "requires absolute SUNBIRD_TEST_FFMPEG and SUNBIRD_TEST_FFPROBE paths"]
   fn keeps_audio_clip_video_within_one_frame_of_audio() {
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let ffprobe = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFPROBE").unwrap());
      let workspace = Workspace::create().unwrap();
      let audio = workspace.0.join("short.wav");
      let exported = workspace.0.join("short.mp4");
      for duration in [0.001_f64, 0.05, 0.199, 4.9] {
         let mut generator = command(&ffmpeg).unwrap();
         generator
            .stdin(Stdio::null())
            .args([
               "-y",
               "-f",
               "lavfi",
               "-i",
               &format!("sine=duration={duration}"),
               "-c:a",
               "pcm_s16le",
            ])
            .arg(&audio);
         run(
            &mut generator,
            PROBE_TIMEOUT,
            false,
            "FFmpeg fixture",
            &|| true,
         )
         .unwrap();

         let (_, bytes) = prepare(&audio, &ffmpeg, &ffprobe, false, &|| true).unwrap();
         fs::write(&exported, bytes).unwrap();
         let rendered = probe(&ffprobe, &mut File::open(&exported).unwrap(), &|| true).unwrap();
         assert!(rendered.h264_420 && rendered.aac);
         let actual = rendered.duration.unwrap();
         assert!(
            (actual - duration).abs() <= 0.04,
            "Expected {duration} seconds, got {actual}"
         );
      }
   }

   #[test]
   #[ignore = "requires an absolute SUNBIRD_TEST_FFMPEG path"]
   fn stops_running_ffmpeg_on_cancellation() {
      use std::sync::atomic::AtomicBool;

      let _job = MEDIA_JOB.lock().unwrap();
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let workspace = Workspace::create().unwrap();
      let output = workspace.0.join("running.ts");
      let mut command = command(&ffmpeg).unwrap();
      command
         .args([
            "-nostdin",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=64x64:r=5",
            "-c:v",
            "mpeg2video",
            "-f",
            "mpegts",
         ])
         .arg(&output);
      let active = AtomicBool::new(true);
      let result = thread::scope(|scope| {
         let cancel = scope.spawn(|| {
            let started = Instant::now();
            while !output.is_file() && started.elapsed() < Duration::from_secs(5) {
               thread::sleep(Duration::from_millis(25));
            }
            assert!(output.is_file(), "FFmpeg did not open its output");
            active.store(false, Ordering::Release);
         });
         let result = run(
            &mut command,
            Duration::from_secs(10),
            false,
            "FFmpeg",
            &|| active.load(Ordering::Acquire),
         );
         cancel.join().unwrap();
         result
      });
      assert_eq!(result, check_active(&|| false).map(|()| Vec::new()));
      // Windows refuses to remove the output while FFmpeg still owns it.
      fs::remove_file(output).unwrap();
   }

   #[test]
   #[ignore = "requires absolute SUNBIRD_TEST_FFMPEG and SUNBIRD_TEST_FFPROBE paths"]
   fn rejects_playlist_renamed_to_video() {
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let ffprobe = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFPROBE").unwrap());
      let workspace = Workspace::create().unwrap();
      let playlist = workspace.0.join("playlist.mp4");
      fs::write(&playlist, b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nhttp://127.0.0.1:1/segment.ts\n#EXT-X-ENDLIST\n").unwrap();
      assert!(prepare(&playlist, &ffmpeg, &ffprobe, true, &|| true).is_err());
      fs::write(&playlist, b"ffconcat version 1.0\nfile other.wav\n").unwrap();
      assert!(prepare(&playlist, &ffmpeg, &ffprobe, true, &|| true).is_err());
   }
}

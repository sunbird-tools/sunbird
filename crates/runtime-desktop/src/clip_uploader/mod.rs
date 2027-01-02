use std::{
   fs::OpenOptions,
   io::{
      self,
      Cursor,
      Read,
   },
   os::windows::fs::OpenOptionsExt,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::UNIX_EPOCH,
};

use phoenix_runtime::PreparedClip;
use zip::{
   ZipWriter,
   write::SimpleFileOptions,
};

mod media;
mod transfer;
#[cfg(test)] pub use transfer::track;
pub use transfer::{
   is_clip,
   progress,
   send,
   upload_active,
};
const MIB: u64 = 1 << 20;
const LIMIT: u64 = 100 * MIB - 24;
static ACTIVE: Mutex<()> = Mutex::new(());
static PREPARING_TURKISH: AtomicBool = AtomicBool::new(false);

const fn localized<'a>(turkish: bool, english: &'a str, translation: &'a str) -> &'a str {
   if turkish { translation } else { english }
}

fn preparing_text<'a>(english: &'a str, translation: &'a str) -> &'a str {
   localized(preparing_in_turkish(), english, translation)
}

fn preparing_in_turkish() -> bool {
   PREPARING_TURKISH.load(Ordering::Relaxed)
}

fn check_active(active: &dyn Fn() -> bool) -> Result<(), String> {
   if active() {
      Ok(())
   } else {
      Err(
         preparing_text(
            "Clip preparation cancelled.",
            "Klip hazırlama iptal edildi.",
         )
         .into(),
      )
   }
}

struct ActiveReader<'a, R>(R, &'a dyn Fn() -> bool);

impl<R: Read> Read for ActiveReader<'_, R> {
   fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
      check_active(self.1).map_err(io::Error::other)?;
      self.0.read(buffer)
   }
}

fn winget_bin() -> Option<PathBuf> {
   let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
      .join("Microsoft/WinGet/Packages/Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe");
   let mut bins = root.read_dir().ok()?.flatten().filter_map(|entry| {
      let name = entry.file_name().into_string().ok()?;
      let version = name.strip_prefix("ffmpeg-")?.strip_suffix("-full_build")?;
      let numbers = version
         .split('.')
         .map(str::parse::<u32>)
         .collect::<Result<Vec<_>, _>>()
         .ok()?;
      let bin = entry.path().join("bin");
      (bin.join("ffmpeg.exe").is_file() && bin.join("ffprobe.exe").is_file())
         .then_some((numbers, bin))
   });
   bins
      .by_ref()
      .max_by_key(|(v, _)| v.clone())
      .map(|(_, dir)| dir)
}

fn tools() -> Result<(PathBuf, PathBuf), String> {
   // Never search the current directory or a plugin-selected path.
   let dir = std::env::var_os("SUNBIRD_FFMPEG_DIR")
      .map(PathBuf::from)
      .or_else(winget_bin)
      .ok_or_else(|| {
         preparing_text(
            "Set SUNBIRD_FFMPEG_DIR to the trusted FFmpeg bin directory.",
            "SUNBIRD_FFMPEG_DIR için güvenilir FFmpeg bin klasörünü belirtin.",
         )
      })?;
   if !dir.is_absolute() {
      return Err(
         preparing_text(
            "An absolute FFmpeg directory is required.",
            "FFmpeg klasörünün tam yolu gerekli.",
         )
         .into(),
      );
   }
   media::local_path(&dir)?;
   let pair = (dir.join("ffmpeg.exe"), dir.join("ffprobe.exe"));
   if !pair.0.is_file() || !pair.1.is_file() {
      return Err(
         preparing_text(
            "FFmpeg and FFprobe are required.",
            "FFmpeg ve FFprobe gerekli.",
         )
         .into(),
      );
   }
   Ok(pair)
}

pub fn pick(
   options: [bool; 4],
   turkish: bool,
   active: &dyn Fn() -> bool,
) -> Result<Option<PreparedClip>, String> {
   if !active() {
      return Ok(None);
   }
   let _guard = ACTIVE.try_lock().map_err(|_| {
      localized(
         turkish,
         "A clip is already being prepared.",
         "Zaten bir klip hazırlanıyor.",
      )
   })?;
   PREPARING_TURKISH.store(turkish, Ordering::Relaxed);
   let picker = phoenix_ui_desktop::Pick {
      title:      preparing_text(
         "ClipUploader - choose a file to share with Discord",
         "ClipUploader - Discord'da paylaşılacak dosyayı seçin",
      ),
      label:      preparing_text("All files", "Tüm dosyalar"),
      extensions: &[],
   };
   let Some(path) = phoenix_ui_desktop::pick_path_while(&picker, active).map_err(|error| {
      format!(
         "{}: {error}",
         preparing_text("Could not open the file dialog", "Dosya seçici açılamadı"),
      )
   })?
   else {
      return Ok(None);
   };
   check_active(active)?;
   let (ffmpeg, probe) = tools()?;
   let clip = prepare(&path, &ffmpeg, &probe, options, active)?;
   check_active(active)?;
   transfer::remember_language(&clip.bytes, turkish);
   Ok(Some(clip))
}

fn prepare(
   path: &Path,
   ffmpeg: &Path,
   probe: &Path,
   [video, audio, compress, zip]: [bool; 4],
   active: &dyn Fn() -> bool,
) -> Result<PreparedClip, String> {
   check_active(active)?;
   media::local_path(path)?;
   let path = path
      .canonicalize()
      .map_err(|_| preparing_text("Cannot open selection.", "Seçilen dosya açılamadı."))?;
   media::local_path(&path)?;
   let info = path.metadata().map_err(|_| {
      preparing_text(
         "Cannot inspect selection.",
         "Seçilen dosyanın bilgileri okunamadı.",
      )
   })?;
   if !info.is_file() || !(1..=300 * MIB).contains(&info.len()) {
      return Err(
         preparing_text(
            "Choose a non-empty file up to 300 MiB.",
            "300 MiB'a kadar boş olmayan bir dosya seçin.",
         )
         .into(),
      );
   }
   let modified = info
      .modified()
      .ok()
      .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
      .and_then(|d| u64::try_from(d.as_millis()).ok())
      .unwrap_or_default();
   let ext = path
      .extension()
      .and_then(|x| x.to_str())
      .unwrap_or("")
      .to_ascii_lowercase();
   let (filename, bytes) = match ext.as_str() {
      "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "flv" | "wmv" | "mpg" | "mpeg" | "ts"
      | "m2ts" | "mts" | "3gp" | "ogv" | "asf" | "vob" | "divx" | "rmvb" | "f4v" => {
         if !video {
            return Err(
               preparing_text("Video clips are disabled.", "Video klipleri devre dışı.").into(),
            );
         }
         media::prepare(&path, ffmpeg, probe, compress, active)?
      },
      "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "oga" | "opus" | "wma" | "aiff" | "aif"
      | "amr" => {
         if !audio {
            return Err(
               preparing_text("Audio clips are disabled.", "Ses klipleri devre dışı.").into(),
            );
         }
         media::prepare(&path, ffmpeg, probe, false, active)?
      },
      _ if zip && (20 * MIB..=100 * MIB).contains(&info.len()) => archive(&path, ffmpeg, active)?,
      _ => {
         return Err(
            preparing_text(
               "Choose video, audio or a 20–100 MiB file with ZIP enabled.",
               "Bir video, ses veya ZIP etkinken 20–100 MiB boyutunda bir dosya seçin.",
            )
            .into(),
         );
      },
   };
   if bytes.len() as u64 > LIMIT {
      return Err(preparing_text("Clip exceeds 100 MiB.", "Klip 100 MiB sınırını aşıyor.").into());
   }
   Ok(PreparedClip {
      filename,
      bytes,
      modified,
   })
}

fn archive(
   path: &Path,
   ffmpeg: &Path,
   active: &dyn Fn() -> bool,
) -> Result<(String, Vec<u8>), String> {
   let name = path
      .file_name()
      .and_then(|s| s.to_str())
      .ok_or_else(|| preparing_text("Invalid file name.", "Dosya adı geçersiz."))?;
   // Hold the selection through preview generation and ZIP writing. Windows
   // permits other readers, but rejects concurrent writes and deletion.
   let file = OpenOptions::new()
      .read(true)
      .share_mode(1)
      .open(path)
      .map_err(|_| preparing_text("Cannot read selection.", "Seçilen dosya okunamadı."))?;
   let info = file.metadata().map_err(|_| {
      preparing_text(
         "Cannot inspect selection.",
         "Seçilen dosyanın bilgileri okunamadı.",
      )
   })?;
   if !info.is_file() || !(20 * MIB..=100 * MIB).contains(&info.len()) {
      return Err(preparing_text("The selected file changed.", "Seçilen dosya değişti.").into());
   }
   let mut command = media::command(ffmpeg)?;
   command.args([
      "-nostdin",
      "-f",
      "lavfi",
      "-i",
      "color=black:s=128x96:r=5:d=1",
      "-threads",
      "1",
      "-c:v",
      "libx264",
      "-preset",
      "ultrafast",
      "-movflags",
      "frag_keyframe+empty_moov",
      "-f",
      "mp4",
      "pipe:1",
   ]);
   let cover = media::run(
      &mut command,
      std::time::Duration::from_secs(15),
      true,
      preparing_text("ZIP preview", "ZIP önizlemesi"),
      active,
   )?;
   if cover.get(4..8) != Some(b"ftyp") || cover.len() >= 16 * 1024 {
      return Err(preparing_text("Invalid ZIP preview.", "ZIP önizlemesi geçersiz.").into());
   }
   // A free box makes the archive skippable to MP4 readers, so the
   // final clip UUID remains visible after the ZIP central directory.
   let mut prefix = cover;
   let offset = prefix.len();
   prefix.extend_from_slice(b"\0\0\0\0free");
   let mut bytes = Cursor::new(prefix);
   bytes.set_position(bytes.get_ref().len() as u64);
   // Store offsets relative to the complete self-extracting archive, including
   // the MP4 prefix.
   let mut writer = ZipWriter::new(bytes);
   writer
      .start_file(
         name,
         SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(3)),
      )
      .map_err(|_| preparing_text("Cannot start ZIP.", "ZIP arşivi başlatılamadı."))?;
   let size = io::copy(
      &mut ActiveReader((&file).take(info.len() + 1), active),
      &mut writer,
   )
   .map_err(|_| preparing_text("Cannot write ZIP.", "ZIP arşivi yazılamadı."))?;
   if size != info.len() {
      return Err(preparing_text("The selected file changed.", "Seçilen dosya değişti.").into());
   }
   let mut bytes = writer
      .finish()
      .map_err(|_| preparing_text("Cannot finish ZIP.", "ZIP arşivi tamamlanamadı."))?
      .into_inner();
   let box_size = u32::try_from(bytes.len() - offset)
      .map_err(|_| preparing_text("Archive too large.", "Arşiv çok büyük."))?;
   bytes[offset..offset + 4].copy_from_slice(&box_size.to_be_bytes());
   Ok((format!("{name}.zip.mp4"), bytes))
}

#[cfg(test)]
mod tests {
   use std::{
      cell::Cell,
      fs::File,
   };

   use super::*;

   #[test]
   #[ignore = "requires SUNBIRD_TEST_FFMPEG"]
   fn archive_locks_source_before_starting_preview() {
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let workspace = media::Workspace::create().unwrap();
      let path = workspace.0.join("archive.dat");
      File::create_new(&path).unwrap().set_len(20 * MIB).unwrap();
      let tested = Cell::new(false);
      archive(&path, &ffmpeg, &|| {
         if !tested.replace(true) {
            let writer = OpenOptions::new().write(true).open(&path);
            assert_eq!(writer.unwrap_err().raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
         }
         true
      })
      .unwrap();
      assert!(tested.get());
      assert!(OpenOptions::new().write(true).open(&path).is_ok());
   }

   #[test]
   #[ignore = "requires SUNBIRD_TEST_FFMPEG"]
   fn archive_round_trip() {
      let ffmpeg = PathBuf::from(std::env::var_os("SUNBIRD_TEST_FFMPEG").unwrap());
      let workspace = media::Workspace::create().unwrap();
      let path = workspace.0.join("archive.dat");
      let file = File::create_new(&path).unwrap();
      file.set_len(20 * MIB).unwrap();
      drop(file);
      let blocked = prepare(&path, &ffmpeg, &ffmpeg, [true, true, true, false], &|| true);
      let result = prepare(&path, &ffmpeg, &ffmpeg, [true, true, true, true], &|| true);
      assert!(blocked.is_err());
      let PreparedClip {
         filename,
         mut bytes,
         ..
      } = result.unwrap();
      assert!(filename.ends_with(".zip.mp4"));
      assert_eq!(&bytes[4..8], b"ftyp");
      bytes.extend_from_slice(
         b"\0\0\0\x18uuid\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF",
      );
      let mut at = 0;
      while at < bytes.len() - 24 {
         let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
         assert!(len >= 8);
         at += len;
      }
      assert_eq!(at, bytes.len() - 24);
      assert_eq!(&bytes[at + 4..at + 8], b"uuid");
      let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
      let mut entry = zip.by_index(0).unwrap();
      assert_eq!(
         entry.name().unwrap(),
         path.file_name().unwrap().to_str().unwrap()
      );
      assert_eq!(io::copy(&mut entry, &mut io::sink()).unwrap(), 20 * MIB);
   }
}

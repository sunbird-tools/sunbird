//! Files the user picks for a plugin. Only this host holds paths and open
//! files.

use std::{
   collections::VecDeque,
   fs::File,
   io::{
      self,
      Cursor,
      Read,
   },
   path::Path,
   sync::{
      Arc,
      Mutex,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use super::{
   Guest,
   bindings::sunbird::plugin::{
      commands,
      http::BodyPart,
   },
   imports::owner,
   lock,
   session::off_thread,
};
use crate::{
   FilePick,
   UiRefusal,
};

/// The most of a file one read puts into a guest's memory, which never shrinks.
const CHUNK: u32 = 1 << 20;

pub struct PickedFile(Arc<Picked>);

struct Picked {
   name: String,
   size: u64,
   /// None once closed.
   file: Mutex<Option<Source>>,
   /// How much of the request that `send-file` sends has been read.
   sent: AtomicU64,
}

#[derive(Clone)]
enum Source {
   File(Arc<File>),
   Bytes(Arc<[u8]>),
}

impl Picked {
   const fn new(name: String, size: u64, source: Source) -> Self {
      Self {
         name,
         size,
         file: Mutex::new(Some(source)),
         sent: AtomicU64::new(0),
      }
   }

   fn of(chosen: FilePick) -> io::Result<Self> {
      match chosen {
         FilePick::Path(path) => Self::open(&path),
         FilePick::Bytes { name, bytes } => {
            Ok(Self::new(name, bytes.len() as u64, Source::Bytes(bytes.into())))
         },
         FilePick::Unread(why) => Err(io::Error::other(why)),
      }
   }

   fn open(path: &Path) -> io::Result<Self> {
      // Opening a pipe would wait for its writer.
      let meta = path.metadata()?;
      if !meta.is_file() {
         return Err(io::Error::other("not a regular file"));
      }
      let name = path
         .file_name()
         .map_or_default(|name| name.to_string_lossy().into_owned());
      Ok(Self::new(
         name,
         meta.len(),
         Source::File(Arc::new(File::open(path)?)),
      ))
   }

   /// Never waits for a read in progress. The next one fails.
   fn close(&self) {
      lock(&self.file).take();
   }

   /// Reads at `offset`, sharing no position with other readers.
   fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
      #[cfg(unix)] use std::os::unix::fs::FileExt as _;
      #[cfg(windows)] use std::os::windows::fs::FileExt as _;

      let source = lock(&self.file)
         .clone()
         .ok_or_else(|| io::Error::other("the file is closed"))?;
      let file = match source {
         Source::File(file) => file,
         Source::Bytes(bytes) => {
            let at = usize::try_from(offset).map_or(bytes.len(), |at| at.min(bytes.len()));
            return (&bytes[at..]).read(buffer);
         },
      };
      #[cfg(unix)]
      return file.read_at(buffer, offset);
      #[cfg(windows)]
      return file.seek_read(buffer, offset);
   }
}

/// What is left to read of a range of a picked file.
struct Range {
   file: Arc<Picked>,
   at:   u64,
   left: u64,
}

impl Read for Range {
   fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
      let most = usize::try_from(self.left).map_or(buffer.len(), |left| left.min(buffer.len()));
      let read = self.file.read_at(&mut buffer[..most], self.at)?;
      self.at += read as u64;
      self.left -= read as u64;
      Ok(read)
   }
}

/// The body of a `send-file`, read as it goes out.
pub struct Body {
   file:    Arc<Picked>,
   parts:   VecDeque<Part>,
   pub len: u64,
}

enum Part {
   Bytes(Cursor<Vec<u8>>),
   File(Range),
}

impl Read for Body {
   fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
      if buffer.is_empty() {
         return Ok(0);
      }
      while let Some(part) = self.parts.front_mut() {
         let read = match part {
            Part::Bytes(bytes) => bytes.read(buffer)?,
            Part::File(range) => {
               match range.read(buffer)? {
                  // It got shorter since, and the server waits for all of it.
                  0 if range.left > 0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                  read => read,
               }
            },
         };
         if read > 0 {
            self.file.sent.fetch_add(read as u64, Ordering::Relaxed);
            return Ok(read);
         }
         self.parts.pop_front();
      }
      Ok(0)
   }
}

impl PickedFile {
   pub fn open(chosen: FilePick) -> io::Result<Self> {
      Picked::of(chosen).map(|picked| Self(Arc::new(picked)))
   }

   /// Its size in bytes when it was opened.
   pub fn size(&self) -> u64 {
      self.0.size
   }

   /// `parts` as one body, unless one lies outside the file.
   pub fn body(&self, parts: Vec<BodyPart>) -> Option<Body> {
      let mut len = 0u64;
      let parts = parts
         .into_iter()
         .map(|part| {
            let (part, size) = match part {
               BodyPart::Bytes(bytes) => {
                  let size = bytes.len() as u64;
                  (Part::Bytes(Cursor::new(bytes)), size)
               },
               BodyPart::File(range) => {
                  if range.offset.checked_add(range.length)? > self.0.size {
                     return None;
                  }
                  let part = Range {
                     file: Arc::clone(&self.0),
                     at:   range.offset,
                     left: range.length,
                  };
                  (Part::File(part), range.length)
               },
            };
            len = len.checked_add(size)?;
            Some(part)
         })
         .collect::<Option<_>>()?;
      self.0.sent.store(0, Ordering::Relaxed);
      Some(Body {
         file: Arc::clone(&self.0),
         parts,
         len,
      })
   }
}

/// Also as the plugin traps or is turned off, which ends its uploads.
impl Drop for PickedFile {
   fn drop(&mut self) {
      self.0.close();
   }
}

impl<T: Send> commands::HostWithStore<T> for HasSelf<Guest> {
   async fn pick_file(
      accessor: &Accessor<T, Self>,
   ) -> Result<Option<Resource<PickedFile>>, String> {
      if accessor.with(|mut access| access.get().blocking) {
         return Err("Discord waits for this handler, so it can't ask for a file".to_owned());
      }
      let platform = crate::platform().ok_or("Sunbird has not started")?;
      let plugin = owner(accessor);
      let title = format!("Choose a File for {}", plugin.name);
      let picked = off_thread(&plugin, move || {
         let chosen = platform.open_file(&title).map_err(|refusal| {
            match refusal {
               UiRefusal::NotOnThisPlatform => "not on this platform",
               UiRefusal::NotFoundInThisBuild | UiRefusal::Failed => "no file dialog opened",
            }
            .to_owned()
         })?;
         chosen
            .map(|chosen| Picked::of(chosen).map_err(|err| err.to_string()))
            .transpose()
      })
      .await
      .ok_or("no thread for the file dialog")??;
      let Some(picked) = picked else {
         return Ok(None);
      };
      accessor
         .with(|mut access| access.get().table.push(PickedFile(Arc::new(picked))))
         .map(Some)
         .map_err(|err| err.to_string())
   }
}

impl commands::HostPickedFile for Guest {
   fn name(&mut self, file: Resource<PickedFile>) -> String {
      self
         .table
         .get(&file)
         .map_or_default(|file| file.0.name.clone())
   }

   fn size(&mut self, file: Resource<PickedFile>) -> u64 {
      self.table.get(&file).map_or_default(|file| file.0.size)
   }

   fn sent(&mut self, file: Resource<PickedFile>) -> u64 {
      self
         .table
         .get(&file)
         .map_or_default(|file| file.0.sent.load(Ordering::Relaxed))
   }

   fn close(&mut self, file: Resource<PickedFile>) {
      if let Ok(file) = self.table.get(&file) {
         file.0.close();
      }
   }

   fn drop(&mut self, file: Resource<PickedFile>) -> wasmtime::Result<()> {
      self.table.delete(file)?;
      Ok(())
   }
}

impl<T: Send> commands::HostPickedFileWithStore<T> for HasSelf<Guest> {
   async fn read(
      accessor: &Accessor<T, Self>,
      file: Resource<PickedFile>,
      offset: u64,
      length: u32,
   ) -> Result<Vec<u8>, String> {
      let file = accessor
         .with(|mut access| {
            access
               .get()
               .table
               .get(&file)
               .map(|file| Arc::clone(&file.0))
         })
         .map_err(|err| err.to_string())?;
      off_thread(&owner(accessor), move || {
         let mut range = Range {
            file,
            at: offset,
            left: u64::from(length.min(CHUNK)),
         };
         let mut bytes = Vec::with_capacity(length.min(CHUNK) as usize);
         range.read_to_end(&mut bytes).map(|_| bytes)
      })
      .await
      .ok_or("no thread to read the file on")?
      .map_err(|err| err.to_string())
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::wasm::bindings::sunbird::plugin::http::FileRange;

   #[test]
   fn a_body_ends_early_only_with_an_error() {
      let path = std::env::temp_dir().join(format!("sunbird-picked-{}", std::process::id()));
      std::fs::write(&path, b"0123456789").unwrap();
      let file = PickedFile(Arc::new(Picked::open(&path).unwrap()));
      let range = |offset, length| BodyPart::File(FileRange { offset, length });
      assert!(file.body(vec![range(8, 3)]).is_none());
      assert!(file.body(vec![range(u64::MAX, 2)]).is_none());

      let parts = || vec![range(0, 4), BodyPart::Bytes(b"-tag-".to_vec()), range(7, 3)];
      let mut body = file.body(parts()).unwrap();
      let mut sent = Vec::new();
      body.read_to_end(&mut sent).unwrap();
      assert_eq!(sent, b"0123-tag-789");
      assert_eq!(body.len, 12);

      // Closing stops an upload under way.
      let mut body = file.body(parts()).unwrap();
      body.read_exact(&mut [0; 2]).unwrap();
      file.0.close();
      assert!(body.read(&mut [0; 2]).is_err());

      let file = PickedFile(Arc::new(Picked::open(&path).unwrap()));
      let mut body = file.body(parts()).unwrap();
      std::fs::write(&path, b"01234567").unwrap();
      let err = body.read_to_end(&mut Vec::new()).unwrap_err();
      assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
      std::fs::remove_file(&path).unwrap();
   }

   #[test]
   fn a_file_in_memory_reads_like_one_on_disk() {
      let chosen = FilePick::Bytes {
         name:  "note.txt".to_owned(),
         bytes: b"0123456789".to_vec(),
      };
      let file = PickedFile(Arc::new(Picked::of(chosen).unwrap()));
      assert_eq!((file.0.name.as_str(), file.0.size), ("note.txt", 10));

      let sent = || file.0.sent.load(Ordering::Relaxed);
      let body = || {
         let range = FileRange {
            offset: 6,
            length: 4,
         };
         file.body(vec![BodyPart::Bytes(b"tag".to_vec()), BodyPart::File(range)])
      };
      let mut read = Vec::new();
      body().unwrap().read_to_end(&mut read).unwrap();
      assert_eq!(read, b"tag6789");
      assert_eq!(sent(), 7);

      // Each request counts from the start.
      let mut next = body().unwrap();
      assert_eq!(sent(), 0);
      file.0.close();
      next.read_exact(&mut [0; 3]).unwrap();
      assert!(next.read(&mut [0; 1]).is_err());
      assert_eq!(sent(), 3);
   }
}

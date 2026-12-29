//! `file-picker.on-refused-files`: files the user adds to a message that
//! Discord refuses, offered to wasm plugins.

use std::sync::{
   Arc,
   Mutex,
   Weak,
};

use wasmtime::component::Resource;

use super::{
   Guest,
   bindings::sunbird::plugin::{
      file_picker::{
         self,
         Refusal,
      },
      types::Place,
   },
   imports::next_id,
   lock,
   picked_file::PickedFile,
   session::Session,
};
use crate::{
   FilePick,
   UiRefusal,
};

#[derive(Clone)]
struct Hook {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
}

static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

pub struct RefusedFiles(u64);

/// Both ends hold `HOOKS` while they switch the platform's hook, so a last
/// drop racing a first hook can't leave it off.
impl Drop for RefusedFiles {
   fn drop(&mut self) {
      let mut hooks = lock(&HOOKS);
      hooks.retain(|hook| hook.id != self.0);
      if hooks.is_empty()
         && let Some(platform) = crate::platform()
      {
         let _ = platform.refused_files(false);
      }
   }
}

impl Guest {
   pub(crate) fn hook_refused_files(&mut self, tag: u32) -> Result<Resource<RefusedFiles>, String> {
      let platform = crate::platform().ok_or("Sunbird has not started")?;
      let id = next_id();
      {
         let mut hooks = lock(&HOOKS);
         if hooks.is_empty() {
            platform.refused_files(true).map_err(|refusal| {
               match refusal {
                  UiRefusal::NotOnThisPlatform => "not on this platform",
                  UiRefusal::NotFoundInThisBuild | UiRefusal::Failed => {
                     "Sunbird can't see refused files on this Discord build"
                  },
               }
               .to_owned()
            })?;
         }
         hooks.push(Hook {
            id,
            session: self.session.clone(),
            tag,
         });
      }
      self
         .table
         .push(RefusedFiles(id))
         .map_err(|err| err.to_string())
   }
}

impl file_picker::HostRefusedFiles for Guest {
   fn drop(&mut self, hook: Resource<RefusedFiles>) -> wasmtime::Result<()> {
      self.table.delete(hook)?;
      Ok(())
   }
}

/// Refused files a plugin took, open for it. They close when this drops.
pub struct TakenFiles {
   session: Arc<Session>,
   tag:     u32,
   files:   Vec<PickedFile>,
}

/// See [`crate::wasm_take_refused_files`].
pub fn take(
   sizes: &[u64],
   limit: u64,
   files: impl FnOnce() -> Option<Vec<FilePick>>,
) -> Option<TakenFiles> {
   let hooks = lock(&HOOKS).clone();
   let (session, tag) = first_taker(&hooks, |hook| {
      let session = hook.session.upgrade()?;
      let takes = session.blocking("refused files", async |accessor, exports| {
         match exports.refused_files.as_ref() {
            Some(handler) => {
               handler
                  .call_takes_refused_files(
                     accessor,
                     hook.tag,
                     Refusal::TooLarge,
                     sizes.to_vec(),
                     limit,
                  )
                  .await
            },
            None => Ok(false),
         }
      })?;
      takes.then_some((session, hook.tag))
   })?;
   Some(TakenFiles {
      session,
      tag,
      files: open(sizes, files()?)?,
   })
}

/// What the first hook to take the files answers with. One that refuses them,
/// traps or stays busy answers `None`.
fn first_taker<T>(hooks: &[Hook], ask: impl Fn(&Hook) -> Option<T>) -> Option<T> {
   hooks.iter().find_map(ask)
}

/// The files as handles, unless one is not what Discord said it is.
fn open(sizes: &[u64], files: Vec<FilePick>) -> Option<Vec<PickedFile>> {
   let files = files
      .into_iter()
      .map(PickedFile::open)
      .collect::<Result<Vec<_>, _>>()
      .inspect_err(|err| log::warn!("refused files: {err}, left to Discord"))
      .ok()?;
   files
      .iter()
      .map(PickedFile::size)
      .eq(sizes.iter().copied())
      .then_some(files)
}

impl TakenFiles {
   /// Hands the files to the plugin, as added to a message in `channel`.
   pub fn deliver(self, channel: u64, guild: Option<u64>) {
      let Self {
         session,
         tag,
         files,
      } = self;
      let place = Place {
         channel: Some(channel),
         guild,
      };
      session.run(Box::new(move |accessor, instance| {
         Box::pin(async move {
            let Some(handler) = instance.refused_files.as_ref() else {
               return Ok(());
            };
            let files = accessor.with(|mut access| {
               let table = &mut access.get().table;
               files
                  .into_iter()
                  .map(|file| table.push(file))
                  .collect::<Result<Vec<_>, _>>()
            })?;
            handler
               .call_refused_files(accessor, tag, files, place)
               .await
         })
      }));
   }
}

#[cfg(test)]
mod tests {
   use std::{
      cell::Cell,
      io::Read as _,
   };

   use super::*;
   use crate::wasm::bindings::sunbird::plugin::http::{
      BodyPart,
      FileRange,
   };

   fn pasted() -> Vec<FilePick> {
      vec![FilePick::Bytes {
         name:  "image.png".to_owned(),
         bytes: vec![1; 10],
      }]
   }

   fn hook(tag: u32) -> Hook {
      Hook {
         id: u64::from(tag),
         session: Weak::new(),
         tag,
      }
   }

   #[test]
   fn only_a_plugin_that_says_yes_takes_the_files() {
      let asked = Cell::new(0);
      let taker = |answers: &[Option<bool>]| {
         asked.set(0);
         let hooks = (0..)
            .zip(answers)
            .map(|(tag, _)| hook(tag))
            .collect::<Vec<_>>();
         first_taker(&hooks, |hook| {
            asked.update(|asked| asked + 1);
            // `None` is a trap or a busy plugin, as `Session::blocking` tells
            // it.
            answers[hook.tag as usize]?.then_some(hook.tag)
         })
      };
      assert_eq!(taker(&[]), None);
      assert_eq!(taker(&[Some(false)]), None);
      assert_eq!(taker(&[None]), None);
      assert_eq!(taker(&[Some(false), None, Some(true), Some(true)]), Some(2));
      assert_eq!(asked.get(), 3);
   }

   #[test]
   fn files_that_are_not_what_discord_said_stay_with_it() {
      assert!(open(&[10], pasted()).is_some());
      assert!(open(&[11], pasted()).is_none());
      assert!(open(&[10, 10], pasted()).is_none());
      let gone = std::env::temp_dir().join("sunbird-refused-and-gone");
      assert!(open(&[10], vec![FilePick::Path(gone)]).is_none());
   }

   #[test]
   fn files_close_with_the_list_a_call_got() {
      let files = open(&[10], pasted()).unwrap();
      let whole = BodyPart::File(FileRange {
         offset: 0,
         length: 10,
      });
      let mut upload = files[0].body(vec![whole]).unwrap();
      upload.read_exact(&mut [0; 4]).unwrap();
      // A guest's list drops as its handler returns.
      drop(files);
      assert!(upload.read(&mut [0; 4]).is_err());
   }

   #[test]
   fn nothing_is_taken_without_a_hook() {
      let taken = take(&[10], 5, || panic!("the files are read only once taken"));
      assert!(taken.is_none());
   }
}

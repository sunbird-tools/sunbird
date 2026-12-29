//! Files the user adds to a message that Discord refuses for their size, for
//! `file-picker.on-refused-files`.
//!
//! A drop, a paste and the file dialog all hand their files to one function,
//! which stages them, or drops them and returns the error its callers show. A
//! detour on it offers the ones over the account's limit to plugins. Once one
//! takes them, Discord gets them apart from the rest, so it refuses and drops
//! them as ever, and only what became of the rest reaches its caller.

use std::{
   ffi::{
      OsStr,
      c_void,
   },
   panic::{
      AssertUnwindSafe,
      catch_unwind,
   },
   ptr,
   slice,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   FilePick,
   TakenFiles,
   store,
};
use phoenix_sigs::locate::uploads::{
   self,
   Uploads,
};

use crate::discord::{
   RawVec,
   host_alloc,
};

/// `Result<Vec<u64>, UploadError>`: the ids of the new uploads, or where
/// `refused` is 1 an error in their place.
#[repr(C)]
struct Outcome {
   refused: usize,
   cap:     usize,
   ids:     *mut u64,
   len:     usize,
}

/// `fn(out, &client, eager, channel, kind, files, mode, id) -> out`. The small
/// arguments ride in whole registers or stack slots, so they pass through as
/// `usize`.
type StageFn = unsafe extern "C" fn(
   *mut Outcome,
   *const c_void,
   usize,
   u64,
   usize,
   *mut RawVec,
   usize,
   usize,
) -> *mut Outcome;
type NitroFn = unsafe extern "C" fn(*const c_void) -> bool;
type LimitFn = unsafe extern "C" fn(*const c_void, u64) -> u64;

struct Hook {
   found: Uploads,
   stage: StageFn,
   nitro: NitroFn,
   limit: LimitFn,
}

/// A forum's and a media channel's type, whose box writes a new post's first
/// message.
const POSTS: [u16; 2] = [15, 16];
/// Enough for a file, which holds words and no vectors.
const ALIGN: usize = 16;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK: OnceLock<Hook> = OnceLock::new();

/// Hooks the function from [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("uploads::uploads", || uploads::uploads(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("uploads: {err}, refused files stay with Discord");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour takes and passes on
   // every argument word the function has.
   let stage = unsafe {
      crate::hook::<StageFn>(image, found.stage, staging as *const () as usize, "uploads")
   };
   let Some(stage) = stage else {
      return;
   };
   // SAFETY: the function calls both with these arguments.
   let (nitro, limit) = unsafe {
      (
         std::mem::transmute::<usize, NitroFn>(found.nitro),
         std::mem::transmute::<usize, LimitFn>(found.limit),
      )
   };
   log::info!("uploads: hooked @ {:#x}", found.stage);
   let _ = HOOK.set(Hook {
      found,
      stage,
      nitro,
      limit,
   });
}

pub fn ready() -> bool {
   HOOK.get().is_some()
}

pub fn set_active(active: bool) {
   ACTIVE.store(active, Ordering::Release);
}

extern "C" fn staging(
   out: *mut Outcome,
   client: *const c_void,
   eager: usize,
   channel: u64,
   kind: usize,
   files: *mut RawVec,
   mode: usize,
   id: usize,
) -> *mut Outcome {
   // The jump is written just before `HOOK` is set, all before Discord runs.
   let hook = HOOK.wait();
   let stage = |out: *mut Outcome, files: *mut RawVec| {
      // SAFETY: the trampoline runs the function with Phoenix's arguments, and
      // the `Vec` is its own to drop.
      unsafe { (hook.stage)(out, client, eager, channel, kind, files, mode, id) }
   };
   // A file added to a message, not a new thread's, a command's or one that
   // replaces another.
   if ACTIVE.load(Ordering::Acquire) && kind.to_le_bytes()[0] == 0 && mode == 0 {
      // SAFETY: Phoenix's live client and files.
      let taken = catch_unwind(AssertUnwindSafe(|| unsafe {
         offer(hook, client, channel, &*files)
      }));
      if let Ok(Some((over, taken))) = taken {
         // SAFETY: `over` has an entry for each of the live files.
         let split = unsafe {
            split(hook.found.file, &over, &*files, host_alloc, |out, files| {
               stage(out, files);
            })
         };
         if let Some((refused, outcome)) = split {
            if refused {
               let guild = phoenix_runtime::state()
                  .and_then(|state| store::channel_guild(&state.files_dir(), channel));
               taken.deliver(channel, guild);
            }
            // SAFETY: Phoenix's return slot.
            unsafe { out.write(outcome) };
            return out;
         }
      }
   }
   stage(out, files)
}

/// Which of `files` a plugin took, all over the limit of `channel`, and their
/// handles.
///
/// # Safety
///
/// `client` and `files` are the live arguments Phoenix passed the function.
unsafe fn offer(
   hook: &Hook,
   client: *const c_void,
   channel: u64,
   files: &RawVec,
) -> Option<(Vec<bool>, TakenFiles)> {
   // SAFETY: the function asks both of the same client.
   let (nitro, limit) = unsafe { ((hook.nitro)(client), (hook.limit)(client, channel)) };
   // With Nitro files are checked once they upload, videos after Discord
   // shrank them, and nothing here tells a video apart.
   if nitro {
      return None;
   }
   let each = || {
      (0..files.len).map(|at| {
         // SAFETY: a file in the live `Vec`.
         unsafe { files.ptr.add(at * hook.found.file) }
      })
   };
   let sizes = each()
      // SAFETY: the locator read where a file keeps its size.
      .map(|file| unsafe { file.add(hook.found.size).cast::<u64>().read_unaligned() })
      .collect::<Vec<_>>();
   let over = sizes.iter().map(|&size| size > limit).collect::<Vec<_>>();
   let refused = sizes
      .into_iter()
      .filter(|&size| size > limit)
      .collect::<Vec<_>>();
   if refused.is_empty() || writes_post(channel) {
      return None;
   }
   let taken = phoenix_runtime::wasm_take_refused_files(&refused, limit, || {
      each()
         .zip(&over)
         .filter(|&(_, &over)| over)
         // SAFETY: the locator read where a file keeps its data.
         .map(|(file, _)| unsafe { data(file.add(hook.found.source)) })
         .collect()
   })?;
   Some((over, taken))
}

fn writes_post(channel: u64) -> bool {
   phoenix_runtime::state()
      .and_then(|state| store::channel_type(&state.files_dir(), channel))
      .is_some_and(|kind| POSTS.contains(&kind))
}

/// Where a file's data is, or the data for a pasted picture.
///
/// # Safety
///
/// `source` is a live file's, laid out as [`Uploads::source`] says.
unsafe fn data(source: *const u8) -> Option<FilePick> {
   // SAFETY: forwarded from the caller.
   let tag = unsafe { source.read() };
   if tag > 1 {
      return None;
   }
   // SAFETY: an `Arc`, whose two counts come before a `Vec<u8>` or the one in a
   // `PathBuf`, of which the live file holds one.
   let bytes = unsafe {
      let shared = source.add(8).cast::<*const u8>().read_unaligned();
      let held = shared.add(16).cast::<RawVec>().read_unaligned();
      slice::from_raw_parts(held.ptr, held.len)
   };
   Some(if tag == 0 {
      FilePick::Bytes {
         name:  picture_name(bytes).to_owned(),
         bytes: bytes.to_vec(),
      }
   } else {
      // SAFETY: Phoenix's `PathBuf` encodes a path as this one does.
      FilePick::Path(unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }.into())
   })
}

/// A name for a file that has no path, which is a pasted picture. No locator
/// reads the one Discord gave it.
fn picture_name(bytes: &[u8]) -> &'static str {
   let holds = |at, magic: &[u8]| {
      bytes
         .get(at..)
         .is_some_and(|rest: &[u8]| rest.starts_with(magic))
   };
   if holds(0, b"\x89PNG") {
      "image.png"
   } else if holds(0, b"\xFF\xD8\xFF") {
      "image.jpg"
   } else if holds(0, b"GIF8") {
      "image.gif"
   } else if holds(8, b"WEBP") {
      "image.webp"
   } else {
      "file"
   }
}

impl Outcome {
   const NOTHING: Self = Self {
      refused: 0,
      cap:     0,
      ids:     ptr::dangling_mut(),
      len:     0,
   };

   const fn ids(&self) -> &[u64] {
      if self.refused != 0 {
         return &[];
      }
      // SAFETY: the live `Vec` of an outcome that is no error.
      unsafe { slice::from_raw_parts(self.ids, self.len) }
   }
}

/// Has `stage` refuse the files `over` marks and then take the others.
///
/// Returns whether it did refuse them, and what became of the others. `None`
/// when `alloc`, Discord's own, has no room, before any file moved.
///
/// # Safety
///
/// `files` is a live `Vec` of `over.len()` files of `size` bytes, whose
/// ownership goes to `stage` unless this returns `None`.
unsafe fn split(
   size: usize,
   over: &[bool],
   files: &RawVec,
   alloc: impl Fn(usize, usize) -> Option<*mut u8>,
   stage: impl Fn(&mut Outcome, &mut RawVec),
) -> Option<(bool, Outcome)> {
   let (cap, ptr) = (files.cap, files.ptr);
   let refused = over.iter().filter(|&&over| over).count();
   let mut verdict = Outcome::NOTHING;
   if refused == over.len() {
      stage(&mut verdict, &mut RawVec {
         cap,
         ptr,
         len: refused,
      });
      return Some(if verdict.refused == 0 {
         (false, verdict)
      } else {
         (true, Outcome::NOTHING)
      });
   }

   let apart = alloc(refused * size, ALIGN)?;
   let (mut gone, mut kept) = (0, 0);
   for (at, &over) in over.iter().enumerate() {
      let (to, count) = if over {
         (apart, &mut gone)
      } else {
         (ptr, &mut kept)
      };
      // SAFETY: both buffers hold their files, which are Rust values and move
      // bytewise. The kept ones only move down, over files already moved.
      unsafe { ptr::copy(ptr.add(at * size), to.add(*count * size), size) };
      *count += 1;
   }
   stage(&mut verdict, &mut RawVec {
      cap: refused,
      ptr: apart,
      len: refused,
   });
   let mut outcome = Outcome::NOTHING;
   stage(&mut outcome, &mut RawVec {
      cap,
      ptr,
      len: kept,
   });
   if outcome.refused == 0 {
      let ids = slots(over, outcome.ids(), verdict.ids());
      // The few bytes of the `Vec` this replaces leak.
      if let Some(room) = alloc(size_of_val(&*ids), align_of::<u64>()) {
         // SAFETY: fresh room for that many ids.
         unsafe { ptr::copy_nonoverlapping(ids.as_ptr().cast(), room, size_of_val(&*ids)) };
         outcome.cap = ids.len();
         outcome.ids = room.cast();
         outcome.len = ids.len();
      }
   }
   Some((verdict.refused != 0, outcome))
}

/// The id each file ended with.
///
/// The caller pairs them in order with previews of all the files it added, so
/// a file that is gone repeats the id after it, whose own preview then
/// replaces that one. Those at the end need none.
fn slots(over: &[bool], kept: &[u64], refused: &[u64]) -> Vec<u64> {
   let (mut kept, mut refused) = (kept.iter().rev(), refused.iter().rev());
   let mut after = None;
   let mut ids = over
      .iter()
      .rev()
      .filter_map(|&over| {
         let id = if over { refused.next() } else { kept.next() };
         after = id.or(after);
         after.copied()
      })
      .collect::<Vec<_>>();
   ids.reverse();
   ids
}

#[cfg(test)]
mod tests {
   use std::{
      alloc::Layout,
      cell::RefCell,
      path::Path,
      sync::Mutex,
   };

   use super::*;

   /// A file as small as one can be here: its id, its size and its source.
   type File = [usize; 4];
   /// Files as pairs of id and size.
   type Held = Vec<(usize, usize)>;
   const LIMIT: usize = 10;

   fn vec(files: &[File]) -> RawVec {
      let files = files.to_vec().leak();
      RawVec {
         cap: files.len(),
         ptr: files.as_mut_ptr().cast(),
         len: files.len(),
      }
   }

   fn alloc(size: usize, align: usize) -> Option<*mut u8> {
      // SAFETY: nothing here asks for an empty layout.
      Some(unsafe { std::alloc::alloc(Layout::from_size_align(size, align).ok()?) })
   }

   fn read(files: &RawVec) -> Held {
      let start: *mut File = files.ptr.cast();
      // SAFETY: a `Vec` of [`vec`]'s or of files moved out of one.
      let files = unsafe { slice::from_raw_parts(start, files.len) };
      files.iter().map(|file| (file[0], file[1])).collect()
   }

   /// Stages files as Discord does: all of them, or none if one is too large.
   fn discord(out: &mut Outcome, files: &[(usize, usize)]) {
      out.refused = usize::from(files.iter().any(|&(_, size)| size > LIMIT));
      if out.refused == 0 {
         let ids = files.iter().map(|&(id, _)| id as u64 + 100);
         let ids = ids.collect::<Vec<_>>().leak();
         (out.cap, out.ids, out.len) = (ids.len(), ids.as_mut_ptr(), ids.len());
      }
   }

   /// [`split`] over files of these sizes, with what Discord got to stage.
   fn added(sizes: &[usize]) -> (bool, Vec<u64>, Vec<Vec<usize>>) {
      let files = (0..).zip(sizes).map(|(id, &size)| [id, size, 0, 0]);
      let over = sizes.iter().map(|&size| size > LIMIT).collect::<Vec<_>>();
      let staged = RefCell::new(Vec::new());
      // SAFETY: a `Vec` of that many files, which nothing frees.
      let (refused, outcome) = unsafe {
         split(
            size_of::<File>(),
            &over,
            &vec(&files.collect::<Vec<_>>()),
            alloc,
            |out, files| {
               let files = read(files);
               discord(out, &files);
               staged
                  .borrow_mut()
                  .push(files.into_iter().map(|(id, _)| id).collect());
            },
         )
      }
      .unwrap();
      assert_eq!(outcome.refused, 0, "Discord's dialog stays away");
      (refused, outcome.ids().to_vec(), staged.into_inner())
   }

   #[test]
   fn taken_files_are_refused_apart_and_the_rest_staged() {
      assert_eq!(added(&[11]), (true, vec![], vec![vec![0]]));
      assert_eq!(added(&[11, 12]), (true, vec![], vec![vec![0, 1]]));
      assert_eq!(added(&[1, 11]), (true, vec![100], vec![vec![1], vec![0]]));
      // The caller pairs ids with its previews of all five in order.
      assert_eq!(
         added(&[11, 1, 12, 13, 2]),
         (true, vec![101, 101, 104, 104, 104], vec![
            vec![0, 2, 3],
            vec![1, 4]
         ])
      );
   }

   #[test]
   fn files_discord_takes_after_all_keep_their_ids() {
      assert_eq!(slots(&[true, false, true], &[7], &[5, 6]), [5, 7, 6]);
   }

   #[test]
   fn a_file_tells_its_path_or_its_bytes() {
      let source = |tag: usize, held: &'static [u8]| {
         let shared = vec![1, 1, held.len(), held.as_ptr().addr(), held.len()].leak();
         // SAFETY: a source laid out as Discord's.
         unsafe { data([tag, shared.as_ptr().addr()].as_ptr().cast()) }
      };
      assert!(matches!(
         source(1, b"/tmp/film.mkv"),
         Some(FilePick::Path(path)) if path == Path::new("/tmp/film.mkv")
      ));
      assert!(matches!(
         source(0, b"\x89PNG\r\n"),
         Some(FilePick::Bytes { name, bytes }) if name == "image.png" && bytes == b"\x89PNG\r\n"
      ));
      assert!(source(2, b"").is_none());
   }

   /// The `Vec`s the hooked function got, by address, and what they held.
   static STAGED: Mutex<Vec<(usize, Held)>> = Mutex::new(Vec::new());

   extern "C" fn hooked(
      out: *mut Outcome,
      _client: *const c_void,
      _eager: usize,
      _channel: u64,
      _kind: usize,
      files: *mut RawVec,
      _mode: usize,
      _id: usize,
   ) -> *mut Outcome {
      // SAFETY: the test's own return slot and files.
      unsafe {
         let held = read(&*files);
         discord(&mut *out, &held);
         STAGED.lock().unwrap().push((files.addr(), held));
      }
      out
   }

   const extern "C" fn no_nitro(_client: *const c_void) -> bool {
      false
   }

   const extern "C" fn limit(_client: *const c_void, _channel: u64) -> u64 {
      LIMIT as u64
   }

   #[test]
   fn files_no_plugin_takes_are_refused_as_ever() {
      let _ = HOOK.set(Hook {
         found: Uploads {
            stage:  0,
            nitro:  0,
            limit:  0,
            file:   size_of::<File>(),
            size:   size_of::<usize>(),
            source: size_of::<[usize; 2]>(),
         },
         stage: hooked,
         nitro: no_nitro,
         limit,
      });
      set_active(true);
      let mut files = vec(&[[0, 1, 0, 0], [1, 11, 0, 0]]);
      let mut out = Outcome::NOTHING;
      let returned = staging(&raw mut out, ptr::null(), 0, 7, 0, &raw mut files, 0, 0);
      assert_eq!(returned, &raw mut out);
      assert_eq!(out.refused, 1, "Discord's error reaches its dialog");
      assert_eq!(*STAGED.lock().unwrap(), [((&raw mut files).addr(), vec![
         (0, 1),
         (1, 11)
      ])]);
   }
}

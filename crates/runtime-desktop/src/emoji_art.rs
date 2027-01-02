//! Standard emoji, including the picker's fallback when it has no sheets.
//! Discord asks from worker threads, so the plugin never runs on this path.

mod pack;

use std::{
   fs::File,
   io::ErrorKind,
   path::PathBuf,
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::emoji_art;
use phoenix_ui_desktop::Pick;

use self::pack::Pack;

// The caller passes the return slot first (in x8 before the arm64 thunk).
type Art = unsafe extern "C" fn(*mut [usize; 3], *const u8, usize) -> *mut [usize; 3];

struct Installed {
   original: Art,
   names:    Vec<String>,
   sheets:   [(usize, usize); 15],
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();
static SHOWN: Mutex<Shown> = Mutex::new(Shown {
   pack:    None,
   blanked: false,
});

struct Shown {
   /// The look that shows it, and the pack.
   pack:    Option<(u64, Arc<Pack>)>,
   /// The picker finds no sheets. Stays set when they could not be given back,
   /// for the next release to try again.
   blanked: bool,
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("emoji_art::locate", || emoji_art::locate(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("emoji art: {err}");
         return;
      },
   };
   let names = found.names(image).map(str::to_owned).collect::<Vec<_>>();
   let sheets = found
      .sheets
      .map(|slot| (slot, image.read_usize(slot).unwrap_or_default()));
   if names.len() != found.count || sheets.iter().any(|&(_, len)| !(15..=21).contains(&len)) {
      log::warn!("emoji art: the names or sheets don't read, emoji stay Discord's");
      return;
   }
   // SAFETY: before Discord starts, with the image reader's slot and name
   // slice.
   let original = unsafe {
      crate::hook_sret::<Art>(
         image,
         found.func,
         art as *const () as usize,
         "emoji art hook failed",
      )
   };
   if let Some(original) = original {
      let _ = INSTALLED.set(Installed {
         original,
         names,
         sheets,
      });
   }
}

fn pack_path(plugin: &str) -> Result<(&'static Installed, PathBuf), String> {
   let Some(installed) = INSTALLED
      .get()
      .filter(|_| crate::discord::host_allocator().0.is_some())
   else {
      return Err("This Discord version does not support changing emoji yet".into());
   };
   let home = &phoenix_runtime::state()
      .ok_or("Sunbird is not running")?
      .home;
   let file = phoenix_runtime::repos::sha256(plugin.as_bytes());
   Ok((installed, home.join("emoji").join(format!("{file}.zip"))))
}

pub fn import(plugin: &str, active: &dyn Fn() -> bool) -> Result<Option<u32>, String> {
   let (installed, path) = pack_path(plugin)?;
   let picked = phoenix_ui_desktop::try_pick_path(&Pick {
      title:      "Choose emoji artwork (.zip)",
      label:      "Emoji ZIP",
      extensions: &["zip"],
   });
   let Some(source) = picked.map_err(|_| "Could not open a file dialog")? else {
      return Ok(None);
   };
   let file = File::open(source).map_err(|_| "Could not open the chosen ZIP")?;
   let pack = Pack::read(file, &installed.names)?;
   let count = pack.count();
   // The dialog can outlive the session that asked, and the next one of the
   // plugin may show the ZIP kept so far.
   if !active() {
      return Ok(None);
   }
   phoenix_runtime::atomic_file::replace(&path, &pack.into_bytes())
      .map_err(|_| "Could not save the emoji ZIP")?;
   Ok(Some(count))
}

pub fn set(id: u64, plugin: &str) -> Result<Option<u32>, String> {
   let (installed, path) = pack_path(plugin)?;
   let file = match File::open(path) {
      Ok(file) => file,
      Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
      Err(_) => return Err("Could not open the saved emoji ZIP".into()),
   };
   let pack = Pack::read(file, &installed.names)?;
   let count = pack.count();
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if !shown.blanked {
      let blank = installed.sheets.map(|(slot, _)| (slot, 0));
      // SAFETY: aligned length words of live asset names. Each slice remains
      // valid at either length, and a missing name selects the SVG fallback.
      unsafe { phoenix_hook::image::swap_words(&blank) }
         .map_err(|_| "Could not switch the emoji picker to individual pictures")?;
      shown.blanked = true;
   }
   shown.pack = Some((id, Arc::new(pack)));
   drop(shown);
   Ok(Some(count))
}

pub fn release(id: u64) {
   let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
   shown.pack.take_if(|(owner, _)| *owner == id);
   if shown.pack.is_none()
      && shown.blanked
      && let Some(installed) = INSTALLED.get()
   {
      // SAFETY: restore exactly the aligned lengths changed by set.
      match unsafe { phoenix_hook::image::swap_words(&installed.sheets) } {
         Ok(_) => shown.blanked = false,
         Err(err) => log::warn!("emoji art: could not restore sheet names: {err}"),
      }
   }
   drop(shown);
}

unsafe extern "C" fn art(out: *mut [usize; 3], ptr: *const u8, len: usize) -> *mut [usize; 3] {
   let installed = INSTALLED.wait();
   let pack = SHOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .pack
      .as_ref()
      .map(|(_, pack)| Arc::clone(pack));
   if let Some(pack) = pack
      && len <= 128
      && !ptr.is_null()
   {
      // SAFETY: Discord passes the UTF-8 name slice for the duration of this
      // call.
      let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
      if let Ok(name) = std::str::from_utf8(bytes)
         && let Some(svg) = pack.picture(name)
         && let Some(words) = crate::builtins::host_string(&svg)
      {
         // SAFETY: the empty return slot takes ownership of a vector from
         // Discord's allocator (capacity, pointer, length), just like a hit.
         unsafe { out.write(words) };
         return out;
      }
   }
   // SAFETY: the original reader receives its arguments and untouched slot.
   unsafe { (installed.original)(out, ptr, len) }
}

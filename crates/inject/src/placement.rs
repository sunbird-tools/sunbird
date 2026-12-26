//! The launcher and in-app updater share both files. Hold the lock from
//! reading the installed version through publication or rollback.
use std::{
   fs::{
      self,
      File,
   },
   io,
   path::Path,
};

pub fn lock(home: &Path) -> io::Result<File> {
   let file = File::options()
      .create(true)
      .truncate(false)
      .write(true)
      .open(home.join("update.lock"))?;
   file.lock()?;
   Ok(file)
}

/// Windows permits renaming a mapped DLL or running launcher. Commit the
/// stamp last and put it back only if its original DLL returned.
pub fn replace(dest: &Path, fresh: &Path, version: Option<&str>) -> io::Result<()> {
   let mut previous = dest.as_os_str().to_owned();
   previous.push(".old");
   let old = Path::new(&previous);
   let stamp = dest.with_file_name("version.txt");
   let backup = dest.with_file_name("version.txt.old");
   let temp = dest.with_file_name("version.txt.new");
   let saved = if let Some(version) = version {
      if stamp.is_dir() {
         return Err(io::Error::other("version.txt is a directory"));
      }
      fs::write(&temp, version)?;
      match fs::rename(&stamp, &backup) {
         Ok(()) => true,
         Err(err) if err.kind() == io::ErrorKind::NotFound => false,
         Err(err) => return Err(err),
      }
   } else {
      false
   };
   let moved = dest.is_file();
   if moved && let Err(err) = fs::rename(dest, old) {
      if saved {
         let _ = fs::rename(&backup, &stamp);
      }
      return Err(err);
   }
   let result = fs::rename(fresh, dest).and_then(|()| {
      if version.is_some()
         && let Err(err) = fs::rename(&temp, &stamp)
      {
         let _ = fs::rename(dest, fresh);
         return Err(err);
      }
      Ok(())
   });
   if let Err(err) = result {
      let restored = old.is_file() && !dest.try_exists()? && fs::rename(old, dest).is_ok();
      if restored && saved {
         let _ = fs::rename(&backup, &stamp);
      }
      if version.is_some() {
         let _ = fs::remove_file(temp);
      }
      return Err(err);
   }
   if saved {
      let _ = fs::remove_file(backup);
   }
   let _ = fs::remove_file(old);
   Ok(())
}

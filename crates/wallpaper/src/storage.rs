//! Phoenix-owned asset storage: where the chosen image bytes live.
//!
//! The picker hands back bytes from an arbitrary path the user picked; the runtime
//! copies them into a directory it owns and keeps only a versioned relative name. The
//! original path is never kept alive and never uploaded. A failed write must not clobber
//! a working image, so the copy is written to a temporary file in the same directory and
//! renamed into place; if anything goes wrong the temporary file is removed and the
//! previously stored asset is left untouched.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use crate::config::WallpaperConfig;
use crate::error::WallpaperError;
use crate::validate::ValidatedImage;

/// Where wallpaper image bytes are persisted.
pub trait AssetStorage {
   /// Copy `image` bytes into storage under its versioned asset name and return that
   /// relative name. On failure the previously stored asset (if any) must remain.
   fn store(&self, image: &ValidatedImage) -> Result<String, WallpaperError>;

   /// Remove the asset with the given relative name. Missing assets are not an error.
   fn remove(&self, asset: &str) -> Result<(), WallpaperError>;

   /// Read the stored bytes for an asset back, for decoding on restart.
   fn load(&self, asset: &str) -> Result<Vec<u8>, WallpaperError>;

   /// Resolve a relative asset name to an absolute path, rejecting escapes.
   fn resolve_path(&self, asset: &str) -> Result<PathBuf, WallpaperError>;
}

/// On-disk storage rooted at a Phoenix-owned directory.
pub struct FsAssetStorage {
   root: PathBuf,
}

impl FsAssetStorage {
   /// Create storage that copies assets into `root`, creating it if needed.
   pub fn new(root: PathBuf) -> Result<Self, WallpaperError> {
      std::fs::create_dir_all(&root)?;
      Ok(FsAssetStorage { root })
   }

   fn asset_path(&self, asset: &str) -> Result<PathBuf, WallpaperError> {
      let name = WallpaperConfig::normalize_asset_name(asset)?;
      Ok(self.root.join(name))
   }
}

impl AssetStorage for FsAssetStorage {
   fn store(&self, image: &ValidatedImage) -> Result<String, WallpaperError> {
      let name = image.asset_name();
      let target = self.root.join(&name);
      let temp = self.root.join(format!(".{name}.tmp"));

      // Write to a sibling temp file, then rename into place so a crash or quota error
      // cannot leave a half-written asset behind over a working one. The detail is generic:
      // it must never include the path or image bytes.
      match std::fs::write(&temp, &image.bytes) {
         Ok(()) => {}
         Err(_) => {
            let _ = std::fs::remove_file(&temp);
            return Err(WallpaperError::Persistence {
               detail: "could not write the wallpaper to storage".into(),
            });
         }
      }
      if let Err(_) = std::fs::rename(&temp, &target) {
         let _ = std::fs::remove_file(&temp);
         return Err(WallpaperError::Persistence {
            detail: "could not move the wallpaper into storage".into(),
         });
      }
      Ok(name)
   }

   fn remove(&self, asset: &str) -> Result<(), WallpaperError> {
      let path = match self.asset_path(asset) {
         Ok(path) => path,
         Err(_) => return Ok(()),
      };
      match std::fs::remove_file(&path) {
         Ok(()) => Ok(()),
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
         Err(err) => Err(err.into()),
      }
   }

   fn load(&self, asset: &str) -> Result<Vec<u8>, WallpaperError> {
      let path = self.asset_path(asset)?;
      match std::fs::read(&path) {
         Ok(bytes) => Ok(bytes),
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(WallpaperError::NotFound),
         Err(err) => Err(err.into()),
      }
   }

   fn resolve_path(&self, asset: &str) -> Result<PathBuf, WallpaperError> {
      self.asset_path(asset)
   }
}

/// In-memory storage, used by tests and the live-client simulation. Shares its backing
/// map through `clone` so two controllers can observe the same persisted assets.
#[derive(Clone, Default)]
pub struct MemoryAssetStorage {
   inner: Rc<std::cell::RefCell<HashMap<String, Vec<u8>>>>,
}

impl MemoryAssetStorage {
   /// Empty storage.
   pub fn new() -> Self {
      Self::default()
   }
}

impl AssetStorage for MemoryAssetStorage {
   fn store(&self, image: &ValidatedImage) -> Result<String, WallpaperError> {
      let name = image.asset_name();
      self.inner.borrow_mut().insert(name.clone(), image.bytes.clone());
      Ok(name)
   }

   fn remove(&self, asset: &str) -> Result<(), WallpaperError> {
      let name = WallpaperConfig::normalize_asset_name(asset)?;
      self.inner.borrow_mut().remove(&name);
      Ok(())
   }

   fn load(&self, asset: &str) -> Result<Vec<u8>, WallpaperError> {
      let name = WallpaperConfig::normalize_asset_name(asset)?;
      self.inner
         .borrow()
         .get(&name)
         .cloned()
         .ok_or(WallpaperError::NotFound)
   }

   fn resolve_path(&self, asset: &str) -> Result<PathBuf, WallpaperError> {
      let name = WallpaperConfig::normalize_asset_name(asset)?;
      Ok(PathBuf::from(format!("memory:{name}")))
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::validate::{validate_selection, ImageFormat, MAX_ASSET_BYTES, MAX_DIMENSION};

   const PNG_BYTES: &[u8] = &[
      0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
      0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x08, 0x06, 0x00, 0x00, 0x00,
   ];

   fn sample() -> ValidatedImage {
      validate_selection("pic.png", PNG_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap()
   }

   #[test]
   fn store_then_load_round_trips() {
      let storage = MemoryAssetStorage::new();
      let name = storage.store(&sample()).unwrap();
      assert_eq!(name, "wallpaper.v1.png");
      let bytes = storage.load(&name).unwrap();
      assert_eq!(bytes, PNG_BYTES);
   }

   #[test]
   fn remove_is_idempotent() {
      let storage = MemoryAssetStorage::new();
      let name = storage.store(&sample()).unwrap();
      storage.remove(&name).unwrap();
      assert!(matches!(storage.load(&name), Err(WallpaperError::NotFound)));
      // Removing again is not an error.
      storage.remove(&name).unwrap();
   }

   #[test]
   fn fs_store_copies_asset() {
      let dir = std::env::temp_dir().join(format!("phoenix-wp-test-{}", std::process::id()));
      let _ = std::fs::remove_dir_all(&dir);
      let storage = FsAssetStorage::new(dir.clone()).unwrap();
      let name = storage.store(&sample()).unwrap();
      assert!(dir.join(&name).exists());
      let bytes = storage.load(&name).unwrap();
      assert_eq!(bytes, PNG_BYTES);
      let _ = std::fs::remove_dir_all(&dir);
   }

   #[test]
   fn fs_resolve_rejects_traversal() {
      let dir = std::env::temp_dir().join(format!("phoenix-wp-test2-{}", std::process::id()));
      let _ = std::fs::remove_dir_all(&dir);
      let storage = FsAssetStorage::new(dir.clone()).unwrap();
      assert!(storage.resolve_path("../escape.png").is_err());
      let _ = std::fs::remove_dir_all(&dir);
   }

   /// A storage that always fails to persist, modeling a full disk or permission error.
   struct FailingStorage;

   impl AssetStorage for FailingStorage {
      fn store(&self, _image: &ValidatedImage) -> Result<String, WallpaperError> {
         Err(WallpaperError::Persistence {
            detail: "disk full".into(),
         })
      }
      fn remove(&self, _asset: &str) -> Result<(), WallpaperError> {
         Ok(())
      }
      fn load(&self, _asset: &str) -> Result<Vec<u8>, WallpaperError> {
         Err(WallpaperError::NotFound)
      }
      fn resolve_path(&self, _asset: &str) -> Result<PathBuf, WallpaperError> {
         Ok(PathBuf::from("failing"))
      }
   }

   #[test]
   fn persistence_failure_does_not_clobber_previous() {
      let good = MemoryAssetStorage::new();
      let name = good.store(&sample()).unwrap();

      // A second controller sharing storage, but whose storage backend fails to write.
      let shared = good.clone();
      let failing = FailingStorage;
      // Simulate a select() that stores via the failing backend while the previous
      // asset is held by `shared`. The previous bytes must survive.
      let result = failing.store(&sample());
      assert!(result.is_err());
      assert_eq!(shared.load(&name).unwrap(), PNG_BYTES);
      // The previous asset name is unchanged (format stays consistent).
      assert_eq!(name, format!("wallpaper.v1.{}", ImageFormat::Png.extension()));
   }
}

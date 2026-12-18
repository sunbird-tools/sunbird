//! Settings-facing orchestration of the three wallpaper layers.
//!
//! A single controller owns the persisted config, the asset storage, and the platform
//! underlay. The runtime calls it from Phoenix settings: `select` to choose a file,
//! `set_dimming` to adjust readability, `clear` to remove the image, and `config_json` /
//! `load_config` to persist and restore the choice across restarts. Decoding the picked
//! bytes to RGBA is the runtime's job (the native Windows decoder); the controller checks
//! the decoded size against the validated size and stores the original bytes.

use crate::config::WallpaperConfig;
use crate::error::WallpaperError;
use crate::render::DecodedImage;
use crate::storage::AssetStorage;
use crate::underlay::WallpaperUnderlay;
use crate::validate::{validate_selection, MAX_ASSET_BYTES, MAX_DIMENSION};

/// Owns the wallpaper state for one Discord session and persists it through the runtime.
pub struct WallpaperController {
   config: WallpaperConfig,
   storage: Box<dyn AssetStorage>,
   underlay: Box<dyn WallpaperUnderlay>,
}

impl WallpaperController {
   /// Build a controller around the given storage and underlay.
   pub fn new(storage: Box<dyn AssetStorage>, underlay: Box<dyn WallpaperUnderlay>) -> Self {
      WallpaperController {
         config: WallpaperConfig::new(),
         storage,
         underlay,
      }
   }

   /// Choose a wallpaper from a picked file.
   ///
   /// `name` is the original file name (for format detection), `raw` the original bytes
   /// (copied into storage), and `decoded` the same image as RGBA (painted by the underlay).
   /// Validation, persistence, and the underlay update all happen here; on any failure the
   /// previously chosen image is left intact and an error is returned.
   pub fn select(
      &mut self,
      name: &str,
      raw: &[u8],
      decoded: DecodedImage,
   ) -> Result<(), WallpaperError> {
      let validated = validate_selection(name, raw, MAX_ASSET_BYTES, MAX_DIMENSION)?;
      if validated.width != decoded.width || validated.height != decoded.height {
         return Err(WallpaperError::DecodeFailed {
            detail: "decoded size does not match the validated image".into(),
         });
      }

      let asset = self
         .storage
         .store(&validated)
         .map_err(|err| match err {
            // A persistence failure must not clobber the previous image, so surface it
            // directly rather than falling through to enable the new one.
            WallpaperError::Persistence { detail } => WallpaperError::Persistence { detail },
            other => WallpaperError::Persistence {
               detail: format!("could not save image: {other}"),
            },
         })?;

      self.config.enable(asset);
      self.underlay.set_image(decoded);
      self.underlay.set_dimming(self.config.dimming);
      Ok(())
   }

   /// Adjust the dim layer; both the config and the live underlay update together.
   pub fn set_dimming(&mut self, dimming: f32) {
      self.config.set_dimming(dimming);
      self.underlay.set_dimming(dimming);
   }

   /// Remove the wallpaper, the stored asset, and the underlay, restoring default surfaces.
   pub fn clear(&mut self) {
      if let Some(asset) = self.config.asset.take() {
         let _ = self.storage.remove(&asset);
      }
      self.config.disable();
      self.underlay.clear();
   }

   /// Notify the underlay that the window resized, so it can recrop and repaint.
   pub fn resize(&mut self, width: u32, height: u32) {
      self.underlay.resize(width, height);
   }

   /// The current config, for persistence.
   pub fn config(&self) -> &WallpaperConfig {
      &self.config
   }

   /// Serialize the current config for the runtime's settings store.
   pub fn config_json(&self) -> Result<String, WallpaperError> {
      self.config.to_json()
   }

   /// Replace the in-memory config from persisted JSON. The runtime then re-selects the
   /// stored asset (re-decoding from storage) to repaint the underlay.
   pub fn load_config(&mut self, json: &str) -> Result<(), WallpaperError> {
      self.config = WallpaperConfig::from_json(json)?;
      Ok(())
   }

   /// Whether a wallpaper is currently installed.
   pub fn has_wallpaper(&self) -> bool {
      self.underlay.has_wallpaper()
   }

   /// Render the current frame to RGBA (software path), or `None` when disabled or on a
   /// native layer that paints to the screen.
   pub fn frame(&self, width: u32, height: u32) -> Option<Vec<u8>> {
      self.underlay.frame_rgba(width, height)
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::render::DecodedImage;
   use crate::storage::MemoryAssetStorage;
   use crate::underlay::SoftwareUnderlay;

   const PNG_BYTES: &[u8] = &[
      0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
      0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x08, 0x06, 0x00, 0x00, 0x00,
   ];

   fn decoded(w: u32, h: u32, color: [u8; 4]) -> DecodedImage {
      DecodedImage::new(w, h, vec![color[0], color[1], color[2], color[3]].repeat(w as usize * h as usize)).unwrap()
   }

   fn controller() -> WallpaperController {
      WallpaperController::new(Box::new(MemoryAssetStorage::new()), Box::new(SoftwareUnderlay::new()))
   }

   #[test]
   fn select_then_clear() {
      let mut c = controller();
      c.select("pic.png", PNG_BYTES, decoded(2, 3, [10, 20, 30, 255])).unwrap();
      assert!(c.has_wallpaper());
      assert_eq!(c.config().asset.as_deref(), Some("wallpaper.v1.png"));

      c.clear();
      assert!(!c.has_wallpaper());
      assert_eq!(c.config().asset, None);
   }

   #[test]
   fn select_persists_and_rejects_wrong_size() {
      let mut c = controller();
      // Decoded size disagrees with the header-claimed size: refuse rather than paint wrong.
      let err = c.select("pic.png", PNG_BYTES, decoded(4, 4, [0, 0, 0, 255])).unwrap_err();
      assert!(matches!(err, WallpaperError::DecodeFailed { .. }));
      assert!(!c.has_wallpaper());
   }

   #[test]
   fn dimming_updates_live_and_config() {
      let mut c = controller();
      c.select("pic.png", PNG_BYTES, decoded(2, 3, [200, 200, 200, 255])).unwrap();
      c.set_dimming(1.0);
      assert_eq!(c.config().dimming, 1.0);
      let frame = c.frame(2, 3).unwrap();
      assert_eq!(&frame[0..4], &[0, 0, 0, 255]);
   }

   #[test]
   fn config_round_trips_across_restart() {
      let storage = MemoryAssetStorage::new();
      let mut c = WallpaperController::new(Box::new(storage.clone()), Box::new(SoftwareUnderlay::new()));
      c.select("pic.png", PNG_BYTES, decoded(2, 3, [10, 20, 30, 255])).unwrap();
      let saved = c.config_json().unwrap();

      // A fresh process: new controller, same storage, restored config.
      let mut c2 = WallpaperController::new(Box::new(storage), Box::new(SoftwareUnderlay::new()));
      c2.load_config(&saved).unwrap();
      assert_eq!(c2.config().asset.as_deref(), Some("wallpaper.v1.png"));
      assert!(c2.config().enabled);
   }
}

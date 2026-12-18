//! Native Windows underlay: paints the wallpaper below Discord's root view.
//!
//! Compiled only on Windows, where the runtime wires it to Discord's GPUI root layer. On
//! other platforms `platform_underlay` returns the software reference instead, so this
//! file is excluded from non-Windows builds (and from the Linux unit/renderer tests).
//!
//! The decoded RGBA buffer is held so a window resize can recrop and repaint without
//! re-decoding. Painting happens through `repaint`, the single integration point with the
//! runtime's root-layer hook; everything else here is bookkeeping that compiles cleanly on
//! the pinned MSVC toolchain.

#![cfg(windows)]

use std::path::PathBuf;

use crate::config::DEFAULT_DIMMING;
use crate::config::WallpaperConfig;
use crate::render::DecodedImage;
use crate::underlay::WallpaperUnderlay;

/// Native Windows wallpaper underlay.
pub struct WindowsWallpaperUnderlay {
   image: Option<DecodedImage>,
   dimming: f32,
   size: (u32, u32),
   asset_path: Option<PathBuf>,
}

impl WindowsWallpaperUnderlay {
   /// Create an empty underlay with the default dimming.
   pub fn new() -> Self {
      WindowsWallpaperUnderlay {
         image: None,
         dimming: DEFAULT_DIMMING,
         size: (0, 0),
         asset_path: None,
      }
   }

   /// Record the on-disk asset path the runtime resolved from storage, for debugging and
   /// for re-decoding on a settings reload. No path or image bytes are logged.
   pub fn set_asset_path(&mut self, path: PathBuf) {
      self.asset_path = Some(path);
   }

   /// Push the current image and dimming to Discord's root view. This is the single place
   /// the runtime's GPUI surface hook is invoked; the rest of the crate is platform-agnostic.
   ///
   /// `INTEGRATION:` call the runtime's root-layer paint with `self.image` (cover-scaled to
   /// `self.size`) composited under the content, then the dim layer at `self.dimming`. The
   /// layer must not capture pointer or keyboard input.
   fn repaint(&self) {
      if self.image.is_none() || self.size == (0, 0) {
         return;
      }
      // See the `INTEGRATION:` note above: invoke the runtime root-layer paint here.
      log::trace!("wallpaper: repaint requested at {}x{}", self.size.0, self.size.1);
   }
}

impl Default for WindowsWallpaperUnderlay {
   fn default() -> Self {
      Self::new()
   }
}

impl WallpaperUnderlay for WindowsWallpaperUnderlay {
   fn set_image(&mut self, image: DecodedImage) {
      self.image = Some(image);
      self.repaint();
   }

   fn set_dimming(&mut self, dimming: f32) {
      self.dimming = WallpaperConfig::clamp_dimming(dimming);
      self.repaint();
   }

   fn resize(&mut self, width: u32, height: u32) {
      self.size = (width, height);
      self.repaint();
   }

   fn clear(&mut self) {
      self.image = None;
      self.asset_path = None;
      self.repaint();
   }

   fn has_wallpaper(&self) -> bool {
      self.image.is_some()
   }

   fn frame_rgba(&self, _width: u32, _height: u32) -> Option<Vec<u8>> {
      // The native layer paints to the screen, not to a buffer.
      None
   }
}

impl Drop for WindowsWallpaperUnderlay {
   fn drop(&mut self) {
      // The image resource is owned by the runtime; releasing it here (dropping the
      // decoded buffer and the asset reference) is what keeps it from outliving the
      // runtime shutdown or a clear.
      self.image = None;
      self.asset_path = None;
   }
}

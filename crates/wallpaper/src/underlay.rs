//! The root underlay primitive: a layer drawn below Discord's content.
//!
//! The underlay receives the decoded wallpaper and a dimming value and paints them below
//! every Discord window without ever intercepting pointer or keyboard input. The software
//! implementation here is the reference the renderer tests run against and the path used
//! in the live-client simulation; the native Windows layer (see `underlay_windows`) does
//! the same job against Discord's root view.

use crate::config::DEFAULT_DIMMING;
use crate::error::WallpaperError;
use crate::render::{DecodedImage, paint_cover};
use crate::theme;

/// A wallpaper layer beneath Discord's root content for a window.
pub trait WallpaperUnderlay {
   /// Install a decoded image as the underlay, replacing any previous one.
   fn set_image(&mut self, image: DecodedImage);

   /// Change the dimming strength without re-uploading the image.
   fn set_dimming(&mut self, dimming: f32);

   /// The window changed size; recrop and repaint. A no-op when no image is set.
   fn resize(&mut self, width: u32, height: u32);

   /// Remove the wallpaper layer so Discord's default surfaces show through.
   fn clear(&mut self);

   /// Whether a wallpaper is currently installed.
   fn has_wallpaper(&self) -> bool;

   /// Render the current frame to an RGBA buffer, or `None` when disabled. The native
   /// layer returns `None` because it paints to the screen instead of a buffer.
   fn frame_rgba(&self, width: u32, height: u32) -> Option<Vec<u8>>;
}

/// Software reference underlay: keeps the decoded image and paints into a buffer.
///
/// Used by the renderer tests and the live-client simulation. It is a correct, if not
/// GPU-accelerated, implementation of the same contract the Windows layer fulfills.
pub struct SoftwareUnderlay {
   image: Option<DecodedImage>,
   dimming: f32,
}

impl SoftwareUnderlay {
   /// Empty underlay with the default dimming.
   pub fn new() -> Self {
      SoftwareUnderlay {
         image: None,
         dimming: DEFAULT_DIMMING,
      }
   }

   /// Paint the current image with the dim layer into an RGBA buffer.
   fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
      let image = self.image.as_ref()?;
      let mut buf = paint_cover(image, width, height);
      if self.dimming > 0.0 {
         let layer = theme::dim_layer(self.dimming);
         for px in buf.chunks_mut(4) {
            let base = theme::Rgba {
               r: px[0],
               g: px[1],
               b: px[2],
               a: px[3],
            };
            let out = theme::over(base, layer);
            px.copy_from_slice(&[out.r, out.g, out.b, out.a]);
         }
      }
      Some(buf)
   }
}

impl Default for SoftwareUnderlay {
   fn default() -> Self {
      Self::new()
   }
}

impl WallpaperUnderlay for SoftwareUnderlay {
   fn set_image(&mut self, image: DecodedImage) {
      self.image = Some(image);
   }

   fn set_dimming(&mut self, dimming: f32) {
      self.dimming = crate::config::WallpaperConfig::clamp_dimming(dimming);
   }

   fn resize(&mut self, _width: u32, _height: u32) {
      // Cover-cropping is recomputed per frame from the current window size, so a resize
      // needs no separate bookkeeping here beyond dropping a stale cached frame.
   }

   fn clear(&mut self) {
      self.image = None;
   }

   fn has_wallpaper(&self) -> bool {
      self.image.is_some()
   }

   fn frame_rgba(&self, width: u32, height: u32) -> Option<Vec<u8>> {
      self.render(width, height)
   }
}

/// Build the platform underlay. On Windows this is the native layer; elsewhere it is the
/// software reference (the initial supported target is Windows only).
pub fn platform_underlay() -> Box<dyn WallpaperUnderlay> {
   #[cfg(windows)]
   {
      Box::new(crate::underlay_windows::WindowsWallpaperUnderlay::new())
   }
   #[cfg(not(windows))]
   {
      Box::new(SoftwareUnderlay::new())
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::render::DecodedImage;

   fn solid(w: u32, h: u32, color: [u8; 4]) -> DecodedImage {
      DecodedImage::new(w, h, vec![color[0], color[1], color[2], color[3]].repeat(w as usize * h as usize)).unwrap()
   }

   #[test]
   fn no_frame_when_disabled() {
      let underlay = SoftwareUnderlay::new();
      assert!(!underlay.has_wallpaper());
      assert!(underlay.frame_rgba(10, 10).is_none());
   }

   #[test]
   fn set_image_then_clear() {
      let mut underlay = SoftwareUnderlay::new();
      underlay.set_image(solid(2, 2, [10, 20, 30, 255]));
      assert!(underlay.has_wallpaper());
      underlay.clear();
      assert!(!underlay.has_wallpaper());
   }

   #[test]
   fn dimming_darkens_frame() {
      let mut underlay = SoftwareUnderlay::new();
      underlay.set_image(solid(2, 2, [200, 200, 200, 255]));

      let lit = underlay.frame_rgba(2, 2).unwrap();
      assert_eq!(&lit[0..3], &[200, 200, 200]);

      underlay.set_dimming(1.0);
      let dark = underlay.frame_rgba(2, 2).unwrap();
      assert_eq!(&dark[0..4], &[0, 0, 0, 255]);
   }

   #[test]
   fn dimming_clamps() {
      let mut underlay = SoftwareUnderlay::new();
      underlay.set_image(solid(2, 2, [200, 200, 200, 255]));
      underlay.set_dimming(5.0);
      let dark = underlay.frame_rgba(2, 2).unwrap();
      assert_eq!(&dark[0..4], &[0, 0, 0, 255]);
   }

   #[test]
   fn frame_has_no_transparent_gaps() {
      let mut underlay = SoftwareUnderlay::new();
      underlay.set_image(solid(4, 4, [123, 45, 67, 255]));
      let frame = underlay.frame_rgba(10, 6).unwrap();
      for chunk in frame.chunks(4) {
         assert_eq!(chunk[3], 255);
      }
   }
}

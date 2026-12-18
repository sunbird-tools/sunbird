//! Root underlay rendering math.
//!
//! The wallpaper is drawn *below* Discord's content for every window, scaled with
//! `cover` behavior (fill the window, crop the overflow) and recropped on resize. The
//! geometry is a pure function of the image and window sizes so it can be unit-tested
//! without a GPU, and the same `cover_crop` output feeds both the software reference
//! renderer and the native Windows layer.

use crate::error::WallpaperError;

/// An axis-aligned rectangle in pixel space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
   /// Left edge, in pixels (may be negative when the image bleeds past the window).
   pub x: i64,
   /// Top edge, in pixels (may be negative when the image bleeds past the window).
   pub y: i64,
   /// Width, in pixels.
   pub w: u64,
   /// Height, in pixels.
   pub h: u64,
}

/// The result of fitting an image into a window with `cover` behavior.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverCrop {
   /// The whole image is always the source region.
   pub src: Rect,
   /// Where the scaled image lands in the window: at least as wide and tall as the
   /// window, centered so the overflow is cropped evenly on both sides.
   pub dst: Rect,
   /// Uniform scale factor from source to destination.
   pub scale: f32,
}

/// Compute the `cover` placement of an `src_w` x `src_h` image inside a `dst_w` x
/// `dst_h` window. The destination is the image scaled up just enough to cover the
/// window on both axes, centered, so its width and height are each >= the window's.
#[must_use]
pub fn cover_crop(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> CoverCrop {
   let (sw, sh, dw, dh) = (src_w as f32, src_h as f32, dst_w as f32, dst_h as f32);

   let scale = if sw > 0.0 && sh > 0.0 {
      (dw / sw).max(dh / sh)
   } else {
      1.0
   };

   let scaled_w = sw * scale;
   let scaled_h = sh * scale;
   let dx = (dw - scaled_w) / 2.0;
   let dy = (dh - scaled_h) / 2.0;

   CoverCrop {
      src: Rect {
         x: 0,
         y: 0,
         w: src_w as u64,
         h: src_h as u64,
      },
      dst: Rect {
         x: dx as i64,
         y: dy as i64,
         w: scaled_w as u64,
         h: scaled_h as u64,
      },
      scale,
   }
}

/// A decoded image as RGBA pixels, row-major, 4 bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedImage {
   /// Pixel width.
   pub width: u32,
   /// Pixel height.
   pub height: u32,
   /// `width * height * 4` bytes of RGBA, row-major from the top-left.
   pub rgba: Vec<u8>,
}

impl DecodedImage {
   /// Build a decoded image, checking the buffer length matches the declared size.
   pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, WallpaperError> {
      let expected = width as usize * height as usize * 4;
      if rgba.len() != expected {
         return Err(WallpaperError::DecodeFailed {
            detail: format!("pixel buffer is {0} bytes, expected {expected}", rgba.len()),
         });
      }
      Ok(DecodedImage { width, height, rgba })
   }
}

/// Paint `image` into a `width` x `height` RGBA buffer using `cover` behavior.
///
/// Every window pixel maps to a pixel inside the image (the cover geometry guarantees
/// this), so the result has no transparent gaps. This is the software reference the
/// renderer tests assert against; the native layer performs the same mapping on the GPU.
#[must_use]
pub fn paint_cover(image: &DecodedImage, width: u32, height: u32) -> Vec<u8> {
   let mut out = vec![0u8; width as usize * height as usize * 4];
   if width == 0 || height == 0 || image.width == 0 || image.height == 0 {
      return out;
   }

   let crop = cover_crop(image.width, image.height, width, height);
   let scale = crop.scale;
   let max_x = (image.width - 1) as f32;
   let max_y = (image.height - 1) as f32;

   for wy in 0..height {
      for wx in 0..width {
         let sx = ((wx as f32 - crop.dst.x as f32) / scale).round().clamp(0.0, max_x) as i64;
         let sy = ((wy as f32 - crop.dst.y as f32) / scale).round().clamp(0.0, max_y) as i64;
         let si = (sy as usize * image.width as usize + sx as usize) * 4;
         let di = (wy as usize * width as usize + wx as usize) * 4;
         out[di..di + 4].copy_from_slice(&image.rgba[si..si + 4]);
      }
   }
   out
}

#[cfg(test)]
mod tests {
   use super::*;

   fn pixel(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
      let i = (y as usize * w as usize + x as usize) * 4;
      [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
   }

   #[test]
   fn cover_always_fills_window() {
      let crop = cover_crop(1920, 1080, 800, 600);
      assert!(crop.dst.w >= 800);
      assert!(crop.dst.h >= 600);
      assert!((crop.scale - (800.0 / 1920.0).max(600.0 / 1080.0)).abs() < 1e-3);
   }

   #[test]
   fn cover_landscape_centers_horizontally() {
      // Square image in a wide window: image is taller than the window, cropped top/bottom.
      let crop = cover_crop(4, 4, 8, 4);
      assert_eq!(crop.dst.w, 8);
      assert_eq!(crop.scale, 2.0);
      assert_eq!(crop.dst.x, 0);
      assert_eq!(crop.dst.y, -2);
   }

   #[test]
   fn cover_portrait_centers_vertically() {
      let crop = cover_crop(4, 4, 4, 8);
      assert_eq!(crop.dst.h, 8);
      assert_eq!(crop.scale, 2.0);
      assert_eq!(crop.dst.x, -2);
      assert_eq!(crop.dst.y, 0);
   }

   /// Build an `w`x`h` image whose pixel color equals its (x, y) coordinate, so any
   /// mapping error is obvious: pixel at (x, y) is `(x, y, 0, 255)`.
   fn coord_image(w: u32, h: u32) -> DecodedImage {
      let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
      for y in 0..h {
         for x in 0..w {
            rgba.extend_from_slice(&[x as u8, y as u8, 0, 255]);
         }
      }
      DecodedImage::new(w, h, rgba).unwrap()
   }

   #[test]
   fn paint_covers_window_with_no_gaps() {
      let img = coord_image(4, 4);
      let frame = paint_cover(&img, 12, 4);
      // Every pixel is opaque (alpha 255) because cover fills the window.
      for y in 0..4u32 {
         for x in 0..12u32 {
            assert_eq!(pixel(&frame, 12, x, y)[3], 255, "gap at {x},{y}");
         }
      }
   }

   #[test]
   fn paint_center_maps_to_image_center_landscape() {
      // 4x4 image, 8x4 window: scale 2, window center (4, 2) -> image center (2, 2).
      let img = coord_image(4, 4);
      let frame = paint_cover(&img, 8, 4);
      assert_eq!(pixel(&frame, 8, 4, 2), [2, 2, 0, 255]);
   }

   #[test]
   fn paint_center_maps_to_image_center_portrait() {
      let img = coord_image(4, 4);
      let frame = paint_cover(&img, 4, 8);
      assert_eq!(pixel(&frame, 4, 2, 4), [2, 2, 0, 255]);
   }

   #[test]
   fn paint_recrops_on_resize() {
      let img = coord_image(4, 4);
      // Start wide, then resize taller; center must still map to the image center.
      let wide = paint_cover(&img, 8, 4);
      assert_eq!(pixel(&wide, 8, 4, 2), [2, 2, 0, 255]);

      let tall = paint_cover(&img, 4, 8);
      assert_eq!(pixel(&tall, 4, 2, 4), [2, 2, 0, 255]);

      // A different size still keeps the image center under the window center.
      let other = paint_cover(&img, 10, 6);
      assert_eq!(pixel(&other, 10, 5, 3), [2, 2, 0, 255]);
   }
}

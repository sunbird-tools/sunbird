//! Selection validation: what the user may point the picker at.
//!
//! Validation happens before any bytes leave the picker. We check the file name
//! extension, then the actual file contents (a PNG/JPEG/WebP selected by mistake via
//! a renamed file must still fail), then the byte size and the *decoded* dimensions.
//! Dimensions are read from the image header, not by fully decoding, so a 20 MB file
//! is rejected on its declared size without allocating a pixel buffer.

use crate::error::WallpaperError;

/// Maximum asset size we will copy into storage. Large files are rejected early so a
/// malformed or hostile selection cannot exhaust disk or memory.
pub const MAX_ASSET_BYTES: u64 = 20 * 1024 * 1024;

/// Maximum decoded side length. Above this, cover-scaling a wallpaper buys nothing and
/// only costs GPU memory, so we refuse and keep the previous image.
pub const MAX_DIMENSION: u32 = 8192;

/// Minimum decoded side length, to avoid zero-sized surprises from a corrupt header.
pub const MIN_DIMENSION: u32 = 1;

/// Image formats the wallpaper feature accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
   /// PNG, decoded by the native layer.
   Png,
   /// JPEG (including JPG), decoded by the native layer.
   Jpeg,
   /// WebP, decoded by the native layer.
   Webp,
}

impl ImageFormat {
   /// Resolve a file name to a format by its extension, case-insensitively.
   pub fn from_extension(name: &str) -> Option<Self> {
      let lower = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
      match lower.as_str() {
         "png" => Some(ImageFormat::Png),
         "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
         "webp" => Some(ImageFormat::Webp),
         _ => None,
      }
   }

   /// The lower-case extension used for the stored asset name.
   pub fn extension(self) -> &'static str {
      match self {
         ImageFormat::Png => "png",
         ImageFormat::Jpeg => "jpg",
         ImageFormat::Webp => "webp",
      }
   }

   /// Whether the leading bytes of `data` actually match this format.
   pub fn matches_content(self, data: &[u8]) -> bool {
      match self {
         ImageFormat::Png => data.len() >= 8 && &data[0..8] == PNG_MAGIC,
         ImageFormat::Jpeg => data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8,
         ImageFormat::Webp => {
            data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
         }
      }
   }
}

const PNG_MAGIC: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// A file that passed validation: its format, decoded size, and the raw bytes to copy.
#[derive(Clone, Debug)]
pub struct ValidatedImage {
   /// Detected format.
   pub format: ImageFormat,
   /// Decoded pixel width.
   pub width: u32,
   /// Decoded pixel height.
   pub height: u32,
   /// The original file bytes, copied into Phoenix-owned storage.
   pub bytes: Vec<u8>,
}

impl ValidatedImage {
   /// The versioned asset name this image should be stored under.
   pub fn asset_name(&self) -> String {
      crate::config::WallpaperConfig::asset_name_for(self.format)
   }
}

/// Validate a picked file by name and contents against the size and dimension limits.
///
/// Returns the recognized format and decoded dimensions, or a user-visible error that
/// leaves any previously chosen image untouched (the caller decides whether to persist).
pub fn validate_selection(
   name: &str,
   bytes: &[u8],
   max_bytes: u64,
   max_dimension: u32,
) -> Result<ValidatedImage, WallpaperError> {
   let format = ImageFormat::from_extension(name).ok_or_else(|| WallpaperError::InvalidFormat {
      detail: "file must be PNG, JPEG, or WebP".into(),
   })?;

   if !format.matches_content(bytes) {
      return Err(WallpaperError::InvalidFormat {
         detail: "the file contents do not match its type".into(),
      });
   }

   if bytes.len() as u64 > max_bytes {
      return Err(WallpaperError::FileTooLarge {
         max: max_bytes,
         found: bytes.len() as u64,
      });
   }

   let (width, height) =
      probe_dimensions(bytes, format).map_err(|detail| WallpaperError::DecodeFailed { detail })?;

   if width < MIN_DIMENSION || height < MIN_DIMENSION {
      return Err(WallpaperError::ImageTooLarge {
         max: max_dimension,
         found: (width, height),
      });
   }
   if width > max_dimension || height > max_dimension {
      return Err(WallpaperError::ImageTooLarge {
         max: max_dimension,
         found: (width, height),
      });
   }

   Ok(ValidatedImage {
      format,
      width,
      height,
      bytes: bytes.to_vec(),
   })
}

/// Read width and height straight from the image header, without decoding pixels.
fn probe_dimensions(bytes: &[u8], format: ImageFormat) -> Result<(u32, u32), String> {
   match format {
      ImageFormat::Png => png_dimensions(bytes),
      ImageFormat::Jpeg => jpeg_dimensions(bytes).ok_or_else(|| "no JPEG frame header found".into()),
      ImageFormat::Webp => webp_dimensions(bytes).ok_or_else(|| "unsupported WebP variant".into()),
   }
}

fn be_u16(data: &[u8], at: usize) -> Option<u16> {
   data.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn le_u16(data: &[u8], at: usize) -> Option<u16> {
   data.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn le_u32(data: &[u8], at: usize) -> Option<u32> {
   data.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
   if bytes.len() < 24 || &bytes[0..8] != PNG_MAGIC {
      return Err("not a PNG".into());
   }
   let width = be_u16(bytes, 16).ok_or("truncated PNG header")? as u32;
   let height = be_u16(bytes, 20).ok_or("truncated PNG header")? as u32;
   Ok((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
   if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
      return None;
   }
   let mut i = 2;
   while i + 4 <= bytes.len() {
      if bytes[i] != 0xFF {
         i += 1;
         continue;
      }
      let marker = bytes[i + 1];
      // Standalone markers carry no length field.
      if marker == 0xD9 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
         i += 2;
         continue;
      }
      let len = be_u16(bytes, i + 2)? as usize;
      if len < 2 || i + len > bytes.len() {
         return None;
      }
      // Start-Of-Frame markers carry the dimensions: 1 precision byte, then height,
      // then width, all big-endian. DHT (C4), JPG (C8) and DAC (CC) are not SOF.
      let is_sof = matches!(
         marker,
         0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
      );
      if is_sof {
         if i + 9 > bytes.len() {
            return None;
         }
         let height = be_u16(bytes, i + 5)? as u32;
         let width = be_u16(bytes, i + 7)? as u32;
         return Some((width, height));
      }
      i += len;
   }
   None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
   if bytes.len() < 24 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
      return None;
   }
   let fourcc = &bytes[12..16];
   if fourcc == b"VP8 " {
      // Lossy: frame header at payload offset 20, width/height are 14-bit fields + 1.
      if bytes.len() < 30 {
         return None;
      }
      let width = le_u16(bytes, 26)? as u32 + 1;
      let height = le_u16(bytes, 28)? as u32 + 1;
      Some((width, height))
   } else if fourcc == b"VP8L" {
      // Lossless: 32-bit bits at offset 20; width and height are 14 bits each + 1.
      if bytes.len() < 24 {
         return None;
      }
      let bits = le_u32(bytes, 20)?;
      let width = (bits & 0x3FFF) + 1;
      let height = ((bits >> 14) & 0x3FFF) + 1;
      Some((width, height))
   } else if fourcc == b"VP8X" {
      // Extended: 24-bit width at offset 21, 24-bit height at offset 24, both + 1.
      if bytes.len() < 28 {
         return None;
      }
      let width = (le_u32(bytes, 20)? & 0x00FF_FFFF) + 1;
      let height = (le_u32(bytes, 24)? & 0x00FF_FFFF) + 1;
      Some((width, height))
   } else {
      None
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   // A minimal PNG prefix: signature, IHDR length, "IHDR", width 2, height 3.
   const PNG_BYTES: &[u8] = &[
      0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
      0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x03, 0x08, 0x06, 0x00, 0x00, 0x00,
   ];

   // JPEG: SOI, then an APP0, then a SOF0 (C0) giving height 3, width 4.
   const JPEG_BYTES: &[u8] = &[
      0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x03, 0x00, 0x04,
      0x01, 0x01, 0x01, 0xFF, 0xD9,
   ];

   // WebP lossless VP8L, 32-bit bits = width 2 (0x0001) and height 2 (0x4001).
   const WEBP_BYTES: &[u8] = &[
      b'R', b'I', b'F', b'F', 0x00, 0x00, 0x00, 0x00, b'W', b'E', b'B', b'P', b'V', b'P', b'8',
      b'L', 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
   ];

   #[test]
   fn extension_resolution_is_case_insensitive() {
      assert_eq!(ImageFormat::from_extension("A.PNG"), Some(ImageFormat::Png));
      assert_eq!(ImageFormat::from_extension("pic.JPEG"), Some(ImageFormat::Jpeg));
      assert_eq!(ImageFormat::from_extension("pic.jpg"), Some(ImageFormat::Jpeg));
      assert_eq!(ImageFormat::from_extension("pic.webp"), Some(ImageFormat::Webp));
      assert_eq!(ImageFormat::from_extension("pic.gif"), None);
   }

   #[test]
   fn png_content_sniff_rejects_renamed_file() {
      // A JPEG renamed to .png must fail the content check.
      assert!(!ImageFormat::Png.matches_content(JPEG_BYTES));
      assert!(ImageFormat::Png.matches_content(PNG_BYTES));
   }

   #[test]
   fn validates_png_dimensions() {
      let img = validate_selection("pic.png", PNG_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap();
      assert_eq!(img.format, ImageFormat::Png);
      assert_eq!((img.width, img.height), (2, 3));
      assert_eq!(img.asset_name(), "wallpaper.v1.png");
   }

   #[test]
   fn validates_jpeg_dimensions() {
      let img = validate_selection("pic.jpg", JPEG_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap();
      assert_eq!((img.width, img.height), (4, 3));
   }

   #[test]
   fn validates_webp_dimensions() {
      let img = validate_selection("pic.webp", WEBP_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap();
      assert_eq!((img.width, img.height), (2, 2));
   }

   #[test]
   fn rejects_unknown_extension() {
      let err = validate_selection("pic.gif", PNG_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap_err();
      assert!(matches!(err, WallpaperError::InvalidFormat { .. }));
   }

   #[test]
   fn rejects_renamed_contents() {
      let err = validate_selection("pic.png", JPEG_BYTES, MAX_ASSET_BYTES, MAX_DIMENSION).unwrap_err();
      assert!(matches!(err, WallpaperError::InvalidFormat { .. }));
   }

   #[test]
   fn rejects_oversized_file() {
      let big = vec![0u8; 100; 1];
      let mut data = PNG_BYTES.to_vec();
      data.extend(big);
      let err = validate_selection("pic.png", &data, 50, MAX_DIMENSION).unwrap_err();
      assert!(matches!(
         err,
         WallpaperError::FileTooLarge { max: 50, found: _ }
      ));
   }

   #[test]
   fn rejects_oversized_dimensions() {
      let huge = 9000u32;
      // Craft a PNG header claiming a 9000x9000 image.
      let mut data = PNG_BYTES.to_vec();
      data[16..18].copy_from_slice(&(huge as u16).to_be_bytes());
      data[20..22].copy_from_slice(&(huge as u16).to_be_bytes());
      let err = validate_selection("pic.png", &data, MAX_ASSET_BYTES, 8192).unwrap_err();
      assert!(matches!(err, WallpaperError::ImageTooLarge { .. }));
   }
}

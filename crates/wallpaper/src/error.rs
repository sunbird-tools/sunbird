//! Errors for the wallpaper feature.
//!
//! Every error here comes from untrusted input (a file the user picked, a config
//! document read back from disk, a storage write) or from a host resource, never
//! from a programming invariant that should have been caught at compile time. None
//! of them are constructed by panicking.

use std::error::Error as StdError;
use std::fmt;

/// Why a wallpaper operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum WallpaperError {
   /// The file's name or contents are not one of the supported image formats.
   InvalidFormat {
      /// Human-readable reason, safe to show in settings.
      detail: String,
   },
   /// The file is larger than the byte ceiling.
   FileTooLarge {
      /// Maximum allowed bytes.
      max: u64,
      /// Bytes the selection actually had.
      found: u64,
   },
   /// The decoded image is larger than the dimension ceiling on a side.
   ImageTooLarge {
      /// Maximum allowed side length, in pixels.
      max: u32,
      /// Width and height the selection actually decoded to.
      found: (u32, u32),
   },
   /// The image header could not be decoded to read its dimensions.
   DecodeFailed {
      /// Human-readable reason.
      detail: String,
   },
   /// A name or path failed normalization (empty, traversal, or control bytes).
   InvalidPath {
      /// Human-readable reason.
      detail: String,
   },
   /// The referenced asset is not present in storage.
   NotFound,
   /// A filesystem or platform I/O call failed.
   Io(std::io::Error),
   /// A config document could not be parsed or migrated.
   Json(serde_json::Error),
   /// The config document asks for a newer schema than this build supports.
   UnsupportedVersion {
      /// Schema version found in the document.
      found: u32,
   },
   /// The asset could not be persisted and the previous asset must stay intact.
   Persistence {
      /// Human-readable reason, with no path or bytes.
      detail: String,
   },
   /// No decoder is wired up on this platform (only Windows ships one initially).
   DecodeUnsupported,
}

impl fmt::Display for WallpaperError {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      match self {
         WallpaperError::InvalidFormat { detail } => write!(f, "unsupported image: {detail}"),
         WallpaperError::FileTooLarge { max, found } => {
            write!(f, "image is {found} bytes, limit is {max}")
         }
         WallpaperError::ImageTooLarge { max, found } => {
            write!(f, "image is {}x{} pixels, limit is {max} a side", found.0, found.1)
         }
         WallpaperError::DecodeFailed { detail } => write!(f, "could not read image: {detail}"),
         WallpaperError::InvalidPath { detail } => write!(f, "invalid name or path: {detail}"),
         WallpaperError::NotFound => write!(f, "wallpaper asset not found"),
         WallpaperError::Io(err) => write!(f, "storage error: {err}"),
         WallpaperError::Json(err) => write!(f, "config error: {err}"),
         WallpaperError::UnsupportedVersion { found } => {
            write!(f, "wallpaper config is version {found}, this build is too old")
         }
         WallpaperError::Persistence { detail } => write!(f, "could not save wallpaper: {detail}"),
         WallpaperError::DecodeUnsupported => {
            write!(f, "this platform has no image decoder wired up yet")
         }
      }
   }
}

impl StdError for WallpaperError {
   fn source(&self) -> Option<&(dyn StdError + 'static)> {
      match self {
         WallpaperError::Io(err) => Some(err),
         WallpaperError::Json(err) => Some(err),
         _ => None,
      }
   }
}

impl From<std::io::Error> for WallpaperError {
   fn from(err: std::io::Error) -> Self {
      WallpaperError::Io(err)
   }
}

impl From<serde_json::Error> for WallpaperError {
   fn from(err: serde_json::Error) -> Self {
      WallpaperError::Json(err)
   }
}

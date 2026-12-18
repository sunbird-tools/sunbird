//! Phoenix Desktop wallpaper underlay.
//!
//! A Phoenix Desktop setting lets the user pick a local PNG, JPEG, or WebP image to sit
//! behind Discord's UI, adjust a dim layer for readability, and clear it again. The first
//! implementation is a static image (animation and video are out of scope), and Windows is
//! the initial supported target; other desktop platforms stay gated until their renderer
//! paths are validated.
//!
//! The feature is built in three layers, each in its own module:
//!
//! - [`config`] and [`validate`] and [`storage`]: image selection and persistence. The picker
//!   hands back bytes; they are validated by name and content, copied into Phoenix-owned
//!   storage under a versioned relative name, and the config records only that name plus the
//!   dimming value. Paths and image bytes are never logged.
//! - [`render`] and [`underlay`]: the root underlay. [`render::cover_crop`] fits the image to
//!   each window with `cover` behavior and recrops on resize. The underlay draws below Discord's
//!   content and never intercepts input. The software reference ([`underlay::SoftwareUnderlay`])
//!   is the test path; the native Windows layer ([`underlay_windows`]) paints to the root view.
//! - [`theme`]: readability integration. A dim translucent layer is composed with Discord's
//!   semantic surfaces so foreground text stays legible, and the prior theme state is restored
//!   when the wallpaper is disabled.
//!
//! [`controller::WallpaperController`] wires the three layers into the settings-facing API the
//! runtime calls.

// Image and layout math does deliberate integer<->float casts; these are warnings, not the
// workspace's single `deny` (unsafe_op_in_unsafe_fn), so silence them crate-wide rather than
// scattering expect attributes through the math modules.
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_wrap)]
#![allow(clippy::needless_range_loop)]

pub mod config;
pub mod controller;
pub mod error;
pub mod render;
pub mod storage;
pub mod theme;
pub mod underlay;
pub mod validate;

#[cfg(windows)]
pub mod underlay_windows;

pub use config::WallpaperConfig;
pub use controller::WallpaperController;
pub use error::WallpaperError;
pub use render::{CoverCrop, DecodedImage, Rect, cover_crop, paint_cover};
pub use storage::{AssetStorage, FsAssetStorage, MemoryAssetStorage};
pub use theme::{Rgba, ThemeSnapshot, compose_surface, dim_layer, over};
pub use underlay::{SoftwareUnderlay, WallpaperUnderlay, platform_underlay};
pub use validate::{ImageFormat, ValidatedImage, validate_selection};

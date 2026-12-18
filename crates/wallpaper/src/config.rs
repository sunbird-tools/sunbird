//! Versioned wallpaper configuration: what the user chose, persisted by the runtime.
//!
//! The config stores a *relative* asset name inside Phoenix-owned storage, never the
//! absolute path the user picked. The image bytes live in storage; the config only
//! names them and records the dimming. Older schemas that kept an absolute path are
//! migrated forward so a restart reads the same intent without re-pointing at an
//! external file the app no longer controls.

use crate::error::WallpaperError;
use crate::validate::ImageFormat;
use serde::{Deserialize, Serialize};

/// Schema version this build writes and understands.
pub const CURRENT_CONFIG_VERSION: u32 = 1;

/// Dimming applied when a wallpaper is first chosen: a 45% dark layer.
pub const DEFAULT_DIMMING: f32 = 0.45;

/// A dimming of 0.0 leaves the image untouched; 1.0 is a fully opaque black backdrop.
pub const MIN_DIMMING: f32 = 0.0;
pub const MAX_DIMMING: f32 = 1.0;

/// Longest asset file name we will keep (matches most filesystems' 255-byte limit).
const MAX_ASSET_NAME_LEN: usize = 255;

/// User-selected wallpaper state. Serializable so the runtime can persist it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct WallpaperConfig {
   /// Schema version, so a newer build can refuse an unknown document.
   pub version: u32,
   /// Whether the underlay is active. When false, Discord renders its default surfaces.
   pub enabled: bool,
   /// Relative asset name inside Phoenix-owned storage, or `None` when disabled.
   #[serde(default)]
   pub asset: Option<String>,
   /// Dark layer strength, clamped to `[0.0, 1.0]`.
   #[serde(default = "default_dimming")]
   pub dimming: f32,
}

fn default_dimming() -> f32 {
   DEFAULT_DIMMING
}

impl Default for WallpaperConfig {
   fn default() -> Self {
      WallpaperConfig {
         version: CURRENT_CONFIG_VERSION,
         enabled: false,
         asset: None,
         dimming: DEFAULT_DIMMING,
      }
   }
}

impl WallpaperConfig {
   /// Build a fresh, disabled config.
   pub fn new() -> Self {
      Self::default()
   }

   /// Clamp a raw dimming value into the valid range without panicking.
   pub fn clamp_dimming(dimming: f32) -> f32 {
      if !dimming.is_finite() {
         return DEFAULT_DIMMING;
      }
      dimming.clamp(MIN_DIMMING, MAX_DIMMING)
   }

   /// Activate the wallpaper with the given stored asset name, clamping dimming.
   pub fn enable(&mut self, asset: String) {
      self.version = CURRENT_CONFIG_VERSION;
      self.enabled = true;
      self.asset = Some(asset);
      self.dimming = Self::clamp_dimming(self.dimming);
   }

   /// Turn the wallpaper off and drop the asset reference. The caller is responsible
   /// for removing the bytes from storage; this only records the intent so Discord
   /// restores its default opaque surfaces.
   pub fn disable(&mut self) {
      self.enabled = false;
      self.asset = None;
   }

   /// Change the dimming strength, clamped to the valid range.
   pub fn set_dimming(&mut self, dimming: f32) {
      self.dimming = Self::clamp_dimming(dimming);
   }

   /// The versioned, fixed asset name for a format. The image is always copied into
   /// storage under this name, so the path the user picked is never kept alive.
   pub fn asset_name_for(format: ImageFormat) -> String {
      format!("wallpaper.v{CURRENT_CONFIG_VERSION}.{}", format.extension())
   }

   /// Strip directories and disallowed bytes so an asset name can never escape storage.
   ///
   /// Rejects empty names, anything containing a path separator or `..`, control
   /// bytes, and names longer than the filesystem limit. Returns the cleaned name.
   pub fn normalize_asset_name(name: &str) -> Result<String, WallpaperError> {
      let trimmed = name.trim();

      if trimmed.is_empty() {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name is empty".into(),
         });
      }

      // Take only the final component, in case an absolute or relative path slipped in.
      let leaf = trimmed
         .rsplit(['/', '\\'])
         .next()
         .unwrap_or(trimmed);

      if leaf.is_empty() {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name has no file component".into(),
         });
      }
      if leaf.contains("..") {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name must not contain '..'".into(),
         });
      }
      if leaf.len() > MAX_ASSET_NAME_LEN {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name is too long".into(),
         });
      }
      if leaf.bytes().any(|b| b < 0x20 || b == 0x7f) {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name has a control character".into(),
         });
      }
      if leaf.chars().any(|c| c.is_whitespace()) {
         return Err(WallpaperError::InvalidPath {
            detail: "asset name must not contain whitespace".into(),
         });
      }

      Ok(leaf.to_owned())
   }

   /// Serialize this config to JSON for persistence.
   pub fn to_json(&self) -> Result<String, WallpaperError> {
      Ok(serde_json::to_string(self)?)
   }

   /// Parse a config document, migrating any older schema to the current one.
   pub fn from_json(json: &str) -> Result<Self, WallpaperError> {
      let value: serde_json::Value = serde_json::from_str(json)?;
      Self::migrate(value)
   }

   /// Migrate a parsed config document to the current schema.
   ///
   /// Documents without a version are treated as the legacy `v0` shape (an absolute
   /// `path` plus a `dimming`); their path is reduced to a relative asset name and the
   /// wallpaper is enabled only when a usable name survives normalization. A document
   /// claiming a newer version than this build supports is refused, leaving the prior
   /// state intact rather than silently downgrading it.
   pub fn migrate(value: serde_json::Value) -> Result<Self, WallpaperError> {
      let version = value
         .get("version")
         .and_then(|v| v.as_u64())
         .unwrap_or(0);

      if version > u64::from(CURRENT_CONFIG_VERSION) {
         return Err(WallpaperError::UnsupportedVersion { found: version as u32 });
      }

      if version == 0 {
         return Self::migrate_v0(&value);
      }

      // Current schema: deserialize directly, then re-normalize the asset name so an
      // absolute path from an older v1 build cannot leak back in.
      let mut config: WallpaperConfig = serde_json::from_value(value)?;
      config.version = CURRENT_CONFIG_VERSION;
      if let Some(asset) = config.asset.take() {
         match Self::normalize_asset_name(&asset) {
            Ok(name) => config.asset = Some(name),
            Err(_) => config.asset = None,
         }
      }
      config.dimming = Self::clamp_dimming(config.dimming);
      if config.asset.is_none() {
         config.enabled = false;
      }
      Ok(config)
   }

   fn migrate_v0(value: &serde_json::Value) -> Result<Self, WallpaperError> {
      let enabled = value
         .get("enabled")
         .and_then(|v| v.as_bool())
         .unwrap_or(false);
      let dimming = value
         .get("dimming")
         .and_then(|v| v.as_f64())
         .map(|d| d as f32)
         .unwrap_or(DEFAULT_DIMMING);

      let mut config = WallpaperConfig {
         version: CURRENT_CONFIG_VERSION,
         enabled: false,
         asset: None,
         dimming: Self::clamp_dimming(dimming),
      };

      if let Some(path) = value.get("path").and_then(|v| v.as_str()) {
         if let Some(ext) = ImageFormat::from_extension(path) {
            let name = Self::asset_name_for(ext);
            // Legacy documents referenced an external path; only keep the intent if
            // the name is still normalizable. The bytes are re-staged by the runtime.
            if Self::normalize_asset_name(&name).is_ok() {
               config.asset = Some(name);
               config.enabled = enabled;
            }
         }
      }

      Ok(config)
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn default_is_disabled() {
      let config = WallpaperConfig::new();
      assert!(!config.enabled);
      assert_eq!(config.asset, None);
      assert_eq!(config.version, CURRENT_CONFIG_VERSION);
   }

   #[test]
   fn enable_sets_asset_and_clamps_dimming() {
      let mut config = WallpaperConfig::new();
      config.set_dimming(2.0);
      config.enable("wallpaper.v1.png".into());
      assert!(config.enabled);
      assert_eq!(config.asset.as_deref(), Some("wallpaper.v1.png"));
      assert_eq!(config.dimming, 1.0);
   }

   #[test]
   fn disable_clears_asset() {
      let mut config = WallpaperConfig::new();
      config.enable("wallpaper.v1.png".into());
      config.disable();
      assert!(!config.enabled);
      assert_eq!(config.asset, None);
   }

   #[test]
   fn dimming_clamps_nan_and_inf() {
      assert_eq!(WallpaperConfig::clamp_dimming(f32::NAN), DEFAULT_DIMMING);
      assert_eq!(WallpaperConfig::clamp_dimming(f32::INFINITY), 1.0);
      assert_eq!(WallpaperConfig::clamp_dimming(-1.0), 0.0);
      assert_eq!(WallpaperConfig::clamp_dimming(0.3), 0.3);
   }

   #[test]
   fn asset_name_is_versioned() {
      assert_eq!(
         WallpaperConfig::asset_name_for(ImageFormat::Png),
         "wallpaper.v1.png"
      );
      assert_eq!(
         WallpaperConfig::asset_name_for(ImageFormat::Webp),
         "wallpaper.v1.webp"
      );
   }

   #[test]
   fn normalize_strips_path_and_rejects_traversal() {
      assert_eq!(
         WallpaperConfig::normalize_asset_name("/home/me/wallpaper.v1.png").unwrap(),
         "wallpaper.v1.png"
      );
      assert_eq!(
         WallpaperConfig::normalize_asset_name("C:\\Users\\me\\a.png").unwrap(),
         "a.png"
      );
      assert!(WallpaperConfig::normalize_asset_name("../escape.png").is_err());
      assert!(WallpaperConfig::normalize_asset_name("").is_err());
      assert!(WallpaperConfig::normalize_asset_name("has space.png").is_err());
      assert!(WallpaperConfig::normalize_asset_name("a\0b.png").is_err());
   }

   #[test]
   fn migrate_v1_round_trips() {
      let config = WallpaperConfig {
         version: CURRENT_CONFIG_VERSION,
         enabled: true,
         asset: Some("wallpaper.v1.png".into()),
         dimming: 0.5,
      };
      let json = config.to_json().unwrap();
      let back = WallpaperConfig::from_json(&json).unwrap();
      assert_eq!(config, back);
   }

   #[test]
   fn migrate_v1_strips_absolute_asset_path() {
      let doc = r#"{"version":1,"enabled":true,"asset":"/abs/path/wallpaper.v1.png","dimming":0.2}"#;
      let config = WallpaperConfig::from_json(doc).unwrap();
      assert_eq!(config.asset.as_deref(), Some("wallpaper.v1.png"));
   }

   #[test]
   fn migrate_legacy_v0_maps_path_to_asset() {
      let doc = r#"{"enabled":true,"path":"/pictures/me.png","dimming":0.6}"#;
      let config = WallpaperConfig::from_json(doc).unwrap();
      assert_eq!(config.asset.as_deref(), Some("wallpaper.v1.png"));
      assert!(config.enabled);
      assert!((config.dimming - 0.6).abs() < 1e-6);
   }

   #[test]
   fn migrate_legacy_v0_without_path_is_disabled() {
      let doc = r#"{"enabled":true,"dimming":0.6}"#;
      let config = WallpaperConfig::from_json(doc).unwrap();
      assert!(!config.enabled);
      assert_eq!(config.asset, None);
   }

   #[test]
   fn migrate_future_version_is_refused() {
      let doc = r#"{"version":99,"enabled":true,"asset":"wallpaper.v99.png"}"#;
      let err = WallpaperConfig::from_json(doc).unwrap_err();
      assert!(matches!(err, WallpaperError::UnsupportedVersion { found: 99 }));
   }
}

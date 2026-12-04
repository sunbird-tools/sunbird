//! Optional JSON theme manifest format convertible to [`ThemeSpec`].

use std::collections::BTreeMap;

use serde::{
   Deserialize,
   Serialize,
};

use crate::{
   css::{
      Backdrop,
      ThemeMeta,
      ThemeMode,
   },
   shader::{
      ShaderSource,
      ThemeShaders,
   },
   spec::ThemeSpec,
};

/// JSON representation of a Sunbird theme (`.theme.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeManifest {
   #[serde(default)]
   pub name:         String,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub description:  Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub author:       Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub version:      Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub source:       Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub mode:         Option<ThemeMode>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub backdrop:     Option<Backdrop>,
   /// Percent of the window's size the background shader draws at.
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub resolution:   Option<f32>,
   /// The picture the background shader reads, as `@image` names it.
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub image:        Option<String>,
   /// Base variables applied in both dark and light modes (with or without
   /// leading `--`).
   #[serde(default)]
   pub tokens:       BTreeMap<String, String>,
   #[serde(default)]
   pub dark_tokens:  BTreeMap<String, String>,
   #[serde(default)]
   pub light_tokens: BTreeMap<String, String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub radius_scale: Option<f32>,
   #[serde(default)]
   pub shaders:      ManifestShaders,
}

/// WGSL sources a `.theme.json` draws, named like `@shader` blocks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestShaders {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub background: Option<String>,
}

fn normalize_map(input: BTreeMap<String, String>) -> BTreeMap<String, String> {
   input
      .into_iter()
      .map(|(k, v)| {
         let lower = k.trim().to_ascii_lowercase();
         let key = if lower.starts_with("--") {
            lower
         } else {
            format!("--{lower}")
         };
         (key, v.trim().to_owned())
      })
      .collect()
}

impl From<ThemeManifest> for ThemeSpec {
   fn from(manifest: ThemeManifest) -> Self {
      Self {
         meta:         ThemeMeta {
            name:        manifest.name,
            description: manifest.description,
            author:      manifest.author,
            version:     manifest.version,
            source:      manifest.source,
            mode:        manifest.mode,
            backdrop:    manifest.backdrop,
            resolution:  manifest
               .resolution
               .and_then(|percent| crate::css::resolution_percent(f64::from(percent))),
            image:       manifest.image.as_deref().and_then(crate::css::parse_image),
         },
         root:         normalize_map(manifest.tokens),
         dark:         normalize_map(manifest.dark_tokens),
         light:        normalize_map(manifest.light_tokens),
         radius_scale: manifest.radius_scale.filter(|v| (0.0..=2.5).contains(v)),
         shaders:      ThemeShaders {
            background: manifest
               .shaders
               .background
               .map(|code| ShaderSource { code, line: 1 }),
         },
      }
   }
}

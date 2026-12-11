//! Vendetta and Bunny mobile themes ("spec 2" JSON).
//!
//! `semanticColors` maps a token name to `[dark, light, midnight]` values and
//! `rawColors` overrides palette colors by name. Parsing is lenient the way
//! those clients are: a value that is not a color is skipped, and unknown
//! fields are ignored.

use std::collections::BTreeMap;

use serde::{
   Deserialize,
   de::IgnoredAny,
};

use crate::{
   color::{
      Color,
      parse_css_color,
   },
   css::ThemeMeta,
};

/// A parsed spec-2 theme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VendettaTheme {
   /// Name, description, and authors joined into `author`.
   pub meta:       ThemeMeta,
   /// Snake case token name to its `[dark, light, midnight]` colors.
   pub semantic:   BTreeMap<String, [Option<Color>; 3]>,
   /// Upper snake case raw color name to its color.
   pub raw:        BTreeMap<String, Color>,
   /// Whether it asks for a chat background image, which Sunbird does not
   /// draw.
   pub background: bool,
   /// Keys of the Themes+ `plus` block (icons, mention line), not applied.
   pub plus:       Vec<String>,
}

#[derive(Debug, flub::Error)]
pub enum VendettaError {
   #[error("invalid theme json: {source}")]
   Json {
      #[source]
      source: serde_json::Error,
   },
   #[error("spec {spec} themes are not supported, only spec 2")]
   Spec { spec: u64 },
}

/// Whether `text` is a spec-2 theme rather than a Sunbird manifest or
/// stylesheet, judged by content since both end in `.json`.
#[must_use]
pub fn is_vendetta(text: &str) -> bool {
   #[derive(Deserialize)]
   struct Probe {
      #[serde(rename = "semanticColors")]
      semantic: Option<IgnoredAny>,
      #[serde(rename = "rawColors")]
      raw:      Option<IgnoredAny>,
   }
   serde_json::from_str::<Probe>(text)
      .is_ok_and(|probe| probe.semantic.is_some() || probe.raw.is_some())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
   Value(T),
   Other(IgnoredAny),
}

impl<T> Lenient<T> {
   fn value(self) -> Option<T> {
      match self {
         Self::Value(value) => Some(value),
         Self::Other(_) => None,
      }
   }
}

#[derive(Deserialize)]
struct RawAuthor {
   name: String,
}

/// A background counts only with the image link the clients need.
#[derive(Deserialize)]
struct RawBackground {
   #[serde(rename = "url")]
   _url: String,
}

/// Token name to its per-base values.
type RawSemantic = BTreeMap<String, Lenient<Vec<Lenient<String>>>>;

#[derive(Deserialize)]
#[expect(
   clippy::zero_sized_map_values,
   reason = "only the keys of `plus` are read"
)]
struct RawTheme {
   #[serde(default)]
   name:        Option<Lenient<String>>,
   #[serde(default)]
   description: Option<Lenient<String>>,
   #[serde(default)]
   authors:     Option<Lenient<Vec<Lenient<RawAuthor>>>>,
   #[serde(default)]
   spec:        Option<Lenient<u64>>,
   #[serde(default, rename = "semanticColors")]
   semantic:    Option<Lenient<RawSemantic>>,
   #[serde(default, rename = "rawColors")]
   raw:         Option<Lenient<BTreeMap<String, Lenient<String>>>>,
   #[serde(default)]
   background:  Option<Lenient<RawBackground>>,
   #[serde(default)]
   plus:        Option<Lenient<BTreeMap<String, IgnoredAny>>>,
}

fn flat<T>(field: Option<Lenient<T>>) -> Option<T> {
   field.and_then(Lenient::value)
}

impl VendettaTheme {
   /// Parses a spec-2 theme.
   pub fn parse(json: &str) -> Result<Self, VendettaError> {
      let raw: RawTheme =
         serde_json::from_str(json).map_err(|source| VendettaError::Json { source })?;
      if let Some(spec) = flat(raw.spec).filter(|&spec| spec != 2) {
         return Err(VendettaError::Spec { spec });
      }
      let mut semantic = BTreeMap::new();
      for (key, values) in flat(raw.semantic).unwrap_or_default() {
         let key = key.trim().to_ascii_lowercase();
         let Some(values) = values.value() else {
            continue;
         };
         let mut colors = [None; 3];
         for (slot, value) in values.into_iter().enumerate().take(3) {
            // `false` means "leave this base alone"; anything else must parse.
            if let Some(color) = value.value().and_then(|text| parse_css_color(&text)) {
               colors[slot] = Some(color);
            }
         }
         if colors.iter().any(Option::is_some) {
            semantic.insert(key, colors);
         }
      }

      let mut raws = BTreeMap::new();
      for (key, value) in flat(raw.raw).unwrap_or_default() {
         let key = key.trim().to_ascii_uppercase();
         if let Some(color) = value.value().and_then(|text| parse_css_color(&text)) {
            raws.insert(key, color);
         }
      }

      let names: Vec<String> = flat(raw.authors)
         .unwrap_or_default()
         .into_iter()
         .filter_map(Lenient::value)
         .map(|author| author.name)
         .filter(|name| !name.is_empty())
         .collect();

      Ok(Self {
         meta: ThemeMeta {
            name: flat(raw.name).unwrap_or_default(),
            description: flat(raw.description),
            author: (!names.is_empty()).then(|| names.join(", ")),
            ..ThemeMeta::default()
         },
         semantic,
         raw: raws,
         background: flat(raw.background).is_some(),
         plus: flat(raw.plus).map_or_else(Vec::new, |plus| plus.into_keys().collect()),
      })
   }

   /// Whether it sets any color.
   #[must_use]
   pub fn is_active(&self) -> bool {
      !self.semantic.is_empty() || !self.raw.is_empty()
   }
}

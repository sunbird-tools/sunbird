//! A theme file of any format Sunbird reads.

use std::path::Path;

use crate::{
   css::ThemeMeta,
   spec::ThemeSpec,
   store::{
      ThemeConfig,
      read_contained_theme,
   },
   vendetta::{
      VendettaTheme,
      is_vendetta,
   },
};

/// A parsed theme, before it is resolved for a platform.
#[derive(Clone, Debug, PartialEq)]
pub enum Theme {
   /// A `.theme.css` stylesheet or a `.theme.json` manifest.
   Spec(ThemeSpec),
   /// A Vendetta or Bunny spec-2 theme, stored as `.theme.json`. Only mobile
   /// applies it: its colors name mobile tokens and raw palette entries.
   Vendetta(VendettaTheme),
}

impl Theme {
   /// Parses a theme file. Spec-2 themes are told apart from Sunbird
   /// manifests by content, since both end in `.json`.
   pub fn parse(file_name: &str, content: &str) -> Result<Self, String> {
      if is_vendetta(content) {
         return VendettaTheme::parse(content)
            .map(Self::Vendetta)
            .map_err(|err| err.to_string());
      }
      ThemeSpec::parse_file(file_name, content).map(Self::Spec)
   }

   #[must_use]
   pub const fn meta(&self) -> &ThemeMeta {
      match self {
         Self::Spec(spec) => &spec.meta,
         Self::Vendetta(theme) => &theme.meta,
      }
   }

   /// Whether it changes anything.
   #[must_use]
   pub fn is_active(&self) -> bool {
      match self {
         Self::Spec(spec) => spec.is_active(),
         Self::Vendetta(theme) => theme.is_active(),
      }
   }
}

/// The active theme and `config.quick_css` as layers for
/// [`SlotMap::paint`](crate::mobile::SlotMap::paint), the mobile counterpart
/// of [`load_active_spec`](crate::store::load_active_spec). Quick CSS merges
/// into a stylesheet theme, as on desktop, and paints over a spec-2 one.
#[must_use]
pub fn load_active_layers(themes_dir: &Path, config: &ThemeConfig) -> Vec<Theme> {
   let base = config.active.as_deref().and_then(|file| {
      let raw = read_contained_theme(themes_dir, file).ok()?;
      match Theme::parse(file, &raw).ok()? {
         Theme::Spec(spec) => Some(Theme::Spec(spec.with_picked(config.picked(file)))),
         vendetta @ Theme::Vendetta(_) => Some(vendetta),
      }
   });
   let quick =
      (!config.quick_css.trim().is_empty()).then(|| ThemeSpec::parse_css(&config.quick_css));
   let layers = match (base, quick) {
      (Some(Theme::Spec(base)), Some(quick)) => vec![Theme::Spec(base.merge(&quick))],
      (Some(base), Some(quick)) => vec![base, Theme::Spec(quick)],
      (Some(base), None) => vec![base],
      (None, Some(quick)) => vec![Theme::Spec(quick)],
      (None, None) => Vec::new(),
   };
   layers.into_iter().filter(Theme::is_active).collect()
}

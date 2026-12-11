//! Normalized [`ThemeSpec`] and mode-resolved [`ResolvedPalette`].

use std::collections::BTreeMap;

use serde::{
   Deserialize,
   Serialize,
};

use crate::{
   aliases::build_token_map,
   color::{
      Color,
      parse_number,
   },
   css::{
      ThemeMeta,
      ThemeMode,
      parse_css,
      resolve_all_vars,
   },
   layout::{
      LayoutLookup,
      LayoutRule,
      enforce_merge_budget,
      push_warning,
   },
   manifest::ThemeManifest,
   params::Picked,
};

/// Platform-agnostic theme specification before resolving against Discord's
/// current dark/light mode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSpec {
   pub meta:                  ThemeMeta,
   pub root:                  BTreeMap<String, String>,
   pub dark:                  BTreeMap<String, String>,
   pub light:                 BTreeMap<String, String>,
   pub radius_scale:          Option<f32>,
   /// Element layout rules in stylesheet order, later rules winning per
   /// property.
   pub layout:                Vec<LayoutRule>,
   /// Selectors and properties the layout parser ignored, for the theme
   /// editor to surface.
   pub layout_warnings:       Vec<String>,
   /// Where `layout` came from, layer by layer. A `var()` colour resolves
   /// against the tokens in effect, and an overlay can redefine a base token,
   /// so a merge parses every stylesheet layer again against the merged maps.
   ///
   /// Serialized with the spec, so a saved and reloaded theme still resolves
   /// its CSS rules against whatever tokens a later overlay sets.
   #[serde(default, skip_serializing_if = "Vec::is_empty")]
   pub(crate) layout_sources: Vec<LayoutSource>,
   /// Whether it declares a `@shader background`, which shader-background
   /// draws behind its surfaces.
   pub has_shader:            bool,
   /// What was picked for its `@param`s, which [`ThemeSpec::resolve`] gives
   /// its CSS as `--param-<name>`.
   pub picked:                Picked,
}

/// One layer of a theme's layout rules.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LayoutSource {
   /// A comment-free stylesheet, parsed against the effective token maps.
   Css(String),
   /// Rules that arrived typed, from a JSON manifest or a deserialized spec,
   /// with the warnings their validation produced.
   Rules {
      rules:    Vec<LayoutRule>,
      warnings: Vec<String>,
   },
}

/// Fully resolved token table and controls for a concrete [`ThemeMode`].
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedPalette {
   pub mode:         ThemeMode,
   pub tokens:       BTreeMap<String, Color>,
   pub radius_scale: Option<f32>,
}

impl ResolvedPalette {
   #[must_use]
   #[allow(clippy::missing_const_for_fn)] // BTreeMap::is_empty is not const on stable
   pub fn is_active(&self) -> bool {
      !self.tokens.is_empty() || self.radius_scale.is_some()
   }

   /// This palette with every translucent token laid over an opaque
   /// backdrop: its lowest background made opaque, else `backdrop`. For a
   /// theme meant to show a background shader through its surfaces while
   /// none draws, so the window behind Discord doesn't show instead.
   #[must_use]
   pub fn opaque(&self, backdrop: Color) -> Self {
      let backdrop = self
         .tokens
         .get(LOWEST_BACKGROUND)
         .copied()
         .unwrap_or(backdrop)
         .with_alpha(u8::MAX);
      let tokens = self
         .tokens
         .iter()
         .map(|(name, &color)| {
            let laid = if color.a == u8::MAX {
               color
            } else {
               backdrop
                  .mix(color.with_alpha(u8::MAX), f32::from(color.a) / 255.0)
                  .with_alpha(u8::MAX)
            };
            (name.clone(), laid)
         })
         .collect();
      Self {
         mode: self.mode,
         tokens,
         radius_scale: self.radius_scale,
      }
   }
}

/// The token under every other surface, which shader-background also clears
/// to while its shader compiles.
pub const LOWEST_BACKGROUND: &str = "background-base-lowest";

fn parse_float(raw: Option<&str>, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
   let (v, unit) = parse_number(raw?.trim())?;
   let v = if unit.starts_with('%') { v / 100.0 } else { v };
   range.contains(&v).then_some(v)
}

fn extract_radius_scale(vars: &BTreeMap<String, String>) -> Option<f32> {
   parse_float(vars.get("--radius-scale").map(String::as_str), 0.0..=2.5)
}

impl ThemeSpec {
   /// Parses a `.theme.css` stylesheet.
   #[must_use]
   pub fn parse_css(css: &str) -> Self {
      let parsed = parse_css(css);
      let radius_scale = extract_radius_scale(&parsed.root);
      Self {
         meta: parsed.meta,
         root: parsed.root,
         dark: parsed.dark,
         light: parsed.light,
         radius_scale,
         has_shader: crate::css::has_background_shader(css),
         picked: Picked::new(),
         layout: parsed.layout,
         layout_warnings: parsed.layout_warnings,
         layout_sources: parsed
            .layout_source
            .map(LayoutSource::Css)
            .into_iter()
            .collect(),
      }
   }

   /// This theme with `picked` for its `@param`s.
   #[must_use]
   pub fn with_picked(mut self, picked: Picked) -> Self {
      self.picked = picked;
      self
   }

   /// Whether its colors read a `@param`, so they change with what is
   /// picked for it.
   #[must_use]
   pub fn reads_params(&self) -> bool {
      !self.meta.params.is_empty()
         && [&self.root, &self.dark, &self.light]
            .into_iter()
            .flat_map(BTreeMap::values)
            .any(|value| value.contains("--param-"))
   }

   /// Parses a `.theme.json` manifest.
   pub fn parse_json(json: &str) -> Result<Self, serde_json::Error> {
      let manifest: ThemeManifest = serde_json::from_str(json)?;
      Ok(Self::from(manifest))
   }

   /// Parses either `.theme.json` or `.theme.css` based on file extension.
   pub fn parse_file(file_name: &str, content: &str) -> Result<Self, String> {
      if file_name.to_ascii_lowercase().ends_with(".theme.json") {
         Self::parse_json(content).map_err(|err| format!("invalid theme json: {err}"))
      } else {
         Ok(Self::parse_css(content))
      }
   }

   /// Layers `overlay` (such as user quick-css) on top of `self`.
   #[must_use]
   pub fn merge(&self, overlay: &Self) -> Self {
      let mut out = self.clone();
      if !overlay.meta.name.is_empty() && out.meta.name.is_empty() {
         out.meta.name.clone_from(&overlay.meta.name);
      }
      if overlay.meta.mode.is_some() {
         out.meta.mode = overlay.meta.mode;
      }
      out.root.extend(
         overlay
            .root
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
      );
      out.dark.extend(
         overlay
            .dark
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
      );
      out.light.extend(
         overlay
            .light
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
      );
      if overlay.radius_scale.is_some() {
         out.radius_scale = overlay.radius_scale;
      }
      out.has_shader |= overlay.has_shader;
      let mut sources = self.sources();
      let overlay_from = sources.len();
      sources.extend(overlay.sources());
      out.layout_sources = sources;
      out.rebuild_layout(overlay_from);
      out
   }

   /// This spec's layout layers, treating rules with no recorded source as
   /// one typed layer.
   fn sources(&self) -> Vec<LayoutSource> {
      if !self.layout_sources.is_empty() {
         return self.layout_sources.clone();
      }
      if self.layout.is_empty() && self.layout_warnings.is_empty() {
         return Vec::new();
      }
      vec![LayoutSource::Rules {
         rules:    self.layout.clone(),
         warnings: self.layout_warnings.clone(),
      }]
   }

   /// Rebuilds `layout` from its layers against this spec's token maps.
   /// Layers from `overlay_from` on are the newest overlay.
   fn rebuild_layout(&mut self, overlay_from: usize) {
      let mut layout = Vec::new();
      let mut warnings = Vec::new();
      let mut base_len = 0;
      for (index, source) in self.layout_sources.iter().enumerate() {
         if index == overlay_from {
            base_len = layout.len();
         }
         let (rules, found) = match source {
            LayoutSource::Css(css) => {
               crate::layout::parse(css, &self.root, &self.dark, &self.light)
            },
            LayoutSource::Rules { rules, warnings } => (rules.clone(), warnings.clone()),
         };
         // A rule that sets nothing is dropped by the lookup anyway, so it
         // must not count against the budget and push out base rules that
         // do; the layer's warnings still say why it was empty.
         layout.extend(rules.into_iter().filter(|rule| !rule.style.is_empty()));
         for warning in found {
            push_warning(&mut warnings, warning);
         }
      }
      if overlay_from >= self.layout_sources.len() {
         base_len = layout.len();
      }
      // The merged result is what the renderer indexes, so the base theme and
      // its overlays share the parser's budget. The overlay wins a tie: it is
      // the operator's own correction, so base rules give way instead of the
      // overlay's tail.
      enforce_merge_budget(&mut layout, base_len, &mut warnings);
      self.layout = layout;
      self.layout_warnings = warnings;
   }

   /// Indexes this theme's layout rules for per-element style lookup.
   #[must_use]
   pub fn layout_lookup(&self) -> LayoutLookup {
      LayoutLookup::new(&self.layout)
   }

   /// Resolves variables, aliases, and control flags for Discord's current
   /// `base_mode` (overridden by `@mode` when explicitly declared).
   #[must_use]
   pub fn resolve(&self, base_mode: ThemeMode) -> ResolvedPalette {
      let mode = self.meta.mode.unwrap_or(base_mode);
      let mut raw = self.root.clone();
      let scoped = match mode {
         ThemeMode::Dark => &self.dark,
         ThemeMode::Light => &self.light,
      };
      raw.extend(scoped.iter().map(|(k, v)| (k.clone(), v.clone())));
      for param in &self.meta.params {
         raw.insert(param.var(), param.css(&self.picked));
      }

      let resolved_vars = resolve_all_vars(&raw);
      let radius_scale = extract_radius_scale(&resolved_vars).or(self.radius_scale);
      let tokens = build_token_map(&resolved_vars, mode);
      ResolvedPalette {
         mode,
         tokens,
         radius_scale,
      }
   }

   /// Whether this theme produces any active override in dark or light mode,
   /// or sets any element layout. A rule with no declarations is not an active
   /// layout, matching what `style_for` can return.
   #[must_use]
   pub fn is_active(&self) -> bool {
      self.layout.iter().any(|rule| !rule.style.is_empty())
         || self.resolve(ThemeMode::Dark).is_active()
         || self.resolve(ThemeMode::Light).is_active()
   }
}

#[cfg(test)]
mod tests {
   use super::{
      LOWEST_BACKGROUND,
      ThemeSpec,
   };
   use crate::{
      Color,
      ThemeMode,
      params::Picked,
   };

   #[test]
   fn finds_a_background_shader_outside_comments() {
      let shader = ":root { --x: #fff; }\n@shader background {\n fn f() {}\n}";
      assert!(ThemeSpec::parse_css(shader).has_shader);
      assert!(ThemeSpec::parse_css("@shader background{}").has_shader);
      assert!(!ThemeSpec::parse_css("/* @shader background { } */").has_shader);
      assert!(!ThemeSpec::parse_css("@shader backgrounds {}").has_shader);
      assert!(!ThemeSpec::parse_css(":root { --x: #fff; }").has_shader);
      let json = r#"{ "shaders": { "background": "fn f() {}" } }"#;
      assert!(ThemeSpec::parse_json(json).unwrap().has_shader);
      let quick = ThemeSpec::parse_css(shader);
      assert!(ThemeSpec::default().merge(&quick).has_shader);
   }

   #[test]
   fn gives_its_params_to_its_css() {
      let spec = ThemeSpec::parse_css(
         "/*\n * @name Ink\n * @param ink color #ff0000 Ink\n * @param bold switch on\n */\n:root \
          { --text-default: var(--param-ink); }",
      );
      assert_eq!(spec.meta.name, "Ink");
      assert_eq!(spec.meta.params.len(), 2);
      assert!(spec.reads_params());
      assert_eq!(
         spec.resolve(ThemeMode::Dark).tokens["text-default"],
         Color::rgb(0xFF, 0, 0)
      );
      let picked = spec.with_picked(Picked::from([(
         "ink".to_owned(),
         serde_json::json!("#00ff00"),
      )]));
      assert_eq!(
         picked.resolve(ThemeMode::Light).tokens["text-default"],
         Color::rgb(0, 0xFF, 0)
      );
      let unread =
         ThemeSpec::parse_css("/* @param ink color #ff0000 */ :root { --text-default: #fff; }");
      assert!(!unread.reads_params());
      let json = r##"{ "params": [
         { "name": "ink", "kind": "color", "default": "#00f" },
         { "name": "bad name", "kind": "switch", "default": true }
      ], "tokens": { "text-default": "var(--param-ink)" } }"##;
      let manifest = ThemeSpec::parse_json(json).unwrap();
      assert_eq!(manifest.meta.params.len(), 1);
      assert_eq!(manifest.meta.params[0].label, "ink");
      assert_eq!(
         manifest.resolve(ThemeMode::Dark).tokens["text-default"],
         Color::rgb(0, 0, 0xFF)
      );
   }

   #[test]
   fn opaque_lays_translucent_tokens_over_the_lowest_background() {
      let spec = ThemeSpec::parse_css(
         ":root { --background-base-lowest: #20406080; --background-surface-high: #ffffff00; \
          --text-default: #ff0000; }",
      );
      let resolved = spec.resolve(ThemeMode::Dark);
      let opaque = resolved.opaque(Color::rgb(0, 0, 0));
      assert!(opaque.tokens.values().all(|color| color.a == u8::MAX));
      assert_eq!(
         opaque.tokens[LOWEST_BACKGROUND],
         Color::rgb(0x20, 0x40, 0x60)
      );
      assert_eq!(
         opaque.tokens["background-surface-high"],
         Color::rgb(0x20, 0x40, 0x60)
      );
      assert_eq!(opaque.tokens["text-default"], Color::rgb(0xFF, 0, 0));
      let half = ThemeSpec::parse_css(":root { --background-surface-high: #ffffff80; }")
         .resolve(ThemeMode::Dark)
         .opaque(Color::rgb(0, 0, 0));
      let high = half.tokens["background-surface-high"];
      assert!(
         (0x7F..=0x81).contains(&high.r) && high.a == u8::MAX,
         "{high:?}"
      );
   }
}

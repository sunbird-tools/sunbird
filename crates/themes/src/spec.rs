//! Normalized [`ThemeSpec`] and mode-resolved [`ResolvedPalette`].

use std::collections::BTreeMap;

use serde::Serialize;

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
   manifest::ThemeManifest,
   params::Picked,
};

/// What parsing a theme kept and dropped, for display and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ThemeDiagnostics {
   /// Custom properties kept, summed over root/dark/light scopes.
   pub vars_parsed:   usize,
   /// Rules dropped because their selectors target components.
   pub dropped_rules: usize,
   /// Custom properties declared in dropped rules.
   pub dropped_vars:  usize,
   /// Kept variables whose value is an image `url(...)`.
   pub image_vars:    Vec<String>,
   /// Kept variables that name fonts (`--font*`).
   pub font_vars:     Vec<String>,
}

impl ThemeDiagnostics {
   /// One-line parsed/dropped/font/image summary for lists, empty when the
   /// theme parsed nothing and dropped nothing.
   #[must_use]
   pub fn summary(&self) -> String {
      let mut parts = Vec::new();
      if self.vars_parsed > 0 {
         parts.push(format!("{} vars", self.vars_parsed));
      }
      if self.dropped_rules > 0 {
         parts.push(format!(
            "{} dropped rules ({} vars)",
            self.dropped_rules, self.dropped_vars
         ));
      }
      if !self.font_vars.is_empty() {
         parts.push(format!("font: {}", self.font_vars.join(", ")));
      }
      if !self.image_vars.is_empty() {
         parts.push(format!("image: {}", self.image_vars.join(", ")));
      }
      parts.join(" · ")
   }
}

fn diagnostics_of(
   scopes: [&BTreeMap<String, String>; 3],
   dropped_rules: usize,
   dropped_vars: usize,
) -> ThemeDiagnostics {
   let mut image_vars = Vec::new();
   let mut font_vars = Vec::new();
   let mut vars_parsed = 0;
   for scope in scopes {
      vars_parsed += scope.len();
      for (name, value) in scope {
         if value.trim_start().to_ascii_lowercase().starts_with("url(") {
            image_vars.push(name.clone());
         }
         if name.starts_with("--font") {
            font_vars.push(name.clone());
         }
      }
   }
   image_vars.sort();
   image_vars.dedup();
   font_vars.sort();
   font_vars.dedup();
   ThemeDiagnostics {
      vars_parsed,
      dropped_rules,
      dropped_vars,
      image_vars,
      font_vars,
   }
}

/// Platform-agnostic theme specification before resolving against Discord's
/// current dark/light mode.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThemeSpec {
   pub meta:             ThemeMeta,
   pub root:             BTreeMap<String, String>,
   pub dark:             BTreeMap<String, String>,
   pub light:            BTreeMap<String, String>,
   pub radius_scale:     Option<f32>,
   /// Whether it declares a `@shader background`, which shader-background
   /// draws behind its surfaces.
   pub has_shader:       bool,
   /// What was picked for its `@param`s, which [`ThemeSpec::resolve`] gives
   /// its CSS as `--param-<name>`.
   pub picked:           Picked,
   /// What parsing kept and dropped, for display and tests.
   pub diagnostics:      ThemeDiagnostics,
   /// First family of its font variables, when it sets one.
   pub font_primary:     Option<String>,
   /// Its background image URL, when it sets one.
   pub background_image: Option<String>,
}

/// Fully resolved token table and controls for a concrete [`ThemeMode`].
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedPalette {
   pub mode:             ThemeMode,
   pub tokens:           BTreeMap<String, Color>,
   pub radius_scale:     Option<f32>,
   /// First family of the theme's font variables, when it sets one.
   pub font_primary:     Option<String>,
   /// Its background image URL, when it sets one.
   pub background_image: Option<String>,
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
         font_primary: self.font_primary.clone(),
         background_image: self.background_image.clone(),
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

/// First family of the first font variable any scope sets: the primary
/// font names themes use, then display, then ecosystem names from
/// `Midnight`, `Material`, and `ClearVision`.
pub(crate) fn font_family_of(scopes: &[&BTreeMap<String, String>]) -> Option<String> {
   const FONT_VARS: [&str; 5] = [
      "--font-primary",
      "--font",
      "--app-font",
      "--main-font",
      "--font-display",
   ];
   for scope in scopes {
      for name in FONT_VARS {
         let Some(raw) = scope.get(name) else {
            continue;
         };
         let first = raw
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
         if !first.is_empty() {
            return Some(first.to_owned());
         }
      }
   }
   None
}

/// First literal `url(...)` any scope sets for a background image variable.
pub(crate) fn image_url_of(scopes: &[&BTreeMap<String, String>]) -> Option<String> {
   const IMAGE_VARS: [&str; 3] = ["--background-image", "--home-image", "--app-bg"];
   for scope in scopes {
      for name in IMAGE_VARS {
         let Some(raw) = scope.get(name) else {
            continue;
         };
         if let Some(url) = extract_url(raw) {
            return Some(url);
         }
      }
   }
   None
}

fn extract_url(raw: &str) -> Option<String> {
   let lower = raw.to_ascii_lowercase();
   let start = lower.find("url(")? + 4;
   let rest = raw[start..].trim_start();
   let end = rest.find(')')?;
   let url = rest[..end]
      .trim()
      .trim_matches(|c| c == '"' || c == '\'')
      .trim();
   (!url.is_empty()).then(|| url.to_owned())
}

impl ThemeSpec {
   /// Parses a `.theme.css` stylesheet.
   #[must_use]
   pub fn parse_css(css: &str) -> Self {
      let parsed = parse_css(css);
      let radius_scale = extract_radius_scale(&parsed.root);
      let diagnostics = diagnostics_of(
         [&parsed.root, &parsed.dark, &parsed.light],
         parsed.dropped_rules,
         parsed.dropped_vars,
      );
      let font_primary = font_family_of(&[&parsed.root, &parsed.dark, &parsed.light]);
      let background_image = image_url_of(&[&parsed.root, &parsed.dark, &parsed.light]);
      Self {
         meta: parsed.meta,
         root: parsed.root,
         dark: parsed.dark,
         light: parsed.light,
         radius_scale,
         has_shader: crate::css::has_background_shader(css),
         picked: Picked::new(),
         diagnostics,
         font_primary,
         background_image,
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
      out.root
         .extend(overlay.root.iter().map(|(k, v)| (k.clone(), v.clone())));
      out.dark
         .extend(overlay.dark.iter().map(|(k, v)| (k.clone(), v.clone())));
      out.light
         .extend(overlay.light.iter().map(|(k, v)| (k.clone(), v.clone())));
      if overlay.radius_scale.is_some() {
         out.radius_scale = overlay.radius_scale;
      }
      out.diagnostics = diagnostics_of(
         [&out.root, &out.dark, &out.light],
         self.diagnostics.dropped_rules + overlay.diagnostics.dropped_rules,
         self.diagnostics.dropped_vars + overlay.diagnostics.dropped_vars,
      );
      if overlay.font_primary.is_some() {
         out.font_primary.clone_from(&overlay.font_primary);
      }
      if overlay.background_image.is_some() {
         out.background_image.clone_from(&overlay.background_image);
      }
      out.has_shader |= overlay.has_shader;
      out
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
         font_primary: font_family_of(&[&resolved_vars]),
         background_image: image_url_of(&[&resolved_vars]),
      }
   }

   /// Whether this theme produces any active override in dark or light mode.
   #[must_use]
   pub fn is_active(&self) -> bool {
      self.resolve(ThemeMode::Dark).is_active() || self.resolve(ThemeMode::Light).is_active()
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

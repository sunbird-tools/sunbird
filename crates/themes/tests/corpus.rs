//! Corpus fixtures: raw `BetterDiscord` themes resolve through the translator.
//! Fixture licenses: Dark Matter (in `dark_matter.rs`) and Midnight are MIT;
//! `ClearVision` is Apache-2.0; Material Discord excerpt has no upstream
//! LICENSE found. Fixtures are test inputs only, never shipped as themes.

use phoenix_themes::{
   Color,
   ThemeMode,
   ThemeSpec,
   parse_css_color,
};

const MIDNIGHT: &str = include_str!("fixtures/corpus/midnight.theme.css");
const CLEARVISION: &str = concat!(
   include_str!("fixtures/corpus/clearvision.theme.css"),
   include_str!("fixtures/corpus/clearvision-main.css"),
   include_str!("fixtures/corpus/clearvision-bd.css"),
);
const MATERIAL: &str = include_str!("fixtures/corpus/material-excerpt.css");

#[test]
fn midnight_resolves_oklch_accent() {
   let spec = ThemeSpec::parse_css(MIDNIGHT);
   assert_eq!(spec.diagnostics.dropped_rules, 0);
   assert!(
      spec.diagnostics.vars_parsed >= 90,
      "{}",
      spec.diagnostics.vars_parsed
   );
   let resolved = spec.resolve(ThemeMode::Dark);
   assert!(resolved.is_active());
   // --accent-1 -> --blue-1 -> oklch(75% 0.1 215)
   let expected = parse_css_color("oklch(75% 0.1 215)").expect("oklch parses");
   assert_eq!(resolved.tokens["brand-500"], expected);
   eprintln!(
      "midnight tokens={} dropped_vars={}",
      resolved.tokens.len(),
      spec.diagnostics.dropped_vars
   );
}

#[test]
fn clearvision_maps_main_color_and_drops_components() {
   let spec = ThemeSpec::parse_css(CLEARVISION);
   assert!(
      spec.diagnostics.dropped_rules >= 800,
      "{}",
      spec.diagnostics.dropped_rules
   );
   let resolved = spec.resolve(ThemeMode::Dark);
   assert_eq!(resolved.tokens["brand-500"], Color::rgb(0x27, 0x80, 0xE6));
   assert_eq!(
      resolved.tokens["text-feedback-positive"],
      Color::rgb(0x43, 0xB5, 0x81)
   );
   eprintln!(
      "clearvision tokens={} vars_parsed={}",
      resolved.tokens.len(),
      spec.diagnostics.vars_parsed
   );
}

#[test]
fn material_excerpt_builds_accent_from_hsl_components() {
   let spec = ThemeSpec::parse_css(MATERIAL);
   let resolved = spec.resolve(ThemeMode::Dark);
   // hsl(224, 71%, 61%) from --accent-hue/-saturation/-lightness.
   assert_eq!(resolved.tokens["brand-500"], Color::rgb(85, 123, 226));
   eprintln!("material excerpt tokens={}", resolved.tokens.len());
}

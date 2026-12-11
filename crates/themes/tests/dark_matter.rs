//! Dark Matter port: the shipped fixture parses, resolves to upstream
//! values, lists as a file theme, and keeps the main text pairings at
//! WCAG AA. Host limitations are pinned by the absent-token asserts.

use std::fs;

use phoenix_themes::{
   Color,
   ThemeMode,
   ThemeSpec,
   list_themes,
};

const FIXTURE: &str = include_str!("fixtures/dark-matter.theme.css");

/// Composites translucent `fg` over opaque `bg` (alpha ignored after).
fn over(fg: Color, bg: Color) -> Color {
   bg.mix(fg, f32::from(fg.a) / 255.0)
}

#[test]
fn dark_matter_resolves_upstream_palette() {
   let spec = ThemeSpec::parse_css(FIXTURE);
   assert_eq!(spec.meta.name, "Dark Matter");
   assert_eq!(spec.meta.mode, Some(ThemeMode::Dark));

   let resolved = spec.resolve(ThemeMode::Dark);
   assert_eq!(resolved.mode, ThemeMode::Dark);
   assert!(resolved.is_active(), "dark matter resolves no tokens");
   assert_eq!(resolved.radius_scale, None, "upstream sets no radius-scale");

   let tokens = &resolved.tokens;
   let solid = Color::rgb(0x16, 0x19, 0x21);
   let accent = Color::rgb(37, 172, 232);
   assert_eq!(tokens["background-primary"], solid);
   assert_eq!(tokens["background-floating"], solid);
   assert_eq!(tokens["modal-background"], solid);
   assert_eq!(
      tokens["modal-footer-background"],
      Color::rgb(0x0C, 0x0E, 0x12)
   );
   // Verbatim upstream cascade: the later #app-mount block wins over
   // the palette block, leaving secondary/tertiary transparent.
   assert_eq!(tokens["background-secondary"], Color::TRANSPARENT);
   assert_eq!(tokens["background-tertiary"], Color::TRANSPARENT);
   assert_eq!(tokens["brand-500"], accent);
   assert_eq!(tokens["text-link"], accent);
   assert_eq!(tokens["focus-primary"], accent);
   assert_eq!(tokens["mention-foreground"], accent);
   assert_eq!(tokens["text-normal"], Color::rgba(255, 255, 255, 153));
   assert_eq!(tokens["text-muted"], Color::rgb(0x8A, 0x8E, 0x94));
   assert_eq!(
      tokens["chat-input-container-background"],
      Color::TRANSPARENT
   );
   assert_eq!(
      tokens["background-modifier-selected"],
      Color::rgba(0, 0, 0, 153)
   );
   assert_eq!(
      tokens["background-modifier-hover"],
      Color::rgba(0, 0, 0, 77)
   );
   // Host limitations, pinned: no image surface, no font surface in files.
   assert!(!tokens.contains_key("background-image"));
   assert!(!tokens.contains_key("font-primary"));

   let primary = tokens["background-primary"];
   let pairings = [
      ("text-normal", tokens["text-normal"]),
      ("text-muted", tokens["text-muted"]),
      ("accent-as-text", accent),
      ("channels-default", tokens["channels-default"]),
   ];
   eprintln!("dark matter resolved tokens: {}", tokens.len());
   for (name, fg) in pairings {
      let ratio = over(fg, primary).contrast_ratio(primary);
      eprintln!("contrast {name} on primary: {ratio:.2}");
   }
   assert!(over(tokens["text-normal"], primary).contrast_ratio(primary) >= 4.5);
   assert!(over(tokens["text-muted"], primary).contrast_ratio(primary) >= 4.5);
   assert!(accent.contrast_ratio(primary) >= 4.5);
}

#[test]
fn dark_matter_lists_as_file_theme() {
   let dir =
      std::env::temp_dir().join(format!("phoenix-themes-dark-matter-{}", std::process::id()));
   fs::create_dir_all(&dir).expect("mkdir");
   fs::write(dir.join("dark-matter.theme.css"), FIXTURE).expect("write fixture");
   let listed = list_themes(&dir);
   let _ = fs::remove_dir_all(&dir);
   assert_eq!(listed.len(), 1);
   assert_eq!(listed[0].file, "dark-matter.theme.css");
   assert_eq!(listed[0].meta.name, "Dark Matter");
}

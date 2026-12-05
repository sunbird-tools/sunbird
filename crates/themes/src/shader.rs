//! `@shader <name> { ... }` blocks in `.theme.css`, holding WGSL.
//!
//! They are cut out before the CSS parser runs: WGSL comments may hold quotes
//! or braces that would derail its block matching.

/// WGSL source a theme draws with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaderSource {
   pub code: String,
   /// 1-based line of the theme file that `code`'s first line sits on (1 for
   /// `.theme.json`), so errors point at the theme's own lines.
   pub line: u32,
}

/// Every shader a theme declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeShaders {
   /// `@shader background`, drawn behind Discord's whole window.
   pub background: Option<ShaderSource>,
}

impl ThemeShaders {
   #[must_use]
   pub const fn is_empty(&self) -> bool {
      self.background.is_none()
   }

   /// Takes each shader `overlay` declares over this one.
   pub fn merge(&mut self, overlay: &Self) {
      if overlay.background.is_some() {
         self.background.clone_from(&overlay.background);
      }
   }
}

/// Splits the top-level `@shader` blocks off `css`, returning the stylesheet
/// without them. A later block of the same name wins, like a CSS declaration,
/// and blocks of unknown names are dropped.
#[must_use]
pub fn extract(css: &str) -> (String, ThemeShaders) {
   let bytes = css.as_bytes();
   let mut out = String::with_capacity(css.len());
   let mut shaders = ThemeShaders::default();
   let mut copied = 0;
   let mut depth = 0usize;
   let mut pos = 0;
   // The line `counted` sits on, counted on the way so that many blocks
   // don't count from the start each.
   let (mut counted, mut line) = (0, 1_usize);
   while pos < bytes.len() {
      match bytes[pos] {
         b'/' if bytes.get(pos + 1) == Some(&b'*') => {
            pos = css[pos + 2..]
               .find("*/")
               .map_or(bytes.len(), |end| pos + 2 + end + 2);
         },
         quote @ (b'"' | b'\'') => {
            pos += 1;
            while pos < bytes.len() && bytes[pos] != quote {
               pos += if bytes[pos] == b'\\' { 2 } else { 1 };
            }
            pos += 1;
         },
         // An escaped character is part of a name, never a brace or `@`.
         b'\\' => pos += 2,
         b'{' => {
            depth += 1;
            pos += 1;
         },
         b'}' => {
            depth = depth.saturating_sub(1);
            pos += 1;
         },
         b'@' if depth == 0 => {
            let Some((name, open)) = shader_header(css, pos) else {
               pos += 1;
               continue;
            };
            let close = wgsl_block_end(bytes, open + 1);
            line += css[counted..open].matches('\n').count();
            counted = open;
            let source = ShaderSource {
               code: css[open + 1..close].to_owned(),
               line: u32::try_from(line).unwrap_or(u32::MAX),
            };
            if name.eq_ignore_ascii_case("background") {
               shaders.background = Some(source);
            }
            out.push_str(&css[copied..pos]);
            pos = (close + 1).min(bytes.len());
            copied = pos;
         },
         _ => pos += 1,
      }
   }
   out.push_str(&css[copied.min(css.len())..]);
   (out, shaders)
}

/// Reads `@shader <name> {` at `at`, returning the name and the index of `{`.
fn shader_header(css: &str, at: usize) -> Option<(&str, usize)> {
   let rest = &css[at..];
   let keyword = rest.get(..7)?;
   if !keyword.eq_ignore_ascii_case("@shader") {
      return None;
   }
   let after = &rest[7..];
   let name_start = css_space(after);
   if name_start == 0 {
      return None;
   }
   let name_len = after[name_start..]
      .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
      .unwrap_or(after.len() - name_start);
   if name_len == 0 {
      return None;
   }
   let name = &after[name_start..name_start + name_len];
   let tail = &after[name_start + name_len..];
   let brace = css_space(tail);
   (tail.as_bytes().get(brace) == Some(&b'{'))
      .then(|| (name, at + 7 + name_start + name_len + brace))
}

/// How many bytes of whitespace and `/* */` comments `text` starts with,
/// which CSS reads as space between the header's words.
fn css_space(text: &str) -> usize {
   let mut rest = text;
   loop {
      let trimmed = rest.trim_start();
      let Some(comment) = trimmed.strip_prefix("/*") else {
         return text.len() - trimmed.len();
      };
      rest = comment.find("*/").map_or("", |end| &comment[end + 2..]);
   }
}

/// Index of the `}` closing a WGSL block whose body starts at `from`, skipping
/// `//` and nested `/* */` comments, or the end of `bytes` when unclosed.
fn wgsl_block_end(bytes: &[u8], from: usize) -> usize {
   let mut depth = 1usize;
   let mut pos = from;
   while pos < bytes.len() {
      match (bytes[pos], bytes.get(pos + 1)) {
         (b'/', Some(b'/')) => {
            while pos < bytes.len() && !line_break(&bytes[pos..]) {
               pos += 1;
            }
         },
         (b'/', Some(b'*')) => {
            let mut nested = 1usize;
            pos += 2;
            while pos < bytes.len() && nested > 0 {
               match (bytes[pos], bytes.get(pos + 1)) {
                  (b'/', Some(b'*')) => {
                     nested += 1;
                     pos += 2;
                  },
                  (b'*', Some(b'/')) => {
                     nested -= 1;
                     pos += 2;
                  },
                  _ => pos += 1,
               }
            }
         },
         (b'{', _) => {
            depth += 1;
            pos += 1;
         },
         (b'}', _) => {
            depth -= 1;
            if depth == 0 {
               return pos;
            }
            pos += 1;
         },
         _ => pos += 1,
      }
   }
   bytes.len()
}

/// Whether `bytes` starts with a line break as WGSL counts them, which ends a
/// `//` comment.
const fn line_break(bytes: &[u8]) -> bool {
   matches!(
      bytes,
      [b'\n' | b'\r' | 0x0B | 0x0C, ..] | [0xC2, 0x85, ..] | [0xE2, 0x80, 0xA8 | 0xA9, ..]
   )
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn cuts_the_background_block_out_of_the_stylesheet() {
      let css = "/* @name Glow */\n:root { --accent: #f00; }\n@shader background {\n  // it's { \
                 unbalanced\n  /* nested /* } */ */\n  @fragment fn main() -> @location(0) vec4f \
                 { return vec4f(1.0); }\n}\n.theme-dark { --bg-1: #000; }\n";
      let (rest, shaders) = extract(css);
      assert_eq!(
         rest,
         "/* @name Glow */\n:root { --accent: #f00; }\n\n.theme-dark { --bg-1: #000; }\n"
      );
      let background = shaders.background.expect("background shader");
      assert_eq!(background.line, 3);
      assert!(background.code.starts_with("\n  // it's { unbalanced"));
      assert!(background.code.ends_with("vec4f(1.0); }\n"));
   }

   #[test]
   fn ignores_shader_text_in_comments_strings_and_blocks() {
      let css = "/* @shader background { } */ :root { --x: '@shader background {'; }\n@media \
                 (prefers-color-scheme: dark) { @shader background { } }";
      let (rest, shaders) = extract(css);
      assert_eq!(rest, css);
      assert!(shaders.is_empty());
   }

   #[test]
   fn escaped_braces_and_at_signs_stay_css() {
      let (rest, shaders) = extract(".\\{ { color: red; }\n@shader background {code}");
      assert_eq!(rest, ".\\{ { color: red; }\n");
      assert_eq!(shaders.background.expect("background").code, "code");
      let css = ".\\@shader background { color: red; }";
      let (rest, shaders) = extract(css);
      assert_eq!(rest, css);
      assert!(shaders.is_empty());
   }

   #[test]
   fn comments_in_the_header_count_as_space() {
      let (rest, shaders) = extract("@shader/* a */background /* pass */ {code}");
      assert_eq!(rest, "");
      assert_eq!(shaders.background.expect("background").code, "code");
      let (rest, shaders) = extract("@shader background /* unclosed {code}");
      assert_eq!(rest, "@shader background /* unclosed {code}");
      assert!(shaders.is_empty());
   }

   #[test]
   fn a_line_comment_ends_at_any_line_break() {
      for newline in ["\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}"] {
         let css =
            format!("@shader background {{ // x{newline}code }}{newline}:root {{ --a: 1; }}");
         let (rest, shaders) = extract(&css);
         assert_eq!(rest, format!("{newline}:root {{ --a: 1; }}"));
         assert_eq!(
            shaders.background.expect("background").code,
            format!(" // x{newline}code ")
         );
      }
   }

   #[test]
   fn later_blocks_win_and_unknown_names_are_dropped() {
      let (rest, shaders) =
         extract("@SHADER background { first }\n@shader overlay { x }\n@shader background{second}");
      assert_eq!(rest, "\n\n");
      assert_eq!(shaders.background.expect("background").code, "second");
   }

   #[test]
   fn themes_keep_tokens_beside_their_shader() {
      use crate::{
         ThemeMode,
         ThemeSpec,
      };

      let spec = ThemeSpec::parse_css(
         ":root { --background-base-lowest: rgb(0 0 0 / 50%); }\n@shader background {\n// don't\n}",
      );
      assert!(spec.root.contains_key("--background-base-lowest"));
      assert_eq!(spec.shaders.background.as_ref().map(|s| s.line), Some(2));
      assert!(spec.resolve(ThemeMode::Dark).is_active());

      let only_shader = ThemeSpec::parse_css("@shader background { }");
      assert!(only_shader.is_active());
      let merged = ThemeSpec::parse_css(":root { --bg-1: #000; }").merge(&only_shader);
      assert!(merged.shaders.background.is_some());

      let json = ThemeSpec::parse_json(r#"{ "name": "J", "shaders": { "background": "x" } }"#)
         .expect("json theme");
      assert_eq!(
         json.shaders.background,
         Some(ShaderSource {
            code: "x".to_owned(),
            line: 1,
         })
      );
   }

   #[test]
   fn backdrop_comes_from_the_header_or_json() {
      use crate::{
         Backdrop,
         ThemeSpec,
      };

      let blur = ThemeSpec::parse_css("/**\n * @name B\n * @backdrop Blur\n */\n:root {}");
      assert_eq!(blur.meta.backdrop, Some(Backdrop::Blur));
      let odd = ThemeSpec::parse_css("/* @backdrop frosted */");
      assert_eq!(odd.meta.backdrop, None);
      let clear = ThemeSpec::parse_css("/* @backdrop clear */");
      assert_eq!(blur.merge(&clear).meta.backdrop, Some(Backdrop::Clear));
      assert_eq!(blur.merge(&odd).meta.backdrop, Some(Backdrop::Blur));

      let json = ThemeSpec::parse_json(r#"{ "name": "J", "backdrop": "blur" }"#).expect("json");
      assert_eq!(json.meta.backdrop, Some(Backdrop::Blur));
   }

   #[test]
   fn resolution_comes_from_the_header_or_json() {
      use crate::ThemeSpec;

      let css = |text: &str| ThemeSpec::parse_css(text).meta.resolution;
      assert_eq!(
         css("/**\n * @name H\n * @resolution 50%\n */\n:root {}"),
         Some(50)
      );
      assert_eq!(css("/* @resolution 40 */"), Some(40));
      assert_eq!(css("/* @resolution 5% */"), Some(25));
      assert_eq!(css("/* @resolution 300% */"), Some(100));
      assert_eq!(css("/* @resolution low */"), None);
      assert_eq!(css("/* @resolution 0 */"), None);
      let half = ThemeSpec::parse_css("/* @resolution 50% */");
      let odd = ThemeSpec::parse_css("/* @resolution low */");
      assert_eq!(half.merge(&odd).meta.resolution, Some(50));

      let json = |text: &str| ThemeSpec::parse_json(text).expect("json").meta.resolution;
      assert_eq!(json(r#"{ "name": "J", "resolution": 50 }"#), Some(50));
      assert_eq!(json(r#"{ "name": "J", "resolution": 0.5 }"#), None);
      assert_eq!(json(r#"{ "name": "J", "resolution": 50.6 }"#), Some(51));
      assert_eq!(json(r#"{ "name": "J", "resolution": 70000 }"#), Some(100));
      assert_eq!(css("/* @resolution 70000% */"), Some(100));
   }

   #[test]
   fn image_comes_from_the_header_or_json() {
      use crate::ThemeSpec;

      let css = |text: &str| ThemeSpec::parse_css(text).meta.image;
      assert_eq!(
         css("/**\n * @name P\n * @image forest.jpg\n */\n:root {}"),
         Some("forest.jpg".to_owned())
      );
      assert_eq!(
         css("/* @image \"my photo.png\" */"),
         Some("my photo.png".to_owned())
      );
      assert_eq!(
         css("/* @image url('data:image/png;base64,iVBO') */"),
         Some("data:image/png;base64,iVBO".to_owned())
      );
      assert_eq!(css("/* @image url(\"\") */"), None);
      let photo = ThemeSpec::parse_css("/* @image a.png */");
      let plain = ThemeSpec::parse_css(":root {}");
      assert_eq!(photo.merge(&plain).meta.image.as_deref(), Some("a.png"));

      let json = ThemeSpec::parse_json(r#"{ "name": "J", "image": "b.jpg" }"#).expect("json");
      assert_eq!(json.meta.image.as_deref(), Some("b.jpg"));
   }

   #[test]
   fn unclosed_block_runs_to_the_end() {
      let (rest, shaders) = extract(":root{}\n@shader background {\nfn f() {");
      assert_eq!(rest, ":root{}\n");
      assert_eq!(shaders.background.expect("background").code, "\nfn f() {");
   }
}

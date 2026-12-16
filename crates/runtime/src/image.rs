//! Custom image URL markers that plugins put in profile responses.
//!
//! Phoenix builds a CDN URL from a badge's `icon` or a profile's `banner`, so
//! plugins encode the real image URL in a `phx_u_<hex>` marker. The host
//! unwraps it before fetching the image.

use crate::permissions::badge_target;

/// The text that starts every image marker.
pub const MARKER: &str = "phx_u_";

/// What Phoenix requests the unwrapped URL as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
   Badge,
   Banner,
}

/// The image URL a marker holds and the path it appeared in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageMarker {
   pub kind: ImageKind,
   pub url:  String,
}

/// The real `https://` image URL `url` carries, when its CDN path is a badge
/// icon or a profile banner.
///
/// An attachment's file name, or an embed's proxied `/external/.../banners/...`
/// path, is picked by whoever posts it, so a marker there would make the
/// client fetch any URL another user chose. Both paths match from their start,
/// and a banner's file may carry the `a_` prefix Phoenix adds for animated
/// assets.
#[must_use]
pub fn unwrap_marker(url: &str) -> Option<ImageMarker> {
   let after_scheme = &url[url.find("://")? + 3..];
   let path = &after_scheme[after_scheme.find('/')?..];
   let (kind, rest) = if let Some(hex) = path.strip_prefix("/badge-icons/phx_u_") {
      (ImageKind::Badge, hex)
   } else {
      let (_, file) = path.strip_prefix("/banners/")?.split_once('/')?;
      let file = file.strip_prefix("a_").unwrap_or(file);
      (ImageKind::Banner, file.strip_prefix(MARKER)?)
   };
   let hex = rest.split(['.', '?', '#']).next().unwrap_or(rest);
   Some(ImageMarker {
      kind,
      url: badge_target(hex)?,
   })
}

#[cfg(test)]
mod tests {
   use std::fmt::Write as _;

   use super::*;

   fn encode(real: &str) -> String {
      real.bytes().fold(String::new(), |mut hex, byte| {
         let _ = write!(hex, "{byte:02x}");
         hex
      })
   }

   #[test]
   fn unwraps_valid_https_badge_urls() {
      let real = "https://badges.equicord.org/icon.png";
      let wrapped = format!(
         "https://cdn.discordapp.com/badge-icons/phx_u_{}.png?size=64",
         encode(real)
      );
      let marker = unwrap_marker(&wrapped).unwrap();
      assert_eq!(marker.kind, ImageKind::Badge);
      assert_eq!(marker.url, real);
   }

   #[test]
   fn unwraps_banner_urls() {
      let real = "https://usrbg.is-hardly.online/usrbg/v2/1?23";
      let hex = encode(real);
      for file in [format!("phx_u_{hex}.png"), format!("a_phx_u_{hex}.webp")] {
         let wrapped = format!("https://cdn.discordapp.com/banners/1/{file}?size=600");
         let marker = unwrap_marker(&wrapped).unwrap();
         assert_eq!(marker.kind, ImageKind::Banner);
         assert_eq!(marker.url, real);
      }
   }

   #[test]
   fn ignores_markers_in_attachment_names() {
      let real = "https://example.com/a.png";
      let hex = encode(real);
      let wrapped = format!("https://cdn.discordapp.com/attachments/1/2/phx_u_{hex}.png");
      assert_eq!(unwrap_marker(&wrapped), None);
      let proxied =
         format!("https://media.discordapp.net/external/x/https/a.com/banners/1/phx_u_{hex}.png");
      assert_eq!(unwrap_marker(&proxied), None);
   }

   #[test]
   fn rejects_non_https_or_malformed_badge_urls() {
      let http = "http://example.com/a.png";
      let wrapped = format!(
         "https://cdn.discordapp.com/badge-icons/phx_u_{}.png",
         encode(http)
      );
      assert_eq!(unwrap_marker(&wrapped), None);
      assert_eq!(
         unwrap_marker("https://cdn.discordapp.com/badge-icons/phx_u_zz.png"),
         None
      );
      assert_eq!(
         unwrap_marker("https://cdn.discordapp.com/badge-icons/normal.png"),
         None
      );
   }
}

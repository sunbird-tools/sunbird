//! The Sunbird page's palette and metrics, so every tab draws from one theme
//! instead of re-reading Discord's tokens in each card.

use crate::mana_theme::{
   color_to_hsla,
   sunbird_palette,
};

/// The widest the content column grows, in logical pixels. Discord's settings
/// pane is much wider on a large window, and a full-width form reads badly.
pub(super) const CONTENT_WIDTH: f32 = 920.0;

// Measured on Discord's own settings pages (2.0.101321).
pub(super) const SECTION_GAP: f32 = 40.0;
pub(super) const TITLE_GAP: f32 = 20.0;
pub(super) const TITLE_PX: f32 = 24.0;
pub(super) const TITLE_WEIGHT: f32 = 500.0;

pub(super) const CARD_PAD: f32 = 16.0;
pub(super) const CARD_RADIUS: f32 = 8.0;

/// Discord's live palette as GPUI `[h, s, l, a]` colors, read once per frame.
#[derive(Clone, Copy)]
pub(super) struct Theme {
   pub(super) text:     [f32; 4],
   pub(super) muted:    [f32; 4],
   pub(super) accent:   [f32; 4],
   pub(super) danger:   [f32; 4],
   pub(super) positive: [f32; 4],
   pub(super) border:   [f32; 4],
   pub(super) code:     [f32; 4],
}

impl Theme {
   /// The palette Discord paints with right now.
   pub(super) fn live() -> Self {
      let pal = sunbird_palette();
      Self {
         text:     color_to_hsla(pal.text, None),
         muted:    color_to_hsla(pal.text_muted, None),
         accent:   color_to_hsla(pal.accent, None),
         danger:   color_to_hsla(pal.danger, None),
         positive: color_to_hsla(pal.positive, None),
         border:   color_to_hsla(pal.border, None),
         code:     color_to_hsla(pal.bg_code, None),
      }
   }

   /// A tint of the text color, since a surface gray clashed with dark themes.
   pub(super) const fn surface(&self) -> [f32; 4] {
      Self::alpha(self.text, 0.05)
   }

   /// `color` with only its alpha replaced.
   #[must_use]
   pub(super) const fn alpha(color: [f32; 4], alpha: f32) -> [f32; 4] {
      [color[0], color[1], color[2], alpha]
   }
}

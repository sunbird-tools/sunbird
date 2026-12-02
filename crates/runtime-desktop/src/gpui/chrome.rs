//! The Sunbird page's palette and metrics, so every tab draws from one theme
//! instead of re-reading Discord's tokens in each card.

use crate::mana_theme::{
   color_to_hsla,
   sunbird_palette,
};

/// The widest the content column grows, in logical pixels. Discord's settings
/// pane is much wider on a large window, and a full-width form reads badly.
pub(super) const CONTENT_WIDTH: f32 = 920.0;

/// The gap between the page's major blocks.
pub(super) const PAGE_GAP: f32 = 20.0;

/// The gap between a block's heading and what it holds.
pub(super) const SECTION_GAP: f32 = 14.0;

/// The shared gutter between cards in a grid.
pub(super) const GRID_GAP: f32 = 12.0;

/// The details panel's width, in logical pixels.
pub(super) const PANEL_WIDTH: f32 = 320.0;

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

   /// `color` with only its alpha replaced.
   #[must_use]
   pub(super) const fn alpha(color: [f32; 4], alpha: f32) -> [f32; 4] {
      [color[0], color[1], color[2], alpha]
   }
}

#[cfg(test)]
mod tests {
   use super::{
      CONTENT_WIDTH,
      Theme,
   };

   #[test]
   fn alpha_replaces_only_the_alpha() {
      let tint = Theme::alpha([0.1, 0.2, 0.3, 0.4], 0.9);
      assert_eq!(&tint[..3], &[0.1, 0.2, 0.3]);
      assert!((tint[3] - 0.9).abs() < f32::EPSILON);
   }

   #[test]
   fn the_content_column_stays_readable() {
      assert!((880.0..=940.0).contains(&CONTENT_WIDTH));
   }
}

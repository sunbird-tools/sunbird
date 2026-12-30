//! Tiles, and the gallery that holds thousands of them: where each one goes
//! follows from the sizes alone, so only what the box shows is drawn.

use phoenix_runtime::{
   IconSpec,
   PageKind,
   PageNode,
};

use super::{
   ALIGN_CENTER,
   OVERFLOW_SCROLL,
   POSITION_ABSOLUTE,
   Part,
   Tree,
   div_with_id,
   gpui_px,
   over_dialog,
};
use crate::gpui::{
   self,
   RawDiv,
};

/// `JustifyContent::Center`.
const JUSTIFY_CENTER: u8 = 4;
/// How tall a child that is no tile is drawn.
const LINE: f32 = 32.0;
/// How far past the box's edges tiles are drawn, so a turn of the wheel
/// shows them at once.
const AHEAD: f32 = 160.0;
const RADIUS: f32 = 8.0;
const CORNER: u32 = 16;

fn px(size: u32) -> f32 {
   f32::from(u16::try_from(size).unwrap_or(u16::MAX))
}

/// Where a child goes: `x`, `y`, width and height.
type Spot = [f32; 4];

/// Puts `sizes`, None for a child on a line of its own as tall as `line`, into
/// a box `width` wide, and says how tall they all are.
fn place(
   sizes: impl Iterator<Item = Option<(f32, f32)>>,
   width: f32,
   gap: f32,
   line: f32,
) -> (Vec<Spot>, f32) {
   // The lower edge of what is placed: from which x on, and how far down.
   let mut edge: Vec<(f32, f32)> = vec![(0.0, 0.0)];
   let mut deepest = 0.0f32;
   let mut spots = Vec::new();
   for size in sizes {
      let Some((wide, tall)) = size else {
         let top = edge.iter().map(|&(_, y)| y).fold(0.0, f32::max);
         spots.push([0.0, top, width, line]);
         deepest = deepest.max(top + line);
         edge = vec![(0.0, top + line)];
         continue;
      };
      let wide = wide.min(width);
      let (mut left, mut top) = (0.0, f32::MAX);
      for (at, &(x, _)) in edge.iter().enumerate() {
         if x + wide > width + 0.5 {
            break;
         }
         let y = edge[at..]
            .iter()
            .take_while(|&&(from, _)| from < x + wide)
            .map(|&(_, y)| y)
            .fold(0.0, f32::max);
         if y < top {
            (left, top) = (x, y);
         }
      }
      spots.push([left, top, wide, tall]);
      deepest = deepest.max(top + tall);
      let end = left + wide + gap;
      let after = edge
         .iter()
         .rev()
         .find(|&&(x, _)| x <= end)
         .map_or(0.0, |&(_, y)| y);
      edge.retain(|&(x, _)| x < left || x > end);
      let at = edge.partition_point(|&(x, _)| x < left);
      edge.insert(at, (left, top + tall + gap));
      if end < width {
         edge.insert(at + 1, (end, after));
      }
   }
   (spots, deepest)
}

impl Tree<'_> {
   /// The children of `node`, tiles as high up as they fit and other nodes on
   /// lines of their own, in a box that scrolls beside its bar.
   pub(super) fn gallery(
      &self,
      node: &PageNode,
      [width, height, gap, pad]: [u32; 4],
      bar: bool,
   ) -> Option<RawDiv> {
      let unit = self.unit();
      let [width, most, gap, pad] = [width, height, gap, pad].map(|size| px(size) * unit);
      let line = LINE * unit;
      let sizes = node.children.iter().map(|child| {
         match child.kind {
            PageKind::Tile { width, height, .. } => Some((px(width) * unit, px(height) * unit)),
            _ => None,
         }
      });
      let (spots, tall) = place(sizes, 2.0f32.mul_add(-pad, width), gap, line);
      let tall = 2.0f32.mul_add(pad, tall);
      let id = self.id(node);
      if self.popover.is_some() {
         crate::popover::drew_gallery(&id, width);
      }
      let (top, height) = crate::scrolling::view(&id, tall).unwrap_or((0.0, most));
      let shown = (top - AHEAD)..(top + most + AHEAD);
      let mut all = gpui::raw_div()?;
      gpui::style_div(&mut all, |s| {
         s.length(s.at.size[0], gpui_px(width));
         s.length(s.at.size[1], gpui_px(tall));
         s.float(s.at.flex_shrink, 0.0);
      });
      for (at, (child, [x, y, wide, tall])) in node.children.iter().zip(spots).enumerate() {
         if y + tall < shown.start || y > shown.end {
            continue;
         }
         let Some(mut drawn) = self.tile_or_line(child, &format!("sunbird-tile-{at}")) else {
            continue;
         };
         if !matches!(child.kind, PageKind::Tile { .. }) {
            gpui::style_div(&mut drawn, |s| s.length(s.at.size[0], gpui::W_FULL));
         }
         let mut spot = gpui::h_row(0.0, false)?;
         gpui::style_div(&mut spot, |s| {
            s.set(s.at.position, POSITION_ABSOLUTE);
            s.length(s.at.inset[3], gpui_px(x + pad));
            s.length(s.at.inset[0], gpui_px(y + pad));
            s.length(s.at.size[0], gpui_px(wide));
            s.length(s.at.size[1], gpui_px(tall));
            s.set(s.at.align_items, ALIGN_CENTER);
         });
         all = gpui::push_div(all, gpui::push_div(spot, drawn));
      }
      let mut inner = gpui::v_stack(0.0)?;
      gpui::style_div(&mut inner, |s| {
         s.length(s.at.size[0], gpui_px(width));
         s.length(s.at.min_size[1], gpui_px(0.0));
         s.set(s.at.overflow_y, OVERFLOW_SCROLL);
      });
      let inner = gpui::push_div(div_with_id(self.msym, inner, &id), all);
      // Less tall than asked where what holds it has less room: the layout
      // decides, and the next frame reads the height off how far it scrolls.
      let mut outer = gpui::v_stack(0.0)?;
      gpui::style_div(&mut outer, |s| {
         s.length(s.at.size[0], gpui_px(width));
         s.length(s.at.max_size[1], gpui_px(most));
         s.length(s.at.min_size[1], gpui_px(0.0));
      });
      super::panes::with_bar(
         (outer, inner),
         &id,
         &node.children,
         if bar {
            height.clamp(line, most.max(line))
         } else {
            0.0
         },
         self.window,
         self.app,
      )
   }

   fn tile_or_line(&self, node: &PageNode, id: &str) -> Option<RawDiv> {
      if matches!(node.kind, PageKind::Tile { .. }) {
         self.tile(node, id)
      } else {
         self.build(node)
      }
   }

   /// A tile, `id` naming it among its neighbors for its hover.
   pub(super) fn tile(&self, node: &PageNode, id: &str) -> Option<RawDiv> {
      let PageKind::Tile {
         label,
         width,
         height,
         active,
         faded,
         corner,
      } = &node.kind
      else {
         return None;
      };
      let unit = self.unit();
      let mut cell = gpui::h_row(6.0 * unit, false)?;
      gpui::style_div(&mut cell, |s| {
         s.length(s.at.size[0], gpui_px(px(*width) * unit));
         s.length(s.at.size[1], gpui_px(px(*height) * unit));
         s.float(s.at.flex_shrink, 0.0);
         s.set(s.at.align_items, ALIGN_CENTER);
         s.set(s.at.justify_content, JUSTIFY_CENTER);
         s.lengths(&s.at.corner_radii, gpui_px(RADIUS * unit));
         if *active {
            s.solid_background(if self.popover == Some(Part::Header) {
               crate::popover::under()
            } else {
               over_dialog(0.14)
            });
         }
         if *faded {
            s.float(s.at.opacity, 0.45);
         }
      });
      #[cfg(x86_desktop)]
      if !active && gpui::supports_hover_style() {
         gpui::hover_style(&mut cell, id, |s| s.solid_background(over_dialog(0.08)));
      }
      for (at, child) in node.children.iter().enumerate() {
         let PageKind::Image {
            url,
            width: wide,
            height: tall,
         } = &child.kind
         else {
            if let Some(drawn) = self.build(child) {
               cell = gpui::push_div(cell, drawn);
            }
            continue;
         };
         // One that fills the tile, up to a gap, has its corners.
         let radius = if wide + CORNER > *width { RADIUS } else { 0.0 };
         let name = format!("{id}-image-{at}");
         if let Some(mut image) = gpui::image_playing(
            url,
            px(*wide) * unit,
            px(*tall) * unit,
            radius * unit,
            &name,
         ) {
            gpui::push_any(&mut cell, &mut image);
         }
      }
      if let Some(mark) = corner.as_ref().and_then(|icon| corner_mark(icon, unit)) {
         cell = gpui::push_div(cell, mark);
      }
      crate::floating_panels::leave_press_to_control(&mut cell);
      let cell = self.pressed(cell, node);
      if label.is_empty() {
         return Some(cell);
      }
      let mut tip = crate::composer::buttons::with_tooltip(cell, &format!("{id}-tip"), label)?;
      let mut wrap = gpui::raw_div()?;
      gpui::push_any(&mut wrap, &mut tip).then_some(wrap)
   }
}

/// `icon` on a dark dot over a tile's lower right corner.
fn corner_mark(icon: &IconSpec, unit: f32) -> Option<RawDiv> {
   let across = px(CORNER) * unit;
   let glyph = match icon {
      IconSpec::Url(url) => super::image_div(url, CORNER - 5, CORNER - 5)?,
      icon => {
         let mut svg = gpui::svg_any(
            crate::icons::path(icon)?,
            gpui_px(px(CORNER - 5) * unit),
            gpui::argb_to_hsla(0xFFFF_FFFF),
         )?;
         let mut wrap = gpui::raw_div()?;
         gpui::push_any(&mut wrap, &mut svg).then_some(wrap)?
      },
   };
   let mut dot = gpui::h_row(0.0, false)?;
   gpui::style_div(&mut dot, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&[s.at.inset[1], s.at.inset[2]], gpui_px(-2.0));
      s.lengths(&s.at.size, gpui_px(across));
      s.lengths(&s.at.corner_radii, gpui_px(across / 2.0));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.solid_background(gpui::argb_to_hsla(0xE600_0000));
   });
   Some(gpui::push_div(dot, glyph))
}

#[cfg(test)]
mod tests {
   use super::place;

   #[test]
   fn tiles_fill_lines_and_a_title_starts_a_new_one() {
      let tile = Some((40.0, 40.0));
      let (spots, tall) = place(
         [None, tile, tile, tile, None, tile].into_iter(),
         100.0,
         4.0,
         32.0,
      );
      let at = spots.iter().map(|s| (s[0], s[1])).collect::<Vec<_>>();
      assert_eq!(at, [
         (0.0, 0.0),
         (0.0, 32.0),
         (44.0, 32.0),
         (0.0, 76.0),
         (0.0, 120.0),
         (0.0, 152.0)
      ]);
      assert!((tall - 192.0).abs() < f32::EPSILON, "{tall}");
   }

   #[test]
   fn pictures_of_two_heights_go_under_the_shorter_column() {
      let (spots, _) = place(
         [(48.0, 60.0), (48.0, 20.0), (48.0, 30.0), (48.0, 10.0)]
            .into_iter()
            .map(Some),
         100.0,
         4.0,
         32.0,
      );
      let at = spots.iter().map(|s| (s[0], s[1])).collect::<Vec<_>>();
      assert_eq!(at, [(0.0, 0.0), (52.0, 0.0), (52.0, 24.0), (52.0, 58.0)]);
   }

   #[test]
   fn a_tile_wider_than_the_box_takes_its_width() {
      let (spots, _) = place([Some((300.0, 10.0))].into_iter(), 100.0, 4.0, 32.0);
      assert_eq!(spots, [[0.0, 0.0, 100.0, 10.0]]);
   }
}

//! Paints a theme into the four mobile color tables.

use std::collections::{
   BTreeMap,
   BTreeSet,
};

use super::{
   Base,
   RAW_ALIASES,
   Rgba,
   SLOTS,
   SlotMap,
   from_rgba,
   to_rgba,
};
use crate::{
   color::{
      Color,
      clamp01,
   },
   spec::{
      LOWEST_BACKGROUND,
      ThemeSpec,
   },
   theme::Theme,
   vendetta::VendettaTheme,
};

/// What a theme reached on one base.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
   /// Slots the theme wrote.
   pub written:   usize,
   /// Names the theme sets that reach no mobile slot, sorted: token names in
   /// snake case, spec-2 raw colors in upper snake case.
   pub unmatched: Vec<String>,
}

/// The four tables to hand Phoenix, in [`Base`] order, and what reached them.
#[derive(Clone, Debug, PartialEq)]
pub struct Painted {
   pub tables:   [Vec<Rgba>; 4],
   pub coverage: [Coverage; 4],
}

/// One table being painted, with the slots written so far.
struct Canvas<'a> {
   table:     &'a mut [Rgba],
   written:   Vec<bool>,
   unmatched: BTreeSet<String>,
}

impl Canvas<'_> {
   fn put(&mut self, at: usize, color: Color) {
      if let Some(slot) = self.table.get_mut(at) {
         *slot = to_rgba(color);
         self.written[at] = true;
      }
   }
}

/// The colors a stylesheet or manifest gives on `base`, keyed by snake case
/// name.
fn spec_colors(spec: &ThemeSpec, base: Base, backdrop: Color) -> BTreeMap<String, Color> {
   let palette = spec.resolve(base.mode());
   // No shader draws on mobile, so translucent surfaces meant to show one
   // would show stale content instead.
   let palette = if spec.has_shader {
      palette.opaque(backdrop)
   } else {
      palette
   };
   palette
      .tokens
      .into_iter()
      .map(|(name, color)| (name.replace('-', "_"), color))
      .collect()
}

/// The semantic colors a spec-2 theme gives on `base`: its first value feeds
/// Dark and Darker, the second Light, the third (else the first) Midnight.
fn vendetta_colors(theme: &VendettaTheme, base: Base) -> BTreeMap<String, Color> {
   theme
      .semantic
      .iter()
      .filter_map(|(name, colors)| {
         let color = match base {
            Base::Dark | Base::Darker => colors[0],
            Base::Light => colors[1],
            Base::Midnight => colors[2].or(colors[0]),
         }?;
         Some((name.clone(), color))
      })
      .collect()
}

/// `color` at `opacity` times its own alpha.
fn faded(color: Color, opacity: f32) -> Color {
   let alpha = (clamp01(f32::from(color.a) / 255.0 * opacity) * 255.0).round();
   // `clamp01` keeps `alpha` finite in `0.0..=255.0`.
   #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
   let alpha = alpha as u8;
   color.with_alpha(alpha)
}

/// The refreshed raw color a legacy one was remapped to, if any.
fn refresh_target(legacy: &str) -> Option<&'static str> {
   RAW_ALIASES
      .binary_search_by_key(&legacy, |(from, _)| from)
      .ok()
      .map(|at| RAW_ALIASES[at].1)
}

impl SlotMap {
   /// Paints `layers` over this build's stock tables, each layer over the one
   /// before (a theme, then quick CSS). No layers gives the stock tables, and
   /// painting the same layers twice gives the same tables.
   #[must_use]
   pub fn paint(&self, layers: &[Theme]) -> Painted {
      let mut tables = self.stock.clone();
      let coverage = Base::ALL.map(|base| {
         let backdrop = from_rgba(
            self
               .slot_of(&LOWEST_BACKGROUND.replace('-', "_"))
               .map_or([0.0, 0.0, 0.0, 1.0], |at| self.stock[base.index()][at]),
         );
         let table = &mut tables[base.index()];
         let mut canvas = Canvas {
            written: vec![false; table.len()],
            table,
            unmatched: BTreeSet::new(),
         };
         for layer in layers {
            match layer {
               Theme::Spec(spec) => {
                  self.paint_names(&spec_colors(spec, base, backdrop), None, base, &mut canvas);
               },
               Theme::Vendetta(theme) => {
                  let colors = vendetta_colors(theme, base);
                  self.paint_names(&colors, Some(theme), base, &mut canvas);
               },
            }
         }
         Coverage {
            written:   canvas.written.iter().filter(|&&w| w).count(),
            unmatched: canvas.unmatched.into_iter().collect(),
         }
      });
      Painted { tables, coverage }
   }

   /// Writes every slot whose own name, tie, or alias `colors` sets, else the
   /// raw color `raw` gives the slot on `base`, and notes the names that
   /// reach none.
   fn paint_names(
      &self,
      colors: &BTreeMap<String, Color>,
      raw: Option<&VendettaTheme>,
      base: Base,
      canvas: &mut Canvas<'_>,
   ) {
      for (at, sources) in &self.plan {
         let color = sources
            .iter()
            .find_map(|name| colors.get(*name).copied())
            .or_else(|| raw.and_then(|theme| self.raw_color(theme, *at, base)));
         if let Some(color) = color {
            canvas.put(*at, color);
         }
      }
      canvas.unmatched.extend(
         colors
            .keys()
            .filter(|name| !self.reaches.contains(name.as_str()))
            .cloned(),
      );
      let raw_reaches = &self.raw_reaches[base.index()];
      canvas.unmatched.extend(
         raw.into_iter()
            .flat_map(|theme| theme.raw.keys())
            .filter(|name| {
               !raw_reaches.contains(name.as_str())
                  && refresh_target(name).is_none_or(|target| !raw_reaches.contains(target))
            })
            .cloned(),
      );
   }

   /// The theme's color for the raw palette entry slot `at` is defined with
   /// on `base`, at the slot's own opacity. A legacy name the web remapped to
   /// that entry stands in when the theme does not set the entry itself;
   /// several legacy names can share one entry, and the first in name order
   /// wins (`PLUM_*`, the darker base's palette, before `PRIMARY_*`).
   fn raw_color(&self, theme: &VendettaTheme, at: usize, base: Base) -> Option<Color> {
      let reference = SLOTS[at].raw[base.index()]?;
      let color = theme.raw.get(reference.name).or_else(|| {
         self
            .refresh_sources
            .get(reference.name)?
            .iter()
            .find_map(|legacy| theme.raw.get(*legacy))
      })?;
      Some(faded(*color, reference.opacity))
   }
}

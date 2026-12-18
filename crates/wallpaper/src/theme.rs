//! Readability integration: keep foreground text legible over a wallpaper.
//!
//! A wallpaper is not a backdrop by itself. Discord's surfaces are repainted as
//! semi-transparent layers over the image, and a dim translucent layer is composed
//! between them so menus, dialogs and settings stay readable. None of this rewrites
//! the user's theme files: the runtime saves the prior theme state and restores it
//! when the wallpaper is disabled.

use crate::config::WallpaperConfig;

/// An 8-bit RGBA color. Used for the dim layer and for composing surface colors in the
/// readability model (the native layer maps these to Phoenix's own color tokens).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rgba {
   /// Red channel, 0..=255.
   pub r: u8,
   /// Green channel, 0..=255.
   pub g: u8,
   /// Blue channel, 0..=255.
   pub b: u8,
   /// Alpha channel, 0..=255 (255 is fully opaque).
   pub a: u8,
}

fn clamp01(v: f32) -> f32 {
   if !v.is_finite() {
      return 0.0;
   }
   v.clamp(0.0, 1.0)
}

/// The dim layer for a given dimming strength: opaque black at strength 1.0, invisible
/// at strength 0.0. This is the layer the runtime paints between the wallpaper and
/// Discord's content so foreground text keeps contrast.
#[must_use]
pub fn dim_layer(dimming: f32) -> Rgba {
   let a = (clamp01(dimming) * 255.0).round() as u8;
   Rgba { r: 0, g: 0, b: 0, a }
}

/// Porter-Duff "over" compositing: `layer` drawn on top of `base`.
#[must_use]
pub fn over(base: Rgba, layer: Rgba) -> Rgba {
   if layer.a == 0 {
      return base;
   }
   if layer.a == 255 {
      return layer;
   }
   let la = layer.a as f32 / 255.0;
   let ba = base.a as f32 / 255.0;
   let out_a = la + ba * (1.0 - la);
   if out_a <= 0.0 {
      return Rgba { r: 0, g: 0, b: 0, a: 0 };
   }
   let r = (layer.r as f32 * la + base.r as f32 * ba * (1.0 - la)) / out_a;
   let g = (layer.g as f32 * la + base.g as f32 * ba * (1.0 - la)) / out_a;
   let b = (layer.b as f32 * la + base.b as f32 * ba * (1.0 - la)) / out_a;
   Rgba {
      r: r.round() as u8,
      g: g.round() as u8,
      b: b.round() as u8,
      a: out_a.round() as u8,
   }
}

/// Compose a semantic surface color over the dim layer for a given dimming strength.
///
/// With no dimming the surface is unchanged; at full dimming it becomes the dim color.
/// The native layer applies the equivalent blend against Phoenix's semantic surfaces.
#[must_use]
pub fn compose_surface(base: Rgba, dimming: f32) -> Rgba {
   over(base, dim_layer(dimming))
}

/// A saved copy of the user's prior theme state, taken before the wallpaper is applied
/// and restored when it is disabled. The runtime owns the actual theme files; this only
/// records the wallpaper config so the prior on/off intent can be reconstructed.
#[derive(Clone, Debug, Default)]
pub struct ThemeSnapshot {
   saved: Option<WallpaperConfig>,
}

impl ThemeSnapshot {
   /// Take a snapshot of the current config so it can be restored later.
   pub fn save(&mut self, config: &WallpaperConfig) {
      self.saved = Some(config.clone());
   }

   /// Return the saved config without consuming it.
   pub fn restore(&self) -> Option<WallpaperConfig> {
      self.saved.clone()
   }

   /// Return the saved config, clearing it so it cannot be restored twice.
   pub fn take(&mut self) -> Option<WallpaperConfig> {
      self.saved.take()
   }

   /// Whether a snapshot is held.
   pub fn is_some(&self) -> bool {
      self.saved.is_some()
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::config::WallpaperConfig;

   #[test]
   fn dim_layer_scales_with_strength() {
      assert_eq!(dim_layer(0.0).a, 0);
      assert_eq!(dim_layer(1.0).a, 255);
      assert_eq!(dim_layer(0.5).a, 128);
      assert_eq!(dim_layer(f32::NAN).a, 0);
   }

   #[test]
   fn over_passthrough() {
      let surface = Rgba { r: 200, g: 200, b: 200, a: 255 };
      assert_eq!(over(surface, dim_layer(0.0)), surface);
      assert_eq!(over(surface, dim_layer(1.0)), Rgba { r: 0, g: 0, b: 0, a: 255 });
   }

   #[test]
   fn compose_surface_diming_darkens() {
      let surface = Rgba { r: 255, g: 255, b: 255, a: 255 };
      let half = compose_surface(surface, 0.5);
      assert!(half.r < 255 && half.r > 0, "expected a dimmed gray, got {half:?}");
      assert_eq!(compose_surface(surface, 0.0), surface);
      assert_eq!(
         compose_surface(surface, 1.0),
         Rgba { r: 0, g: 0, b: 0, a: 255 }
      );
   }

   #[test]
   fn snapshot_saves_and_restores() {
      let mut snapshot = ThemeSnapshot::default();
      assert!(!snapshot.is_some());

      let mut enabled = WallpaperConfig::new();
      enabled.enable("wallpaper.v1.png".into());
      snapshot.save(&enabled);
      assert!(snapshot.is_some());

      let restored = snapshot.restore().unwrap();
      assert_eq!(restored, enabled);

      // take() returns it once and clears the slot.
      assert!(snapshot.take().is_some());
      assert!(!snapshot.is_some());
   }
}

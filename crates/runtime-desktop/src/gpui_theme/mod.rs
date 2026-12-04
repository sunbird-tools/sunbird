//! Theme file helpers, the cross-platform `--radius-scale` Scene hook, and
//! background shaders.
//!
//! Color theming is handled natively through [`crate::mana_theme`] (Discord's
//! `SemanticColors` table). This module keeps the `gpui::Scene` draw hook
//! for scaling corner radii and repairing split quad masks when a theme sets
//! `--radius-scale`. Geometry is restored around `draw` so re-presented scenes
//! never compound-scale. On Windows and Linux the same hook marks the draw a
//! theme's `@shader background` is drawn under ([`background`]); macOS draws
//! it in a layer of its own ([`metal`]).

use std::path::{
   Path,
   PathBuf,
};

use phoenix_hook::image::Image;

#[cfg(any(windows, target_os = "linux"))] mod audio;
pub mod background;
#[cfg(target_os = "linux")] mod blur;
#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
mod clock;
#[cfg(windows)] mod d3d11;
#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
pub mod events;
mod geometry;
#[cfg(target_os = "linux")] pub mod input;
#[cfg(all(arm64_desktop, target_os = "macos"))] mod metal;
#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
mod picture;
mod radius;
#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
mod shader;
#[cfg(target_os = "linux")] mod vulkan;
#[cfg(windows)] mod window;

#[cfg(target_os = "linux")]
pub use vulkan::register as register_vulkan_layer;

/// Installs the cross-platform `--radius-scale` Scene hook during `prepare()`,
/// and on Windows and Linux locates what background shaders draw with.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let hooked = radius::install(image, ix);
   // Each background draw is armed from the renderer draw hook.
   #[cfg(any(windows, target_os = "linux"))]
   if hooked {
      background::install(ix);
   } else {
      background::imp::cannot_draw("Sunbird can't hook how this Discord build draws its window.");
   }
   #[cfg(not(any(windows, target_os = "linux")))]
   let _ = hooked;
}

#[must_use]
pub fn is_supported() -> bool {
   crate::mana_theme::is_supported()
}

/// Applies `.theme.css` text live. Returns whether it themes anything.
pub fn set_css(css: &str) -> bool {
   crate::mana_theme::set_css(css)
}

pub fn clear() {
   crate::mana_theme::forget_saved();
   crate::mana_theme::restore_persisted();
}

/// A `.theme.css` or `.theme.json` file in the themes folder.
pub struct ThemeFile {
   pub file:        String,
   pub name:        String,
   pub description: Option<String>,
   pub author:      Option<String>,
}

/// `*.theme.css` and `*.theme.json` files in `dir`, named by their metadata.
#[must_use]
pub fn list(dir: &Path) -> Vec<ThemeFile> {
   phoenix_themes::list_themes(dir)
      .into_iter()
      .map(|entry| {
         ThemeFile {
            file:        entry.file,
            name:        entry.meta.name,
            description: entry.meta.description,
            author:      entry.meta.author,
         }
      })
      .collect()
}

pub fn open_dir(dir: &Path) {
   let _ = std::fs::create_dir_all(dir);
   let opener = if cfg!(windows) {
      "explorer"
   } else if cfg!(target_os = "macos") {
      "open"
   } else {
      "xdg-open"
   };
   let _ = std::process::Command::new(opener)
      .arg(PathBuf::from(dir))
      .spawn();
}

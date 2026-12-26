//! Who set Discord's theme and fonts, from plugins of either engine, so a
//! plugin stopping takes back only what it set itself, and whether a theme
//! plugin is on for the Themes tab and the saved theme to show.

use std::{
   path::PathBuf,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use crate::{
   gpui_font,
   gpui_theme,
   mana_theme,
};

#[derive(Clone, PartialEq, Eq)]
pub enum Owner {
   Js(String),
   /// The id of the look a wasm plugin holds.
   Wasm(u64),
   /// The Themes tab in Sunbird's settings, which no plugin stopping undoes.
   Settings,
}

struct Theme {
   owner: Owner,
   /// The themes folder file, `None` for CSS a plugin passed.
   file:  Option<String>,
}

static THEME: Mutex<Option<Theme>> = Mutex::new(None);
static FONTS: Mutex<Option<Owner>> = Mutex::new(None);
/// Whether it is known if a theme plugin is on, which it is not until every
/// plugin is loaded.
static FOLLOWED: AtomicBool = AtomicBool::new(false);

pub fn themes_dir() -> PathBuf {
   phoenix_runtime::state().map_or_else(
      || PathBuf::from("themes"),
      |state| state.plugins_dir().with_file_name("themes"),
   )
}

/// Applies `file` from the themes folder and saves it for the next start.
pub fn apply_file(owner: Owner, file: &str) -> Result<(), String> {
   if !mana_theme::is_supported() {
      return Err("themes are not supported on this build".to_owned());
   }
   mana_theme::apply_file(file)?;
   *THEME.lock().unwrap_or_else(PoisonError::into_inner) = Some(Theme {
      owner,
      file: Some(file.to_owned()),
   });
   Ok(())
}

/// Shows `css` until something replaces it. Returns whether it themes anything.
///
/// A plugin sets its CSS again whenever Discord starts. A saved theme was
/// turned on after it, so one `launching` leaves that theme showing.
pub fn set_css(owner: Owner, css: &str, launching: bool) -> bool {
   let mut theme = THEME.lock().unwrap_or_else(PoisonError::into_inner);
   if !launching {
      mana_theme::forget_saved();
   } else if FOLLOWED.load(Ordering::Acquire) && themes_shown() && mana_theme::shows_file() {
      return mana_theme::is_theme(css);
   }
   *theme = Some(Theme { owner, file: None });
   let themed = gpui_theme::set_css(css);
   // Held until it shows, or the saved theme could come back in between.
   drop(theme);
   themed
}

pub fn clear_theme() {
   *THEME.lock().unwrap_or_else(PoisonError::into_inner) = None;
   gpui_theme::clear();
}

/// The file showing, whether a plugin applied it or Discord started with it.
pub fn active_file() -> Option<String> {
   THEME
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map_or_else(mana_theme::active_file, |theme| theme.file.clone())
}

pub fn owns_file(owner: &Owner) -> bool {
   THEME
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .is_some_and(|theme| &theme.owner == owner && theme.file.is_some())
}

pub fn set_fonts(owner: Owner, main: &str, mono: &str) {
   gpui_font::set(main, mono);
   *FONTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(owner);
}

pub fn clear_fonts() {
   *FONTS.lock().unwrap_or_else(PoisonError::into_inner) = None;
   gpui_font::clear();
}

/// Brings back Discord's theme and fonts where `owner` set them last.
pub fn release(owner: &Owner) {
   let mut theme = THEME.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(was) = theme.take_if(|theme| &theme.owner == owner) {
      // CSS was never the saved theme, which it only covered.
      if let Some(file) = &was.file {
         mana_theme::forget_file(file);
      }
      restore_saved(&theme);
   }
   drop(theme);
   let fonts = FONTS.lock().unwrap_or_else(PoisonError::into_inner).as_ref() == Some(owner);
   if fonts {
      clear_fonts();
   }
}

/// The plugins that show themes. `appearance` is in every plugin's world, so
/// imports can't single them out: font-changer imports it for fonts, and
/// shader-background imports none of it and reads `themes.json` itself.
const THEME_PLUGINS: [&str; 2] = ["desktop-themes", "shader-background"];

/// Whether the Themes tab shows, which it does while a theme plugin is on.
pub fn themes_shown() -> bool {
   mana_theme::saved_shown()
}

fn any_theme_plugin<'a>(plugins: impl IntoIterator<Item = (&'a str, bool)>) -> bool {
   plugins
      .into_iter()
      .any(|(name, on)| on && THEME_PLUGINS.contains(&name))
}

/// Whether the saved theme is what shows, rather than a plugin's own look,
/// which stays until that plugin drops it.
const fn saved_showing(theme: Option<&Owner>) -> bool {
   !matches!(theme, Some(Owner::Js(_) | Owner::Wasm(_)))
}

/// Shows or hides the Themes tab and the theme `themes.json` keeps by whether
/// a theme plugin is on, so a theme never stays with no switch to take it
/// off. Runs at start and whenever a plugin is switched, installed or removed.
pub fn follow_theme_plugins() {
   let themed = any_theme_plugin(
      phoenix_runtime::plugins()
         .iter()
         .map(|plugin| (plugin.name.as_str(), plugin.state.is_on())),
   );
   follow(themed);
}

fn follow(themed: bool) {
   let mut theme = THEME.lock().unwrap_or_else(PoisonError::into_inner);
   let changed = mana_theme::show_saved(themed);
   // CSS a plugin set while the others still loaded. Only the thread that
   // starts Sunbird gets here, which can wait on the theme's file.
   if !FOLLOWED.swap(true, Ordering::AcqRel)
      && themed
      && theme.as_ref().is_some_and(|theme| theme.file.is_none())
      && mana_theme::cover_css()
   {
      *theme = None;
   }
   if !changed {
      return;
   }
   log::info!(
      "themes: {}",
      if themed {
         "a theme plugin is on"
      } else {
         "no theme plugin is on"
      }
   );
   if saved_showing(theme.as_ref().map(|theme| &theme.owner)) {
      // The tab's theme is the saved one, which `active_file` reads instead.
      *theme = None;
      restore_saved(&theme);
   }
   drop(theme);
   crate::settings::refresh();
}

/// Shows the saved theme, or Discord's own look without one. Takes the locked
/// [`THEME`], so no look set meanwhile is covered by it.
fn restore_saved(_theme: &MutexGuard<'_, Option<Theme>>) {
   if !themes_shown() || mana_theme::active_file().is_none() {
      mana_theme::restore_persisted();
      return;
   }
   // Reads the theme's file, which the caller's thread (often Discord's UI
   // thread) shouldn't wait on.
   std::thread::spawn(|| {
      let theme = THEME.lock().unwrap_or_else(PoisonError::into_inner);
      // A look set since then stays, and one set now waits for this to show.
      if theme.is_none() {
         mana_theme::restore_persisted();
      }
      drop(theme);
   });
}

#[cfg(test)]
mod tests {
   use std::sync::{
      PoisonError,
      atomic::Ordering,
   };

   use super::{
      FOLLOWED,
      Owner,
      THEME,
      active_file,
      any_theme_plugin,
      follow,
      release,
      saved_showing,
      set_css,
   };
   use crate::mana_theme::{
      self,
      tests::{
         TEST_LOCK,
         reset_for_test,
         shown,
      },
   };

   #[test]
   fn only_an_enabled_theme_plugin_shows_themes() {
      assert!(!any_theme_plugin([]));
      assert!(!any_theme_plugin([
         ("desktop-themes", false),
         ("shader-background", false),
         ("font-changer", true),
      ]));
      assert!(any_theme_plugin([
         ("desktop-themes", true),
         ("shader-background", false)
      ]));
      assert!(any_theme_plugin([
         ("font-changer", false),
         ("shader-background", true)
      ]));
   }

   #[test]
   fn a_plugin_look_stays_over_the_saved_theme() {
      assert!(saved_showing(None));
      assert!(saved_showing(Some(&Owner::Settings)));
      assert!(!saved_showing(Some(&Owner::Wasm(3))));
      assert!(!saved_showing(Some(&Owner::Js("theme".to_owned()))));
   }

   const TOKEN: &str = "background-base-low";

   /// Runs `test` as Discord starts with `saved.theme.css` turned on, holding
   /// `css`, or gone without any.
   fn launch(css: Option<&str>, test: impl FnOnce()) {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      let reset = || {
         *THEME.lock().unwrap_or_else(PoisonError::into_inner) = None;
         FOLLOWED.store(false, Ordering::Release);
         reset_for_test();
      };
      reset();
      let home = std::env::temp_dir().join(format!("sunbird-launch-test-{}", std::process::id()));
      let _ = std::fs::remove_dir_all(&home);
      std::fs::create_dir_all(home.join("themes")).unwrap();
      if let Some(css) = css {
         std::fs::write(home.join("themes/saved.theme.css"), css).unwrap();
      }
      std::fs::write(home.join("themes.json"), r#"{"active":"saved.theme.css"}"#).unwrap();
      mana_theme::load_persisted(&home);
      test();
      reset();
      let _ = std::fs::remove_dir_all(&home);
   }

   fn tint(plugin: u64, launching: bool) {
      let css = format!(":root {{ --{TOKEN}: #0405{plugin:02}; }}");
      assert!(set_css(Owner::Wasm(plugin), &css, launching));
   }

   #[test]
   fn a_look_set_while_discord_starts_leaves_the_saved_theme() {
      launch(Some(":root { --background-base-low: #010203; }"), || {
         let saved = shown(TOKEN);
         assert!(saved.is_some());

         // Before the last plugin is loaded, then after.
         tint(1, true);
         assert_ne!(shown(TOKEN), saved);
         follow(true);
         assert_eq!(shown(TOKEN), saved);
         tint(2, true);
         assert_eq!(shown(TOKEN), saved);
         assert_eq!(active_file().as_deref(), Some("saved.theme.css"));

         // A color the user picks later replaces the theme.
         tint(1, false);
         assert_ne!(shown(TOKEN), saved);
         assert_eq!(mana_theme::active_file(), None);
      });
   }

   #[test]
   fn a_plugin_turned_off_leaves_the_saved_theme_it_covered() {
      launch(Some(":root { --background-base-low: #010203; }"), || {
         tint(1, true);
         // No theme plugin is on, so the saved theme stays off.
         follow(false);
         assert!(shown(TOKEN).is_some());
         release(&Owner::Wasm(1));
         assert_eq!(shown(TOKEN), None);
         assert_eq!(
            mana_theme::active_file().as_deref(),
            Some("saved.theme.css")
         );
      });
   }

   #[test]
   fn a_look_stays_when_the_saved_theme_is_gone() {
      launch(None, || {
         tint(1, true);
         let first = shown(TOKEN);
         assert!(first.is_some());
         follow(true);
         assert_eq!(shown(TOKEN), first);
         tint(2, true);
         assert!(shown(TOKEN).is_some());
         assert_ne!(shown(TOKEN), first);
      });
   }
}

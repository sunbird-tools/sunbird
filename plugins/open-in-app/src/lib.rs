//! Opens links in the app they belong to, like Vencord's `OpenInApp`. A link
//! whose app isn't installed opens in the browser as before.

use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::Tweak;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "spotify",
      title = "Spotify",
      description = "Open Spotify links in the Spotify app",
      default = true
   )]
   spotify:     bool,
   #[setting(
      key = "steam",
      title = "Steam",
      description = "Open Steam links in the Steam app",
      default = true
   )]
   steam:       bool,
   #[setting(
      key = "epic",
      title = "Epic Games",
      description = "Open Epic Games Store links in the Epic Games Launcher",
      default = true
   )]
   epic:        bool,
   #[setting(
      key = "tidal",
      title = "Tidal",
      description = "Open Tidal links in the Tidal app",
      default = true
   )]
   tidal:       bool,
   #[setting(
      key = "itunes",
      title = "Apple Music",
      description = "Open Apple Music links in the iTunes or Apple Music app",
      default = true
   )]
   apple_music: bool,
}

thread_local! {
   static HELD: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
}

fn apply(options: &Options) {
   let held = [
      (options.spotify, Tweak::LinksInSpotify),
      (options.steam, Tweak::LinksInSteam),
      (options.epic, Tweak::LinksInEpic),
      (options.tidal, Tweak::LinksInTidal),
      (options.apple_music, Tweak::LinksInAppleMusic),
   ]
   .into_iter()
   .filter_map(|(on, tweak)| {
      let taken = on.then(|| take(tweak.name()))?;
      taken
         .inspect_err(|err| {
            write(
               Level::Warn,
               &format!("{} is not on here: {}", tweak.name(), err.name()),
            );
         })
         .ok()
   })
   .collect();
   HELD.set(held);
}

struct OpenInApp;

#[sunbird_sdk::plugin(
   platform: "windows",
   settings: Options,
   grants: [],
   description: "Opens Spotify, Steam, Epic Games, Tidal and Apple Music links in their apps \
                 instead of your browser (Windows)",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for OpenInApp {
   async fn init() -> Result<(), String> {
      apply(&Options::load());
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      apply(&options);
   }
}

//! Sets the volume of Spotify's players in chat, a port of FixSpotifyEmbeds
//! for Vencord.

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

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "volume",
      title = "Volume",
      description = "How loud Spotify players in chat are, in percent. Above 10 is very loud. \
                     A player that is already open changes too",
      default = 10.0,
      min = 0.0,
      max = 100.0,
      step = 1.0
   )]
   volume: f64,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

fn apply(volume: f64) {
   let percent = volume.round().clamp(0.0, 100.0) as u8;
   match take(&sunbird_sdk::spotify_embed_volume(percent)) {
      // The new hold goes in before the old one drops.
      Ok(held) => HELD.set(Some(held)),
      Err(err) => write(Level::Warn, &format!("Spotify embeds: {}", err.name())),
   }
}

struct FixSpotifyEmbeds;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [],
   description: "Turns down the Spotify players in chat, which start very loud",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.30.1209",
)]
impl Plugin for FixSpotifyEmbeds {
   async fn init() -> Result<(), String> {
      apply(Options::load().volume);
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      apply(options.volume);
   }
}

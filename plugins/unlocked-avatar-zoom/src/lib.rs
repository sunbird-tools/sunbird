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

/// How far the crop tool zooms into a new avatar or banner.
#[derive(Clone, Copy, Default, PartialEq, Eq, sunbird_sdk::Choice)]
enum Cap {
   #[choice(value = "300", label = "3 times")]
   Three,
   #[default]
   #[choice(value = "400", label = "4 times")]
   Four,
   #[choice(value = "600", label = "6 times")]
   Six,
   #[choice(value = "1000", label = "10 times")]
   Ten,
}

impl Cap {
   const fn percent(self) -> u16 {
      match self {
         Self::Three => 300,
         Self::Four => 400,
         Self::Six => 600,
         Self::Ten => 1000,
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "cap",
      title = "Highest zoom",
      description = "How far the crop tool zooms into a new avatar, in place of 2 times",
      default = Cap::Four
   )]
   cap: Cap,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

fn apply(cap: Cap) {
   match take(&sunbird_sdk::avatar_zoom(cap.percent())) {
      // The new hold goes in before the old one drops, so the range never
      // shrinks back to 2 times in between.
      Ok(held) => HELD.set(Some(held)),
      Err(err) => write(Level::Warn, &format!("avatar zoom: {}", err.name())),
   }
}

struct UnlockedAvatarZoom;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [],
   description: "Lets the avatar crop tool zoom in further than 2 times",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.30.1338",
)]
impl Plugin for UnlockedAvatarZoom {
   async fn init() -> Result<(), String> {
      apply(Options::load().cap);
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      apply(options.cap);
   }
}

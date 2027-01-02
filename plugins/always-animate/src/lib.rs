//! Plays animated avatars, decorations, server icons and banners all the time,
//! like Vencord's AlwaysAnimate. Discord plays them only under the pointer.

use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct AlwaysAnimate;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   grants: [],
   description: "Plays animated avatars, decorations, server icons and banners all the time, not only while you hover them",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.30.1209",
)]
impl Plugin for AlwaysAnimate {
   async fn init() -> Result<(), String> {
      HELD.set(Some(
         take(Tweak::AnimateImages.name()).map_err(|err| err.name().to_owned())?,
      ));
      Ok(())
   }
}

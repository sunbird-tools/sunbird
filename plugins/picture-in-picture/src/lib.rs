//! Keeps videos in chat playing in a floating player, for what Vencord's
//! PictureInPicture has a button for. Discord has a player of its own that
//! does this by itself, which it ships turned off.

use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct PictureInPicture;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   grants: [],
   description: "Keeps a video or sound from chat playing in a small floating player when you scroll past it or switch channels",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for PictureInPicture {
   async fn init() -> Result<(), String> {
      HELD.set(Some(
         take(Tweak::MediaPip.name()).map_err(|err| err.name().to_owned())?,
      ));
      Ok(())
   }
}

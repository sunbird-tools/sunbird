use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct YouTubeAdblock;

#[sunbird_sdk::plugin(
   platform: "android",
   grants: [],
   description: "Filters ads in YouTube embeds. Reopen the player after toggling.",
   version: "0.1.0",
   author: "Velq-crow",
)]
impl Plugin for YouTubeAdblock {
   async fn init() -> Result<(), String> {
      let held = take(Tweak::YouTubeAdblock.name()).map_err(|err| {
         format!(
            "YouTube ad blocking needs the matching Android loader: {}",
            err.name()
         )
      })?;
      HELD.set(Some(held));
      Ok(())
   }
}

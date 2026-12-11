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
#[expect(dead_code, reason = "the host reads this switch itself")]
struct Options {
   #[setting(
      key = "onlySnow",
      title = "Only play Snow Halation",
      description = "Always pick the Snow Halation theme instead of 50/50 with the beat remix",
      default = false,
      tweak = SecretRingtoneSnow
   )]
   only_snow: bool,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct SecretRingTone;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Plays Discord's 1-in-1000 secret call ringtone on every incoming call (Desktop)",
   version: "0.1.0",
   author: "SYNLiquify",
)]
impl Plugin for SecretRingTone {
   async fn init() -> Result<(), String> {
      match take(Tweak::SecretRingtone.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("call ringtone roll stays as shipped here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}

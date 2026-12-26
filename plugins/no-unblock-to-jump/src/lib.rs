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

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct NoUnblockToJump;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   grants: [],
   description: "Jumps to a blocked or ignored person's message without asking you to unblock them first",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for NoUnblockToJump {
   async fn init() -> Result<(), String> {
      match take(Tweak::NoUnblockToJump.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("jump still asks to unblock here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}

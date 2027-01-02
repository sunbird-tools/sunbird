//! Uploads with one click on the message box's + button, like Vencord's
//! BetterUploadButton. Discord opens a menu first.

use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct BetterUploadButton;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   grants: [],
   description: "Opens the file picker with one click on the message box's + button. Right-click it for its menu",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.30.1338",
)]
impl Plugin for BetterUploadButton {
   async fn init() -> Result<(), String> {
      HELD.set(Some(
         take(Tweak::UploadClick.name()).map_err(|err| err.name().to_owned())?,
      ));
      Ok(())
   }
}

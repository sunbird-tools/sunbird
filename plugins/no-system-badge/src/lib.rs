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

struct NoSystemBadge;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [],
   description: "Hides the unread badge on the system tray icon and the taskbar or Dock (Desktop)",
   version: "0.1.0",
   author: "SYNLiquify",
)]
impl Plugin for NoSystemBadge {
   async fn init() -> Result<(), String> {
      match take(Tweak::HideSystemBadge.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("system badge stays shown here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}

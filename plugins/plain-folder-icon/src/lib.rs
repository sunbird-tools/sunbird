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

struct PlainFolderIcon;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [],
   description: "Shows Discord's plain folder icon on collapsed server folders (Desktop)",
   version: "0.1.0",
   author: "SYNLiquify",
)]
impl Plugin for PlainFolderIcon {
   async fn init() -> Result<(), String> {
      match take(Tweak::PlainFolderIcons.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("folder grid stays shown here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}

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

struct BetterFolders;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   grants: [],
   description: "Opens server folders in a column beside the server list (Windows and Linux)",
   version: "0.1.0",
   author: "x6568tank",
)]
impl Plugin for BetterFolders {
   async fn init() -> Result<(), String> {
      match take(Tweak::FolderColumn.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("folders open in the server list here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}

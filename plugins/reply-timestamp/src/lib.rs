//! Shows when the message a reply answers was sent, like Vencord's
//! `ReplyTimestamp`, at the end of the line that shows it. An id tells its
//! time, so this works for one that is deleted or not loaded too.

use std::cell::RefCell;

use sunbird::plugin::{
   host::local_offset,
   stores::drawn_message,
   ui::{
      Decorator,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::Decoration;

thread_local! {
   static LINE: RefCell<Option<Decorator>> = const { RefCell::new(None) };
}

/// When message `id` was sent, in milliseconds since the Unix epoch.
const fn sent(id: u64) -> u64 {
   (id >> 22) + 1_420_070_400_000
}

/// The local day `at` is on.
fn day(at: u64) -> u64 {
   let offset = i64::from(local_offset(at).unwrap_or(0)) * 1000;
   at.saturating_add_signed(offset) / 86_400_000
}

struct ReplyTimestamp;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   grants: [gateway],
   description: "Shows when the message a reply answers was sent",
   version: "1.0.0",
   min_sunbird: "2027.01.02.1652",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for ReplyTimestamp {
   async fn init() -> Result<(), String> {
      LINE.set(Some(decorate(0, Decoration::MessageReply.name(), 0)?));
      Ok(())
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      let at = sent(drawn_message(id)?.reply_to()?);
      let secs = at / 1000;
      let text = if day(at) == day(sent(id)) {
         format!("<t:{secs}:t>")
      } else {
         format!("<t:{secs}:d> <t:{secs}:t>")
      };
      Some(Rendered {
         pieces: vec![Piece {
            text,
            color: None,
            icons: Vec::new(),
         }],
         tint:   None,
      })
   }
}

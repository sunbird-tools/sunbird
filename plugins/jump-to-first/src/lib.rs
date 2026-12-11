use std::cell::RefCell;

use sunbird::plugin::{
   entities::Message,
   http::open_url,
   log::{
      Level,
      write,
   },
   types::Icon,
   ui::{
      Action,
      Choice,
      MessageAction,
      add_message_action,
      toast,
   },
};

// Like Vencord's JumpToFirst: a message's menu opens the link to message 0 of
// its conversation, which Discord resolves to the first message there.

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
}

fn link(message: &Message) -> Option<String> {
   let channel = message.channel()?;
   let place = message.guild().map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
   Some(format!("discord://-/channels/{place}/{channel}/0"))
}

struct JumpToFirst;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [http],
   description: "Adds Jump to First Message to messages (Desktop)",
   version: "1.0.0",
   author: "Ozhx",
)]
impl Plugin for JumpToFirst {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row:         Choice {
            label:  "Jump to First Message".to_owned(),
            icon:   Some(Icon::Mana("ArrowUp".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    vec![],
      })
      .map_err(|err| err.name())?;
      ACTION.set(Some(action));
      Ok(())
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      let Some(url) = link(message) else {
         toast("Unable to identify the conversation");
         return;
      };
      if let Err(err) = open_url(&url) {
         write(Level::Warn, &format!("jump-to-first: {}", err.name()));
         toast("Unable to open the first message");
      }
   }
}

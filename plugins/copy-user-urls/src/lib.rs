//! Port of Vencord's CopyUserURLs by castdrian.
//! https://github.com/Vendicated/Vencord/tree/main/src/plugins/copyUserURLs

use std::cell::RefCell;

use sunbird::plugin::{
   entities::Message,
   log::{
      Level,
      write,
   },
   types::Icon,
   ui::{
      Action,
      Choice,
      MenuAction,
      MenuTarget,
      MessageAction,
      UiError,
      add_menu_action,
      add_message_action,
      copy,
      toast,
   },
};

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   User,
   Message,
}

fn user_url(id: u64) -> String {
   format!("https://discord.com/users/{id}")
}

fn copy_user_url(id: u64) {
   copy(&user_url(id));
   toast("Copied user URL");
}

thread_local! {
   static HELD: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
}

struct CopyUserUrls;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [],
   description: "Adds Copy User URL to user and message menus",
   version: "1.0.0",
   author: "castdrian, Zergiv2",
)]
impl Plugin for CopyUserUrls {
   async fn init() -> Result<(), String> {
      let mut held = Vec::new();

      let message = add_message_action(
         Hook::Message.into(),
         &MessageAction {
            row:         Choice {
               label:  "Copy author URL".to_owned(),
               icon:   Some(Icon::Mana("BrowserLink".to_owned())),
               danger: false,
            },
            priority:    0,
            conditional: true,
            children:    Vec::new(),
         },
      )
      .map_err(|err| err.name())?;
      held.push(message);

      let user_row = MenuAction {
         row:         Choice {
            label:  "Copy User URL".to_owned(),
            icon:   Some(Icon::Mana("BrowserLink".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      };
      match add_menu_action(Hook::User.into(), MenuTarget::User, &user_row) {
         Ok(action) => held.push(action),
         // Phones have no person menu; the message action covers them.
         Err(UiError::NotOnThisPlatform) => {},
         Err(err) => {
            write(
               Level::Warn,
               &format!("copy-user-urls: no user menu: {}", err.name()),
            )
         },
      }

      HELD.set(held);
      Ok(())
   }

   fn action_visible(_tag: Hook, message: &Message) -> bool {
      message.author().and_then(|author| author.id()).is_some()
   }

   async fn message_action(_tag: Hook, _child: Option<u32>, message: &Message) {
      let Some(id) = message.author().and_then(|author| author.id()) else {
         toast("No user");
         return;
      };
      copy_user_url(id);
   }

   async fn menu_action(_tag: Hook, _child: Option<u32>, _target: MenuTarget, id: u64) {
      copy_user_url(id);
   }
}

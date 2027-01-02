use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   appearance::{
      Look,
      LookError,
      import_emoji,
      restart,
      set_emoji,
   },
   settings::{
      Kind,
      Spec,
      define,
   },
   storage,
   ui::toast,
};

thread_local! {
   static CHANGED: Cell<bool> = const { Cell::new(false) };
   static SHOWN: RefCell<Option<(Look, u32)>> = const { RefCell::new(None) };
}

fn button(key: &str, title: &str, description: String) -> Spec {
   Spec {
      key:         key.to_owned(),
      title:       title.to_owned(),
      description: Some(description),
      kind:        Kind::Button(None),
   }
}

fn page(reason: Option<&str>, changed: bool) {
   let count = SHOWN.with_borrow(|shown| shown.as_ref().map(|(_, count)| *count));
   let current = count.map_or_else(
      || "Using Discord's artwork".to_owned(),
      |n| format!("{n} standard emoji found. Other emoji keep Discord's artwork"),
   );
   let description = match reason {
      Some(why) => format!("{why}. {current}"),
      None => {
         format!("{current}. Name pictures by code points, like 1f600.svg or emoji_u1f600.png")
      },
   };
   let mut rows = vec![button("import", "Choose a ZIP", description)];
   if count.is_some() {
      rows.push(button(
         "discord",
         "Use Discord's artwork",
         "Keep the ZIP for later".to_owned(),
      ));
   } else if storage::get("discord").as_deref() == Some("true") {
      rows.push(button(
         "restore",
         "Use the saved ZIP",
         "Switch back without choosing the file again".to_owned(),
      ));
   }
   if changed {
      CHANGED.set(true);
   }
   if CHANGED.get() {
      rows.push(button(
         "restart",
         "Restart Discord",
         "Restart to update emoji already on screen".to_owned(),
      ));
   }
   define(&rows);
}

fn refused(error: LookError) {
   let why = match error {
      LookError::Failed(reason) => reason,
      LookError::NotOnThisPlatform => "Changing emoji is not supported on this platform".to_owned(),
   };
   page(Some(&why), false);
   toast(&why);
}

fn show(changed: bool) {
   match set_emoji() {
      Ok(Some(look)) => {
         SHOWN.set(Some(look));
         let kept = !changed || storage::set("discord", "false").is_ok();
         page(
            (!kept).then_some("The emoji changed, but this choice could not be saved"),
            changed,
         );
      },
      Ok(None) => {
         page(changed.then_some("No saved ZIP found"), false);
      },
      Err(err) => refused(err),
   }
}

struct EmojiStyle;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [],
   description: "Change how standard emoji look",
   version: "0.1.0",
   author: "DarkPhilosophy",
   min_sunbird: "2026.12.29.0304",
   restart: true,
)]
impl Plugin for EmojiStyle {
   async fn init() -> Result<(), String> {
      if storage::get("discord").as_deref() == Some("true") {
         page(None, false);
      } else {
         show(false);
      }
      Ok(())
   }

   async fn setting_pressed(key: String) {
      match key.as_str() {
         "import" => {
            match import_emoji().await {
               Ok(Some(_)) => show(true),
               Ok(None) => {},
               Err(err) => refused(err),
            }
         },
         "discord" => {
            if storage::set("discord", "true").is_err() {
               return refused(LookError::Failed("Could not save your choice".to_owned()));
            }
            SHOWN.set(None);
            page(None, true);
         },
         "restore" => show(true),
         "restart" if restart().is_err() => {
            CHANGED.set(false);
            page(
               Some("Close Discord and start it again through Sunbird"),
               false,
            );
         },
         _ => {},
      }
   }
}

use phoenix_runtime::{
   Decoration,
   MountSlot,
};
use plugin_harness::{
   Api,
   App,
   Message,
   scenario,
};

fn send_secret(app: &App, cover: &str, secret: &str, password: &str) {
   app.button(MountSlot::ComposerActions).press();
   let page = app.page();
   page.type_text(0, cover);
   page.type_text(1, secret);
   page.type_text(2, password);
   page.press(0);
}

scenario!(shows_the_secret_row, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Secret Message");
   assert!(row.shown_on(&Message::new(900)));
});

scenario!(says_when_a_message_holds_no_secret, |app| {
   app.action().press(&Message::new(900));
   assert_eq!(app.toasts(), ["No secret in this message"]);
});

scenario!(opens_the_composer_dialog, |app| {
   app.button(MountSlot::ComposerActions).press();
   let page = app.page();
   assert_eq!(page.title(), "Secret Messages");
   assert_eq!(page.buttons(), ["Send", "Exit"]);
});

scenario!(asks_for_each_missing_part, |app| {
   app.button(MountSlot::ComposerActions).press();
   let page = app.page();
   page.press(0);
   page.type_text(0, "see you");
   page.press(0);
   page.type_text(1, "the blue key");
   page.press(0);
   assert_eq!(app.toasts(), [
      "Write a cover message first",
      "Write a secret message first",
      "Set a password first",
   ]);
});

scenario!(posts_the_locked_message, |app| {
   let dm = app.dm().open();
   send_secret(app, "see you", "the blue key", "pw");
   let requests = app.requests();
   assert_eq!(requests.len(), 1);
   match &requests[0] {
      Api::SendMessage { channel, .. } => assert_eq!(*channel, dm.id()),
      other => panic!("the plugin sent {other:?}"),
   }
});

scenario!(reveals_after_unlocking, |app| {
   let dm = app.dm().open();
   let secret = "the blue key";
   send_secret(app, "see you", secret, "pw");
   let content = match app.requests().first() {
      Some(Api::SendMessage { channel, content }) if *channel == dm.id() => content.clone(),
      _ => panic!("the plugin sent no locked message"),
   };
   app.action().press(&Message::new(901).saying(&content));
   let page = app.page();
   page.type_text(0, "pw");
   page.press(0);
   let drawn = app.decorations(Decoration::MessageContentMarkup, 901);
   assert_eq!(drawn.len(), 1);
   assert!(drawn[0].text().ends_with(secret));
});

scenario!(says_when_the_password_is_wrong, |app| {
   let locked = "\u{2061}".repeat(116);
   app.action().press(&Message::new(901).saying(&locked));
   let page = app.page();
   page.type_text(0, "wrong");
   page.press(0);
   assert_eq!(app.toasts(), ["Wrong password"]);
});

scenario!(asks_for_a_password_before_unlocking, |app| {
   let locked = "\u{2061}".repeat(116);
   app.action().press(&Message::new(901).saying(&locked));
   app.page().press(0);
   assert_eq!(app.toasts(), ["Enter the password"]);
});

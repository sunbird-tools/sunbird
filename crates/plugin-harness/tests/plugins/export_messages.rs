use plugin_harness::{
   Api,
   Message,
   Method,
   scenario,
};

fn first_page() -> Api {
   Api::Other {
      method: Method::Get,
      path: "/channels/1/messages?limit=100".to_owned(),
   }
}

scenario!(registers_the_export_messages_action, |app| {
   let action = app.action();
   assert_eq!(action.label(), "Export Messages");
   assert!(action.shown_on(&Message::new(900).in_channel(1)));
});

scenario!(reports_when_discord_rejects_the_export, |app| {
   app.reply(first_page(), 403);
   app.action().press(&Message::new(900).in_channel(1));

   let toasts = app.toasts();
   assert_eq!(
      toasts.last().map(String::as_str),
      Some("Couldn't export chat: Discord returned HTTP 403")
   );
});
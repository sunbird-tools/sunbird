use plugin_harness::{
   Message,
   scenario,
};

scenario!(opens_message_zero_of_a_dm, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Jump to First Message");
   row.press(&Message::new(900).in_channel(500));
   assert_eq!(app.opened(), ["discord://-/channels/@me/500/0"]);
});

scenario!(opens_message_zero_of_a_server_channel, |app| {
   let server = app.server();
   let message = Message::new(900).in_server(server);
   app.action().press(&message);
   let opened = app.opened();
   assert_eq!(opened.len(), 1);
   assert!(opened[0].starts_with(&format!("discord://-/channels/{}/", server.id())));
   assert!(opened[0].ends_with("/0"));
});

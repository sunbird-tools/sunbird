use plugin_harness::{
   Message,
   scenario,
};

scenario!(shows_copy_author_url_on_messages, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Copy author URL");
   assert!(row.shown_on(&Message::new(900)));
});

scenario!(copies_the_author_url_from_a_message, |app| {
   let user = app.user();
   app.action()
      .press(&Message::new(900).by(user.id()));
   assert_eq!(
      app.copied(),
      [format!("https://discord.com/users/{}", user.id())]
   );
   assert_eq!(app.toasts(), ["Copied user URL"]);
});

scenario!(copies_the_user_url_from_the_person_menu, |app| {
   let rows = app.user_actions();
   // Phones refuse add-menu-action; only desktop gets this row.
   let Some(row) = rows.first() else {
      return;
   };
   assert_eq!(row.label(), "Copy User URL");
   let user = app.user();
   row.press(user);
   assert_eq!(
      app.copied(),
      [format!("https://discord.com/users/{}", user.id())]
   );
   assert_eq!(app.toasts(), ["Copied user URL"]);
});

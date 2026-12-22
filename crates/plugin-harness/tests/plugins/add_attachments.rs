use plugin_harness::{
   Message,
   scenario,
};

scenario!(shows_only_on_my_own_messages, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Add Attachments");
   assert!(row.shown_on(&Message::new(900).by(app.me())));
   assert!(!row.shown_on(&Message::new(901)));
});

scenario!(types_attach_for_the_picker, |app| {
   app.action()
      .press(&Message::new(900).in_channel(500).by(app.me()));
   assert_eq!(app.toasts(), ["Press Enter to pick a file"]);
});

scenario!(asks_for_a_message_first, |app| {
   let _ = app.command_with_file("attach", "file", "cat.png", b"png");
   assert_eq!(app.toasts(), ["Pick a message first with Add Attachments"]);
});

scenario!(says_when_the_upload_fails, |app| {
   app.action()
      .press(&Message::new(900).in_channel(500).by(app.me()));
   let _ = app.command_with_file("attach", "file", "cat.png", b"png");
   let toasts = app.toasts();
   assert_eq!(toasts[..2], ["Press Enter to pick a file", "Uploading..."]);
   assert!(
      toasts
         .last()
         .is_some_and(|toast| toast.starts_with("Couldn't add it: ")),
      "{toasts:?}"
   );
});

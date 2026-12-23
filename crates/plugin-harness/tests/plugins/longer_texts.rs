use phoenix_runtime::MountSlot;
use plugin_harness::{
   Api,
   Draft,
   scenario,
};

fn msg(channel: u64, content: &str) -> Api {
   Api::SendMessage {
      channel,
      content: content.to_owned(),
   }
}

scenario!(leaves_short_messages_alone, |app| {
   let _channel = app.dm().open();
   let sent = app.post(Draft::new("hello world")).expect("sent as-is");

   assert_eq!(sent.content(), "hello world");
   assert!(app.requests().is_empty());
});

scenario!(splits_long_messages_and_sends_consecutively, |app| {
   let channel = app.dm().open();
   app.setting("showToast").switch(true);
   let first = "a".repeat(2000);
   let second = "b".repeat(500);
   app.reply(msg(channel.id(), &first), 200);
   app.reply(msg(channel.id(), &second), 200);

   let text = format!("{first}{second}");
   assert!(app.post(Draft::new(&text)).is_none());
   app.wait_until("sends both parts and shows toast", |app| {
      app.requests().len() == 2 && !app.toasts().is_empty()
   });

   assert_eq!(
      app.requests(),
      [msg(channel.id(), &first), msg(channel.id(), &second)]
   );
   assert_eq!(app.toasts(), ["Sent 2 parts"]);
});

scenario!(retries_after_a_rate_limit_and_stops_after_max_retries, |app| {
   let channel = app.dm().open();
   app.setting("maxLength").number(50.0);
   let first = "a".repeat(50);
   let second = "b".repeat(10);
   app.reply(msg(channel.id(), &first), 429);
   app.reply(msg(channel.id(), &second), 200);

   let text = format!("{first}{second}");
   assert!(app.post(Draft::new(&text)).is_none());
   // Missing retry_after uses exponential backoff: 1s, 2s, 4s (3 retries).
   app.wait_until("stops after max rate-limit retries", |app| {
      app.requests().len() == 4 && app.toasts().len() == 3
   });

   assert_eq!(
      app.requests(),
      [
         msg(channel.id(), &first),
         msg(channel.id(), &first),
         msg(channel.id(), &first),
         msg(channel.id(), &first),
      ]
   );
   assert_eq!(
      app.toasts(),
      [
         "Rate limited, waiting 2s (part 1/2)",
         "Rate limited, waiting 4s (part 1/2)",
         "Stopped at part 1 of 2: HTTP 429 (unsent text restored)",
      ]
   );
   assert_eq!(app.composed(), [format!("{first}\n{second}")]);
});

scenario!(refuses_messages_exceeding_max_parts, |app| {
   let _channel = app.dm().open();
   app.setting("maxLength").number(50.0);
   app.setting("maxParts").number(2.0);
   let text = "x".repeat(150);

   let kept = app.post(Draft::new(&text)).expect("kept so draft is not lost");
   assert_eq!(kept.content(), text);
   assert!(app.requests().is_empty());
   assert_eq!(
      app.toasts(),
      ["Message needs 3 parts (max is 2). Nothing sent."]
   );
});

scenario!(composer_button_splits_and_sends_what_is_typed, |app| {
   let channel = app.dm().open();
   let first = "a".repeat(2000);
   let second = "b".repeat(20);
   app.reply(msg(channel.id(), &first), 200);
   app.reply(msg(channel.id(), &second), 200);

   app.type_message(&format!("{first}{second}"));
   app.wait_until("composer button mounts", |app| {
      app.has_button(MountSlot::ComposerActions)
   });
   app.button(MountSlot::ComposerActions).press();
   app.wait_until("sends both parts from composer button", |app| {
      app.requests().len() == 2
   });

   assert_eq!(
      app.requests(),
      [msg(channel.id(), &first), msg(channel.id(), &second)]
   );

   // Pressing again with the unchanged draft must not resend it.
   app.button(MountSlot::ComposerActions).press();
   app.wait_until("warns on duplicate button send", |app| {
      app.toasts()
         .iter()
         .any(|t| t.contains("Already sent this draft"))
   });
   assert_eq!(app.requests().len(), 2);
});

scenario!(preview_does_not_send_split_parts, |app| {
   let _channel = app.dm().open();
   let text = "x".repeat(2500);

   assert_eq!(app.rehearse(&text).as_deref(), Some(text.as_str()));
   assert!(app.requests().is_empty());
});

scenario!(stops_at_non_retryable_error, |app| {
   let channel = app.dm().open();
   app.setting("maxLength").number(50.0);
   let first = "a".repeat(50);
   let second = "b".repeat(10);
   app.reply(msg(channel.id(), &first), 403);

   assert!(app.post(Draft::new(&format!("{first}{second}"))).is_none());
   // On mobile, app.post returns None from on_send without waiting for deferred work.
   app.wait_until("stops after 403", |app| !app.toasts().is_empty());

   assert_eq!(app.requests(), [msg(channel.id(), &first)]);
   assert_eq!(
      app.toasts(),
      ["Stopped at part 1 of 2: HTTP 403 (unsent text restored)"]
   );
   assert_eq!(app.composed(), [format!("{first}\n{second}")]);
});

scenario!(restores_only_unsent_part_after_partial_failure, |app| {
   let channel = app.dm().open();
   app.setting("maxLength").number(50.0);
   let first = "a".repeat(50);
   let second = "b".repeat(10);
   app.reply(msg(channel.id(), &first), 200);
   app.reply(msg(channel.id(), &second), 403);

   assert!(app.post(Draft::new(&format!("{first}{second}"))).is_none());
   app.wait_until("stops after part 2 fails", |app| !app.toasts().is_empty());

   assert_eq!(
      app.requests(),
      [msg(channel.id(), &first), msg(channel.id(), &second)]
   );
   assert_eq!(
      app.toasts(),
      ["Stopped at part 2 of 2: HTTP 403 (unsent text restored)"]
   );
   assert_eq!(app.composed(), [second]);
});

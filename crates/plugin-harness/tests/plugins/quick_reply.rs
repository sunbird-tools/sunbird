use plugin_harness::{
   App,
   Event,
   Keys,
   Message,
   scenario,
};

fn arrive(app: &App, message: &Message) {
   let _ = app.receive(Event::MessageCreate, message);
}

scenario!(walks_the_chat_with_the_arrows, |app| {
   let channel = app.dm().open().id();
   app.cache_message(&Message::new(900).in_channel(channel));
   arrive(app, &Message::new(901).in_channel(channel));
   arrive(app, &Message::new(999).in_channel(channel + 1));

   for key in ["up", "up", "up", "down", "down"] {
      app.press_in_app(&Keys::new(key).ctrl());
   }

   assert_eq!(app.gestures(), ["901 Reply", "900 Reply", "901 Reply"]);
});

scenario!(shift_edits_only_my_messages, |app| {
   let channel = app.dm().open().id();
   arrive(app, &Message::new(900).in_channel(channel).by(app.me()));
   arrive(app, &Message::new(901).in_channel(channel));
   arrive(app, &Message::new(902).in_channel(channel).by(app.me()));

   for key in ["up", "up", "down"] {
      app.press_in_app(&Keys::new(key).ctrl().shift());
   }

   assert_eq!(app.gestures(), ["902 Edit", "900 Edit", "902 Edit"]);
});

scenario!(sending_starts_over_from_the_newest, |app| {
   let channel = app.dm().open().id();
   for id in [900, 901] {
      arrive(app, &Message::new(id).in_channel(channel));
   }
   let up = Keys::new("up").ctrl();
   app.press_in_app(&up);
   app.press_in_app(&up);
   arrive(app, &Message::new(902).in_channel(channel).by(app.me()));
   app.press_in_app(&up);

   assert_eq!(app.gestures(), ["901 Reply", "900 Reply", "902 Reply"]);
});

scenario!(saving_an_edit_starts_over_from_the_newest, |app| {
   let channel = app.dm().open().id();
   let mine = |id| Message::new(id).in_channel(channel).by(app.me());
   arrive(app, &mine(900));
   arrive(app, &mine(901));
   let up = Keys::new("up").ctrl().shift();
   app.press_in_app(&up);
   app.press_in_app(&up);
   let _ = app.receive(
      Event::MessageUpdate,
      &mine(900).edited("2026-12-26T12:00:00+00:00"),
   );
   app.press_in_app(&up);

   assert_eq!(app.gestures(), ["901 Edit", "900 Edit", "901 Edit"]);
});

scenario!(skips_deleted_messages, |app| {
   let channel = app.dm().open().id();
   let last = Message::new(902).in_channel(channel);
   for id in [900, 901] {
      arrive(app, &Message::new(id).in_channel(channel));
   }
   arrive(app, &last);
   let _ = app.receive(Event::MessageDelete, &last);
   app.gateway_json(
      Event::MessageDeleteBulk,
      &format!(r#"{{"ids":["901"],"channel_id":"{channel}"}}"#),
   );

   app.press_in_app(&Keys::new("up").ctrl());

   assert_eq!(app.gestures(), ["900 Reply"]);
});

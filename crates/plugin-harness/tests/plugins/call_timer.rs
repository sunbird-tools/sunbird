use plugin_harness::{
   App,
   Change,
   Event,
   scenario,
};

/// Discord's two answers to joining a private call.
fn join(app: &App) {
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });
   voice_server(app, 500);
}

fn voice_server(app: &App, channel: u64) {
   app.gateway_json(
      Event::VoiceServerUpdate,
      &format!(r#"{{"token":"t","guild_id":null,"channel_id":"{channel}","endpoint":null}}"#),
   );
}

scenario!(times_a_call_from_when_i_join, |app| {
   app.change(Change::SignedIn);
   join(app);

   assert_eq!(app.panel(), None);
   let timer = app.voice_status().expect("the timer is drawn");
   // A slow run can read it a tick late.
   assert!(timer.starts_with("00:0"), "{timer}");
});

scenario!(clears_the_timer_when_i_leave, |app| {
   app.change(Change::SignedIn);
   join(app);
   app.change(Change::Voice {
      user:    app.me(),
      channel: None,
   });

   assert_eq!(app.voice_status(), None);
});

scenario!(ignores_someone_else_joining, |app| {
   let other = app.user();

   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    other.id(),
      channel: Some(500),
   });

   assert_eq!(app.voice_status(), None);
});

scenario!(keeps_timing_after_another_account_sends_ready, |app| {
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::Ready,
      r#"{"user":{"id":"42"},"session_id":"other-account"}"#,
   );
   join(app);

   let timer = app.voice_status().expect("the timer is drawn");
   assert!(timer.starts_with("00:0"), "{timer}");

   app.gateway_json(
      Event::VoiceStateUpdate,
      &format!(
         r#"{{"user_id":"{}","channel_id":"500","session_id":"other-device"}}"#,
         app.me()
      ),
   );
   assert_eq!(app.voice_status(), None);
});

scenario!(times_no_call_that_ran_before_it_was_on, |app| {
   app.change(Change::SignedIn);
   join(app);
   app.restart();

   // Neither a READY nor another place's voice server says that this call
   // began now.
   app.change(Change::SignedIn);
   app.change(Change::VoiceMuted {
      user:    app.me(),
      channel: 500,
   });
   assert_eq!(app.voice_status(), None);
   voice_server(app, 7);
   assert_eq!(app.voice_status(), None);

   // The next channel is a new call.
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(501),
   });
   let timer = app.voice_status().expect("the timer is drawn");
   assert!(timer.starts_with("00:0"), "{timer}");
});

scenario!(times_a_call_joined_after_it_was_turned_on, |app| {
   app.change(Change::SignedIn);
   app.restart();

   join(app);
   let timer = app.voice_status().expect("the timer is drawn");
   assert!(timer.starts_with("00:0"), "{timer}");
});

scenario!(times_a_call_whose_voice_server_came_first, |app| {
   app.change(Change::SignedIn);
   app.restart();

   voice_server(app, 500);
   // Another account's call.
   voice_server(app, 7);
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });
   let timer = app.voice_status().expect("the timer is drawn");
   assert!(timer.starts_with("00:0"), "{timer}");
});

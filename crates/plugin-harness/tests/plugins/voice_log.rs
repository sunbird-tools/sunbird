use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Change,
   Event,
   scenario,
};

fn voice(app: &App, user: u64, channel: Option<u64>) {
   app.change(Change::Voice { user, channel });
}

fn lines(app: &App) -> Vec<String> {
   // the first text is the hint and each line starts with an 8 character time
   app.page().texts()[1..]
      .iter()
      .map(|line| line[8..].trim().to_owned())
      .collect()
}

scenario!(has_a_button_only_during_a_call, |app| {
   app.change(Change::SignedIn);
   assert!(!app.has_button(MountSlot::AccountActions));

   voice(app, app.me(), Some(500));
   assert_eq!(app.button(MountSlot::AccountActions).label(), "Voice log");

   voice(app, app.me(), None);
   assert!(!app.has_button(MountSlot::AccountActions));
});

scenario!(logs_joins_and_leaves_newest_first, |app| {
   let other = app.user();
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   voice(app, other.id(), Some(500));
   app.button(MountSlot::AccountActions).press();
   let name = other.username();
   assert_eq!(lines(app), [format!("{name} joined")]);

   voice(app, other.id(), Some(501));
   assert_eq!(lines(app), [
      format!("{name} left"),
      format!("{name} joined")
   ]);
});

scenario!(skips_mutes_and_other_channels, |app| {
   let other = app.user();
   app.change(Change::SignedIn);
   voice(app, other.id(), Some(500));
   voice(app, app.me(), Some(500));
   app.change(Change::VoiceMuted {
      user:    other.id(),
      channel: 500,
   });
   voice(app, app.user().id(), Some(501));

   app.button(MountSlot::AccountActions).press();
   assert!(lines(app).is_empty());
});

scenario!(uses_the_server_nickname, |app| {
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   app.gateway_json(
      Event::VoiceStateUpdate,
      r#"{"user_id":"42","channel_id":"500","guild_id":"7","member":{"nick":"Nick","user":{"username":"plain"}}}"#,
   );

   app.button(MountSlot::AccountActions).press();
   assert_eq!(lines(app), ["Nick joined"]);
});

scenario!(hides_a_call_on_another_device, |app| {
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::VoiceStateUpdate,
      &format!(
         r#"{{"user_id":"{}","channel_id":"500","session_id":"other-device"}}"#,
         app.me()
      ),
   );
   assert!(!app.has_button(MountSlot::AccountActions));

   voice(app, app.me(), Some(500));
   assert!(app.has_button(MountSlot::AccountActions));
});

scenario!(stays_when_another_device_leaves, |app| {
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   app.gateway_json(
      Event::VoiceStateUpdate,
      &format!(
         r#"{{"user_id":"{}","channel_id":null,"session_id":"other-device"}}"#,
         app.me()
      ),
   );
   assert!(app.has_button(MountSlot::AccountActions));
});

scenario!(logs_batched_changes, |app| {
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   app.gateway_json(
      Event::VoiceStateUpdateBatch,
      r#"{"guild_id":"7","voice_states":[
         {"user_id":"42","channel_id":"500","member":{"nick":"One"}},
         {"user_id":"43","channel_id":"500","member":{"nick":"Two"}}
      ]}"#,
   );

   app.button(MountSlot::AccountActions).press();
   assert_eq!(lines(app), ["Two joined", "One joined"]);
});

scenario!(logs_passive_updates_of_the_same_server, |app| {
   let other = app.user();
   let (id, name) = (other.id(), other.username());
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   app.gateway_json(
      Event::PassiveUpdateV2,
      &format!(
         r#"{{"guild_id":"7","updated_voice_states":[{{"user_id":"{id}","channel_id":"500"}}]}}"#
      ),
   );
   app.button(MountSlot::AccountActions).press();
   let removed_from = |guild| {
      app.gateway_json(
         Event::PassiveUpdateV2,
         &format!(r#"{{"guild_id":"{guild}","removed_voice_states":["{id}"]}}"#),
      );
   };
   removed_from(8);
   assert_eq!(lines(app), [format!("{name} joined")]);

   removed_from(7);
   assert_eq!(lines(app), [
      format!("{name} left"),
      format!("{name} joined")
   ]);
});

scenario!(knows_who_was_in_a_server_call_already, |app| {
   let other = app.user();
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::GuildCreate,
      &format!(
         r#"{{"id":"7","voice_states":[{{"user_id":"{}","channel_id":"500"}}]}}"#,
         other.id()
      ),
   );
   voice(app, app.me(), Some(500));
   app.button(MountSlot::AccountActions).press();
   assert!(lines(app).is_empty());

   voice(app, other.id(), None);
   assert_eq!(lines(app), [format!("{} left", other.username())]);
});

scenario!(knows_who_was_in_a_dm_call_already, |app| {
   let other = app.user();
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::CallCreate,
      &format!(
         r#"{{"channel_id":"500","voice_states":[{{"user_id":"{}","channel_id":"500"}}]}}"#,
         other.id()
      ),
   );
   voice(app, app.me(), Some(500));
   voice(app, other.id(), None);

   app.button(MountSlot::AccountActions).press();
   assert_eq!(lines(app), [format!("{} left", other.username())]);
});

scenario!(forgets_who_left_during_a_reconnect, |app| {
   let other = app.user();
   let in_server = |user| {
      Change::Streaming {
         user,
         server: Some(7),
         channel: 500,
      }
   };
   app.change(Change::SignedIn);
   app.change(in_server(app.me()));
   app.change(in_server(other.id()));
   app.change(Change::Presences);
   assert!(!app.has_button(MountSlot::AccountActions));

   app.change(in_server(app.me()));
   app.change(in_server(other.id()));
   app.button(MountSlot::AccountActions).press();
   let joined = format!("{} joined", other.username());
   assert_eq!(lines(app), [joined.clone(), joined]);
});

scenario!(closes_the_page_when_the_call_changes, |app| {
   app.change(Change::SignedIn);
   for next in [Some(501), None] {
      voice(app, app.me(), Some(500));
      app.button(MountSlot::AccountActions).press();
      assert!(app.has_page());
      voice(app, app.me(), next);
      assert!(!app.has_page());
   }
});

scenario!(ends_with_the_server_or_dm_call, |app| {
   app.change(Change::SignedIn);
   app.change(Change::Streaming {
      user:    app.me(),
      server:  Some(7),
      channel: 500,
   });
   app.gateway_json(Event::GuildDelete, r#"{"id":"7","unavailable":true}"#);
   assert!(app.has_button(MountSlot::AccountActions));
   app.gateway_json(Event::GuildDelete, r#"{"id":"7"}"#);
   assert!(!app.has_button(MountSlot::AccountActions));

   voice(app, app.me(), Some(600));
   app.gateway_json(Event::CallDelete, r#"{"channel_id":"600"}"#);
   assert!(!app.has_button(MountSlot::AccountActions));
});

scenario!(keeps_the_call_with_a_second_account, |app| {
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::Ready,
      &format!(
         r#"{{"user":{{"id":"{}"}},"session_id":"second"}}"#,
         app.me() + 1
      ),
   );
   app.change(Change::Streaming {
      user:    app.me(),
      server:  Some(7),
      channel: 500,
   });
   app.change(Change::Presences);
   assert!(app.has_button(MountSlot::AccountActions));
   app.gateway_json(Event::GuildDelete, r#"{"id":"7"}"#);
   assert!(app.has_button(MountSlot::AccountActions));
});

scenario!(starts_over_on_another_account, |app| {
   let switch = |user, in_call| {
      app.accounts(user, true);
      phoenix_runtime::account::nudge_now();
      app.wait_until("switching accounts", |app| {
         app.has_button(MountSlot::AccountActions) == in_call
      });
   };
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   voice(app, app.user().id(), Some(500));
   app.button(MountSlot::AccountActions).press();
   assert_eq!(lines(app).len(), 1);

   switch(app.me() + 1, false);
   assert!(!app.has_page());

   switch(app.me(), true);
   app.button(MountSlot::AccountActions).press();
   assert!(lines(app).is_empty());
});

scenario!(drops_the_oldest_lines_from_an_open_page, |app| {
   app.change(Change::SignedIn);
   voice(app, app.me(), Some(500));
   app.button(MountSlot::AccountActions).press();
   let joins = (0..501)
      .map(|at| {
         format!(
            r#"{{"user_id":"{}","channel_id":"500","member":{{"nick":"n{at}"}}}}"#,
            1000 + at
         )
      })
      .collect::<Vec<_>>();
   app.gateway_json(
      Event::VoiceStateUpdateBatch,
      &format!(r#"{{"voice_states":[{}]}}"#, joins.join(",")),
   );

   let lines = lines(app);
   assert_eq!(lines.len(), 500);
   assert_eq!(lines[0], "n500 joined");
   assert_eq!(lines[499], "n1 joined");
});

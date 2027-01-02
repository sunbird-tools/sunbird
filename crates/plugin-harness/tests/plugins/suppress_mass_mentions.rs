use plugin_harness::{
   Api,
   Change,
   Method,
   scenario,
};

fn bulk_settings() -> Api {
   Api::Other {
      method: Method::Patch,
      path:   "/users/@me/guilds/settings".to_owned(),
   }
}

fn parse_guilds(body: &[u8]) -> serde_json::Map<String, serde_json::Value> {
   let json: serde_json::Value = serde_json::from_slice(body).expect("bulk payload is valid JSON");
   json["guilds"].as_object().expect("guilds map").clone()
}

fn set_skipped(ids: &[u64]) {
   phoenix_runtime::set_setting(
      "suppress-mass-mentions",
      "skip",
      phoenix_runtime::Chosen::List(ids.iter().map(ToString::to_string).collect()),
   );
}

fn has_setting(key: &str) -> bool {
   phoenix_runtime::plugins()
      .into_iter()
      .find(|plugin| plugin.name == "suppress-mass-mentions")
      .is_some_and(|plugin| plugin.settings.iter().any(|setting| setting.key == key))
}

scenario!(applies_and_restores_changed_fields_locally_on_undo, |app| {
   let first = app.server();
   let second = app.server();
   app.reply(bulk_settings(), 200);

   // First press arms confirmation without sending requests.
   app.setting("apply").press();
   assert_eq!(app.requests(), []);
   assert_eq!(
      app.setting("apply").title(),
      "Press again to apply to 2 servers"
   );

   // Second press applies bulk PATCH and exposes Undo with no snapshot API
   // calls.
   app.setting("apply").press();
   assert_eq!(app.requests(), [bulk_settings()]);
   assert_eq!(app.setting("apply").title(), "Apply to servers");
   assert_eq!(app.setting("undo").title(), "Undo last apply");
   assert_eq!(app.toasts(), ["Updated 2 servers"]);

   let guilds = parse_guilds(&app.raw_requests()[0].body);
   assert_eq!(guilds.len(), 2);
   for server in [first, second] {
      assert_eq!(
         guilds[&server.id().to_string()],
         serde_json::json!({
            "suppress_everyone": true,
            "suppress_roles": true,
         })
      );
   }

   // Undo persists across restart and restores only the fields that were
   // applied.
   app.restart();
   assert!(has_setting("undo"));
   app.setting("undo").press();
   assert_eq!(
      app.setting("undo").title(),
      "Press again to restore changed settings"
   );
   assert_eq!(app.requests().len(), 1);

   app.setting("undo").press();
   assert_eq!(app.requests(), [bulk_settings(), bulk_settings()]);
   let restored = parse_guilds(&app.raw_requests()[1].body);
   assert_eq!(restored.len(), 2);
   for server in [first, second] {
      assert_eq!(
         restored[&server.id().to_string()],
         serde_json::json!({
            "suppress_everyone": false,
            "suppress_roles": false,
         })
      );
   }
   assert_eq!(app.toasts(), [
      "Updated 2 servers",
      "Restored previous server settings",
   ]);
   assert!(!has_setting("undo"));
});

scenario!(respects_individual_switches_and_undoes_only_those, |app| {
   let server = app.server();
   let id = server.id().to_string();
   app.reply(bulk_settings(), 200);

   app.setting("roles").switch(false);
   app.setting("apply").press();
   app.setting("apply").press();

   app.setting("everyone").switch(false);
   app.setting("roles").switch(true);
   app.setting("highlights").switch(true);
   app.setting("events").switch(true);
   app.setting("apply").press();
   app.setting("apply").press();

   app.setting("undo").press();
   app.setting("undo").press();

   assert_eq!(app.requests(), [
      bulk_settings(),
      bulk_settings(),
      bulk_settings(),
   ]);

   let raw = app.raw_requests();
   assert_eq!(
      parse_guilds(&raw[0].body)[&id],
      serde_json::json!({ "suppress_everyone": true })
   );
   assert_eq!(
      parse_guilds(&raw[1].body)[&id],
      serde_json::json!({
         "suppress_roles": true,
         "notify_highlights": 1,
         "mute_scheduled_events": true,
      })
   );
   assert_eq!(
      parse_guilds(&raw[2].body)[&id],
      serde_json::json!({
         "suppress_roles": false,
         "notify_highlights": 0,
         "mute_scheduled_events": false,
      })
   );
});

scenario!(disarms_confirmation_when_a_setting_changes, |app| {
   let _server = app.server();

   app.setting("apply").press();
   assert_eq!(
      app.setting("apply").title(),
      "Press again to apply to 1 server"
   );

   app.setting("roles").switch(false);
   assert_eq!(app.setting("apply").title(), "Apply to servers");
   assert_eq!(app.requests(), []);
});

scenario!(sends_nothing_when_all_options_off_or_no_servers, |app| {
   app.setting("apply").press();

   let _server = app.server();
   app.setting("everyone").switch(false);
   app.setting("roles").switch(false);
   app.setting("apply").press();

   assert_eq!(app.requests(), []);
   assert_eq!(app.toasts(), [
      "No servers found yet",
      "Enable at least one option first",
   ]);
});

scenario!(retries_rate_limit_and_handles_undo_failure, |app| {
   let _server = app.server();
   app.reply_with(
      bulk_settings(),
      429,
      &serde_json::json!({ "retry_after": 1.5 }),
   );

   app.setting("apply").press();
   app.setting("apply").press();
   app.elapse(std::time::Duration::from_secs(2));
   app.elapse(std::time::Duration::from_secs(2));

   assert_eq!(app.requests(), [
      bulk_settings(),
      bulk_settings(),
      bulk_settings(),
   ]);
   assert_eq!(app.setting("apply").title(), "Apply to servers");
   // Nothing was updated, so no Undo backup should be created.
   assert!(!has_setting("undo"));
   assert_eq!(app.toasts(), ["Couldn't update server settings (HTTP 429)"]);

   // After a successful apply, a failed Undo keeps the backup and reports
   // "restore" (not "update").
   app.reply(bulk_settings(), 200);
   app.setting("apply").press();
   app.setting("apply").press();
   assert!(has_setting("undo"));

   app.reply(bulk_settings(), 500);
   app.setting("undo").press();
   app.setting("undo").press();
   assert!(has_setting("undo"));
   assert_eq!(app.toasts(), [
      "Couldn't update server settings (HTTP 429)",
      "Updated 1 server",
      "Couldn't restore server settings (HTTP 500)",
   ]);
});

scenario!(skips_selected_servers_and_refreshes_on_ready, |app| {
   let kept = app.server();
   let updated = app.server();
   app.reply(bulk_settings(), 200);

   app.setting("scope").pick("except");
   // A server that arrives before READY should appear after READY refreshes
   // the multiselect options.
   let late = app.server();
   app.change(Change::SignedIn);
   set_skipped(&[kept.id(), late.id()]);
   app.restart();

   app.setting("apply").press();
   assert_eq!(
      app.setting("apply").title(),
      "Press again to apply to 1 server"
   );

   app.setting("apply").press();
   assert_eq!(app.requests(), [bulk_settings()]);
   let guilds = parse_guilds(&app.raw_requests()[0].body);
   assert_eq!(guilds.len(), 1);
   assert!(guilds.contains_key(&updated.id().to_string()));
   assert!(!guilds.contains_key(&kept.id().to_string()));
   assert!(!guilds.contains_key(&late.id().to_string()));
   assert_eq!(app.toasts(), ["Updated 1 server (2 skipped)"]);

   set_skipped(&[kept.id(), late.id(), updated.id()]);
   app.setting("apply").press();
   assert_eq!(app.requests().len(), 1);
   assert_eq!(app.toasts(), [
      "Updated 1 server (2 skipped)",
      "No servers updated (3 skipped)",
   ]);
});

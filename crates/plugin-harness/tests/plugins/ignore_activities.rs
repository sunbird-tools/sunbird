use phoenix_runtime::gateway::{
   SendAction,
   observe_send,
};
use plugin_harness::{
   App,
   Host,
   scenario,
};

const PRESENCE: &str = r#"{"op":3,"d":{"since":0,"status":"online","afk":false,"activities":[{"type":4,"name":"Custom Status","state":"hi"},{"type":0,"name":"Minecraft","application_id":"356875570916753438"},{"type":2,"name":"Spotify"},{"type":0,"name":"Celeste"},{"type":1,"name":"Twitch"},{"type":3,"name":"YouTube"},{"type":5,"name":"Chess"}]}}"#;
/// The names in [`PRESENCE`].
const ALL: [&str; 7] = [
   "Custom Status",
   "Minecraft",
   "Spotify",
   "Celeste",
   "Twitch",
   "YouTube",
   "Chess",
];

fn without(hidden: &[&str]) -> Vec<&'static str> {
   ALL.into_iter()
      .filter(|name| !hidden.contains(name))
      .collect()
}

/// The names of the activities the frame goes out with, or none when it is
/// dropped. Phones run no send hooks, so there it always goes out as it came.
fn sent(app: &App) -> Option<Vec<String>> {
   let frame = match observe_send(PRESENCE) {
      SendAction::Pass => PRESENCE.to_owned(),
      SendAction::Replace(frame) => frame,
      SendAction::Drop => return None,
   };
   let _ = app;
   let json: serde_json::Value = serde_json::from_str(&frame).ok()?;
   Some(
      json["d"]["activities"]
         .as_array()?
         .iter()
         .filter_map(|activity| activity["name"].as_str().map(str::to_owned))
         .collect(),
   )
}

fn desktop(app: &App) -> bool {
   !matches!(app.host(), Host::Android | Host::Ios)
}

scenario!(sends_every_activity_by_default, |app| {
   assert_eq!(sent(app).unwrap(), ALL);
});

scenario!(hides_a_listed_game_by_name_or_id, |app| {
   if !desktop(app) {
      return;
   }
   app.setting("ignored").text(" minecraft \n");
   assert_eq!(sent(app).unwrap(), without(&["Minecraft"]));

   app.setting("ignored").text("356875570916753438");
   assert_eq!(sent(app).unwrap(), without(&["Minecraft"]));
});

scenario!(hides_whole_kinds_but_keeps_the_custom_status, |app| {
   if !desktop(app) {
      return;
   }
   for (key, hidden) in [
      ("playing", &["Minecraft", "Celeste"][..]),
      ("streaming", &["Twitch"]),
      ("listening", &["Spotify"]),
      ("watching", &["YouTube"]),
      ("competing", &["Chess"]),
   ] {
      app.setting(key).switch(true);
      assert_eq!(sent(app).unwrap(), without(hidden), "{key}");
      app.setting(key).switch(false);
   }
});

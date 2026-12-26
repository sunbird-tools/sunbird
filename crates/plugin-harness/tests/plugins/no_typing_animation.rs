use phoenix_runtime::Tweak;
use plugin_harness::{
   App,
   Event,
   scenario,
};
use serde_json::{
   Value,
   json,
};

/// Someone with emojis of their own starts typing: what Discord is told.
fn typing(app: &App) -> Value {
   let event = json!({
      "channel_id": "1", "user_id": "2", "timestamp": 3,
      "typing_indicator_style": { "emojis": [{ "id": "4", "name": "blob" }], "text": "yapping" }
   });
   app.receive_json(Event::TypingStart, &event.to_string())
      .expect("Discord hears of the typing")
}

scenario!(keeps_the_typing_dots_still, |app| {
   assert_eq!(app.tweaks(), [Tweak::NoAnimationTypingDots]);
});

scenario!(custom_typing_emojis_become_the_default_dots, |app| {
   assert_eq!(
      typing(app),
      json!({ "channel_id": "1", "user_id": "2", "timestamp": 3 })
   );
});

scenario!(custom_typing_emojis_can_stay, |app| {
   app.setting("defaultDots").switch(false);
   assert!(typing(app).get("typing_indicator_style").is_some());
});

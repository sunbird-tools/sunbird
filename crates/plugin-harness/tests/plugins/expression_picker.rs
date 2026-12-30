use std::time::Duration;

use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Channel,
   scenario,
};
use serde_json::json;

/// Opens the panel from `channel`, and searches it for `query`.
fn search(app: &App, channel: Channel, query: &str) {
   app.button(MountSlot::ComposerActions).press_in(channel);
   app.page().type_text(0, query);
   // The search for GIFs waits for the typing to pause.
   app.elapse(Duration::from_millis(400));
}

fn press(app: &App, label: &str) {
   let at = app
      .page()
      .tiles()
      .iter()
      .position(|tile| *tile == label)
      .unwrap_or_else(|| panic!("no {label} among {:?}", app.page().tiles()));
   app.page().press_tile(at);
}

scenario!(hides_the_buttons_it_replaces_while_told_to, |app| {
   assert_eq!(app.hidden(), [
      "#composer-scroller #gif-favorited-tip",
      "#composer-scroller #sticker",
      "#composer-scroller #emoji-tooltip #emoji",
   ]);
   app.setting("hideButtons").switch(false);
   assert_eq!(app.hidden(), [""; 0]);
});

scenario!(finds_an_emoji_by_what_it_shows, |app| {
   let channel = app.dm().open();
   search(app, channel, "tears laugh");
   press(app, ":joy:");
   assert_eq!(channel.draft().as_deref(), Some("\u{1F602} "));
});

scenario!(searches_the_picked_provider_for_gifs, |app| {
   let gif = |name: &str| {
      json!({
         "itemurl": format!("https://tenor.com/view/{name}"),
         "content_description": name,
         "media": [{ "tinygif": { "url": format!("https://media.tenor.com/{name}.gif"), "dims": [220, 160] } }],
      })
   };
   for (path, name) in [("trending?", "wave"), ("search?q=cat&", "cat")] {
      app.web(
         &format!("https://api.tenor.com/v1/{path}key=3Z0688EVWYKH&limit=40"),
         200,
         &json!({ "results": [gif(name)] }),
      );
   }
   search(app, app.dm().open(), "cat");
   let page = app.page();
   assert!(page.tiles().contains(&"cat"));
   assert!(!page.tiles().contains(&"wave"));
   assert!(page.images().contains(&"https://media.tenor.com/cat.gif"));
});

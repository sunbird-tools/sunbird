use phoenix_runtime::{
   Decoration,
   MountSlot,
};
use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};
use serde::Serialize;

const TRANSLATE: &str = "https://translate-pa.googleapis.com/v1/translate";
const LANGUAGES: &str = "https://translate-pa.googleapis.com/v1/supportedLanguages";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Translated {
   translation:     &'static str,
   source_language: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Languages {
   source_languages: [Language; 1],
}

#[derive(Serialize)]
struct Language {
   language: &'static str,
   name:     &'static str,
}

fn google(app: &App, translation: &'static str) {
   app.web(TRANSLATE, 200, &Translated {
      translation,
      source_language: "es",
   });
   app.web(LANGUAGES, 200, &Languages {
      source_languages: [Language {
         language: "es",
         name:     "Spanish",
      }],
   });
}

fn under(app: &App, message: u64) -> Vec<String> {
   [Decoration::MessageContentMarkup, Decoration::MessageContent]
      .into_iter()
      .flat_map(|spot| app.decorations(spot, message))
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(translates_a_channel_toggled_from_the_composer, |app| {
   let channel = app.dm().open();
   google(app, "hello");

   app.button(MountSlot::ComposerActions).press();
   assert_eq!(app.toasts(), ["Translation enabled for this channel"]);

   app.shows(&Message::new(900).in_channel(channel.id()).saying("hola"));

   assert_eq!(under(app, 900), ["hello  ·  Spanish"]);
});

scenario!(skips_history_until_the_setting_allows_it, |app| {
   let channel = app.dm().open();
   google(app, "hello");
   app.setting("translateHistory").switch(false);

   app.button(MountSlot::ComposerActions).press();
   app.shows(&Message::new(901).in_channel(channel.id()).saying("hola"));
   assert!(under(app, 901).is_empty());

   app.setting("translateHistory").switch(true);
   assert_eq!(under(app, 901), ["hello  ·  Spanish"]);
});

scenario!(follows_edits_and_deletes, |app| {
   let channel = app.dm().open();
   google(app, "hello");

   app.button(MountSlot::ComposerActions).press();
   app.shows(&Message::new(902).in_channel(channel.id()).saying("hola"));
   assert_eq!(under(app, 902), ["hello  ·  Spanish"]);

   google(app, "goodbye");
   app.gateway(
      Event::MessageUpdate,
      &Message::new(902).in_channel(channel.id()).saying("adios"),
   );
   assert_eq!(under(app, 902), ["goodbye  ·  Spanish"]);

   app.gateway(
      Event::MessageDelete,
      &Message::new(902).in_channel(channel.id()),
   );
   assert!(under(app, 902).is_empty());
});

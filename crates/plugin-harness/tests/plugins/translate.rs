use phoenix_runtime::{
   Chosen,
   Decoration,
   MountSlot,
};
use plugin_harness::{
   App,
   Draft,
   Channel,
   Event,
   HeldKeys,
   Host,
   Message,
   Paths,
   Read,
   Server,
   scenario,
};
use serde::{
   Deserialize,
   Serialize,
};

const TRANSLATE: &str = "https://translate-pa.googleapis.com/v1/translate";
const LANGUAGES: &str = "https://translate-pa.googleapis.com/v1/supportedLanguages";
const KAGI: &str = "https://translate.kagi.com/api/translate";

/// Google's answer to a translation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Translated {
   translation:     &'static str,
   source_language: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Languages {
   source_languages: [Language; 2],
}

#[derive(Serialize)]
struct Language {
   language: &'static str,
   name:     &'static str,
}

fn google(app: &App, translation: &'static str, source_language: &'static str) {
   app.web(TRANSLATE, 200, &Translated {
      translation,
      source_language,
   });
   app.web(LANGUAGES, 200, &Languages {
      source_languages: [
         Language {
            language: "es",
            name:     "Spanish",
         },
         Language {
            language: "en",
            name:     "English",
         },
      ],
   });
}

/// Kagi's answer to a translation.
#[derive(Serialize)]
struct KagiTranslated {
   translation:       &'static str,
   detected_language: Detected,
}

#[derive(Serialize)]
struct Detected {
   iso:   &'static str,
   label: &'static str,
}

fn kagi(app: &App, status: u16) {
   app.setting("service").pick("kagi");
   app.setting("kagiToken").text("synthetic-token");
   app.web(KAGI, status, &KagiTranslated {
      translation:       "hi there",
      detected_language: Detected {
         iso:   "es",
         label: "Español",
      },
   });
}

fn under(app: &App, message: u64) -> Vec<String> {
   app.decorations(Decoration::MessageContent, message)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

/// How much tells which version of `message` shows, once drawing it has done
/// what it starts: its mark, or the note under it on iOS, which draws no mark.
fn tellers(app: &App, message: u64) -> usize {
   let spot = if matches!(app.host(), Host::Ios) {
      Decoration::MessageContent
   } else {
      Decoration::MessageMark
   };
   app.decorations(spot, message).len()
}

/// Checks what tells which version of `message` shows: its mark, which
/// Android draws with Discord's own icon, and on iOS the `note` under it.
fn tells_version(app: &App, message: u64, note: &str) {
   if matches!(app.host(), Host::Ios) {
      assert_eq!(under(app, message), [note]);
      return;
   }
   let marks = app.decorations(Decoration::MessageMark, message);
   assert_eq!(marks.len(), 1);
   let drawable = marks[0].icons().any(|icon| {
      icon
         .uri
         .as_deref()
         .is_some_and(|uri| uri.starts_with("res://"))
   });
   assert_eq!(drawable, matches!(app.host(), Host::Android));
   assert!(under(app, message).is_empty());
}

const TRANSLATED: &str = "Translated from Spanish. Click to show the original";

/// The texts the plugin gave messages since, in order.
fn given(app: &App) -> Vec<(u64, String)> {
   app.edits()
      .iter()
      .map(|edit| (edit.id(), edit.content().to_owned()))
      .collect()
}

/// Has the chat hold `message`: desktop reads it as drawn, and phones from
/// their cache.
fn show(app: &App, message: &Message) {
   app.draw_message(message);
   app.cache_message(message);
}

/// Whether the plugin asked Google about `part`, a pair of the query.
fn asked_with(app: &App, part: &str) -> bool {
   app.fetched()
      .iter()
      .filter_map(|url| url.strip_prefix(TRANSLATE))
      .any(|query| query.trim_start_matches('?').split('&').any(|pair| pair == part))
}

/// Shows the other version of `message`: by a click on desktop, and from the
/// message menu on phones, which take no clicks on messages.
fn switch_version(app: &App, id: u64, message: &Message) {
   if matches!(app.host(), Host::Android | Host::Ios) {
      app.action_labeled("Switch original / translation")
         .press(message);
   } else {
      // Only its mark switches: a click on the text is Discord's.
      assert!(!app.click(message, HeldKeys::default()));
      let mark = app.decorations(Decoration::MessageMark, id);
      assert!(app.click_on(message, HeldKeys::default(), Some(mark[0].decorator)));
   }
}

scenario!(shows_only_on_a_message_with_text, |app| {
   let row = app.action();
   assert!(row.shown_on(&Message::new(900).saying("hola")));
   assert!(!row.shown_on(&Message::new(901)));
});

scenario!(draws_the_translation_under_the_message, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(puts_the_translation_in_place_of_the_text, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);

   app.action().press(&Message::new(900).saying("hola"));

   let edited = app.edited().expect("the text is replaced");
   assert_eq!(edited.content(), "hello");
   tells_version(
      app,
      900,
      TRANSLATED,
   );
});

scenario!(a_click_switches_between_original_and_translation, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   let message = Message::new(900).saying("hola");
   app.action().press(&message);
   app.edited().expect("the text is replaced");

   switch_version(app, 900, &message);
   let original = app.edited().expect("the original comes back");
   assert_eq!(original.content(), "hola");
   tells_version(app, 900, "Original. Click to show the translation");

   switch_version(app, 900, &message);
   let translated = app.edited().expect("the translation comes back");
   assert_eq!(translated.content(), "hello");
   tells_version(
      app,
      900,
      TRANSLATED,
   );
});

scenario!(changes_only_the_text_of_a_message, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   // What a message has besides its text can change after it is translated,
   // like media another plugin hid and shows again: no change names it.
   let message = Message::new(900)
      .in_channel(500)
      .saying("hola")
      .file("cat.png");
   let text_alone = ["channel_id", "content", "id"];

   app.action().press(&message);
   assert_eq!(
      app.edited_keys().expect("the text is replaced"),
      text_alone
   );

   switch_version(app, 900, &message);
   assert_eq!(
      app.edited_keys().expect("the original comes back"),
      text_alone
   );
});

scenario!(the_menu_switches_versions_too, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   let message = Message::new(900).saying("hola");
   app.action().press(&message);
   app.edited().expect("the text is replaced");

   app.action_labeled("Switch original / translation")
      .press(&message);

   assert_eq!(
      app.edited().expect("the original comes back").content(),
      "hola"
   );
});

scenario!(translates_into_the_language_picked_in_the_submenu, |app| {
   app.setting("replace").switch(false);
   google(app, "Salut", "en");

   app.action()
      .press_row(1, &Message::new(903).saying("hello"));

   assert_eq!(under(app, 903), ["Salut (English)"]);
});

scenario!(leaves_clicks_on_untranslated_messages_to_discord, |app| {
   assert!(!app.click(&Message::new(901).saying("hi"), HeldKeys::default()));
});

scenario!(translates_from_the_toolbar_while_the_setting_is_on, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   assert!(app.message_buttons().is_empty());

   app.setting("hoverButton").switch(true);

   if matches!(app.host(), Host::Android | Host::Ios) {
      assert!(app.message_buttons().is_empty());
      app.action().press(&Message::new(900).saying("hola"));
   } else {
      let buttons = app.message_buttons();
      let [button] = &buttons[..] else {
         panic!("{} toolbar buttons", buttons.len());
      };
      assert!(!button.shown_on(&Message::new(901)));
      let message = Message::new(900).saying("hola");
      assert!(button.shown_on(&message));
      button.press(&message);
   }
   assert_eq!(under(app, 900), ["hello (Spanish)"]);

   app.setting("hoverButton").switch(false);
   assert!(app.message_buttons().is_empty());
});

scenario!(says_when_the_message_is_in_the_target_language, |app| {
   google(app, "hello", "en");

   app.action().press(&Message::new(900).saying("hello"));

   assert_eq!(under(app, 900), ["Already in English"]);
});

scenario!(says_when_google_fails, |app| {
   app.web(TRANSLATE, 500, &());

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Translation failed: Google answered 500"]);
});

scenario!(says_already_in_a_regional_variant_of_the_target, |app| {
   google(app, "¡hola!", "es-419");
   app.setting("target").text("es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Already in Spanish"]);
});

/// Whether the client has menus on servers and channels; phones list them in
/// the settings instead.
fn has_menus(app: &App) -> bool {
   !matches!(app.host(), Host::Android | Host::Ios)
}

/// Presses `label` in the menu on `channel`, or on a phone edits the
/// Channels setting the way that row does.
fn on_channel(app: &App, label: &str, channel: Channel) {
   if !has_menus(app) {
      let list = if label == STOP { String::new() } else { channel.id().to_string() };
      app.setting("channels").text(&list);
      return;
   }
   let rows = app.channel_actions();
   let row = rows
      .iter()
      .find(|row| row.label() == label)
      .unwrap_or_else(|| panic!("no channel menu row {label}"));
   assert!(row.shown_on(channel), "{label} shows on the channel");
   row.press(channel);
}

/// Presses `label` in the menu on `server`, or on a phone edits the Servers
/// setting the way that row does.
fn on_server(app: &App, label: &str, server: Server) {
   if !has_menus(app) {
      let list = if label == STOP { String::new() } else { server.id().to_string() };
      app.setting("servers").text(&list);
      return;
   }
   let rows = app.server_actions();
   let row = rows
      .iter()
      .find(|row| row.label() == label)
      .unwrap_or_else(|| panic!("no server menu row {label}"));
   assert!(row.shown_on(server), "{label} shows on the server");
   row.press(server);
}

const TRANSLATE_NEW: &str = "Translate new messages";
const STOP: &str = "Stop translating new messages";
const NO_PLACE_LEFT: &str = "No place is left, so your messages go out as typed";

scenario!(translates_new_messages_in_channels_picked_from_their_menu, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   let server = app.server();
   let picked = server.channel();
   let other = server.channel();
   on_channel(app, TRANSLATE_NEW, picked);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900)
         .in_server(server)
         .in_channel(picked.id())
         .saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901)
         .in_server(server)
         .in_channel(other.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
   assert_eq!(under(app, 901), Vec::<String>::new());
});

scenario!(translates_new_messages_in_servers_picked_from_their_menu, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   let picked = app.server();
   let other = app.server();
   on_server(app, TRANSLATE_NEW, picked);

   app.gateway(
      Event::MessageCreate,
      &Message::new(902)
         .in_server(picked)
         .in_channel(picked.channel().id())
         .saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(905)
         .in_server(other)
         .in_channel(other.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 902), ["hello (Spanish)"]);
   assert_eq!(under(app, 905), Vec::<String>::new());
});

scenario!(stops_translating_a_server_taken_off_from_its_menu, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   assert!(
      app.server_actions()
         .iter()
         .all(|row| row.label() != TRANSLATE_NEW || !row.shown_on(server)),
      "a picked server offers only to stop"
   );

   on_server(app, STOP, server);
   app.gateway(
      Event::MessageCreate,
      &Message::new(906)
         .in_server(server)
         .in_channel(server.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 906), Vec::<String>::new());
});

scenario!(stays_quiet_when_a_picked_channel_fails, |app| {
   app.web(TRANSLATE, 500, &());
   let server = app.server();
   let channel = server.channel();
   on_channel(app, TRANSLATE_NEW, channel);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900)
         .in_server(server)
         .in_channel(channel.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 900), Vec::<String>::new());
});

scenario!(translates_through_kagi_with_a_token, |app| {
   app.setting("replace").switch(false);
   kagi(app, 200);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hi there (Español)"]);
});

scenario!(says_when_kagi_rejects_the_token, |app| {
   kagi(app, 401);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), [
      "Translation failed: Kagi rejected the session token"
   ]);
});

scenario!(uses_google_once_kagi_runs_out_of_quota, |app| {
   app.setting("replace").switch(false);
   kagi(app, 429);
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(uses_google_for_kagi_without_a_token, |app| {
   app.setting("replace").switch(false);
   app.setting("service").pick("kagi");
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(sends_your_message_in_the_picked_language, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let posted = app
      .post(Draft::new("hello").replying_to(5))
      .expect("the message goes out, held until translated");

   assert_eq!(posted.content(), "Salut");
   assert!(posted.pings_reply());
   assert!(app.requests().is_empty(), "no second message is sent");
});

scenario!(a_preview_shows_your_message_as_it_would_go_out, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let shown = app.rehearse("hello").expect("a preview of the message");

   assert_eq!(shown, "Salut");
});

scenario!(sends_your_message_translated_in_a_listed_server, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   let _ = server.channel().open();

   let posted = app.post(Draft::new("hello")).expect("the message goes out");

   assert_eq!(posted.content(), "Salut");
});

scenario!(sends_a_held_message_as_typed_once_turned_off, |app| {
   google(app, "Salut", "en");
   app.setting("sentTarget").text("ro");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   let _ = server.channel().open();
   let post = || {
      let posted = app.post(Draft::new("hello")).expect("the message goes out");
      posted.content().to_owned()
   };

   // While its server is looked up, before the service is asked.
   app.setting("translateSent").switch(true);
   app.setting("translateSent").switch_on_lookup(false);
   assert_eq!(post(), "hello");
   assert!(!asked_with(app, "query.text=hello"));

   // While the service translates it.
   app.setting("translateSent").switch(true);
   app.setting("translateSent").switch_on_fetch(false);
   assert_eq!(post(), "hello");
   assert!(asked_with(app, "query.text=hello"));
});

scenario!(
   sends_your_message_as_typed_outside_the_listed_places,
   |app| {
      google(app, "Salut", "en");
      app.setting("translateSent").switch(true);
      app.setting("sentTarget").text("ro");
      let listed = app.server();
      on_server(app, TRANSLATE_NEW, listed);
      let _ = app.server().channel().open();

      let posted = app.post(Draft::new("hello")).expect("the message goes out");

      assert_eq!(posted.content(), "hello");
   }
);

scenario!(sends_as_typed_once_the_last_place_is_taken_off, |app| {
   if !has_menus(app) {
      return;
   }
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   let (server, other) = (app.server(), app.server());
   on_server(app, TRANSLATE_NEW, server);
   on_server(app, TRANSLATE_NEW, other);
   let _ = server.channel().open();

   on_server(app, STOP, other);
   assert!(app.setting("translateSent").is_on());
   on_server(app, STOP, server);

   assert!(!app.setting("translateSent").is_on());
   assert_eq!(
      app.toasts().last().map(String::as_str),
      Some(
         "Stopped translating this server. No place is left, so your messages go out as typed"
      )
   );
   let posted = app.post(Draft::new("hello")).expect("the message goes out");
   assert_eq!(posted.content(), "hello");
});

scenario!(the_last_place_off_the_settings_page_stops_it_too, |app| {
   google(app, "Salut", "en");
   let sent = app.setting("translateSent");
   sent.switch(true);
   app.setting("servers").text("42");
   app.setting("channels").text("44");

   app.setting("servers").text("");
   assert!(sent.is_on(), "a channel is left");
   app.setting("channels").text("");

   assert!(!sent.is_on());
   assert_eq!(app.toasts(), [NO_PLACE_LEFT]);
   let posted = app.post(Draft::new("hello")).expect("the message goes out");
   assert_eq!(posted.content(), "hello");
   assert!(!asked_with(app, "query.text=hello"));
});

scenario!(another_plugin_still_changes_a_translated_message, |app| {
   const SILENT: &str = "silent-message-toggle";
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");
   // Its hook comes after Translate's, which was on before it.
   let path = Paths::from_env(app.host())
      .unwrap()
      .plugins
      .join(format!("{SILENT}.wasm"));
   phoenix_runtime::save_wasm(SILENT, &std::fs::read(path).unwrap()).unwrap();
   phoenix_runtime::set_enabled(SILENT, true);
   app.wait_until("the other plugin started", |_| {
      phoenix_runtime::plugins()
         .iter()
         .any(|plugin| plugin.name == SILENT && plugin.state.is_on())
   });
   phoenix_runtime::set_setting(SILENT, "always", Chosen::Switch(true));

   let posted = app.post(Draft::new("hello")).expect("the message goes out");
   assert_eq!(posted.content(), "Salut");
   assert!(posted.silent());

   // Let go of as typed, it is changed all the same.
   app.web(TRANSLATE, 500, &());
   let posted = app.post(Draft::new("bye")).expect("the message goes out");
   assert_eq!(posted.content(), "bye");
   assert!(posted.silent());
});

scenario!(
   every_channel_is_about_incoming_messages_not_yours,
   |app| {
      google(app, "Salut", "en");
      app.setting("translateSent").switch(true);
      app.setting("everywhere").switch(true);
      let listed = app.server();
      on_server(app, TRANSLATE_NEW, listed);
      let _ = app.server().channel().open();

      let posted = app.post(Draft::new("hello")).expect("the message goes out");

      assert_eq!(posted.content(), "hello");
      assert!(!asked_with(app, "query.text=hello"));
   }
);

scenario!(
   shows_your_message_as_you_typed_it_when_it_comes_back,
   |app| {
      google(app, "Hello", "es");
      app.setting("translateSent").switch(true);
      app.setting("target").text("es");

      let posted = app.post(Draft::new("hola")).expect("the message goes out");
      assert_eq!(posted.content(), "Hello");

      let message = Message::new(950).by(app.me()).saying("Hello");
      app.gateway(Event::MessageCreate, &message);

      let shown = app.edited().expect("your message shows as you typed it");
      assert_eq!(shown.content(), "hola");
      tells_version(app, 950, "Sent in English. Click to show it as sent");

      switch_version(app, 950, &message);
      let sent = app.edited().expect("what went out shows");
      assert_eq!(sent.content(), "Hello");
      tells_version(
         app,
         950,
         "As sent in English. Click to show what you wrote",
      );
   }
);

scenario!(
   believes_discord_when_your_message_went_out_as_typed,
   |app| {
      google(app, "Hello", "es");
      app.setting("translateSent").switch(true);
      app.setting("target").text("es");

      // The plugin let it go translated, and it went out as typed all the
      // same, as from a client that cannot hold a request back.
      let posted = app
         .post(Draft::new("hola").nonce(77))
         .expect("the message goes out");
      assert_eq!(posted.content(), "Hello");
      app.gateway(
         Event::MessageCreate,
         &Message::new(952).by(app.me()).saying("hola").nonce(77),
      );

      assert!(app.edited().is_none(), "it stays as Discord holds it");
      assert!(
         app.decorations(Decoration::MessageMark, 952).is_empty(),
         "nothing says it went out translated"
      );
      assert!(under(app, 952).is_empty());
   }
);

scenario!(shows_your_edit_as_you_typed_it_when_it_comes_back, |app| {
   google(app, "Hello", "es");
   app.setting("translateSent").switch(true);

   let sent = app
      .patch(951, &Draft::new("hola"))
      .expect("the edit goes out, held until translated");
   assert_eq!(sent.content(), "Hello");
   let edit = Message::new(951).by(app.me()).saying("Hello");
   app.gateway(Event::MessageUpdate, &edit);

   let shown = app.edited().expect("your edit shows as you typed it");
   assert_eq!(shown.content(), "hola");

   // An embed unfurling leaves the version you switched to.
   switch_version(app, 951, &edit);
   assert_eq!(given(app), [(951, "Hello".to_owned())]);
   app.gateway(Event::MessageUpdate, &edit);
   assert_eq!(given(app), []);
});

scenario!(shows_an_edit_that_goes_out_as_the_same_text, |app| {
   google(app, "Hello", "es");
   app.setting("translateSent").switch(true);
   let message = Message::new(951).by(app.me()).saying("Hello");
   app.post(Draft::new("hola")).expect("the message goes out");
   app.gateway(Event::MessageCreate, &message);

   app.patch(951, &Draft::new("buenas")).expect("the edit goes out");
   app.gateway(Event::MessageUpdate, &message);

   assert_eq!(given(app), [(951, "buenas".to_owned())]);
});

/// Edits your message 951 to `typed`, which goes out as `sent`.
fn edit_as(app: &App, typed: &str, sent: &'static str) {
   google(app, sent, "es");
   let edit = app.patch(951, &Draft::new(typed)).expect("the edit goes out");
   assert_eq!(edit.content(), sent);
}

/// Delivers the update of your message 951 to `sent`, and returns the texts
/// the plugin then gives messages.
fn update_to(app: &App, sent: &str) -> Vec<(u64, String)> {
   app.gateway(
      Event::MessageUpdate,
      &Message::new(951).by(app.me()).saying(sent),
   );
   given(app)
}

scenario!(shows_each_of_two_quick_edits_as_you_typed_it, |app| {
   app.setting("translateSent").switch(true);
   edit_as(app, "hola", "Hello");
   edit_as(app, "adios", "Bye");

   assert_eq!(update_to(app, "Hello"), [(951, "hola".to_owned())]);
   assert_eq!(update_to(app, "Bye"), [(951, "adios".to_owned())]);

   // Neither edit answers to a later update, so what you switched to stays.
   switch_version(app, 951, &Message::new(951).by(app.me()).saying("Bye"));
   assert_eq!(given(app), [(951, "Bye".to_owned())]);
   assert_eq!(update_to(app, "Bye"), []);
});

scenario!(shows_quick_edits_that_go_out_as_the_same_text_in_order, |app| {
   app.setting("translateSent").switch(true);
   edit_as(app, "hola", "Hello");
   edit_as(app, "buenas", "Hello");

   assert_eq!(update_to(app, "Hello"), [(951, "hola".to_owned())]);
   assert_eq!(update_to(app, "Hello"), [(951, "buenas".to_owned())]);
});

scenario!(shows_a_quick_edit_back_to_an_earlier_text_in_order, |app| {
   app.setting("translateSent").switch(true);
   edit_as(app, "hola", "Hello");
   edit_as(app, "adios", "Bye");
   edit_as(app, "buenas", "Hello");

   assert_eq!(update_to(app, "Hello"), [(951, "hola".to_owned())]);
   assert_eq!(update_to(app, "Bye"), [(951, "adios".to_owned())]);
   assert_eq!(update_to(app, "Hello"), [(951, "buenas".to_owned())]);
});

scenario!(tells_messages_sent_as_the_same_text_apart, |app| {
   google(app, "Hello", "es");
   app.setting("translateSent").switch(true);
   let message = |id| Message::new(id).by(app.me()).saying("Hello");
   app.post(Draft::new("hola").nonce(1)).expect("it goes out");
   app.post(Draft::new("buenas").nonce(2)).expect("it goes out");

   app.gateway(Event::MessageCreate, &message(952).nonce(2));
   assert_eq!(given(app), [(952, "buenas".to_owned())]);
   app.gateway(Event::MessageCreate, &message(951).nonce(1));
   assert_eq!(given(app), [(951, "hola".to_owned())]);
   // One that names another draft is none of them.
   app.gateway(Event::MessageCreate, &message(953).nonce(3));
   assert_eq!(given(app), []);
   // Without a nonce, the newest is the likeliest.
   app.gateway(Event::MessageCreate, &message(954));
   assert_eq!(given(app), [(954, "buenas".to_owned())]);
});

scenario!(leaves_someone_else_saying_what_you_sent, |app| {
   google(app, "Hello", "es");
   app.setting("translateSent").switch(true);
   app.post(Draft::new("hola")).expect("the message goes out");

   app.gateway(Event::MessageCreate, &Message::new(960).saying("Hello"));

   assert_eq!(given(app), []);
   assert_eq!(tellers(app, 960), 0);
});

scenario!(translates_the_new_text_of_a_message_edited_meanwhile, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   let edit = Message::new(900).saying("adios");

   app.gateway_on_fetch(Event::MessageUpdate, &edit);
   app.gateway(Event::MessageCreate, &Message::new(900).saying("hola"));

   assert!(asked_with(app, "query.text=hola"));
   assert!(asked_with(app, "query.text=adios"));
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   switch_version(app, 900, &edit);
   assert_eq!(given(app), [(900, "adios".to_owned())]);
});

scenario!(asks_nothing_about_an_edit_once_the_chat_is_left_alone, |app| {
   google(app, "hello", "es");
   app.setting("everywhere").switch(true);

   app.setting("everywhere").switch_on_fetch(false);
   app.gateway_on_fetch(Event::MessageUpdate, &Message::new(900).saying("adios"));
   app.gateway(Event::MessageCreate, &Message::new(900).saying("hola"));

   assert!(asked_with(app, "query.text=hola"));
   assert!(!asked_with(app, "query.text=adios"));
   assert_eq!(given(app), []);
});

scenario!(keeps_the_version_that_shows_when_discord_puts_the_other_back, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   let message = Message::new(900).saying("hola");
   app.action().press(&message);
   assert_eq!(given(app), [(900, "hello".to_owned())]);

   // An embed unfurls, which comes with the text Discord holds.
   app.gateway(Event::MessageUpdate, &message);
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   // The text given then, were it to come back, ends it.
   app.gateway(Event::MessageUpdate, &Message::new(900).saying("hello"));
   assert_eq!(given(app), []);
   // One that names no text changes none.
   app.gateway_json(
      Event::MessageUpdate,
      r#"{"id":"900","channel_id":"1","flags":4}"#,
   );
   assert_eq!(given(app), []);
   tells_version(app, 900, TRANSLATED);

   switch_version(app, 900, &message);
   assert_eq!(given(app), [(900, "hola".to_owned())]);
   app.gateway(Event::MessageUpdate, &message);
   assert_eq!(given(app), []);
});

scenario!(forgets_the_versions_of_a_message_that_was_edited, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.action().press(&Message::new(900).saying("hola"));
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   let edit = Message::new(900).saying("adios");

   // Its chat is none whose new messages are translated.
   app.gateway(Event::MessageUpdate, &edit);

   assert_eq!(given(app), []);
   assert_eq!(tellers(app, 900), 0);
   assert!(!app.action_labeled("Switch original / translation").shown_on(&edit));
   assert!(!asked_with(app, "query.text=adios"));
});

scenario!(translates_an_edit_where_new_messages_are, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   app.gateway(Event::MessageCreate, &Message::new(900).saying("hola"));
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   let edit = Message::new(900).saying("adios");

   app.gateway(Event::MessageUpdate, &edit);

   assert_eq!(given(app), [(900, "hello".to_owned())]);
   tells_version(app, 900, TRANSLATED);
   switch_version(app, 900, &edit);
   assert_eq!(given(app), [(900, "adios".to_owned())]);
});

/// How many messages the plugin keeps in two versions.
const KEPT: u64 = 2048;

scenario!(gives_the_oldest_messages_back_the_text_discord_holds, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   app.setting("translateSent").switch(true);
   let say = |id| Message::new(id).saying("hola");
   app.post(Draft::new("hola")).expect("the message goes out");
   app.gateway(
      Event::MessageCreate,
      &Message::new(950).by(app.me()).saying("hello"),
   );
   app.gateway(Event::MessageCreate, &say(951));
   app.gateway(Event::MessageCreate, &say(952));
   switch_version(app, 952, &say(952));
   for id in 1000..1000 + KEPT - 3 {
      app.gateway(Event::MessageCreate, &say(id));
   }
   tells_version(app, 951, TRANSLATED);
   let _ = app.edits();

   let next = |id| {
      app.gateway(Event::MessageCreate, &say(id));
      given(app)
   };
   // Yours goes back to what was sent, and someone else's to what they wrote.
   assert_eq!(next(9000), [
      (9000, "hello".to_owned()),
      (950, "hello".to_owned())
   ]);
   assert_eq!(next(9001), [
      (9001, "hello".to_owned()),
      (951, "hola".to_owned())
   ]);
   // This one showed it already.
   assert_eq!(next(9002), [(9002, "hello".to_owned())]);
   for id in [950, 951, 952] {
      assert_eq!(tellers(app, id), 0, "{id} has no version to switch to");
   }
});

scenario!(a_rehearsed_message_is_translated_and_not_sent, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   // What a preview asks: the request is held until it is translated, as
   // one that is sent is.
   assert_eq!(app.rehearse("hello").as_deref(), Some("Salut"));
   assert!(app.requests().is_empty());
});

scenario!(sends_a_message_with_files_translated_with_its_files, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let posted = app
      .post(Draft::new("hello").attachment("a.png"))
      .expect("the message goes out, held until translated");

   assert_eq!(posted.content(), "Salut");
   assert_eq!(posted.attachments(), ["a.png"]);
});

scenario!(sends_files_without_text_as_they_are, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let posted = app
      .post(Draft::new("").attachment("a.png"))
      .expect("the files go out");

   assert_eq!(posted.content(), "");
   assert_eq!(posted.attachments(), ["a.png"]);
   assert!(app.fetched().is_empty(), "nothing is translated");
});

scenario!(sends_your_message_as_typed_when_translation_fails, |app| {
   app.web(TRANSLATE, 500, &());
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let posted = app
      .post(Draft::new("hello").replying_to(5))
      .expect("the message still goes out");

   assert_eq!(posted.content(), "hello");
   assert!(posted.pings_reply());
});

scenario!(leaves_your_message_alone_when_off, |app| {
   let posted = app.post(Draft::new("hello")).expect("the message goes out");

   assert_eq!(posted.content(), "hello");
});

scenario!(leaves_new_messages_when_kagi_has_no_token, |app| {
   app.setting("service").pick("kagi");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   google(app, "hello", "es");

   app.gateway(
      Event::MessageCreate,
      &Message::new(903)
         .in_server(server)
         .in_channel(server.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 903), Vec::<String>::new());
});

scenario!(leaves_new_messages_once_kagi_runs_out_of_quota, |app| {
   kagi(app, 429);
   google(app, "hello", "es");
   let server = app.server();
   let channel = server.channel();
   on_channel(app, TRANSLATE_NEW, channel);

   app.gateway(
      Event::MessageCreate,
      &Message::new(904)
         .in_server(server)
         .in_channel(channel.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 904), Vec::<String>::new());
});

scenario!(translates_new_messages_everywhere_with_auto_translate_incoming, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   app.setting("everywhere").switch(true);
   let server = app.server();

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).in_channel(7).saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901)
         .in_server(server)
         .in_channel(8)
         .saying("hola"),
   );

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
   assert_eq!(under(app, 901), ["hello (Spanish)"]);
});

scenario!(sends_your_message_translated_in_every_chat_while_none_is_listed, |app| {
   google(app, "Salut", "en");
   app.setting("translateSent").switch(true);
   app.setting("sentTarget").text("ro");

   let posted = app
      .post(Draft::new("hello"))
      .expect("the message goes out, held until translated");

   assert_eq!(posted.content(), "Salut");
});

// The menus and the Channels setting edit one list: a channel picked from its
// menu stops when the setting is cleared, and a typed one shows Stop.
scenario!(menus_and_the_setting_edit_the_same_list, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   let server = app.server();
   let menu = server.channel();
   let typed = server.channel();
   on_channel(app, TRANSLATE_NEW, menu);
   app.setting("channels").text(&typed.id().to_string());
   if has_menus(app) {
      assert!(
         app.channel_actions()
            .iter()
            .any(|row| row.label() == STOP && row.shown_on(typed)),
         "a typed channel offers to stop"
      );
   }

   for (id, channel) in [(907, menu), (908, typed)] {
      app.gateway(
         Event::MessageCreate,
         &Message::new(id)
            .in_server(server)
            .in_channel(channel.id())
            .saying("hola"),
      );
   }

   assert_eq!(under(app, 907), Vec::<String>::new(), "the setting replaced the list");
   assert_eq!(under(app, 908), ["hello (Spanish)"]);
});

scenario!(translates_a_message_the_chat_already_showed, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   let message = Message::new(900).in_channel(500).saying("hola");
   show(app, &message);

   // Its mark or note is asked for as the chat draws it, which starts the
   // translation.
   assert_eq!(tellers(app, 900), 1);

   let edited = app.edited().expect("the drawn message is translated");
   assert_eq!(edited.content(), "hello");
   // Drawn again, it is not translated a second time.
   assert_eq!(tellers(app, 900), 1);
   assert!(app.edited().is_none());
});

/// Message 900 as a page of history gives it.
#[derive(Deserialize)]
struct Fetched {
   content: String,
}

/// Has the client load a page of history with `message`, and returns the text
/// it then shows.
fn load(app: &App, message: &Message) -> String {
   let mut page: Vec<Fetched> = app.reads(Read::Messages { channel: 500 }, &[message]);
   assert_eq!(page.len(), 1);
   page.remove(0).content
}

scenario!(keeps_a_translation_when_the_history_comes_after_it, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   let message = Message::new(900).in_channel(500).saying("hola");
   show(app, &message);
   assert_eq!(tellers(app, 900), 1);
   assert_eq!(given(app), [(900, "hello".to_owned())]);

   assert_eq!(load(app, &message), "hello");

   // One edited since comes as it is, and is translated again.
   google(app, "bye", "es");
   let edited = Message::new(900).in_channel(500).saying("adios");
   assert_eq!(load(app, &edited), "adios");
   show(app, &edited);
   assert_eq!(tellers(app, 900), 1);
   assert_eq!(given(app), [(900, "bye".to_owned())]);
});

scenario!(translates_a_message_the_cache_kept_translated, |app| {
   // The client kept the translation given before it last closed, and the
   // plugin finds nothing to translate in it.
   google(app, "hello", "en");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   show(app, &Message::new(900).in_channel(500).saying("hello"));
   assert_eq!(tellers(app, 900), 0);
   assert_eq!(given(app), []);

   // Discord's own text comes with the history, ahead of the cache.
   google(app, "hello", "es");
   let message = Message::new(900).in_channel(500).saying("hola");
   assert_eq!(load(app, &message), "hola");
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   assert_eq!(tellers(app, 900), 1);

   // The next page finds it translated.
   assert_eq!(load(app, &message), "hello");
   assert_eq!(given(app), []);
});

scenario!(translates_a_drawn_message_asked_for_its_note_alone, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   let message = Message::new(900).in_channel(500).saying("hola");
   show(app, &message);

   // Phones ask for the mark on some rows only, and for the note on all.
   let notes = under(app, 900);
   if matches!(app.host(), Host::Ios) {
      assert_eq!(notes, [TRANSLATED]);
   } else {
      assert!(notes.is_empty(), "the mark tells it");
   }

   let edited = app.edited().expect("the drawn message is translated");
   assert_eq!(edited.content(), "hello");
});

scenario!(translates_a_drawn_message_once_the_service_answers_again, |app| {
   let asked = |app: &App| {
      app.fetched()
         .iter()
         .filter(|url| url.starts_with(TRANSLATE))
         .count()
   };
   app.web(TRANSLATE, 429, &());
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   let message = Message::new(900).in_channel(500).saying("hola");
   show(app, &message);

   // The chat draws it once, and the service is out of quota then.
   assert_eq!(tellers(app, 900), 0);
   assert_eq!(asked(app), 1);
   assert!(app.edited().is_none());

   // Nothing draws it again: the plugin asks again by itself.
   google(app, "hello", "es");
   app.wait_until("a second try", |app| asked(app) >= 2);

   let edited = app.edited().expect("the drawn message is translated");
   assert_eq!(edited.content(), "hello");
});

scenario!(leaves_a_message_a_plugin_showed_on_this_device, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   // A preview, say: local messages come from user 0.
   let message = Message::new(900).by(0).in_channel(500).saying("hola");
   show(app, &message);

   assert_eq!(tellers(app, 900), 0);

   assert!(app.edited().is_none());
   assert!(app.fetched().is_empty(), "nothing is translated");
});

scenario!(leaves_a_drawn_message_alone_where_nothing_is_picked, |app| {
   google(app, "hello", "es");
   app.setting("replace").switch(true);
   let message = Message::new(900).in_channel(500).saying("hola");
   show(app, &message);

   assert_eq!(tellers(app, 900), 0);

   assert!(app.edited().is_none());
});

/// The chat bar dialog's dropdowns, top to bottom.
const INCOMING_FROM: usize = 0;
const INCOMING_TO: usize = 1;
const OUTGOING_FROM: usize = 2;
const OUTGOING_TO: usize = 3;
const ADD_SERVER: usize = 4;
const ADD_PLACE: usize = 5;
/// Its switches.
const AUTO_TRANSLATE: usize = 0;
const IMMERSIVE: usize = 1;

fn open_dialog(app: &App) {
   app.button(MountSlot::ComposerActions).press();
}

scenario!(the_dialog_picks_the_languages_of_incoming_messages, |app| {
   google(app, "hallo", "es");
   open_dialog(app);
   let dialog = app.page();
   assert_eq!(dialog.title(), "Translate");

   dialog.pick(INCOMING_FROM, "es");
   dialog.pick(INCOMING_TO, "de");
   app.action().press(&Message::new(900).saying("hola"));

   assert!(asked_with(app, "query.sourceLanguage=es"));
   assert!(asked_with(app, "query.targetLanguage=de"));
});

scenario!(the_dialog_has_your_messages_go_out_translated, |app| {
   google(app, "Salut", "ro");
   open_dialog(app);
   let dialog = app.page();

   dialog.pick(OUTGOING_FROM, "ro");
   dialog.pick(OUTGOING_TO, "fr");
   assert!(dialog.flip(AUTO_TRANSLATE));

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Translate (your messages go out in French)"
   );
   let posted = app.post(Draft::new("buna")).expect("the message goes out");
   assert_eq!(posted.content(), "Salut");
   assert!(asked_with(app, "query.sourceLanguage=ro"));
   assert!(asked_with(app, "query.targetLanguage=fr"));

   open_dialog(app);
   assert!(!app.page().flip(AUTO_TRANSLATE));
   let posted = app.post(Draft::new("buna")).expect("the message goes out");
   assert_eq!(posted.content(), "buna");
});

scenario!(a_second_click_in_the_open_dialog_switches_back, |app| {
   let sent = app.setting("translateSent");
   open_dialog(app);

   assert!(app.page().flip(AUTO_TRANSLATE));
   assert!(sent.is_on());
   assert!(!app.page().flip(AUTO_TRANSLATE));
   assert!(!sent.is_on());
});

scenario!(the_settings_page_shows_what_the_dialog_switched, |app| {
   let sent = app.setting("translateSent");
   let everywhere = app.setting("everywhere");
   open_dialog(app);

   assert!(app.page().flip(AUTO_TRANSLATE));
   app.page().choose("all");
   assert!(sent.is_on() && everywhere.is_on());

   open_dialog(app);
   assert!(!app.page().flip(AUTO_TRANSLATE));
   app.page().choose("none");
   assert!(!sent.is_on() && !everywhere.is_on());
});

/// What the plugin's storage file holds.
fn stored() -> String {
   let path = phoenix_runtime::state().unwrap().storage_path("translate");
   std::fs::read_to_string(path).unwrap()
}

scenario!(
   keeps_an_earlier_list_until_the_setting_is_saved,
   storage = Some(r#"{"servers":"42,43","channels":"44"}"#),
   |app| {
      assert_eq!(app.setting("servers").typed(), "42,43");
      assert!(stored().contains("42,43") && stored().contains("44"));

      app.restart();
      assert_eq!(app.setting("servers").typed(), "42,43");
      assert_eq!(app.setting("channels").typed(), "44");
      assert!(!stored().contains("42") && !stored().contains("44"));
   }
);

scenario!(
   never_brings_back_a_place_taken_off_an_earlier_list,
   storage = Some(r#"{"servers":"42,43"}"#),
   |app| {
      app.setting("servers").text("43");

      app.restart();

      assert_eq!(app.setting("servers").typed(), "43");
   }
);

scenario!(
   takes_the_switches_an_earlier_build_stored,
   storage = Some(r#"{"autoOutgoing":true,"everywhereChosen":false}"#),
   settings = &[("everywhere", Chosen::Switch(true))],
   |app| {
      assert!(app.setting("translateSent").is_on());
      assert!(!app.setting("everywhere").is_on());

      // Only once: what is switched since stays.
      app.setting("translateSent").switch(false);
      app.restart();
      assert!(!app.setting("translateSent").is_on());
   }
);

scenario!(the_dialog_translates_every_chat_and_picks_where_it_shows, |app| {
   google(app, "hello", "es");
   let say = |id| app.gateway(Event::MessageCreate, &Message::new(id).saying("hola"));
   open_dialog(app);

   app.page().choose("all");
   say(900);
   assert_eq!(given(app), [(900, "hello".to_owned())]);
   assert!(!app.page().flip(IMMERSIVE));
   say(901);
   assert_eq!(given(app), []);
   assert_eq!(under(app, 901), ["hello (Spanish)"]);

   app.page().choose("picked");
   say(902);
   assert!(under(app, 902).is_empty());
});

scenario!(the_dialog_picks_between_no_chat_every_one_and_some, |app| {
   const NONE: &str = "None picked yet. Add one below, or from the menu of a server or channel";
   google(app, "hello", "es");
   let (server, other) = (app.server(), app.server());
   let translated = |id, server: Server| {
      app.gateway(
         Event::MessageCreate,
         &Message::new(id)
            .in_server(server)
            .in_channel(server.channel().id())
            .saying("hola"),
      );
      !given(app).is_empty()
   };
   // With no chat there is nothing to add one with: four languages are all.
   open_dialog(app);
   assert_eq!(app.page().selects(), 4);
   assert!(!translated(900, other));

   // The same dialog stays open through all of it.
   let dialog = app.page();
   dialog.choose("all");
   assert_eq!(app.page().selects(), 4);
   assert!(translated(901, other));

   app.page().choose("picked");
   assert!(app.page().texts().contains(&NONE));
   app.page().pick(ADD_SERVER, &server.id().to_string());
   app.page().pick(ADD_PLACE, "server");
   assert!(translated(902, server));
   assert!(!translated(903, other));

   // The picked ones stay for when they are chosen again.
   assert!(dialog.flip(AUTO_TRANSLATE), "it is still open");
   app.page().choose("none");
   assert_eq!(app.page().selects(), 4);
   assert!(!translated(904, server));
   app.page().choose("picked");
   assert!(translated(905, server));
});

scenario!(another_language_has_the_messages_on_screen_looked_at_again, |app| {
   google(app, "hello", "en");
   app.setting("replace").switch(true);
   app.setting("everywhere").switch(true);
   show(app, &Message::new(900).in_channel(500).saying("hello"));
   assert_eq!(tellers(app, 900), 0);
   assert_eq!(given(app), []);

   open_dialog(app);
   google(app, "salut", "en");
   app.page().pick(INCOMING_TO, "ro");
   assert_eq!(tellers(app, 900), 1);
   assert_eq!(given(app), [(900, "salut".to_owned())]);
});

scenario!(the_dialog_adds_and_removes_a_server_and_a_channel, |app| {
   app.setting("replace").switch(false);
   google(app, "hello", "es");
   let (server, other) = (app.server(), app.server());
   let channel = other.channel();
   let translated = |id, server: Server, channel: Channel| {
      app.gateway(
         Event::MessageCreate,
         &Message::new(id)
            .in_server(server)
            .in_channel(channel.id())
            .saying("hola"),
      );
      !under(app, id).is_empty()
   };
   let whole = format!("server{}, every channel", server.id());
   let one = format!("#channel{} in server{}", channel.id(), other.id());

   open_dialog(app);
   app.page().choose("picked");
   app.page().pick(ADD_SERVER, &server.id().to_string());
   app.page().pick(ADD_PLACE, "server");
   app.page().pick(ADD_SERVER, &other.id().to_string());
   app.page().pick(ADD_PLACE, &channel.id().to_string());

   let dialog = app.page();
   assert!(dialog.texts().contains(&whole.as_str()));
   assert!(dialog.texts().contains(&one.as_str()));
   assert_eq!(dialog.buttons(), ["Remove", "Remove", "Done"]);
   assert!(translated(900, server, server.channel()));
   assert!(translated(901, other, channel));
   assert!(!translated(902, other, other.channel()));

   dialog.press(0);
   assert!(!app.page().texts().contains(&whole.as_str()));
   assert!(!translated(903, server, server.channel()));
   assert!(translated(904, other, channel));

   app.page().press(0);
   assert_eq!(app.page().buttons(), ["Done"]);
   assert!(!translated(905, other, channel));
});

scenario!(the_last_place_removed_in_the_dialog_stops_what_you_send, |app| {
   google(app, "Salut", "en");
   let server = app.server();
   let _ = server.channel().open();
   app.setting("translateSent").switch(true);
   app.setting("servers").text(&server.id().to_string());
   open_dialog(app);
   app.page().choose("picked");

   app.page().press(0);

   assert!(!app.setting("translateSent").is_on());
   assert_eq!(app.toasts(), [NO_PLACE_LEFT]);
   let posted = app.post(Draft::new("hello")).expect("the message goes out");
   assert_eq!(posted.content(), "hello");
   assert!(app.page().flip(AUTO_TRANSLATE), "the dialog showed it off");
});

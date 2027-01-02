use std::time::Duration;

use plugin_harness::{
   Api,
   App,
   Change,
   Channel,
   Event,
   Method,
   Server,
   scenario,
};
use serde_json::json;

fn read(channel: Channel) -> Api {
   Api::Other {
      method: Method::Get,
      path:   format!("/channels/{}", channel.id()),
   }
}

fn named(server: Server, channel: Channel, name: &str) -> serde_json::Value {
   json!({
      "id": channel.id().to_string(),
      "guild_id": server.id().to_string(),
      "type": 0,
      "name": name,
   })
}

/// A server with one of its channels hidden.
fn hidden(app: &App) -> (Server, Channel) {
   let server = app.server();
   let channel = server.channel();
   app.reply_with(read(channel), 200, &named(server, channel, "general"));
   app.channel_actions()[0].press(channel);
   assert_eq!(fed(app), [told("CHANNEL_DELETE", "general")]);
   (server, channel)
}

fn told(event: &str, name: &str) -> (String, String) {
   (event.to_owned(), name.to_owned())
}

/// The events the plugin fed Discord, with their channels' names.
fn fed(app: &App) -> Vec<(String, String)> {
   app.fed()
      .into_iter()
      .map(|(event, channel)| (event, channel["name"].as_str().unwrap().to_owned()))
      .collect()
}

/// Has Discord take what the plugin queued, which it does with its next event.
fn next_event(app: &App) {
   let server = app.server();
   let update = named(server, server.channel(), "other");
   assert!(app.takes(Event::ChannelUpdate, &update.to_string()));
}

scenario!(hides_a_channel_until_it_is_picked, |app| {
   let (server, channel) = hidden(app);
   assert_eq!(app.toasts(), [
      "Hid #general. Right-click the server to show it again"
   ]);
   let show = &app.server_actions()[0];
   assert!(show.shown_on(server));
   assert!(!show.shown_on(app.server()));

   app.reply_with(read(channel), 200, &named(server, channel, "news"));
   app.pick(0);
   show.press(server);
   assert_eq!(fed(app), [told("CHANNEL_UPDATE", "news")]);
   assert!(show.shown_on(server));
   next_event(app);
   assert!(!show.shown_on(server));
});

scenario!(
   leaves_a_channel_on_its_way_back_when_discord_lists_it,
   |app| {
      let (server, channel) = hidden(app);
      app.reply(read(channel), 500);
      app.pick(0);
      app.server_actions()[0].press(server);
      assert_eq!(fed(app), [told("CHANNEL_UPDATE", "general")]);

      app.change(Change::SignedIn);
      assert!(fed(app).is_empty());
      assert!(!app.server_actions()[0].shown_on(server));
   }
);

scenario!(shows_every_hidden_channel_at_once, |app| {
   let (server, channel) = hidden(app);
   let other = server.channel();
   app.reply_with(read(other), 200, &named(server, other, "art"));
   app.channel_actions()[0].press(other);
   drop(fed(app));

   // Renamed once while the first is read, and again before its own turn.
   app.event_before_reply(
      Event::ChannelUpdate,
      &named(server, channel, "news").to_string(),
   );
   app.reply_with(read(channel), 200, &named(server, channel, "talk"));
   app.pick(2);
   app.server_actions()[0].press(server);
   next_event(app);
   assert_eq!(fed(app), [
      told("CHANNEL_UPDATE", "art"),
      told("CHANNEL_UPDATE", "talk"),
   ]);
   next_event(app);
   assert!(!app.server_actions()[0].shown_on(server));
});

scenario!(hides_again_whenever_discord_lists_the_channels, |app| {
   let (server, _) = hidden(app);

   app.turn(false);
   assert_eq!(fed(app), [
      told("CHANNEL_UPDATE", "general"),
      told("CHANNEL_UPDATE", "general"),
   ]);
   app.turn(true);
   assert_eq!(fed(app), [told("CHANNEL_DELETE", "general")]);
   app.change(Change::SignedIn);
   assert_eq!(fed(app), [told("CHANNEL_DELETE", "general")]);
   app.change(Change::Joined {
      server: server.id(),
      ago:    Duration::ZERO,
   });
   assert_eq!(fed(app), [told("CHANNEL_DELETE", "general")]);
});

scenario!(keeps_an_update_for_when_the_channel_is_shown, |app| {
   let (server, channel) = hidden(app);
   let update = |channel| named(server, channel, "news").to_string();

   assert!(!app.takes(Event::ChannelUpdate, &update(channel)));
   assert!(app.takes(Event::ChannelUpdate, &update(server.channel())));
   app.reply(read(channel), 500);
   app.pick(0);
   app.server_actions()[0].press(server);
   assert_eq!(fed(app), [told("CHANNEL_UPDATE", "news")]);
});

scenario!(
   keeps_an_update_that_comes_while_the_channel_is_read,
   |app| {
      let (server, channel) = hidden(app);

      app.reply_with(read(channel), 200, &named(server, channel, "news"));
      app.event_before_reply(
         Event::ChannelUpdate,
         &named(server, channel, "general").to_string(),
      );
      app.pick(0);
      app.server_actions()[0].press(server);
      assert_eq!(fed(app), [told("CHANNEL_UPDATE", "general")]);
   }
);

scenario!(leaves_out_a_channel_that_is_gone, |app| {
   let (server, channel) = hidden(app);

   app.reply(read(channel), 404);
   app.pick(0);
   app.server_actions()[0].press(server);
   assert!(fed(app).is_empty());
   assert_eq!(
      app.toasts()[1],
      "#general was deleted, or you can't see it any more"
   );
   assert!(!app.server_actions()[0].shown_on(server));
});

scenario!(
   shows_the_channels_before_discord_answers_when_turned_off,
   |app| {
      let (_, channel) = hidden(app);

      app.reply(read(channel), 404);
      app.turn(false);
      assert_eq!(fed(app), [
         told("CHANNEL_UPDATE", "general"),
         told("CHANNEL_DELETE", "general"),
      ]);
      app.turn(true);
      assert_eq!(fed(app), [told("CHANNEL_DELETE", "general")]);
   }
);

scenario!(asks_every_account_before_a_channel_is_gone, |app| {
   let (server, channel) = hidden(app);
   let other = app.me() + 1;
   app.accounts(other, true);

   app.reply(read(channel), 403);
   app.pick(0);
   app.server_actions()[0].press(server);
   let asked = app.raw_requests();
   let asked = asked[asked.len() - 2..].iter().map(|request| request.user);
   assert_eq!(asked.collect::<Vec<_>>(), [Some(other), Some(app.me())]);
});

scenario!(leaves_out_a_topic_with_a_link, |app| {
   let server = app.server();
   let channel = server.channel();
   let bare = named(server, channel, "rules");
   let mut full = bare.clone();
   full["topic"] = json!("Read https://example.com first");
   app.reply_with(read(channel), 200, &full);

   app.channel_actions()[0].press(channel);
   assert_eq!(app.fed(), [("CHANNEL_DELETE".to_owned(), bare.clone())]);
   app.pick(0);
   app.server_actions()[0].press(server);
   assert_eq!(app.fed(), [("CHANNEL_UPDATE".to_owned(), bare)]);
});

scenario!(hides_no_category, |app| {
   let server = app.server();
   let category = server.channel();
   let mut answer = named(server, category, "Text Channels");
   answer["type"] = json!(4);
   app.reply_with(read(category), 200, &answer);
   app.channel_actions()[0].press(category);

   assert!(fed(app).is_empty());
   assert_eq!(app.toasts(), [
      "Only a server's channels can be hidden, not categories, threads or DMs"
   ]);
});

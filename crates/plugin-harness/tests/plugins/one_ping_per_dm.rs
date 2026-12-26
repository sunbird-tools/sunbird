use phoenix_runtime::Tweak;
use plugin_harness::{
   Change,
   Event,
   Message,
   scenario,
};

scenario!(pings_once_until_the_dm_is_read, |app| {
   let user = app.user().id();
   for id in [900, 901, 902] {
      assert!(app.receive(Event::MessageCreate, &Message::new(id).by(user)).is_some());
   }
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(901), Tweak::SilenceAlert(902)]);

   app.change(Change::Read {
      channel: 1,
      message: 902,
   });
   let _ = app.receive(Event::MessageCreate, &Message::new(903).by(user));
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(901), Tweak::SilenceAlert(902)]);
   let _ = app.receive(Event::MessageCreate, &Message::new(904).by(user));
   assert!(app.tweaks().contains(&Tweak::SilenceAlert(904)));
});

scenario!(reading_an_older_message_leaves_the_dm_unread, |app| {
   let _ = app.receive(Event::MessageCreate, &Message::new(900));
   let _ = app.receive(Event::MessageCreate, &Message::new(901));
   app.change(Change::Read {
      channel: 1,
      message: 900,
   });
   let _ = app.receive(Event::MessageCreate, &Message::new(902));
   assert!(app.tweaks().contains(&Tweak::SilenceAlert(902)));
});

scenario!(leaves_servers_and_other_dms_alone, |app| {
   let server = app.server();
   for id in [900, 901] {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).in_server(server));
   }
   let _ = app.receive(Event::MessageCreate, &Message::new(902).in_channel(2));
   let _ = app.receive(Event::MessageCreate, &Message::new(903).in_channel(3));
   assert_eq!(app.tweaks(), []);
});

scenario!(only_the_picked_kind_of_dm_pings_once, |app| {
   app.setting("channelToAffect").pick("user_dm");
   for id in [900, 901] {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).in_group_dm(2));
   }
   assert_eq!(app.tweaks(), []);

   app.setting("channelToAffect").pick("group_dm");
   let _ = app.receive(Event::MessageCreate, &Message::new(902).in_group_dm(2));
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(902)]);
});

scenario!(mentions_ping_every_time_when_allowed, |app| {
   let _ = app.receive(Event::MessageCreate, &Message::new(900).in_group_dm(2));
   app.setting("allowMentions").switch(true);
   app.setting("allowEveryone").switch(true);

   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(901).in_group_dm(2).mentioning_you(),
   );
   let _ = app.receive(
      Event::MessageCreate,
      &Message::new(902).in_group_dm(2).mentioning_everyone(),
   );
   assert_eq!(app.tweaks(), []);
   let _ = app.receive(Event::MessageCreate, &Message::new(903).in_group_dm(2));
   assert_eq!(app.tweaks(), [Tweak::SilenceAlert(903)]);
});

use plugin_harness::{
   Event,
   Message,
   scenario,
};

scenario!(suppresses_mass_mentions_by_default, |app| {
   let message = Message::new(900)
      .saying("@everyone @here <@&12345> heads up")
      .mentioning_everyone()
      .mentioning_roles(&[12_345, 67_890]);

   for event in [Event::MessageCreate, Event::MessageUpdate] {
      let shown = app
         .receive(event, &message)
         .expect("Discord takes the message");

      assert!(!shown.mentions_everyone());
      assert!(shown.mention_roles().is_empty());
      assert_eq!(shown.content(), "@everyone @here <@&12345> heads up");
   }

   for key in ["everyone", "here", "roles"] {
      app.setting(key).switch(false);
   }
   let kept = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");
   assert!(kept.mentions_everyone());
   assert_eq!(kept.mention_roles(), [12_345, 67_890]);
});

scenario!(distinguishes_everyone_and_here, |app| {
   app.setting("here").switch(false);

   let everyone = Message::new(902)
      .saying("@everyone check this")
      .mentioning_everyone();
   let here = Message::new(903)
      .saying("@here check this")
      .mentioning_everyone();
   let both = Message::new(904)
      .saying("@everyone @here check this")
      .mentioning_everyone();

   assert!(
      !app
         .receive(Event::MessageCreate, &everyone)
         .expect("Discord takes everyone")
         .mentions_everyone()
   );
   assert!(
      app.receive(Event::MessageCreate, &here)
         .expect("Discord takes here")
         .mentions_everyone()
   );
   assert!(
      app.receive(Event::MessageCreate, &both)
         .expect("Discord takes both")
         .mentions_everyone()
   );

   app.setting("everyone").switch(false);
   app.setting("here").switch(true);

   assert!(
      app.receive(Event::MessageCreate, &everyone)
         .expect("Discord takes everyone")
         .mentions_everyone()
   );
   assert!(
      !app
         .receive(Event::MessageCreate, &here)
         .expect("Discord takes here")
         .mentions_everyone()
   );
   assert!(
      app.receive(Event::MessageCreate, &both)
         .expect("Discord takes both")
         .mentions_everyone()
   );
});

scenario!(respects_exempt_servers_when_scope_is_except, |app| {
   let allowed_guild = app.server();
   let other_guild = app.server();
   app.restart();

   app.setting("scope").pick("except");
   let key = format!("server-{}", allowed_guild.id());
   let key: &'static str = Box::leak(key.into_boxed_str());
   app.setting(key).switch(true);

   let in_exempt_guild = Message::new(905)
      .in_server(allowed_guild)
      .in_channel(999)
      .saying("@everyone")
      .mentioning_everyone()
      .mentioning_roles(&[42]);
   let blocked = Message::new(906)
      .in_server(other_guild)
      .in_channel(999)
      .saying("@everyone")
      .mentioning_everyone()
      .mentioning_roles(&[42]);

   let shown_guild = app
      .receive(Event::MessageCreate, &in_exempt_guild)
      .expect("exempt guild message");
   assert!(shown_guild.mentions_everyone());
   assert_eq!(shown_guild.mention_roles(), [42]);

   let shown_blocked = app
      .receive(Event::MessageCreate, &blocked)
      .expect("non-exempt message");
   assert!(!shown_blocked.mentions_everyone());
   assert!(shown_blocked.mention_roles().is_empty());

   // Switching scope back to "all" suppresses every server again.
   app.setting("scope").pick("all");
   let shown_after = app
      .receive(Event::MessageCreate, &in_exempt_guild)
      .expect("suppressed again");
   assert!(!shown_after.mentions_everyone());
   assert!(shown_after.mention_roles().is_empty());
});

scenario!(
   parses_channel_mentions_links_and_ids_without_false_positives,
   |app| {
      let guild = app.server();
      let by_mention = guild.channel();
      let by_link = guild.channel();
      let by_msg_link = guild.channel();
      let by_id = guild.channel();
      let other = guild.channel();
      let fake_guild_id = 777_001u64;
      let fake_msg_id = 888_002u64;

      app.setting("exemptChannels").text(&format!(
         "<#{}> https://discord.com/channels/{fake_guild_id}/{};\n\
       https://canary.discord.com/channels/{fake_guild_id}/{}/{fake_msg_id}?foo=1, {}\n\
       <@&999001> <@999002> https://example.com/channels/1/999003 0 <#bad>",
         by_mention.id(),
         by_link.id(),
         by_msg_link.id(),
         by_id.id(),
      ));

      for (i, ch) in [by_mention, by_link, by_msg_link, by_id]
         .into_iter()
         .enumerate()
      {
         let msg = Message::new(910 + i as u64)
            .in_server(guild)
            .in_channel(ch.id())
            .saying("@everyone")
            .mentioning_everyone();
         assert!(
            app.receive(Event::MessageCreate, &msg)
               .expect("exempt channel")
               .mentions_everyone()
         );
      }

      for (i, ch_id) in [
         other.id(),
         fake_guild_id,
         fake_msg_id,
         999_001,
         999_002,
         999_003,
      ]
      .into_iter()
      .enumerate()
      {
         let msg = Message::new(920 + i as u64)
            .in_server(guild)
            .in_channel(ch_id)
            .saying("@everyone")
            .mentioning_everyone();
         assert!(
            !app
               .receive(Event::MessageCreate, &msg)
               .expect("non-exempt channel")
               .mentions_everyone()
         );
      }
   }
);

scenario!(
   parses_role_mentions_and_ids_and_ignores_other_tokens,
   |app| {
      app.setting("exemptRoles")
         .text("<@&200> 300; <#400> <@500> <@!600> https://discord.com/channels/1/700 0 <@&bad>");

      let message = Message::new(930)
         .saying("<@&100> <@&200> <@&300>")
         .mentioning_roles(&[100, 200, 300, 400, 500, 600, 700]);

      let shown = app
         .receive(Event::MessageCreate, &message)
         .expect("Discord takes the message");

      assert_eq!(shown.mention_roles(), [200, 300]);
   }
);

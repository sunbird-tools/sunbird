use phoenix_runtime::{
   Decoration,
   GuildMember,
   OwnerCrown,
   Rendered,
   wasm::decorations::members::{
      self,
      guild_for_channel,
   },
};
use plugin_harness::{
   App,
   Event,
   Message,
   Server,
   User,
   scenario,
};
use serde_json::json;

const NO_TAGS: [&str; 0] = [];

fn chat(app: &App, message: u64) -> Vec<String> {
   app.decorations(Decoration::MessageAuthor, message)
      .iter()
      .map(Rendered::text)
      .collect()
}

fn beside(app: &App, server: Server, user: User) -> Vec<String> {
   app.member_decorations(server, user)
      .iter()
      .map(Rendered::text)
      .collect()
}

/// What the host can draw at `spot` without asking the plugin.
fn published(spot: Decoration, guild: u64, user: u64) -> Option<Vec<Rendered>> {
   let member = GuildMember { guild, user };
   Some(members::published(spot, member, OwnerCrown::Unknown)?.labels)
}

/// What the plugin draws beside `user` before it has read anything for them.
fn first_drawn(server: Server, user: User) -> Vec<Rendered> {
   let member = GuildMember {
      guild: server.id(),
      user:  user.id(),
   };
   phoenix_runtime::wasm_decorate_member(member, OwnerCrown::Unknown).labels
}

/// The labels the host holds for `user`, none being an answer as well.
fn assert_published(server: Server, user: User, tags: &[&str]) {
   for spot in [Decoration::GuildMemberName, Decoration::MessageAuthor] {
      let labels = published(spot, server.id(), user.id()).expect("prepared");
      let labels = labels.iter().map(Rendered::text).collect::<Vec<_>>();
      assert_eq!(labels, tags, "{spot:?}");
   }
}

/// Leaves `user` to be asked about, which is not the same as having no label.
fn assert_unpublished(server: Server, user: User) {
   for spot in [Decoration::GuildMemberName, Decoration::MessageAuthor] {
      assert_eq!(published(spot, server.id(), user.id()), None, "{spot:?}");
   }
}

/// Discord can paint both rows before it has a member to put in SQLite.
fn draw_without_member(app: &App, server: Server, user: User) {
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(server),
   );
   assert_eq!(
      phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, 900),
      []
   );
   assert_eq!(first_drawn(server, user), []);
   // Only a retry reads the messages table, once the initial reads are done.
   app.wait_until("a retry without a member", |app| app.message_queries() > 0);
   assert!(!app.requested_redraw(Decoration::MessageAuthor, 900));
   assert!(!app.requested_redraw(Decoration::GuildMemberName, user.id()));
}

fn assert_late_admin(app: &App, server: Server, user: User) {
   assert!(app.requested_redraw(Decoration::MessageAuthor, 900));
   assert!(app.requested_redraw(Decoration::GuildMemberName, user.id()));
   assert_eq!(chat(app, 900), ["ADMIN"]);
   assert_eq!(beside(app, server, user), ["ADMIN"]);
}

scenario!(redraws_rows_first_seen_during_a_guild_read, |app| {
   let server = app.server();
   let (first, second) = (app.user(), app.user());
   for (id, user) in [(899, first), (900, second)] {
      app.gateway(
         Event::MessageCreate,
         &Message::new(id)
            .by(user.id())
            .in_server(server)
            .with_member_roles(&[10]),
      );
   }
   // Both assignments are known. Only the first row needs to read the
   // role table, but every row painted before it returns needs a redraw.
   server.role(10, 1 << 3);
   app.during_next_query(move || {
      assert_eq!(first_drawn(server, second), []);
      assert_eq!(
         phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, 900),
         []
      );
   });
   assert_eq!(first_drawn(server, first), []);
   app.wait_until("the first member's role table", |app| {
      app.requested_redraw(Decoration::GuildMemberName, first.id())
   });
   assert_late_admin(app, server, second);
   assert_eq!(beside(app, server, first), ["ADMIN"]);
   assert_eq!(app.raw_requests(), []);
});

scenario!(updates_visible_rows_as_the_member_list_streams_in, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   draw_without_member(app, server, user);
   let guild = server.id().to_string();
   let member =
      |roles: &[&str]| json!({"member": {"user": {"id": user.id().to_string()}, "roles": roles}});
   app.gateway_json(
      Event::GuildMemberListUpdate,
      &json!({"guild_id": guild, "ops": [{"op": "SYNC", "range": [0, 1], "items": [
         {"group": {"id": "online", "count": 1}}, member(&["10"])
      ]}]})
      .to_string(),
   );
   assert_late_admin(app, server, user);
   app.gateway_json(
      Event::GuildMemberListUpdate,
      &json!({"guild_id": guild, "ops": [{"op": "UPDATE", "index": 1, "item": member(&[])}]})
         .to_string(),
   );
   assert_published(server, user, &[]);
   assert_eq!(chat(app, 900), NO_TAGS);
   assert_eq!(beside(app, server, user), NO_TAGS);
});

scenario!(
   uses_a_member_chunk_before_painting_only_in_its_server,
   |app| {
      let (server, other) = (app.server(), app.server());
      let (admin, moderator) = (app.user(), app.user());
      server.role(10, 1 << 3);
      server.role(11, 1 << 13);
      other.role(10, 1 << 3);
      other.member(admin);
      // Put a moderator at the end of a full chunk so truncation is visible.
      let mut members = vec![json!({"user": {"id": admin.id().to_string()}, "roles": ["10"]})];
      members.extend(
         (0..998)
            .map(|n| json!({"user": {"id": (100_000 + n).to_string()}, "roles": ["12", "13"]})),
      );
      members.push(json!({"user": {"id": moderator.id().to_string()}, "roles": ["11"]}));
      app.gateway_json(
         Event::GuildMembersChunk,
         &json!({"guild_id": server.id().to_string(), "members": members}).to_string(),
      );
      assert_eq!(beside(app, server, admin), ["ADMIN"]);
      assert_eq!(beside(app, server, moderator), ["MOD"]);
      assert_eq!(beside(app, other, admin), NO_TAGS);
      assert_eq!(app.raw_requests(), []);
   }
);

scenario!(old_roles_only_label_messages_up_to_their_own, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   let channel = server.channel().open().id();
   let message = |id| Message::new(id).by(user.id()).in_channel(channel);
   app.draw_message(&message(900).with_member_roles(&[10]));
   assert_eq!(chat(app, 900), ["ADMIN"]);
   app.draw_message(&message(899));
   assert_eq!(chat(app, 899), ["ADMIN"]);
   app.draw_message(&message(901));
   assert_eq!(chat(app, 901), NO_TAGS);
   assert_eq!(beside(app, server, user), NO_TAGS);
   assert_unpublished(server, user);

   server.member(user).roles(&[10]);
   assert_eq!(beside(app, server, user), ["ADMIN"]);
   assert_eq!(chat(app, 901), ["ADMIN"]);
   assert_published(server, user, &["ADMIN"]);
});

scenario!(uses_initial_permissions_on_the_first_draw, |app| {
   for event in [Event::Ready, Event::InitialGuild, Event::GuildCreate] {
      let server = app.server();
      let (owner, admin) = (app.user(), app.user());
      let guild = json!({
         "id": server.id().to_string(),
         "properties": {"owner_id": owner.id().to_string()},
         "roles": [{"id": "10", "permissions": "8"}],
         "members": [{"user": {"id": admin.id().to_string()}, "roles": ["10"]}]
      });
      let payload = if matches!(event, Event::Ready) {
         json!({"user": {"id": app.me().to_string()}, "guilds": [guild]})
      } else {
         guild
      };
      app.gateway_json(event, &payload.to_string());
      for (user, expected) in [(admin, "ADMIN"), (owner, "OWNER")] {
         let items = first_drawn(server, user);
         assert_eq!(items.len(), 1, "{event:?} {expected}");
         assert_eq!(items[0].text(), expected);
      }
   }
   assert_eq!(app.raw_requests(), []);
});

scenario!(publishes_a_whole_chunk_before_any_row_renders, |app| {
   let server = app.server();
   let other = app.server();
   let user = app.user();
   let guild = server.id();
   let channel = server.channel().id();
   let first = user.id();
   let member = Decoration::GuildMemberName;
   let chat = Decoration::MessageAuthor;
   app.gateway_json(
      Event::GuildCreate,
      &json!({
         "id":guild.to_string(), "channels":[{"id":channel.to_string()}],
         "roles":[{"id":"11","permissions":"8"},{"id":"12","permissions":"8192"}]
      })
      .to_string(),
   );
   let people = (0..1000)
      .map(|i| {
         json!({"user":{"id":(first+i).to_string()},
      "roles":[if i%2==0 {"11"} else {"12"}]})
      })
      .collect::<Vec<_>>();
   app.gateway_json(
      Event::GuildMembersChunk,
      &json!({"guild_id":guild.to_string(),"members":people}).to_string(),
   );
   assert_eq!(guild_for_channel(channel), Some(guild));
   for i in 0..1000 {
      for spot in [member, chat] {
         let items = published(spot, guild, first + i).expect("prepared on receipt");
         assert_eq!(items.len(), 1);
         assert_eq!(items[0].text(), if i % 2 == 0 { "ADMIN" } else { "MOD" });
      }
   }
   assert!(published(chat, other.id(), first).is_none());
   assert!(published(chat, 0, first).is_none());
   app.setting("members").switch(false);
   assert_eq!(published(member, guild, first), Some(vec![]));
   assert_eq!(published(chat, guild, first).unwrap()[0].text(), "ADMIN");
   app.setting("members").switch(true);
   app.gateway_json(
      Event::GuildMemberUpdate,
      &json!({
         "guild_id":guild.to_string(),"user":{"id":first.to_string()},"roles":[]
      })
      .to_string(),
   );
   for spot in [member, chat] {
      assert_eq!(published(spot, guild, first), Some(vec![]));
      assert_eq!(
         published(spot, guild, first + 2).unwrap()[0].text(),
         "ADMIN"
      );
   }
   app.restart();
   assert!(published(member, guild, first + 2).is_none());
   assert_eq!(app.message_queries(), 0);
   assert_eq!(app.raw_requests(), []);
});

scenario!(prepares_cached_ownership_and_roles_on_startup, |app| {
   let server = app.server();
   let (owner, admin) = (app.user(), app.user());
   server.set_owner(owner.id());
   server.role(10, 8);
   app.restart();
   let labels = |user: User, crown| {
      let member = GuildMember {
         guild: server.id(),
         user:  user.id(),
      };
      members::published(Decoration::GuildMemberName, member, crown)
         .expect("prepared")
         .labels
   };
   assert_eq!(labels(owner, OwnerCrown::Unknown)[0].text(), "OWNER");
   app.setting("iconMode").switch(true);
   assert_eq!(labels(owner, OwnerCrown::Drawn), []);
   assert_eq!(labels(owner, OwnerCrown::Absent)[0].icons().count(), 1);
   let msg = Message::new(900)
      .by(admin.id())
      .in_server(server)
      .with_member_roles(&[10]);
   app.gateway(Event::MessageCreate, &msg);
   assert_eq!(labels(admin, OwnerCrown::Unknown)[0].text(), "ADMIN");
   assert_eq!(app.raw_requests(), []);
});

scenario!(
   uses_initial_members_and_later_chunks_for_the_same_role,
   |app| {
      let server = app.server();
      server.role(10, 1 << 3);
      for event in [
         Event::InitialGuild,
         Event::GuildCreate,
         Event::GuildMembersChunk,
      ] {
         let user = app.user();
         let key = if matches!(event, Event::GuildMembersChunk) {
            "guild_id"
         } else {
            "id"
         };
         app.gateway_json(
            event,
            &json!({(key): server.id().to_string(), "members": [
               {"user_id": user.id().to_string(), "roles": ["10"]}
            ]})
            .to_string(),
         );
         assert_eq!(beside(app, server, user), ["ADMIN"]);
      }
   }
);

scenario!(
   corrects_an_old_drawn_role_from_newer_cached_history,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(10, 1 << 3);
      let message = |id| Message::new(id).by(user.id()).in_server(server);
      app.draw_message(&message(900).with_member_roles(&[10]));
      assert_eq!(chat(app, 900), ["ADMIN"]);
      app.cache_message(&message(901).with_member_roles(&[]));
      app.wait_until("check for a newer role snapshot", |app| {
         app.message_queries() > 0
      });
      assert_eq!(chat(app, 900), NO_TAGS);
      assert_eq!(beside(app, server, user), NO_TAGS);
   }
);

scenario!(fills_known_authors_from_late_drawn_roles, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   draw_without_member(app, server, user);
   app.draw_message(
      &Message::new(900)
         .by(user.id())
         .in_server(server)
         .with_member_roles(&[10]),
   );
   app.wait_until("late roles on a known author", |app| {
      app.requested_redraw(Decoration::MessageAuthor, 900)
   });
   assert_eq!(chat(app, 900), ["ADMIN"]);
   assert_eq!(beside(app, server, user), NO_TAGS);
});

scenario!(rechecks_member_rows_written_several_seconds_late, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   draw_without_member(app, server, user);
   app.wait_until("a second retry", |app| app.message_queries() > 1);
   server.member(user).roles(&[10]);
   app.wait_until("the member store catches up", |app| {
      app.requested_redraw(Decoration::GuildMemberName, user.id())
   });
   assert_late_admin(app, server, user);
});

scenario!(
   fills_missing_roles_from_cached_messages_in_the_same_guild,
   |app| {
      let (server, other) = (app.server(), app.server());
      let (first, second) = (app.user(), app.user());
      server.role(10, 1 << 3);
      server.role(11, 1 << 13);
      server.member(first).roles(&[10]);
      assert_eq!(beside(app, server, first), ["ADMIN"]);
      let message = |id, guild| Message::new(id).by(second.id()).in_server(guild);
      app.draw_message(&message(900, server));
      app.cache_message(&message(900, server).with_member_roles(&[10]));
      app.cache_message(&message(901, server).with_member_roles(&[11]));
      app.cache_message(&message(902, other).with_member_roles(&[]));
      assert_eq!(first_drawn(server, second), []);
      assert_eq!(
         phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, 900),
         []
      );
      app.wait_until("a cached message fills the missing roles", |app| {
         app.requested_redraw(Decoration::MessageAuthor, 900)
      });
      assert_eq!(chat(app, 900), ["MOD"]);
      assert_eq!(beside(app, server, second), NO_TAGS);
      assert_eq!(app.raw_requests(), []);
   }
);

scenario!(
   scopes_cached_roles_by_channel_when_guild_is_missing,
   |app| {
      let (server, other) = (app.server(), app.server());
      let (admin, revoked) = (app.user(), app.user());
      let channel = server.channel().id();
      server.role(10, 1 << 3);
      let message = |id, user: User, roles: &[u64]| {
         Message::new(id)
            .by(user.id())
            .in_channel(channel)
            .with_member_roles(roles)
      };
      app.cache_message(&message(900, admin, &[10]));
      app.cache_message(&message(901, admin, &[]).in_channel(other.channel().id()));
      app.cache_message(&message(902, admin, &[]).in_channel(app.dm().id()));
      app.cache_message(&message(903, admin, &[]).in_server(other));
      app.cache_message(&message(904, revoked, &[10]).in_server(server));
      app.cache_message(&message(905, revoked, &[]));

      // The drawn messages carry no roles of their own.
      for (id, user) in [(898, admin), (899, revoked)] {
         app.cache_message(&Message::new(id).by(user.id()).in_channel(channel));
         assert_eq!(
            phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, id),
            []
         );
      }
      app.wait_until("cached member roles", |app| {
         [898, 899]
            .iter()
            .all(|&id| app.requested_redraw(Decoration::MessageAuthor, id))
      });
      assert_eq!(chat(app, 898), ["ADMIN"]);
      assert_eq!(chat(app, 899), NO_TAGS);
      assert_eq!(app.raw_requests(), []);
   }
);

scenario!(
   prefers_newer_history_until_the_member_record_arrives,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(10, 1 << 3);
      server.role(11, 1 << 13);
      let draw = |id, roles: &[u64]| {
         app.draw_message(
            &Message::new(id)
               .by(user.id())
               .in_server(server)
               .with_member_roles(roles),
         );
         chat(app, id)
      };
      assert_eq!(draw(900, &[10]), ["ADMIN"]);
      assert_eq!(draw(902, &[11]), ["MOD"]);
      assert_eq!(draw(901, &[10]), ["MOD"]);
      assert_eq!(beside(app, server, user), NO_TAGS);
      server.member(user).roles(&[]);
      assert_eq!(draw(903, &[10]), NO_TAGS);
      assert_eq!(beside(app, server, user), NO_TAGS);
      assert_eq!(chat(app, 900), NO_TAGS);
   }
);

scenario!(history_and_edits_cannot_restore_revoked_roles, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   server.member(user).roles(&[]);
   let message = |id, roles: &[u64]| {
      Message::new(id)
         .by(user.id())
         .in_server(server)
         .with_member_roles(roles)
   };
   app.draw_message(&message(900, &[10]));
   assert_eq!(chat(app, 900), NO_TAGS);
   app.gateway(Event::MessageCreate, &message(901, &[10]));
   assert_eq!(chat(app, 900), ["ADMIN"]);
   app.gateway(Event::MessageCreate, &message(902, &[]));
   app.gateway(Event::MessageUpdate, &message(900, &[10]));
   assert_eq!(chat(app, 900), NO_TAGS);
   assert_eq!(beside(app, server, user), NO_TAGS);
});

scenario!(
   a_new_message_supplies_roles_for_previously_blank_rows,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(10, 1 << 3);
      draw_without_member(app, server, user);
      app.gateway(
         Event::MessageCreate,
         &Message::new(901)
            .by(user.id())
            .in_server(server)
            .with_member_roles(&[10]),
      );
      assert_late_admin(app, server, user);
      assert!(!app.requested_redraw(Decoration::MessageAuthor, 901));
      assert_eq!(chat(app, 901), ["ADMIN"]);
   }
);

scenario!(
   keeps_the_same_person_separate_in_each_server_and_private_chat,
   |app| {
      let (first, second) = (app.server(), app.server());
      let user = app.user();
      first.set_owner(user.id());
      first.role(10, 1 << 3);
      first.member(user).roles(&[10]);
      second.role(11, 1 << 13);
      second.member(user).roles(&[11]);

      let channel = first.channel().open();
      app.cache_message(&Message::new(900).by(user.id()).in_channel(channel.id()));
      assert_eq!(beside(app, first, user), ["OWNER"]);
      let other = second.channel().open();
      app.gateway(
         Event::MessageCreate,
         &Message::new(901)
            .by(user.id())
            .in_server(second)
            .in_channel(other.id()),
      );
      assert_eq!(beside(app, second, user), ["MOD"]);
      assert_eq!(chat(app, 901), ["MOD"]);
      assert_eq!(chat(app, 900), ["OWNER"]);

      let dm = app.dm_with(user).open();
      app.cache_message(&Message::new(902).by(user.id()).in_channel(dm.id()));
      assert_eq!(chat(app, 902), NO_TAGS);
      for spot in [
         Decoration::MemberName,
         Decoration::AuthorName,
         Decoration::GuildMemberName,
      ] {
         assert_eq!(app.decorations(spot, user.id()), []);
      }
      assert_eq!(beside(app, first, user), ["OWNER"]);
      assert_eq!(app.raw_requests(), []);
   }
);

scenario!(
   shows_a_tag_when_the_message_arrives_in_the_cache_late,
   |app| {
      let server = app.server();
      let channel = server.channel().open();
      let user = app.user();
      server.set_owner(user.id());
      server.member(user);
      let before = app.message_queries();
      app.cache_message_late(&Message::new(903).by(user.id()).in_channel(channel.id()));
      assert_eq!(
         phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, 903),
         []
      );
      app.wait_until("a redraw after the missing message arrives", |app| {
         app.requested_redraw(Decoration::MessageAuthor, 903)
      });
      assert!(app.message_queries() - before >= 2);
      assert_eq!(chat(app, 903), ["OWNER"]);
   }
);

scenario!(
   shows_a_tag_when_a_message_is_drawn_before_its_author_is_known,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(10, 1 << 3);
      server.member(user).roles(&[10]);
      assert_eq!(beside(app, server, user), ["ADMIN"]);
      for (id, event) in [(900, Event::MessageCreate), (901, Event::MessageUpdate)] {
         assert_eq!(
            phoenix_runtime::wasm_decorate(Decoration::MessageAuthor, id),
            []
         );
         // It says nothing about the member that isn't known already.
         app.gateway(event, &Message::new(id).by(user.id()).in_server(server));
         assert!(app.requested_redraw(Decoration::MessageAuthor, id));
         assert_eq!(chat(app, id), ["ADMIN"]);
      }
   }
);

scenario!(picks_the_highest_permission_across_roles, |app| {
   let server = app.server();
   server.role(10, 1 << 3);
   server.role(11, 1 << 28);
   server.role(12, 1 << 40);
   server.role(13, 1 << 22);
   let roles = [13, 12, 11, 10];
   for (n, tag) in ["VC MOD", "MOD", "STAFF", "ADMIN"].into_iter().enumerate() {
      let user = app.user();
      server.member(user).roles(&roles[..=n]);
      assert_eq!(beside(app, server, user), [tag]);
   }
   let ordinary = app.user();
   server.member(ordinary);
   assert_eq!(beside(app, server, ordinary), NO_TAGS);
});

scenario!(
   can_show_only_the_owner_without_falling_back_to_lower_ranks,
   |app| {
      let server = app.server();
      let owner = app.user();
      server.set_owner(owner.id());
      server.member(owner);
      let others = [
         (app.user(), "admin", "ADMIN", 3),
         (app.user(), "staff", "STAFF", 28),
         (app.user(), "mod", "MOD", 13),
         (app.user(), "vcMod", "VC MOD", 22),
      ];
      let mut roles = Vec::new();
      for (user, _, _, bit) in others.into_iter().rev() {
         server.role(bit, 1 << bit);
         roles.push(bit);
         server.member(user).roles(&roles);
      }
      for user in std::iter::once(owner).chain(others.map(|(user, ..)| user)) {
         app.gateway(
            Event::MessageCreate,
            &Message::new(user.id()).by(user.id()).in_server(server),
         );
      }
      for (user, key, tag, _) in others {
         assert_eq!(beside(app, server, user), [tag]);
         assert_eq!(chat(app, user.id()), [tag]);
         app.setting(key).switch(false);
         assert_eq!(beside(app, server, user), NO_TAGS);
         assert_eq!(chat(app, user.id()), NO_TAGS);
      }
      assert_eq!(beside(app, server, owner), ["OWNER"]);
      assert_eq!(chat(app, owner.id()), ["OWNER"]);
      app.setting("iconMode").switch(true);
      for (user, ..) in others {
         assert_eq!(beside(app, server, user), NO_TAGS);
         assert_eq!(chat(app, user.id()), NO_TAGS);
      }
      assert_eq!(app.member_decorations(server, owner)[0].icons().count(), 1);
      assert_eq!(
         app.decorations(Decoration::MessageAuthor, owner.id())[0]
            .icons()
            .count(),
         1
      );
      app.setting("owner").switch(false);
      assert_eq!(beside(app, server, owner), NO_TAGS);
      assert_eq!(chat(app, owner.id()), NO_TAGS);
      app.setting("admin").switch(true);
      assert_eq!(beside(app, server, others[0].0), ["ADMIN"]);
   }
);

scenario!(
   skips_only_a_duplicate_owner_icon_in_the_member_list,
   |app| {
      let server = app.server();
      let (owner, admin) = (app.user(), app.user());
      server.set_owner(owner.id());
      server.member(owner);
      server.role(10, 1 << 3);
      server.member(admin).roles(&[10]);
      app.gateway(
         Event::MessageCreate,
         &Message::new(900).by(owner.id()).in_server(server),
      );
      let row = |user, crown| app.member_row(server, user, crown);
      assert_eq!(row(owner, OwnerCrown::Drawn)[0].text(), "OWNER");
      app.setting("iconMode").switch(true);
      assert_eq!(row(owner, OwnerCrown::Drawn), []);
      assert_eq!(
         app.decorations(Decoration::MessageAuthor, 900)[0]
            .icons()
            .count(),
         1
      );
      assert_eq!(row(admin, OwnerCrown::Drawn)[0].icons().count(), 1);
      for crown in [OwnerCrown::Absent, OwnerCrown::Unknown] {
         assert_eq!(row(owner, crown)[0].icons().count(), 1);
      }
      assert_eq!(row(owner, OwnerCrown::Drawn), []);
   }
);

scenario!(refreshes_both_places_when_permissions_change, |app| {
   let server = app.server();
   let user = app.user();
   server.role(10, 1 << 3);
   server.member(user).roles(&[10]);
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(server),
   );
   assert_eq!(chat(app, 900), ["ADMIN"]);
   assert_eq!(beside(app, server, user), ["ADMIN"]);
   assert_published(server, user, &["ADMIN"]);

   let guild = server.id().to_string();
   app.gateway_json(
      Event::GuildRoleUpdate,
      &json!({"guild_id": guild, "role": {"id": "10", "permissions": "8192"}}).to_string(),
   );
   assert_published(server, user, &["MOD"]);
   assert_eq!(chat(app, 900), ["MOD"]);
   assert_eq!(beside(app, server, user), ["MOD"]);
   app.gateway_json(
      Event::GuildMemberUpdate,
      &json!({"guild_id": guild, "user": {"id": user.id().to_string()}, "roles": []}).to_string(),
   );
   assert_published(server, user, &[]);
   assert_eq!(chat(app, 900), NO_TAGS);
   assert_eq!(beside(app, server, user), NO_TAGS);
});

scenario!(labels_a_new_member_once_their_role_is_created, |app| {
   let server = app.server();
   let user = app.user();
   let guild = server.id().to_string();
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(server),
   );
   app.gateway_json(
      Event::GuildMemberAdd,
      &json!({"guild_id": guild, "user": {"id": user.id().to_string()}, "roles": ["10"]})
         .to_string(),
   );
   assert_eq!(chat(app, 900), NO_TAGS);
   assert_eq!(beside(app, server, user), NO_TAGS);
   app.gateway_json(
      Event::GuildRoleCreate,
      &json!({"guild_id": guild, "role": {"id": "10", "permissions": "8"}}).to_string(),
   );
   assert_published(server, user, &["ADMIN"]);
   assert_eq!(chat(app, 900), ["ADMIN"]);
   assert_eq!(beside(app, server, user), ["ADMIN"]);
   assert_eq!(app.raw_requests(), []);
});

scenario!(moves_the_label_when_ownership_changes, |app| {
   let server = app.server();
   let (former, next) = (app.user(), app.user());
   server.set_owner(former.id());
   server.member(former);
   server.member(next);
   assert_eq!(beside(app, server, former), ["OWNER"]);
   assert_eq!(beside(app, server, next), NO_TAGS);
   assert_published(server, former, &["OWNER"]);
   assert_published(server, next, &[]);

   app.gateway_json(
      Event::GuildUpdate,
      &json!({"id": server.id().to_string(), "owner_id": next.id().to_string()}).to_string(),
   );
   assert_published(server, former, &[]);
   assert_published(server, next, &["OWNER"]);
   assert_eq!(beside(app, server, former), NO_TAGS);
   assert_eq!(beside(app, server, next), ["OWNER"]);
});

scenario!(
   respects_role_deletion_and_reloads_members_on_reconnect,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(10, 1 << 3);
      server.member(user).roles(&[10]);
      assert_eq!(beside(app, server, user), ["ADMIN"]);

      app.gateway_json(
         Event::GuildRoleDelete,
         &json!({"guild_id": server.id().to_string(), "role_id": "10"}).to_string(),
      );
      assert_published(server, user, &[]);
      assert_eq!(beside(app, server, user), NO_TAGS);

      // A reconnect must consult the current cache even for a previously seen
      // user.
      server.role(11, 1 << 22);
      server.member(user).roles(&[11]);
      app.gateway_json(
         Event::Ready,
         &json!({"user": {"id": app.me().to_string()}}).to_string(),
      );
      assert_unpublished(server, user);
      assert_eq!(beside(app, server, user), ["VC MOD"]);
   }
);

scenario!(
   stops_applying_everyone_permissions_when_a_member_leaves,
   |app| {
      let server = app.server();
      let user = app.user();
      server.role(server.id(), 1 << 13);
      server.member(user);
      app.gateway(
         Event::MessageCreate,
         &Message::new(900).by(user.id()).in_server(server),
      );
      assert_eq!(chat(app, 900), ["MOD"]);
      assert_published(server, user, &["MOD"]);
      app.gateway_json(
         Event::GuildMemberRemove,
         &json!({"guild_id": server.id().to_string(), "user": {"id": user.id().to_string()}})
            .to_string(),
      );
      assert_published(server, user, &[]);
      assert_eq!(chat(app, 900), NO_TAGS);
      assert_eq!(beside(app, server, user), NO_TAGS);
   }
);

scenario!(forgets_the_longest_unseen_members_of_a_huge_server, |app| {
   let server = app.server();
   let [oldest, departed, bot, active] = [(); 4].map(|()| app.user());
   let guild = server.id().to_string();
   server.role(10, 1 << 3);
   server.set_owner(bot.id());
   for user in [oldest, departed] {
      server.member(user).roles(&[10]);
      assert_eq!(beside(app, server, user), ["ADMIN"]);
   }
   app.gateway_json(
      Event::GuildMemberRemove,
      &json!({"guild_id": guild, "user": {"id": departed.id().to_string()}}).to_string(),
   );
   app.gateway_json(
      Event::GuildMemberUpdate,
      &json!({
         "guild_id": guild, "user": {"id": bot.id().to_string(), "bot": true}, "roles": []
      })
      .to_string(),
   );
   let first = active.id() + 1;
   let chunk = |users: std::ops::Range<u64>| {
      let members = std::iter::once(active.id())
         .chain(users)
         .map(|id| json!({"user": {"id": id.to_string()}, "roles": ["10"]}))
         .collect::<Vec<_>>();
      app.gateway_json(
         Event::GuildMembersChunk,
         &json!({"guild_id": guild, "members": members}).to_string(),
      );
   };
   chunk(first..first + 16_000);
   assert_published(server, oldest, &["ADMIN"]);
   assert_published(server, bot, &[]);
   // Fills the plugin's index without evicting anything from the host's.
   chunk(first + 16_000..first + 16_380);
   assert_unpublished(server, oldest);
   assert_published(server, active, &["ADMIN"]);
   // An owner is known without a record, and still is a bot.
   assert_published(server, bot, &[]);
   assert_eq!(beside(app, server, oldest), ["ADMIN"]);
   // The members table still has this one.
   assert_published(server, departed, &[]);
   assert_eq!(beside(app, server, departed), NO_TAGS);
});

scenario!(keeps_one_place_when_the_client_lacks_the_other, |app| {
   let server = app.server();
   let user = app.user();
   server.set_owner(user.id());
   for (lacking, names, headers) in [
      (Decoration::MessageAuthor, vec!["OWNER"], vec![]),
      (Decoration::GuildMemberName, vec![], vec!["OWNER"]),
   ] {
      app.lack_decoration(lacking);
      app.restart();
      app.gateway(
         Event::MessageCreate,
         &Message::new(900).by(user.id()).in_server(server),
      );
      assert_eq!(beside(app, server, user), names, "without {lacking:?}");
      assert_eq!(chat(app, 900), headers, "without {lacking:?}");
   }
});

scenario!(changes_the_label_and_each_display_independently, |app| {
   let server = app.server();
   let user = app.user();
   server.set_owner(user.id());
   server.role(10, 1 << 3);
   server.member(user).roles(&[10]);
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(server),
   );
   app.setting("ownerText").text("Founder");
   app.setting("ownerTagColor").text("#1234ab");
   assert_eq!(chat(app, 900), ["Founder"]);
   for rendered in [
      app.member_decorations(server, user),
      app.decorations(Decoration::MessageAuthor, 900),
   ] {
      assert_eq!(rendered[0].color(), Some(0xFFFF_FFFF));
      assert_eq!(rendered[0].tint, Some(0xFF12_34AB));
      assert_eq!(rendered[0].icons().count(), 0);
   }
   app.setting("chat").switch(false);
   assert_eq!(chat(app, 900), NO_TAGS);
   assert_eq!(beside(app, server, user), ["Founder"]);
   app.setting("chat").switch(true);
   app.setting("members").switch(false);
   assert_eq!(beside(app, server, user), NO_TAGS);
   assert_eq!(chat(app, 900), ["Founder"]);
   app.setting("owner").switch(false);
   assert_eq!(chat(app, 900), NO_TAGS);
});

scenario!(keeps_separate_tag_and_icon_colors_across_restarts, |app| {
   let server = app.server();
   let owner = app.user();
   server.set_owner(owner.id());
   server.member(owner);
   let palette = || {
      phoenix_runtime::plugins()
         .into_iter()
         .find(|plugin| plugin.name == "staff-tag")
         .unwrap()
         .settings
         .into_iter()
         .map(|setting| setting.key)
         .filter(|key| key.ends_with("Color"))
         .collect::<Vec<_>>()
   };
   let tags = [
      "ownerTagColor",
      "adminTagColor",
      "staffTagColor",
      "modTagColor",
      "vcModTagColor",
   ];
   let icons = [
      "ownerColor",
      "adminColor",
      "staffColor",
      "modColor",
      "vcModColor",
   ];
   let row = || app.member_decorations(server, owner).remove(0);

   assert_eq!(palette(), tags);
   app.setting("ownerTagColor").text("#1234ab");
   app.setting("iconMode").switch(true);
   assert_eq!(palette(), icons);
   assert_eq!(row().icons().next().unwrap().color, Some(0xFFF3_BA2F));
   app.setting("ownerColor").text("#ef9876");
   app.restart();
   assert_eq!(palette(), icons);
   assert_eq!(row().icons().next().unwrap().color, Some(0xFFEF_9876));
   app.setting("iconMode").switch(false);
   assert_eq!(palette(), tags);
   assert_eq!(row().tint, Some(0xFF12_34AB));
   app.setting("iconMode").switch(true);
   assert_eq!(row().icons().next().unwrap().color, Some(0xFFEF_9876));
});

scenario!(
   switches_between_compact_tags_and_five_distinct_icons,
   |app| {
      let server = app.server();
      let owner = app.user();
      server.set_owner(owner.id());
      server.member(owner);
      let mut people = vec![(owner, "OWNER", 0xFFF3_BA2F)];
      for (role, bit, name, tint) in [
         (10, 3, "ADMIN", 0xFFE8_1225),
         (11, 28, "STAFF", 0xFF8D_50F1),
         (12, 13, "MOD", 0xFF12_71E8),
         (13, 22, "VC MOD", 0xFF0A_865B),
      ] {
         let member = app.user();
         server.role(role, 1 << bit);
         server.member(member).roles(&[role]);
         people.push((member, name, tint));
      }
      for &(user, name, _) in &people {
         app.gateway(
            Event::MessageCreate,
            &Message::new(user.id()).by(user.id()).in_server(server),
         );
         let row = &app.member_decorations(server, user)[0];
         assert_eq!(row.text(), name);
         assert_eq!(row.color(), Some(0xFFFF_FFFF));
         assert_eq!(row.tint, Some(0xFF58_65F2));
         assert_eq!(
            app.decorations(Decoration::MessageAuthor, user.id())[0].tint,
            row.tint
         );
         assert!(row.icons().next().is_none());
      }
      app.setting("iconMode").switch(true);
      let mut shapes = std::collections::HashSet::new();
      for &(user, name, tint) in &people {
         let member = &app.member_decorations(server, user)[0];
         let header = &app.decorations(Decoration::MessageAuthor, user.id())[0];
         assert_eq!(member.pieces, header.pieces);
         assert_eq!(member.text(), name, "fallback when SVGs aren't available");
         assert_eq!(member.icons().count(), 1);
         let icon = member.icons().next().unwrap();
         assert_eq!(icon.color, Some(tint));
         assert_eq!(icon.color, member.tint);
         assert_eq!(icon.color, header.tint);
         assert!(icon.frames[0].starts_with("<svg"));
         assert!(shapes.insert(icon.frames[0].clone()));
      }
      app.setting("ownerText").text("");
      assert_eq!(app.member_decorations(server, owner)[0].icons().count(), 1);
      app.setting("iconMode").switch(false);
      assert_eq!(beside(app, server, owner), NO_TAGS);
      assert_eq!(app.raw_requests(), []);
   }
);

scenario!(hides_a_bot_in_every_server_once_one_tells, |app| {
   let (server, other) = (app.server(), app.server());
   server.role(10, 1 << 3);
   for (id, cached) in [(900, false), (902, true)] {
      let bot = app.user();
      app.gateway_json(
         Event::GuildMembersChunk,
         &json!({"guild_id": server.id().to_string(), "members": [
            {"user_id": bot.id().to_string(), "roles": ["10"]}
         ]})
         .to_string(),
      );
      app.gateway(
         Event::MessageCreate,
         &Message::new(id).by(bot.id()).in_server(server),
      );
      assert_published(server, bot, &["ADMIN"]);
      assert_eq!(chat(app, id), ["ADMIN"]);

      let elsewhere = Message::new(id + 1).by_bot(bot.id()).in_server(other);
      if cached {
         app.cache_message(&elsewhere);
         assert_eq!(chat(app, id + 1), NO_TAGS);
      } else {
         app.gateway(Event::MessageCreate, &elsewhere);
      }
      assert_published(server, bot, &[]);
      assert!(app.requested_redraw(Decoration::MessageAuthor, id));
      assert_eq!(chat(app, id), NO_TAGS);
   }
});

scenario!(hides_bots_and_the_account_when_asked, |app| {
   let server = app.server();
   server.set_owner(app.me());
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(app.me()).in_server(server),
   );
   assert_eq!(chat(app, 900), ["OWNER"]);
   app.setting("hideSelf").switch(true);
   assert_eq!(chat(app, 900), NO_TAGS);

   let bot = app.user();
   let guild = app.server();
   guild.role(10, 1 << 3);
   guild.member(bot).roles(&[10]);
   app.gateway_json(
      Event::MessageCreate,
      &json!({
         "id": "901", "guild_id": guild.id().to_string(), "channel_id": guild.channel().id().to_string(),
         "author": {"id": bot.id().to_string(), "bot": true}, "member": {"roles": ["10"]}
      }).to_string(),
   );
   assert_eq!(chat(app, 901), NO_TAGS);
   app.setting("hideBots").switch(false);
   assert_eq!(chat(app, 901), ["ADMIN"]);
});

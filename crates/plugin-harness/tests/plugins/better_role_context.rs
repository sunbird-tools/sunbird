use plugin_harness::{
   Api,
   App,
   Change,
   Method,
   RoleAction,
   scenario,
};

fn row<'app>(app: &'app App, label: &str) -> RoleAction<'app> {
   app.role_actions()
      .into_iter()
      .find(|row| row.label() == label)
      .unwrap_or_else(|| panic!("no {label} row"))
}

/// Has the plugin read the roles made since it started, as it does when a
/// role's menu opens.
fn read_roles(app: &App, role: u64) {
   let color = row(app, "Copy Role Color");
   app.wait_until("the roles are read", |_| color.shown_on(role));
}

scenario!(copies_the_color_of_a_role_that_has_one, |app| {
   let server = app.server();
   let plain = server.role("Plain", 0, None);
   let blue = server.role("Blue", 0x00_58_F2, None);
   read_roles(app, blue);
   let color = row(app, "Copy Role Color");

   assert!(!color.shown_on(plain));
   color.press(blue);

   assert_eq!(app.copied(), ["#0058F2"]);
});

scenario!(knows_a_color_the_moment_a_role_takes_it, |app| {
   let role = app.server().role("Plain", 0, None);

   app.change(Change::RoleColored { role, color: 1 });

   assert!(row(app, "Copy Role Color").shown_on(role));
});

scenario!(forgets_a_role_that_is_deleted, |app| {
   let server = app.server();
   let role = server.role("Blue", 1, None);
   read_roles(app, role);

   app.change(Change::RoleDeleted { role });

   assert!(!row(app, "Copy Role Color").shown_on(role));
   assert_ne!(server.role("Red", 0, None), role);
});

scenario!(views_the_icon_of_a_role_in_the_picked_format, |app| {
   let server = app.server();
   let blue = server.role("Blue", 1, None);
   let starred = server.role("Starred", 1, Some("abc"));
   read_roles(app, starred);
   app.setting("iconFormat").pick("webp");
   let icon = row(app, "View Role Icon");

   assert!(!icon.shown_on(blue));
   icon.press(starred);

   assert_eq!(app.viewed(), [format!(
      "https://cdn.discordapp.com/role-icons/{starred}/abc.webp?size=1024"
   )]);
});

scenario!(lists_the_members_of_a_role, |app| {
   let server = app.server();
   let role = server.role("Blue", 0, None);
   app.reply_with(
      Api::Other {
         method: Method::Get,
         path:   format!("/guilds/{}/roles/{role}/member-ids", server.id()),
      },
      200,
      &["11", "12"],
   );

   row(app, "View Role Members").press(role);

   let page = app.page();
   assert_eq!(page.title(), "Blue");
   assert_eq!(page.markups(), ["<@11>", "<@12>"]);
});

scenario!(lists_no_more_members_than_it_says, |app| {
   let server = app.server();
   let role = server.role("Blue", 0, None);
   let members = (0..101).map(|id: u32| id.to_string()).collect::<Vec<_>>();
   app.reply_with(
      Api::Other {
         method: Method::Get,
         path:   format!("/guilds/{}/roles/{role}/member-ids", server.id()),
      },
      200,
      &members,
   );

   row(app, "View Role Members").press(role);

   assert_eq!(app.page().markups().len(), 100);
});

scenario!(says_when_the_answer_lists_no_members, |app| {
   let server = app.server();
   let role = server.role("Blue", 0, None);
   app.reply_with(
      Api::Other {
         method: Method::Get,
         path:   format!("/guilds/{}/roles/{role}/member-ids", server.id()),
      },
      200,
      &"nobody",
   );

   row(app, "View Role Members").press(role);

   assert_eq!(app.toasts(), ["Couldn't load this role's members"]);
});

scenario!(says_when_the_members_cannot_be_read, |app| {
   let role = app.server().role("Blue", 0, None);

   row(app, "View Role Members").press(role);

   assert_eq!(app.toasts(), ["Couldn't load this role's members"]);
});

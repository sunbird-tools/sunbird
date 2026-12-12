use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Host,
   User,
   scenario,
};

/// Noon UTC, so the date reads the same in every time zone the checks run in.
const MARCH_2021: &str = "2021-03-12T12:00:00.000000+00:00";

fn on_phone(app: &App) -> bool {
   matches!(app.host(), Host::Android | Host::Ios)
}

/// What the plugin says about `user`: its profile section on phones, the toast
/// its menu row shows on desktop. Empty when it says nothing.
fn said(app: &App, user: User) -> Vec<String> {
   if on_phone(app) {
      return app
         .decorations(Decoration::ProfileSection, user.id())
         .iter()
         .map(|drawn| drawn.text())
         .collect();
   }
   let row = app.user_action();
   if !row.shown_on(user) {
      return Vec::new();
   }
   row.press(user);
   app.toasts()
}

scenario!(shows_when_a_friendship_started, |app| {
   let friend = app.user();
   friend.friend_since(MARCH_2021);
   app.restart();

   let said = said(app, friend);
   assert_eq!(said.len(), 1);
   assert!(
      said[0].starts_with("Friends since 12 Mar 2021 ("),
      "said {said:?}"
   );
   assert!(said[0].ends_with(" years)"), "said {said:?}");
});

scenario!(leaves_out_how_long_when_asked, |app| {
   let friend = app.user();
   friend.friend_since(MARCH_2021);
   app.setting("showDuration").switch(false);
   app.restart();

   assert_eq!(said(app, friend), ["Friends since 12 Mar 2021"]);
});

scenario!(shows_pending_requests_both_ways, |app| {
   let theirs = app.user();
   let ours = app.user();
   theirs.requested_on(MARCH_2021, true);
   ours.requested_on(MARCH_2021, false);
   app.setting("showDuration").switch(false);
   app.restart();

   assert_eq!(said(app, theirs), [
      "They sent you a friend request on 12 Mar 2021"
   ]);
   let expected = if on_phone(app) {
      vec!["You sent a friend request on 12 Mar 2021"]
   } else {
      // Toasts pile up across presses.
      vec![
         "They sent you a friend request on 12 Mar 2021",
         "You sent a friend request on 12 Mar 2021",
      ]
   };
   assert_eq!(said(app, ours), expected);
});

scenario!(hides_requests_when_asked, |app| {
   let theirs = app.user();
   theirs.requested_on(MARCH_2021, true);
   app.setting("showRequests").switch(false);
   app.restart();

   assert!(said(app, theirs).is_empty());
});

scenario!(says_nothing_about_strangers_or_blocked_users, |app| {
   let stranger = app.user();
   let blocked = app.user();
   blocked.blocked_since(MARCH_2021);
   app.restart();

   assert!(said(app, stranger).is_empty());
   assert!(said(app, blocked).is_empty());
});

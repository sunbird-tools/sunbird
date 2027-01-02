use std::time::{
   SystemTime,
   UNIX_EPOCH,
};

use phoenix_runtime::CommandOutcome;
use plugin_harness::{
   Api,
   Method,
   scenario,
};
use serde_json::{
   Value,
   json,
};

const SUMMARY: &str = "2 active quests · 1 ready to claim · 400 Orbs listed";
const FOOTER: &str = "Read-only. Progress comes from your normal Discord activity.";
const ACTIVE_VIEW: [&str; 9] = [
   "Your quests",
   SUMMARY,
   "Watch a stream",
   "Watch video · 12m 32s of 30m (42%)",
   "In progress · 200 Orbs · No deadline listed · Other options: Play on desktop",
   "Play a game",
   "Play on desktop · 0s of 15m (0%)",
   "Available · 50 Orbs · No deadline listed",
   FOOTER,
];
const READY_VIEW: [&str; 6] = [
   "Your quests",
   SUMMARY,
   "Ready quest",
   "Play on desktop · Done",
   "Ready to claim · 150 Orbs · No deadline listed",
   FOOTER,
];

fn quests_request() -> Api {
   Api::Other {
      method: Method::Get,
      path:   "/quests/@me".to_owned(),
   }
}

/// How the board words the time since 2020-01-08T00:00:00Z.
fn since_rewards_ended() -> String {
   const REWARDS_ENDED: u64 = 1_578_441_600;
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .expect("the clock is past 1970")
      .as_secs();
   let hours = (now - REWARDS_ENDED) / 3600;
   match (hours / 24, hours % 24) {
      (days, 0) => format!("{days}d"),
      (days, hours) => format!("{days}d {hours}h"),
   }
}

/// Two open quests, one ready to claim and one expired, in the order Discord
/// lists them. Only the expired quest turns on the clock.
fn quests() -> Value {
   json!({
      "quests": [
         {
            "id": "old",
            "config": {
               "messages": { "quest_name": "Old quest" },
               "expires_at": "2020-01-01T00:00:00Z",
               "rewards_config": {
                  "rewards": [{ "orb_quantity": 999, "messages": { "name": "999 Orbs" } }],
               },
               "task_config_v2": { "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } } },
            },
         },
         {
            "id": "ready",
            "config": {
               "messages": { "quest_name": "Ready quest" },
               "rewards_config": {
                  "rewards": [{ "orb_quantity": 150, "messages": { "name": "150 Orbs" } }],
               },
               "task_config_v2": { "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } } },
            },
            "user_status": {
               "enrolled_at": "2026-01-01T00:00:00Z",
               "completed_at": "2026-01-02T00:00:00Z",
               "progress": { "PLAY_ON_DESKTOP": { "value": 900 } },
            },
         },
         {
            "id": "watch",
            "config": {
               "messages": { "quest_name": "Watch a stream" },
               "rewards_config": {
                  "rewards": [{ "orb_quantity": 200, "messages": { "name": "200 Orbs" } }],
               },
               "task_config_v2": {
                  "tasks": {
                     "WATCH_VIDEO": { "target": 1800 },
                     "PLAY_ON_DESKTOP": { "target": 900 },
                  },
               },
            },
            "user_status": {
               "enrolled_at": "2026-01-01T00:00:00Z",
               "progress": { "WATCH_VIDEO": { "value": 752 } },
            },
         },
         {
            "id": "game",
            "config": {
               "messages": { "quest_name": "Play a game" },
               "rewards_config": {
                  "rewards": [{ "orb_quantity": 50, "messages": { "name": "50 Orbs" } }],
               },
               "task_config_v2": { "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } } },
            },
         },
      ],
   })
}

scenario!(shows_open_quests_from_its_command, |app| {
   app.reply_with(quests_request(), 200, &quests());

   assert_eq!(app.command("quests", ""), CommandOutcome::Nothing);

   let page = app.page();
   assert_eq!(page.title(), "Discord Quests");
   assert_eq!(page.buttons(), ["Active", "Ready", "Orbs", "All", "Refresh"]);
   assert_eq!(page.texts(), ACTIVE_VIEW);
});

scenario!(switches_views_from_its_buttons, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", ""));

   app.page().press(1);
   assert_eq!(app.page().texts(), READY_VIEW);

   app.page().press(2);
   assert_eq!(app.page().texts(), ACTIVE_VIEW);

   app.page().press(3);
   let page = app.page();
   let all = page.texts();
   assert_eq!(all.len(), 15);
   assert_eq!(all[0], "Your quests");
   assert_eq!(all[1], SUMMARY);
   assert_eq!(all[11], "Old quest");
   assert!(all[13].starts_with("Expired · 999 Orbs · Ended "));
   assert!(all[13].ends_with(" ago"));
   assert_eq!(all[14], FOOTER);

   app.page().press(0);
   assert_eq!(app.page().texts(), ACTIVE_VIEW);
});

scenario!(takes_a_view_from_its_command, |app| {
   app.reply_with(quests_request(), 200, &quests());

   drop(app.command("quests", "ready"));

   assert_eq!(app.page().texts(), READY_VIEW);
});

scenario!(opens_the_board_from_its_setting, |app| {
   app.setting("open").press();
   assert_eq!(app.toasts(), [
      "Discord Quests: Discord isn't ready for this account yet. Try again once it has finished \
       loading."
   ]);

   app.reply_with(quests_request(), 200, &quests());
   app.setting("open").press();

   assert_eq!(app.page().title(), "Discord Quests");
   assert_eq!(app.page().texts(), ACTIVE_VIEW);
});

scenario!(refreshes_the_board_from_discord, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", ""));

   app.reply_with(quests_request(), 200, &json!({ "quests": [] }));
   app.page().press(4);
   assert_eq!(app.page().texts(), [
      "Your quests",
      "0 active quests · 0 ready to claim",
      "No active quests. Quests you have not started or finished show up here.",
      FOOTER
   ]);

   app.page().press(3);
   assert_eq!(
      app.page().texts()[2],
      "Discord did not return any quests for this account."
   );
});

scenario!(opens_a_new_board_after_it_was_closed, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", ""));
   assert_eq!(app.page().texts(), ACTIVE_VIEW);

   app.page().dismiss();
   // A board the plugin still held would be redrawn on Ready instead of
   // opening again.
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", "ready"));

   assert_eq!(app.page().title(), "Discord Quests");
   assert_eq!(app.page().texts(), READY_VIEW);
});

scenario!(lists_the_tasks_a_quest_needs_all_of, |app| {
   app.reply_with(quests_request(), 200, &json!({
      "quests": [{
         "id": "both",
         "config": {
            "messages": { "quest_name": "Do both" },
            "rewards_config": {
               "rewards": [{ "orb_quantity": 100, "messages": { "name": "100 Orbs" } }],
            },
            "task_config_v2": {
               "join_operator": "and",
               "tasks": {
                  "WATCH_VIDEO": { "target": 600 },
                  "PLAY_ON_DESKTOP": { "target": 900 },
               },
            },
         },
         "user_status": {
            "enrolled_at": "2026-01-01T00:00:00Z",
            "progress": { "WATCH_VIDEO": { "value": 600 } },
         },
      }],
   }));

   drop(app.command("quests", ""));

   assert_eq!(
      app.page().texts()[4],
      "In progress · 100 Orbs · No deadline listed · Also needed: Play on desktop 0s of 15m (0%)"
   );
});

scenario!(drops_a_reward_once_claiming_has_ended, |app| {
   app.reply_with(quests_request(), 200, &json!({
      "quests": [{
         "id": "late",
         "config": {
            "messages": { "quest_name": "Late quest" },
            "expires_at": "2020-01-01T00:00:00Z",
            "rewards_config": {
               "rewards_expire_at": "2020-01-08T00:00:00Z",
               "rewards": [{ "orb_quantity": 150, "messages": { "name": "150 Orbs" } }],
            },
            "task_config_v2": { "tasks": { "PLAY_ON_DESKTOP": { "target": 900 } } },
         },
         "user_status": {
            "enrolled_at": "2019-12-01T00:00:00Z",
            "completed_at": "2019-12-02T00:00:00Z",
            "progress": { "PLAY_ON_DESKTOP": { "value": 900 } },
         },
      }],
   }));

   drop(app.command("quests", "ready"));
   assert_eq!(app.page().texts()[1], "0 active quests · 0 ready to claim");

   // The hour can turn while the board is drawn.
   let before = since_rewards_ended();
   app.page().press(3);
   let after = since_rewards_ended();
   let page = app.page();
   let shown = page.texts()[4];
   assert!(
      [before, after]
         .iter()
         .any(|span| shown == format!("Expired · 150 Orbs · Ended {span} ago")),
      "{shown}"
   );
});

scenario!(shows_the_quests_of_the_account_switched_to, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", "all"));

   app.reply_with(quests_request(), 200, &json!({ "quests": [] }));
   app.switch_to(42);
   app.wait_until("the board asking again", |app| app.requests().len() == 2);

   assert_eq!(
      app.page().texts()[2],
      "Discord did not return any quests for this account."
   );
});

scenario!(asks_again_when_the_account_switches_before_the_answer, |app| {
   app.reply_with(quests_request(), 200, &quests());
   app.switch_before_reply(42);

   drop(app.command("quests", ""));

   assert_eq!(app.requests(), [quests_request(), quests_request()]);
   let asked = app.raw_requests();
   let asked = asked.iter().map(|request| request.user);
   assert_eq!(asked.collect::<Vec<_>>(), [Some(app.me()), Some(42)]);
   assert_eq!(app.page().texts(), ACTIVE_VIEW);
});

scenario!(opens_a_new_board_when_a_refresh_meets_a_switch, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", "ready"));

   app.switch_before_reply(42);
   app.page().press(4);

   assert_eq!(app.requests().len(), 3);
   assert_eq!(app.page().texts(), READY_VIEW);
});

scenario!(shows_the_view_asked_for_last, |app| {
   app.reply_with(quests_request(), 200, &quests());
   app.command_before_reply("quests", "ready");

   // Its answer comes after the command's.
   app.setting("open").press();

   assert_eq!(app.requests().len(), 2);
   assert_eq!(app.page().texts(), READY_VIEW);
});

scenario!(says_when_discord_refuses_the_request, |app| {
   app.reply(quests_request(), 429);

   assert_eq!(app.command("quests", ""), CommandOutcome::Nothing);
   assert_eq!(app.toasts(), [
      "Discord Quests: Discord is rate limiting quest requests. Try again in a little while."
   ]);
});

scenario!(says_when_the_answer_lacks_quests, |app| {
   app.reply_with(quests_request(), 200, &json!({ "error": "nope" }));

   assert_eq!(app.command("quests", ""), CommandOutcome::Nothing);
   assert_eq!(app.toasts(), [
      "Discord Quests: Discord returned quest data in a format this plugin doesn't understand."
   ]);
});

scenario!(says_when_a_refresh_fails, |app| {
   app.reply_with(quests_request(), 200, &quests());
   drop(app.command("quests", ""));
   let before = app.page().texts().join("\n");

   app.reply(quests_request(), 500);
   app.page().press(4);

   assert_eq!(app.toasts(), [
      "Discord's quest service is having trouble (HTTP 500). Try again later."
   ]);
   assert_eq!(app.page().texts().join("\n"), before);
});

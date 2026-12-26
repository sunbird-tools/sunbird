use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Message,
   scenario,
};

const DISCORD_EPOCH: u64 = 1_420_070_400;
const DAY: u64 = 86_400;

/// A message sent `secs` after 1970 began.
const fn at(secs: u64) -> u64 {
   ((secs - DISCORD_EPOCH) * 1000) << 22
}

/// 2026-03-10, 10:30 UTC. No time zone has midnight in the minute before it, so
/// that minute is on the same day anywhere, March 9, 10 or 11.
const SENT: u64 = 1_773_138_600;

/// What the header says after the arrow.
fn shown(app: &App, message: &Message, id: u64) -> Option<String> {
   app.draw_message(message);
   let header = app.decorations(Decoration::MessageHeader, id);
   let [drawn] = header.as_slice() else {
      return None;
   };
   assert_eq!(drawn.pieces.len(), 2, "the arrow and the time");
   Some(drawn.text())
}

scenario!(a_reply_tells_when_its_message_was_sent, |app| {
   let reply = at(SENT);
   let on = |replied| shown(app, &Message::new(reply).replying_to(replied), reply).unwrap();

   let same_day = on(at(SENT - 60));
   assert!(same_day.ends_with("M") && same_day.contains(':'), "{same_day}");
   let last_week = on(at(SENT - 7 * DAY));
   assert!(
      ["Mar 2, ", "Mar 3, ", "Mar 4, "]
         .iter()
         .any(|day| last_week.starts_with(day)),
      "{last_week}"
   );
   let last_year = on(at(SENT - 365 * DAY));
   assert!(
      last_year.starts_with("Mar ") && last_year.contains(", 2025, "),
      "{last_year}"
   );
});

scenario!(a_message_that_is_no_reply_shows_nothing, |app| {
   let id = at(SENT);
   assert_eq!(shown(app, &Message::new(id), id), None);
});

scenario!(shows_24_hour_time, |app| {
   app.setting("hours24").switch(true);
   let reply = at(SENT);
   let text = shown(app, &Message::new(reply).replying_to(at(SENT - 60)), reply).unwrap();
   assert!(text.len() == 5 && !text.contains('M'), "{text}");
});

use phoenix_runtime::Decoration;
use plugin_harness::{
   Message,
   scenario,
};

/// 2026-03-10, 10:30 UTC. No time zone has midnight in the minute before it.
const SENT: u64 = 1_773_138_600;

/// A message sent `secs` after 1970 began.
const fn at(secs: u64) -> u64 {
   ((secs - 1_420_070_400) * 1000) << 22
}

scenario!(a_reply_tells_when_its_message_was_sent, |app| {
   let reply = at(SENT);
   let shown = |message: &Message| {
      app.draw_message(message);
      let drawn = app.decorations(Decoration::MessageReply, reply);
      drawn.iter().map(|drawn| drawn.text()).collect::<Vec<_>>()
   };
   let on = |sent| shown(&Message::new(reply).replying_to(at(sent)));

   let (minute, week) = (SENT - 60, SENT - 7 * 86_400);
   assert_eq!(on(minute), [format!("<t:{minute}:t>")]);
   assert_eq!(on(week), [format!("<t:{week}:d> <t:{week}:t>")]);
   assert!(shown(&Message::new(reply)).is_empty());
});

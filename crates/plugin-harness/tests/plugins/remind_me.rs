use plugin_harness::{
   Message,
   scenario,
};

scenario!(offers_the_delays, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Remind Me");
   assert!(row.shown_on(&Message::new(900)));
});

scenario!(confirms_a_reminder, |app| {
   app.action()
      .press_row(0, &Message::new(900).in_channel(500).saying("Buy milk"));
   assert_eq!(app.toasts(), ["Reminder set: in 10 minutes"]);
});

scenario!(confirms_tomorrow, |app| {
   app.action()
      .press_row(4, &Message::new(901).in_channel(500).saying("Call back"));
   assert_eq!(app.toasts(), ["Reminder set: tomorrow"]);
});

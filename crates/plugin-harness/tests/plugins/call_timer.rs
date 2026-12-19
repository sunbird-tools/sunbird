use plugin_harness::{
   Change,
   scenario,
};

scenario!(times_a_call_from_when_i_join, |app| {
   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });

   assert_eq!(app.panel(), None);
   let timer = app.voice_status().expect("the timer is drawn");
   // A slow run can read it a tick late.
   assert!(timer.starts_with("00:0"), "{timer}");
});

scenario!(clears_the_timer_when_i_leave, |app| {
   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });
   app.change(Change::Voice {
      user:    app.me(),
      channel: None,
   });

   assert_eq!(app.voice_status(), None);
});

scenario!(ignores_someone_else_joining, |app| {
   let other = app.user();

   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    other.id(),
      channel: Some(500),
   });

   assert_eq!(app.voice_status(), None);
});

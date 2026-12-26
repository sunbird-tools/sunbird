use std::time::Duration;

use plugin_harness::scenario;

const SIT: (u32, u32) = (3, 3);

scenario!(runs_to_the_pointer_and_sits_down_by_it, |app| {
   app.point_at((400.0, 16.0));
   app.elapse(Duration::from_secs(1));
   let ((x, _), cell) = app.sprite().expect("a cat");
   assert!((20.0..300.0).contains(&x), "{x}");
   assert!([(3, 0), (3, 1)].contains(&cell), "{cell:?} does not run right");

   app.wait_until("the cat sits down", |app| {
      app.sprite().is_some_and(|(_, cell)| cell == SIT)
   });
   let ((x, _), _) = app.sprite().expect("a cat");
   assert!((336.0..400.0).contains(&(x + 16.0)), "{x}");
});

scenario!(leaves_with_the_plugin, |app| {
   app.point_at((400.0, 16.0));
   app.elapse(Duration::from_secs(1));
   assert!(app.sprite().is_some());
   app.turn(false);
   assert_eq!(app.sprite(), None);
});

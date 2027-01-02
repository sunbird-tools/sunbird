use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(keeps_videos_playing, |app| {
   assert_eq!(app.tweaks(), [Tweak::MediaPip]);
});

scenario!(turns_it_off_with_the_plugin, |app| {
   app.turn(false);
   assert_eq!(app.tweaks(), []);
});

use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(animates_every_image, |app| {
   assert_eq!(app.tweaks(), [Tweak::AnimateImages]);
});

scenario!(leaves_them_still_with_the_plugin_off, |app| {
   app.turn(false);
   assert_eq!(app.tweaks(), []);
});

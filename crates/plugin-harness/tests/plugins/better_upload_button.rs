use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(uploads_with_one_click, |app| {
   assert_eq!(app.tweaks(), [Tweak::UploadClick]);
});

scenario!(opens_the_menu_with_the_plugin_off, |app| {
   app.turn(false);
   assert_eq!(app.tweaks(), []);
});

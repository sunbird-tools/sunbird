use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(raises_the_crop_zoom_to_4_times_until_set, |app| {
   assert_eq!(app.tweaks(), [Tweak::AvatarZoom(400)]);

   app.setting("cap").pick("1000");
   assert_eq!(app.tweaks(), [Tweak::AvatarZoom(1000)]);
});

scenario!(keeps_the_chosen_crop_zoom_after_a_restart, |app| {
   app.setting("cap").pick("300");
   app.restart();
   assert_eq!(app.tweaks(), [Tweak::AvatarZoom(300)]);
});

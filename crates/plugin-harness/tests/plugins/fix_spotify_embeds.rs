use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(starts_quiet, |app| {
   assert_eq!(app.tweaks(), [Tweak::SpotifyEmbedVolume(10)]);
});

scenario!(follows_the_slider, |app| {
   app.setting("volume").number(35.0);
   assert_eq!(app.tweaks(), [Tweak::SpotifyEmbedVolume(35)]);
   app.restart();
   assert_eq!(app.tweaks(), [Tweak::SpotifyEmbedVolume(35)]);
});

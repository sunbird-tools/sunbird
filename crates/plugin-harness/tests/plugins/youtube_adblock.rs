use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(filters_embeds, |app| {
   assert_eq!(app.tweaks(), [Tweak::YouTubeAdblock]);
});

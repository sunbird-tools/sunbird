use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(blocks_ads_and_unblocks_embeds, |app| {
   assert_eq!(app.tweaks(), [
      Tweak::YoutubeEmbedAds,
      Tweak::YoutubeEmbedUnblock
   ]);
});

scenario!(lets_the_ads_go_once_switched_off, |app| {
   app.setting("block-ads").switch(false);
   assert_eq!(app.tweaks(), [Tweak::YoutubeEmbedUnblock]);
});

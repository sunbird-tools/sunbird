use phoenix_runtime::{
   LinkApp,
   Tweak,
};
use plugin_harness::scenario;

scenario!(opens_links_in_the_apps_left_on, |app| {
   assert_eq!(app.tweaks(), [
      LinkApp::AppleMusic,
      LinkApp::Epic,
      LinkApp::Spotify,
      LinkApp::Steam,
      LinkApp::Tidal,
   ].map(Tweak::LinksIn));

   app.setting("steam").switch(false);

   assert!(!app.tweaks().contains(&Tweak::LinksIn(LinkApp::Steam)));
   assert_eq!(app.tweaks().len(), 4);
});

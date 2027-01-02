use plugin_harness::scenario;

const SWITCHES: [(&str, &str); 11] = [
   ("discover", "rail.discover"),
   ("composerApps", "composer.apps"),
   ("emoji", "composer.emoji"),
   ("stickers", "composer.stickers"),
   ("gifs", "composer.gifs"),
   ("speakMessage", "message.menu.tts"),
   ("messageApps", "message.menu.apps"),
   ("shareLink", "message.menu.share-link"),
   ("profileWishlist", "profile.wishlist"),
   ("profileStyles", "profile.styles"),
   ("profileShop", "profile.shop"),
];

fn sorted(mut hidden: Vec<String>) -> Vec<String> {
   hidden.sort();
   hidden
}

fn without(removed: &str) -> Vec<String> {
   sorted(
      SWITCHES
         .iter()
         .filter(|(_, id)| *id != removed)
         .map(|(_, id)| (*id).to_owned())
         .collect(),
   )
}

scenario!(each_switch_hides_and_restores_its_view, |app| {
   let all = sorted(SWITCHES.iter().map(|(_, id)| (*id).to_owned()).collect());
   assert_eq!(sorted(app.hidden()), all);

   for (key, id) in SWITCHES {
      app.setting(key).switch(false);
      assert_eq!(sorted(app.hidden()), without(id), "{key}");
      app.setting(key).switch(true);
      assert_eq!(sorted(app.hidden()), all, "{key}");
   }
});

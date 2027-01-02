use phoenix_runtime::LookError;
use plugin_harness::scenario;

scenario!(keeps_the_last_good_pack_until_discord_is_selected, |app| {
   let choose = app.setting("import");
   assert_eq!(app.emoji_count(), None);
   app.pick_emoji(Ok(3));
   choose.press();
   assert_eq!(app.emoji_count(), Some(3));
   assert!(choose.description().contains('3'));

   choose.press();
   assert_eq!(app.emoji_count(), Some(3));
   let why = "A ZIP entry exceeds 1 MiB";
   app.pick_emoji(Err(LookError::Failed(why.to_owned())));
   choose.press();
   assert!(choose.description().contains(why));
   assert_eq!(app.emoji_count(), Some(3));

   app.pick_emoji(Ok(42));
   choose.press();
   assert!(!choose.description().contains(why));
   assert_eq!(app.emoji_count(), Some(42));
   app.turn(false);
   assert_eq!(app.emoji_count(), None);
   app.turn(true);
   assert_eq!(app.emoji_count(), Some(42));

   app.setting("discord").press();
   assert_eq!(app.restart_requests(), 0);
   app.setting("restart").press();
   assert_eq!(app.restart_requests(), 1);
   app.setting("restore").press();
   assert_eq!(app.emoji_count(), Some(42));

   app.setting("discord").press();
   assert_eq!(app.emoji_count(), None);
   app.restart();
   assert_eq!(app.emoji_count(), None);
   app.setting("restore").press();
   assert_eq!(app.emoji_count(), Some(42));
});

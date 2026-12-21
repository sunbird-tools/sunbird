use plugin_harness::{
   Change,
   scenario,
};

scenario!(puts_favorite_emojis_first, |app| {
   app.favorite_emoji("smile");
   app.favorite_emoji("123456789012345678");
   app.change(Change::Settings);

   assert_eq!(app.favorite_emojis(), ["smile", "123456789012345678"]);
});

scenario!(puts_them_first_again_on_start, |app| {
   app.favorite_emoji("smile");
   app.restart();

   assert_eq!(app.favorite_emojis(), ["smile"]);
});

scenario!(refreshes_when_i_sign_in, |app| {
   app.favorite_emoji("smile");
   app.change(Change::SignedIn);

   assert_eq!(app.favorite_emojis(), ["smile"]);

   app.favorite_emoji("123456789012345678");
   app.change(Change::SignedIn);

   assert_eq!(app.favorite_emojis(), ["smile", "123456789012345678"]);
});

scenario!(leaves_the_order_alone_without_favorites, |app| {
   assert!(app.favorite_emojis().is_empty());
});

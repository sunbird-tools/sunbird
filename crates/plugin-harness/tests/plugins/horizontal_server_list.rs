use phoenix_runtime::{
   RowAlign,
   RowLook,
   Tweak,
};
use plugin_harness::scenario;

scenario!(row_follows_the_settings, |app| {
   let look = RowLook::default();
   assert_eq!(app.tweaks(), [Tweak::HorizontalServers(look)]);

   app.setting("position").pick("bottom");
   let look = RowLook {
      bottom: true,
      ..look
   };
   assert_eq!(app.tweaks(), [Tweak::HorizontalServers(look)]);

   app.setting("alignment").pick("center");
   let look = RowLook {
      align: RowAlign::Center,
      ..look
   };
   assert_eq!(app.tweaks(), [Tweak::HorizontalServers(look)]);

   app.setting("reverse").switch(true);
   let look = RowLook {
      reverse: true,
      ..look
   };
   assert_eq!(app.tweaks(), [Tweak::HorizontalServers(look)]);
});

use phoenix_runtime::Tweak;
use plugin_harness::{
   Host,
   scenario,
};

scenario!(stops_the_message_fade_until_switched_off, |app| {
   assert_eq!(app.tweaks(), [Tweak::NoAnimationMessageFade]);

   app.setting("messageFade").switch(false);

   assert_eq!(app.tweaks(), []);
});

scenario!(typing_dots_switch_independently_on_windows, |app| {
   if !matches!(app.host(), Host::Windows) {
      return;
   }
   app.setting("typingDots").switch(true);
   assert_eq!(app.tweaks(), [Tweak::NoAnimationMessageFade, Tweak::NoAnimationTypingDots]);
   app.setting("messageFade").switch(false);
   assert_eq!(app.tweaks(), [Tweak::NoAnimationTypingDots]);
   app.setting("typingDots").switch(false);
   assert_eq!(app.tweaks(), []);
});

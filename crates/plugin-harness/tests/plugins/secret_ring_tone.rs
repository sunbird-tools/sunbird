use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(holds_secret_ringtone_and_toggles_snow_halation, |app| {
   assert_eq!(app.tweaks(), [Tweak::SecretRingtone]);

   app.setting("onlySnow").switch(true);

   assert_eq!(app.tweaks(), [
      Tweak::SecretRingtone,
      Tweak::SecretRingtoneSnow
   ]);
});

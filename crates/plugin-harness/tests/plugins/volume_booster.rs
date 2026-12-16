use phoenix_runtime::{
   Tweak,
   native_scale::VolumeLimit,
};
use plugin_harness::scenario;

scenario!(each_multiplier_replaces_the_previous_limit, |app| {
   assert_eq!(app.tweaks(), [Tweak::NativeVoiceVolume(
      VolumeLimit::DEFAULT
   )]);
   for steps in 2..=10 {
      app.setting("multiplier").pick(&steps.to_string());
      let limit = VolumeLimit::from_steps(steps).unwrap();
      assert_eq!(app.tweaks(), [Tweak::NativeVoiceVolume(limit)]);
   }
});

scenario!(restart_restores_the_saved_multiplier, |app| {
   app.setting("multiplier").pick("5");
   app.restart();
   assert_eq!(app.tweaks(), [Tweak::NativeVoiceVolume(
      VolumeLimit::from_steps(5).unwrap()
   )]);
});

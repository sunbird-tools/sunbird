use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(hides_the_system_badge, |app| {
   assert_eq!(app.tweaks(), [Tweak::HideSystemBadge]);
});

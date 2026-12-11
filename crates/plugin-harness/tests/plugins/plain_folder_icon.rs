use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(holds_plain_folder_icons, |app| {
   assert_eq!(app.tweaks(), [Tweak::PlainFolderIcons]);
});

use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(opens_folders_in_a_column_beside_the_server_list, |app| {
   assert_eq!(app.tweaks(), [Tweak::FolderColumn]);
});

use std::{
   fs,
   io,
   path::PathBuf,
   thread,
   time::Duration,
};

use phoenix_runtime::{
   Chosen,
   Decoration,
};
use plugin_harness::{
   App,
   Channel,
   Event,
   Message,
   scenario,
};
use serde::Deserialize;

/// What the logger draws under message `id`, wherever this client takes it.
fn under(app: &App, id: u64) -> Vec<String> {
   [
      Decoration::MessageContentMarkup,
      Decoration::MessageContent,
      Decoration::MessageEdits,
   ]
   .into_iter()
   .flat_map(|spot| app.decorations(spot, id))
   .map(|rendered| rendered.text())
   .collect()
}

/// The logger's database, opened beside the plugin's own connection.
fn database() -> rusqlite::Connection {
   let dir = phoenix_runtime::state().unwrap().home.join("databases");
   let mut found = fs::read_dir(dir)
      .unwrap()
      .map(|file| file.unwrap().path())
      .filter(|path| {
         path
            .extension()
            .is_some_and(|extension| extension == "sqlite")
      });
   let path = found.next().expect("the logger has a database");
   assert!(found.next().is_none(), "more than one plugin database");
   rusqlite::Connection::open(path).unwrap()
}

/// Holds the write lock on the logger's database until dropped.
fn locked() -> rusqlite::Connection {
   let other = database();
   other.execute_batch("BEGIN IMMEDIATE").unwrap();
   other
}

fn edit(app: &App, id: u64) {
   let _ = app.receive(Event::MessageCreate, &Message::new(id).saying("first"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(id).saying("second"));
}

scenario!(saves_new_edits_and_keeps_unchanged_history, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   for id in [900, 901] {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).saying("first"));
      let _ = app.receive(Event::MessageUpdate, &Message::new(id).saying("second"));
   }
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("third"));
   app.restart();
   let changed = under(app, 900).join("");
   assert!(changed.contains("first") && changed.contains("second"));
   assert!(under(app, 901).iter().any(|text| text.contains("first")));
});

scenario!(keeps_a_message_a_placeholder_reuses_the_id_of, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());

   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
   assert!(app.receive(Event::MessageDelete, &Message::new(901)).is_none());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));

   assert!(under(app, 900).iter().any(|text| text.starts_with("Silently deleted")));
   assert!(app.toasts().iter().any(|toast| toast.contains("silent delete")));
});

scenario!(silent_delete_toast_can_be_switched_off, |app| {
   app.setting("toastSilentDelete").switch(false);
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());

   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
   assert!(app.receive(Event::MessageDelete, &Message::new(901)).is_none());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));

   assert!(under(app, 900).iter().any(|text| text.starts_with("Silently deleted")));
   assert!(app.toasts().is_empty());
});

scenario!(keep_edits_off_records_nothing, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("keepEdits").switch(false);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("first"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("second"));
   app.setting("keepEdits").switch(true);
   assert!(under(app, 900).is_empty());
   app.restart();
   assert!(under(app, 900).is_empty());
});

scenario!(keep_edits_off_leaves_earlier_history, |app| {
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("middle"));
   app.setting("keepEdits").switch(false);
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("last"));
   app.setting("keepEdits").switch(true);
   let history = under(app, 900).join("");
   assert!(history.contains("original") && !history.contains("middle"));
});

scenario!(keep_edits_off_still_saves_the_current_text, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("middle"));
   app.setting("keepEdits").switch(false);
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("last"));
   app.restart();
   app.setting("keepEdits").switch(true);
   // Drawing loads the saved row, whose text the next edit replaces.
   assert!(under(app, 900).join("").contains("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("newest"));
   let history = under(app, 900).join("");
   assert!(history.contains("last") && !history.contains("middle"));
});

scenario!(keep_edits_off_saves_text_edited_before_history_loads, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("middle"));
   app.setting("keepEdits").switch(false);
   app.restart();
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("last"));
   app.restart();
   app.setting("keepEdits").switch(true);
   assert!(under(app, 900).join("").contains("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("newest"));
   let history = under(app, 900).join("");
   assert!(history.contains("last") && !history.contains("middle"));
});

scenario!(keep_edits_off_saves_text_of_a_message_received_again, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("middle"));
   app.setting("keepEdits").switch(false);
   app.restart();
   // Back in memory without its history, and nothing has drawn it.
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("middle"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("last"));
   app.restart();
   app.setting("keepEdits").switch(true);
   assert!(under(app, 900).join("").contains("original"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("newest"));
   let history = under(app, 900).join("");
   assert!(history.contains("last") && !history.contains("middle"));
});

scenario!(keep_edits_off_still_restores_a_removed_attachment, |app| {
   app.setting("keepEdits").switch(false);
   let sent = Message::new(900).saying("look").file("cat.png");
   let _ = app.receive(Event::MessageCreate, &sent);
   let taken = app
      .receive(Event::MessageUpdate, &Message::new(900).saying("look"))
      .expect("the edit reaches Discord");
   assert_eq!(taken.files(), ["cat.png"]);
   app.setting("keepEdits").switch(true);
   assert!(under(app, 900).is_empty());
});

scenario!(drops_a_placeholder_for_a_message_it_never_saw, |app| {
   // A 2018 snowflake, long before the send.
   let placeholder = Message::new(901).saying("*_~`").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
});

scenario!(keeps_ordinary_and_switched_off_sends, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());
   // Text after a stale nonce is a real message, not a placeholder.
   let old = Message::new(902).saying("hi").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &old).is_some());

   app.setting("blockSilent").switch(false);
   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_some());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));
   assert!(under(app, 900).iter().all(|text| !text.starts_with("Silently")));
});

// The external plugin pin can still be the JSON-only version during rollout.
fn uses_database() -> bool {
   let logger = phoenix_runtime::plugins()
      .into_iter()
      .find(|plugin| plugin.name == "message-logger")
      .unwrap();
   if logger
      .header
      .version
      .as_deref()
      .is_some_and(|version| version.starts_with("0.4.") || version.starts_with("0.5."))
   {
      return false;
   }
   assert!(logger.permissions.contains(&phoenix_runtime::permissions::Permission::Database));
   true
}

fn legacy() -> String {
   let row = |id: u64, text: &str| {
      serde_json::json!({
         "id": id, "channel": 1, "author": 2, "content": "after", "attachments": [],
         "changes": [{"text": text, "removed": false, "at": 1}],
      })
   };
   serde_json::json!({"history:1": [row(900, "initial")], "history:3": [row(900, "other")]})
      .to_string()
}

scenario!(
   migrates_edit_history_and_expires_old_rows,
   storage = Some(&legacy()),
   settings = &[
      ("keepAcrossRestarts", Chosen::Switch(true)),
      ("daysToKeep", Chosen::Number(0.0))
   ],
   |app| {
      if !uses_database() {
         return;
      }
      assert!(under(app, 900).join("").contains("initial"));
      app.restart();
      assert!(under(app, 900).join("").contains("initial"));
      app.accounts(3, false);
      let other = under(app, 900).join("");
      assert!(other.contains("other") && !other.contains("initial"));
      app.setting("daysToKeep").number(1.0);
      app.restart();
      app.setting("daysToKeep").number(0.0);
      app.accounts(1, false);
      app.restart();
      assert!(under(app, 900).is_empty());
   }
);

scenario!(keeps_history_past_the_old_row_and_byte_limits, |app| {
   if !uses_database() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("daysToKeep").number(0.0);
   let text = "x".repeat(1900);
   for id in 1000..1530 {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).saying(&text));
      let _ = app.receive(Event::MessageUpdate, &Message::new(id).saying("changed"));
   }
   app.restart();
   for id in [1000, 1529] {
      assert!(under(app, id).join("").contains(&text));
   }
   app.setting("clearSaved").press();
   app.restart();
   assert!(under(app, 1000).is_empty());
   assert!(under(app, 1150).is_empty());
});

scenario!(turning_off_storage_erases_unloaded_history, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("old"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("new"));
   app.restart();
   app.setting("keepAcrossRestarts").switch(false);
   app.restart();
   app.setting("keepAcrossRestarts").switch(true);
   app.restart();
   assert!(under(app, 900).is_empty());
});

scenario!(
   retains_the_original_when_a_legacy_row_is_malformed,
   storage = Some(
      r#"{"history:1":[{"id":900,"content":"one","changes":[{"text":"zero","removed":false,"at":1}],"attachments":[]},{"id":901,"changes":"bad"}]}"#
   ),
   settings = &[
      ("keepAcrossRestarts", Chosen::Switch(true)),
      ("daysToKeep", Chosen::Number(0.0))
   ],
   |app| {
      if !uses_database() {
         return;
      }
      assert!(under(app, 900).is_empty());
      app.restart();
      assert!(under(app, 900).is_empty());
      let path = phoenix_runtime::state()
         .unwrap()
         .storage_path("message-logger");
      let original = std::fs::read_to_string(path).unwrap();
      assert!(original.contains("history:1") && original.contains("zero"));
   }
);

scenario!(an_edit_before_the_first_draw_keeps_older_edits, |app| {
   if !uses_database() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("first"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("second"));
   app.restart();
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("third"));
   app.restart();
   let history = under(app, 900).join("");
   assert!(history.contains("first") && history.contains("second"));
});

scenario!(keeps_an_edit_made_while_the_database_is_locked, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let lock = locked();
   edit(app, 900);
   app.elapse(Duration::from_secs(3));
   assert_eq!(app.toasts(), ["Could not update message history"]);
   // Past the next attempt, which fails too without a second toast.
   app.elapse(Duration::from_secs(8));
   assert_eq!(app.toasts(), ["Could not update message history"]);
   drop(lock);
   app.elapse(Duration::from_secs(11));
   app.restart();
   assert!(under(app, 900).join("").contains("first"));
});

scenario!(save_toast_can_be_switched_off, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("toastSaveFailed").switch(false);
   let _lock = locked();
   edit(app, 900);
   app.elapse(Duration::from_secs(3));
   assert!(app.toasts().is_empty());
});

scenario!(drops_only_the_write_the_database_refuses, |app| {
   edit(app, 900);
   // Fifty versions of 100 KB pass the host's 4 MiB limit on one value. One
   // message that size would run into the hook's own limits first.
   let _ = app.receive(Event::MessageCreate, &Message::new(901).saying("first"));
   for version in 0..50 {
      let text = format!("{version}{}", "x".repeat(100_000));
      app.gateway(Event::MessageUpdate, &Message::new(901).saying(&text));
   }
   edit(app, 902);
   // Saves all three in one transaction.
   app.setting("keepAcrossRestarts").switch(true);
   assert!(app.toasts().is_empty());
   app.restart();
   for id in [900, 902] {
      assert!(under(app, id).join("").contains("first"));
   }
   assert!(under(app, 901).is_empty());
});

scenario!(keeps_an_edit_made_while_the_disk_is_full, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   // A full disk still takes a write that changes no pages, and fails the rest.
   database()
      .execute_batch(
         "CREATE TRIGGER full BEFORE INSERT ON history
          BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
      )
      .unwrap();
   edit(app, 900);
   app.elapse(Duration::from_secs(3));
   assert_eq!(app.toasts(), ["Could not update message history"]);
   database().execute_batch("DROP TRIGGER full").unwrap();
   app.elapse(Duration::from_secs(11));
   app.restart();
   assert!(under(app, 900).join("").contains("first"));
});

/// Saves an edit of 900, then starts an outage and edits it again before the
/// saved row can be loaded. Returns the lock and the chat whose edit ran into
/// the outage.
fn edit_unloaded_during_an_outage(app: &App) -> (rusqlite::Connection, Channel) {
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   app.restart();
   let lock = locked();
   let other = app.dm();
   let message = Message::new(950).in_channel(other.id());
   let _ = app.receive(Event::MessageCreate, &message.saying("first"));
   let message = Message::new(950).in_channel(other.id());
   let _ = app.receive(Event::MessageUpdate, &message.saying("second"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("third"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("fourth"));
   (lock, other)
}

scenario!(clearing_another_chat_during_an_outage_keeps_saved_edits, |app| {
   let (lock, other) = edit_unloaded_during_an_outage(app);
   app.channel_actions()
      .into_iter()
      .find(|action| action.label() == "Clear Message Log")
      .expect("the row on a chat")
      .press(other);
   drop(lock);
   app.elapse(Duration::from_secs(11));
   app.restart();
   let history = under(app, 900).join("");
   assert!(history.contains("first") && history.contains("third"));
   assert!(under(app, 950).is_empty());
});

scenario!(switching_account_during_an_outage_keeps_saved_edits, |app| {
   let (lock, _) = edit_unloaded_during_an_outage(app);
   app.accounts(3, false);
   // Drawing is what notices the switch.
   assert!(under(app, 900).is_empty());
   app.accounts(app.me(), false);
   drop(lock);
   app.elapse(Duration::from_secs(11));
   app.restart();
   assert!(under(app, 900).join("").contains("first"));
});

scenario!(leaving_the_account_keeps_a_saved_row_never_read, |app| {
   let (lock, _) = edit_unloaded_during_an_outage(app);
   // Now hidden, so memory has nothing to save for 900, but its saved row has
   // not been read either.
   app.setting("ignoreUsers").text(&(app.me() + 1).to_string());
   app.accounts(3, false);
   assert!(under(app, 900).is_empty());
   app.accounts(app.me(), false);
   app.setting("ignoreUsers").text("");
   drop(lock);
   app.elapse(Duration::from_secs(11));
   app.restart();
   assert!(under(app, 900).join("").contains("first"));
});

scenario!(clearing_a_message_never_read_still_erases_its_saved_row, |app| {
   let (lock, _) = edit_unloaded_during_an_outage(app);
   app.action_labeled("Clear Message History")
      .press(&Message::new(900));
   drop(lock);
   app.elapse(Duration::from_secs(11));
   assert!(!saved().contains(&900));
   app.restart();
   assert!(under(app, 900).is_empty());
});

scenario!(clearing_a_message_never_read_erases_it_across_a_switch, |app| {
   let (lock, _) = edit_unloaded_during_an_outage(app);
   app.action_labeled("Clear Message History")
      .press(&Message::new(900));
   app.accounts(3, false);
   assert!(under(app, 900).is_empty());
   app.accounts(app.me(), false);
   drop(lock);
   app.elapse(Duration::from_secs(11));
   assert!(!saved().contains(&900));
});

scenario!(clearing_during_a_retry_erases_what_the_retry_puts_back, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let lock = locked();
   edit(app, 900);
   // Into the next attempt, which holds its writes while the erase is queued.
   thread::sleep(Duration::from_secs(11));
   app.setting("clearSaved").press();
   drop(lock);
   app.elapse(Duration::from_secs(11));
   app.restart();
   assert!(under(app, 900).is_empty());
});

const DAY: i64 = 86_400_000;

/// Makes every saved row `days` older than it was.
fn age(days: i64) {
   database()
      .execute("UPDATE history SET at = at - ?", [days * DAY])
      .unwrap();
}

/// Saves a row the plugin did not write, dated 1970.
fn insert(account: u64, id: u64, entry: &str) {
   database()
      .execute(
         "INSERT INTO history(account,id,channel,at,deleted,entry) VALUES(?,?,NULL,0,0,?)",
         [format!("{account:020}"), format!("{id:020}"), entry.to_owned()],
      )
      .unwrap();
}

/// The message ids still saved.
fn saved() -> Vec<u64> {
   database()
      .prepare("SELECT id FROM history ORDER BY id")
      .unwrap()
      .query_map([], |row| row.get::<_, String>(0))
      .unwrap()
      .map(|id| id.unwrap().parse().unwrap())
      .collect()
}

/// One line of an exported `history.jsonl`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
   account: String,
   id:      String,
   channel: Option<String>,
   at:      u64,
   time:    String,
   deleted: bool,
   /// Whatever was stored, so its shape is what some tests check.
   entry:   serde_json::Value,
}

fn exports_dir() -> PathBuf {
   phoenix_runtime::state().unwrap().home.join("exports")
}

/// The export folders made so far.
fn folders() -> Vec<PathBuf> {
   match fs::read_dir(exports_dir()) {
      Ok(found) => found.map(|folder| folder.unwrap().path()).collect(),
      Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
      Err(err) => panic!("reading the exports folder: {err}"),
   }
}

/// The lines of every export, oldest folder first.
fn exports() -> Vec<Line> {
   let mut found = folders();
   found.sort();
   found
      .into_iter()
      .flat_map(|folder| {
         fs::read_to_string(folder.join("history.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect::<Vec<Line>>()
      })
      .collect()
}

fn exported_ids() -> Vec<String> {
   let mut ids = exports().into_iter().map(|line| line.id).collect::<Vec<_>>();
   ids.sort();
   ids
}

/// Saving and archiving on, with the default 30 days kept.
fn archiving(app: &App) {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("archiveOld").switch(true);
}

/// Edits of 900, 901 and 902, now 61, 31 and 0 days old.
fn three_ages(app: &App) {
   edit(app, 900);
   age(30);
   edit(app, 901);
   age(31);
   edit(app, 902);
}

scenario!(archives_old_history_and_keeps_recent, |app| {
   archiving(app);
   edit(app, 900);
   let _ = app.receive(Event::MessageDelete, &Message::new(900));
   age(30);
   edit(app, 901);
   age(31);
   edit(app, 902);
   app.restart();
   assert_eq!(saved(), [902]);
   if !app.host().desktop() {
      // Phones have no export folder, so old history expires as it always did.
      assert!(folders().is_empty());
      return;
   }
   assert_eq!(folders().len(), 1);
   assert_eq!(exported_ids(), ["900", "901"]);
   let lines = exports();
   let first = &lines[0];
   assert_eq!(first.account, app.me().to_string());
   assert!(first.channel.as_deref().is_some_and(|id| !id.starts_with('0')));
   assert!(first.at > 0 && first.time.len() == 20 && first.time.ends_with('Z'));
   assert!(first.deleted);
   assert!(!lines[1].deleted);
   for line in &lines {
      assert_eq!(line.entry["content"], "second");
      assert_eq!(line.entry["changes"][0]["text"], "first");
   }
   app.restart();
   assert_eq!(folders().len(), 1);
});

scenario!(waits_until_history_is_twice_the_days_kept, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   edit(app, 900);
   age(28);
   edit(app, 901);
   age(31);
   app.restart();
   assert!(folders().is_empty());
   assert_eq!(saved(), [900, 901]);
   for id in [900, 901] {
      assert!(under(app, id).join("").contains("first"));
   }
});

scenario!(deletes_old_history_when_archiving_is_off, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   age(31);
   app.restart();
   assert!(saved().is_empty());
   assert!(!exports_dir().exists());
});

scenario!(a_failed_archive_keeps_every_row, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   three_ages(app);
   fs::write(exports_dir(), "in the way").unwrap();
   app.restart();
   assert_eq!(saved(), [900, 901, 902]);
   assert_eq!(app.toasts(), ["Could not archive old message history"]);
   fs::remove_file(exports_dir()).unwrap();
   app.restart();
   assert_eq!(saved(), [902]);
   assert_eq!(exported_ids(), ["900", "901"]);
   assert_eq!(app.toasts(), ["Could not archive old message history"]);
});

scenario!(a_half_written_archive_deletes_nothing, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   insert(app.me(), 900, "readable");
   // Stored within the host's limit on one value, but not once quoted.
   insert(app.me(), 901, &"\"".repeat(3 << 20));
   app.restart();
   assert_eq!(saved(), [900, 901]);
   assert_eq!(app.toasts(), ["Could not archive old message history"]);
});

scenario!(archives_rows_too_big_to_read_together, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   let entry = format!(r#"{{"content":"{}"}}"#, "x".repeat(300_000));
   for id in 1000..1060 {
      insert(app.me(), id, &entry);
   }
   app.restart();
   assert!(saved().is_empty());
   assert_eq!(folders().len(), 1);
   assert_eq!(
      exported_ids(),
      (1000..1060).map(|id| id.to_string()).collect::<Vec<_>>()
   );
});

scenario!(archives_a_row_that_no_longer_parses, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   insert(app.me(), 900, "not json");
   app.restart();
   let lines = exports();
   assert_eq!(lines[0].entry.as_str(), Some("not json"));
   assert_eq!(lines[0].channel, None);
   assert_eq!(lines[0].time, "1970-01-01T00:00:00Z");
   assert!(saved().is_empty());
});

scenario!(retries_only_the_delete_after_an_archive, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   three_ages(app);
   database()
      .execute_batch(
         "CREATE TRIGGER full BEFORE DELETE ON history
          BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
      )
      .unwrap();
   app.restart();
   assert_eq!(saved(), [900, 901, 902]);
   assert_eq!(app.toasts(), ["Could not update message history"]);
   database().execute_batch("DROP TRIGGER full").unwrap();
   app.elapse(Duration::from_secs(11));
   assert_eq!(saved(), [902]);
   assert_eq!(folders().len(), 1);
});

/// Makes every delete from the saved history fail, as a full disk would.
fn fail_deletes() {
   database()
      .execute_batch(
         "CREATE TRIGGER full BEFORE DELETE ON history
          BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
      )
      .unwrap();
}

fn allow_deletes() {
   database().execute_batch("DROP TRIGGER full").unwrap();
}

/// An edit of 900, 61 days old, whose expiry at start fails and waits to be
/// tried again.
fn a_held_up_expiry(app: &App) {
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   age(61);
   fail_deletes();
   app.restart();
   assert_eq!(saved(), [900]);
}

scenario!(an_expiry_held_up_by_an_outage_spares_rows_once_archiving, |app| {
   if !app.host().desktop() {
      return;
   }
   a_held_up_expiry(app);
   app.setting("archiveOld").switch(true);
   allow_deletes();
   app.elapse(Duration::from_secs(11));
   assert_eq!(saved(), [900]);
   app.restart();
   assert!(saved().is_empty());
   assert_eq!(exported_ids(), ["900"]);
});

scenario!(an_expiry_held_up_by_an_outage_follows_the_current_setting, |app| {
   a_held_up_expiry(app);
   // Keep everything, before the deletion could run.
   app.setting("daysToKeep").number(0.0);
   allow_deletes();
   app.elapse(Duration::from_secs(11));
   assert_eq!(saved(), [900]);
   app.restart();
   assert_eq!(saved(), [900]);
});

scenario!(retries_an_expiry_that_fails, |app| {
   a_held_up_expiry(app);
   allow_deletes();
   app.elapse(Duration::from_secs(11));
   assert!(saved().is_empty());
});

/// Rows 7 days old, then "Days to keep" edited from 30 to 30 by way of 3, as
/// backspacing and retyping does.
fn types_a_number_of_days(app: &App) {
   edit(app, 900);
   edit(app, 901);
   age(7);
   app.restart();
   app.setting("daysToKeep").number(3.0);
   // Saved history past the number typed so far still loads.
   assert!(under(app, 900).join("").contains("first"));
   app.setting("daysToKeep").number(30.0);
   assert_eq!(saved(), [900, 901]);
   app.restart();
   assert_eq!(saved(), [900, 901]);
   for id in [900, 901] {
      assert!(under(app, id).join("").contains("first"));
   }
   assert!(folders().is_empty());
}

scenario!(typing_the_days_to_keep_deletes_nothing, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   types_a_number_of_days(app);
});

scenario!(typing_the_days_to_keep_archives_nothing, |app| {
   archiving(app);
   types_a_number_of_days(app);
});

scenario!(switching_archiving_off_and_on_keeps_every_row, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   edit(app, 900);
   edit(app, 901);
   age(45);
   app.setting("archiveOld").switch(false);
   app.setting("archiveOld").switch(true);
   assert_eq!(saved(), [900, 901]);
   app.restart();
   assert_eq!(saved(), [900, 901]);
   assert!(folders().is_empty());
});

scenario!(a_failed_due_check_is_not_a_failed_archive, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   edit(app, 900);
   age(61);
   // A table with no `at` column, which the check for due rows cannot read. The
   // indexes keep their names, so starting leaves both tables alone.
   database()
      .execute_batch(
         "ALTER TABLE history RENAME TO away;
          CREATE TABLE history(account TEXT, id TEXT)",
      )
      .unwrap();
   app.restart();
   assert!(app.toasts().is_empty());
   assert!(folders().is_empty());
   database()
      .execute_batch("DROP TABLE history; ALTER TABLE away RENAME TO history")
      .unwrap();
   app.restart();
   assert!(saved().is_empty());
   assert_eq!(exported_ids(), ["900"]);
});

/// Saves `rows` rows the plugin did not write, ids 1000 on, each a millisecond
/// newer than the one before, starting in 1970.
fn insert_many(account: u64, rows: u32) {
   database()
      .execute(
         "WITH RECURSIVE n(x) AS (VALUES (0) UNION ALL SELECT x+1 FROM n WHERE x+1 < ?2)
          INSERT INTO history(account,id,channel,at,deleted,entry)
          SELECT ?1, printf('%020d', 1000+x), NULL, x, 0, '{\"deleted_at\":1}' FROM n",
         (format!("{account:020}"), rows),
      )
      .unwrap();
}

/// How many rows are saved.
fn count() -> i64 {
   database()
      .query_row("SELECT count(*) FROM history", [], |row| row.get(0))
      .unwrap()
}

// One statement for a very large history passes the host's time limit, so rows
// go in batches. This is more than two of them.
scenario!(deletes_old_history_in_batches, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   insert_many(app.me(), 12_000);
   app.restart();
   app.wait_until("the old rows to be deleted", |_| count() == 1);
   assert_eq!(saved(), [900]);
   assert!(app.toasts().is_empty());
});

scenario!(deletes_archived_history_in_batches, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   edit(app, 900);
   insert_many(app.me(), 12_000);
   app.restart();
   assert_eq!(saved(), [900]);
   assert_eq!(folders().len(), 1);
   assert_eq!(exports().len(), 12_000);
});

scenario!(finishes_an_interrupted_delete_before_writing_anything_else, |app| {
   if !app.host().desktop() {
      return;
   }
   archiving(app);
   insert_many(app.me(), 12_000);
   // Lets the first batches through and then fails, as a lock taken then would.
   database()
      .execute_batch(
         "CREATE TRIGGER full BEFORE DELETE ON history WHEN old.at >= 7000
          BEGIN SELECT RAISE(ABORT, 'database is locked'); END",
      )
      .unwrap();
   app.restart();
   let left = count();
   assert!((5000..12_000).contains(&left), "{left} rows left");
   assert_eq!(app.toasts(), ["Could not update message history"]);
   edit(app, 900);
   app.elapse(Duration::from_secs(11));
   // A write now could put back an archived row that the delete then takes.
   assert_eq!(count(), left);
   allow_deletes();
   app.elapse(Duration::from_secs(11));
   assert_eq!(saved(), [900]);
   assert_eq!(folders().len(), 1);
   assert_eq!(exports().len(), 12_000);
});

scenario!(an_export_includes_edits_still_waiting_to_be_written, |app| {
   if !app.host().desktop() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   let lock = locked();
   edit(app, 900);
   app.elapse(Duration::from_secs(3));
   // Made while the writer waits to retry, so not yet turned into a write.
   edit(app, 901);
   drop(lock);
   app.setting("exportSaved").press();
   app.elapse(Duration::from_secs(11));
   assert_eq!(exported_ids(), ["900", "901"]);
});

scenario!(exports_saved_history_on_request, |app| {
   if !app.host().desktop() {
      app.setting("exportSaved").press();
      assert_eq!(app.toasts(), ["Exporting works on desktop only"]);
      assert!(!exports_dir().exists());
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   app.setting("exportSaved").press();
   assert_eq!(app.toasts(), ["Exported 1 message"]);
   assert_eq!(app.folders_shown(), 1);

   insert(3, 901, r#"{"content":"other"}"#);
   app.setting("daysToKeep").number(0.0);
   // The answer to a press is not one of the switchable notices.
   app.setting("toastSaveFailed").switch(false);
   app.setting("exportSaved").press();
   assert_eq!(app.toasts()[1..], ["Exported 2 messages"]);
   assert_eq!(app.folders_shown(), 2);
   assert_eq!(folders().len(), 2);
   let lines = exports();
   let accounts = lines[1..].iter().map(|line| line.account.clone()).collect::<Vec<_>>();
   assert_eq!(accounts, [app.me().to_string(), "3".to_owned()]);
   assert_eq!(saved(), [900, 901]);
});

scenario!(says_when_there_is_nothing_to_export, |app| {
   if !app.host().desktop() {
      return;
   }
   app.setting("exportSaved").press();
   assert_eq!(app.toasts(), ["No saved message history to export"]);
   assert!(!exports_dir().exists());
});

scenario!(answers_an_export_asked_for_during_an_outage, |app| {
   if !app.host().desktop() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("toastSaveFailed").switch(false);
   let lock = locked();
   edit(app, 900);
   app.elapse(Duration::from_secs(3));
   app.setting("exportSaved").press();
   app.elapse(Duration::from_secs(11));
   assert_eq!(app.toasts(), ["Could not export message history"]);
   // Answered, so not exported later.
   drop(lock);
   app.elapse(Duration::from_secs(11));
   assert_eq!(app.toasts(), ["Could not export message history"]);
   assert!(!exports_dir().exists());
});

/// Everything the open message log draws, markup and then plain text, each top
/// to bottom. Phones draw no markup, so there it is all plain text.
fn drawn(app: &App) -> Vec<String> {
   let page = app.page();
   page
      .markups()
      .into_iter()
      .chain(page.texts())
      .map(str::to_owned)
      .collect()
}

fn open_log(app: &App) -> Vec<String> {
   app.setting("openLogs").press();
   drawn(app)
}

/// The message texts in the log that a test named "message N".
fn numbered(log: &[String]) -> Vec<&str> {
   log
      .iter()
      .filter(|text| text.starts_with("message "))
      .map(String::as_str)
      .collect()
}

fn expected(ids: std::ops::Range<u64>) -> Vec<String> {
   ids.rev().map(|id| format!("message {id}")).collect()
}

/// A saved deleted message saying `text`.
fn deleted_entry(text: &str) -> String {
   format!(r#"{{"content":"{text}","deleted_at":1}}"#)
}

fn has(log: &[String], part: &str) -> bool {
   log.iter().any(|text| text.contains(part))
}

scenario!(opens_the_message_log, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   edit(app, 900);
   let _ = app.receive(Event::MessageCreate, &Message::new(901).saying("gone"));
   let _ = app.receive(Event::MessageDelete, &Message::new(901));
   app.restart();
   let log = open_log(app);
   assert_eq!(app.page().title(), "Message Logs");
   let at = |text: &str| {
      log.iter()
         .position(|shown| shown == text)
         .unwrap_or_else(|| panic!("no {text:?} in {log:?}"))
   };
   assert!(at("gone") < at("second"));
   assert!(at("second") < at("first"));
   assert!(has(&log, "Deleted"));
   assert!(has(&log, "Edited"));
   assert!(has(&log, "<#") || !app.host().desktop());
});

scenario!(the_log_labels_authors_silent_deletes_and_removed_files, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   insert(
      app.me(),
      900,
      r#"{"content":"hi","deleted_at":1,"silent_at":1,"channel":500,"author":7,
          "changes":[{"text":"cat_1.png","removed":true,"at":1}],
          "message":"{\"id\":\"900\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"author\":{\"id\":\"7\",\"global_name\":\"a_b\",\"username\":\"u\"}}"}"#,
   );
   let log = open_log(app);
   assert!(has(&log, "Silently deleted"));
   assert!(has(&log, "Removed attachment cat_1.png"));
   // Escaped, so a name cannot format the line it is in.
   assert!(!app.host().desktop() || has(&log, r"a\_b"));
   assert!(!has(&log, "Edited"));
});

scenario!(loads_older_logs, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("ignoreUsers").text("5");
   // All saved at the same time, so pages are cut by id alone.
   for id in 1000..1030 {
      insert(app.me(), id, &deleted_entry(&format!("message {id}")));
   }
   // More than a page of hidden rows and one unreadable come first.
   for id in 2000..2030 {
      insert(app.me(), id, r#"{"content":"hidden","deleted_at":1,"author":5}"#);
   }
   insert(app.me(), 3000, "not json");
   let log = open_log(app);
   assert_eq!(numbered(&log), expected(1005..1030));
   assert!(!has(&log, "hidden"));
   assert_eq!(app.page().buttons(), ["Load more"]);
   app.page().press(0);
   assert_eq!(numbered(&drawn(app)), expected(1000..1030));
   assert!(app.page().buttons().is_empty());
});

scenario!(the_log_pages_entries_too_big_to_read_together, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let padding = "x".repeat(400_000);
   for id in 1000..1030 {
      insert(app.me(), id, &deleted_entry(&format!("message {id} {padding}")));
   }
   let shown = |log: &[String]| {
      numbered(log)
         .iter()
         .map(|text| text.trim_end_matches('x').trim_end().to_owned())
         .collect::<Vec<_>>()
   };
   assert_eq!(shown(&open_log(app)), expected(1005..1030));
   app.page().press(0);
   assert_eq!(shown(&drawn(app)), expected(1000..1030));
});

scenario!(the_log_follows_ignore_settings_and_account, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("ignoreUsers").text("5");
   insert(app.me(), 900, &deleted_entry("mine"));
   insert(app.me(), 901, r#"{"content":"ignored","deleted_at":1,"author":5}"#);
   insert(3, 902, &deleted_entry("theirs"));
   let log = open_log(app);
   assert!(has(&log, "mine") && !has(&log, "ignored") && !has(&log, "theirs"));
   app.accounts(3, false);
   // Drawing is what notices the switch.
   assert!(under(app, 900).is_empty());
   assert!(!app.has_page());
   let log = open_log(app);
   assert!(has(&log, "theirs") && !has(&log, "mine"));
});

scenario!(the_log_leaves_out_your_own_messages_while_ignored, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let own = format!(
      r#"{{"content":"from myself","deleted_at":1,"author":{}}}"#,
      app.me()
   );
   insert(app.me(), 900, &own);
   insert(app.me(), 901, r#"{"content":"from another","deleted_at":1,"author":5}"#);
   assert!(has(&open_log(app), "from myself"));
   app.page().dismiss();
   app.setting("ignoreSelf").switch(true);
   let log = open_log(app);
   assert!(has(&log, "from another") && !has(&log, "from myself"));
});

scenario!(the_log_knows_a_bot_by_its_saved_message, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("ignoreBots").switch(true);
   insert(
      app.me(),
      900,
      r#"{"content":"beep","deleted_at":1,"author":7,
          "message":"{\"id\":\"900\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"author\":{\"id\":\"7\",\"bot\":true}}"}"#,
   );
   insert(app.me(), 901, r#"{"content":"hello","deleted_at":1,"author":8}"#);
   let log = open_log(app);
   assert!(has(&log, "hello") && !has(&log, "beep"));
});

scenario!(the_log_works_without_saving, |app| {
   for id in 1000..1030 {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).saying("before"));
      let changed = Message::new(id).saying(&format!("message {id}"));
      let _ = app.receive(Event::MessageUpdate, &changed);
   }
   // Without history, so not in the log.
   let _ = app.receive(Event::MessageCreate, &Message::new(2000).saying("untouched"));
   let log = open_log(app);
   assert_eq!(numbered(&log).len(), 25);
   assert!(!has(&log, "untouched"));
   app.page().press(0);
   let log = drawn(app);
   let mut found = numbered(&log);
   found.sort_unstable();
   found.reverse();
   assert_eq!(found, expected(1000..1030));
});

scenario!(the_log_skips_rows_that_do_not_parse, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   insert(app.me(), 900, &deleted_entry("message 900"));
   insert(app.me(), 901, "not json");
   insert(app.me(), 902, &deleted_entry("message 902"));
   assert_eq!(numbered(&open_log(app)), ["message 902", "message 900"]);
});

scenario!(an_empty_log_says_so, |app| {
   const EMPTY: &str = "No deleted or edited messages yet";
   assert_eq!(open_log(app), [EMPTY]);
   app.page().dismiss();
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("ignoreUsers").text("5");
   insert(app.me(), 900, r#"{"content":"hidden","deleted_at":1,"author":5}"#);
   assert_eq!(open_log(app), [EMPTY]);
   assert!(app.page().buttons().is_empty());
});

scenario!(the_log_leaves_out_messages_with_nothing_to_show, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   // Deleted without this client ever having had it.
   let _ = app.receive(Event::MessageDelete, &Message::new(950));
   assert_eq!(open_log(app), ["No deleted or edited messages yet"]);
   assert!(app.page().buttons().is_empty());
   app.page().dismiss();
   // A full page of them neither shows nor counts.
   for id in 2000..2030 {
      insert(app.me(), id, r#"{"deleted_at":1}"#);
   }
   insert(app.me(), 900, &deleted_entry("message 900"));
   assert_eq!(numbered(&open_log(app)), ["message 900"]);
   assert_eq!(drawn(app).iter().filter(|text| text.contains("Unknown user")).count(), 1);
   assert!(app.page().buttons().is_empty());
   // Only the log leaves them out. Phones keep no delete they have no copy of.
   assert_eq!(saved().contains(&950), app.host().desktop());
});

scenario!(the_log_looks_past_many_ignored_rows, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("ignoreUsers").text("5");
   for id in 1000..1030 {
      insert(app.me(), id, &deleted_entry(&format!("message {id}")));
   }
   // Several pages of the largest size, all newer and all hidden.
   for id in 2000..2900 {
      insert(app.me(), id, r#"{"content":"hidden","deleted_at":1,"author":5}"#);
   }
   assert_eq!(numbered(&open_log(app)), expected(1005..1030));
   app.page().press(0);
   assert_eq!(numbered(&drawn(app)), expected(1000..1030));
});

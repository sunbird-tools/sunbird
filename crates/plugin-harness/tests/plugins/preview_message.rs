use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Host,
   scenario,
};

/// The account the harness signs in.
const ME: u64 = 1;

/// What each preview says on a phone, where nothing tells whether files wait.
const MAY_LACK_FILES: &str = "Any files you added aren't in the preview";

const fn on_a_phone(app: &App) -> bool {
   matches!(app.host(), Host::Android | Host::Ios)
}

/// Where the plugin shows its preview from once `show_with` is `choice`.
fn slots_with(app: &App, choice: &str) -> Vec<MountSlot> {
   app.setting("show_with").pick(choice);
   app.slots()
}

scenario!(shows_what_the_message_box_holds, |app| {
   let _channel = app.dm().open();
   app.type_message("**bold** and <@42>");
   app.button(MountSlot::ComposerActions).press();

   let said = on_a_phone(&app).then_some(MAY_LACK_FILES);
   assert_eq!(app.toasts(), said.as_slice());
   let preview = app.added().expect("the preview is in the chat");
   assert_eq!(preview.content(), "**bold** and <@42>");
   assert_eq!(preview.answers(), None);
   assert_eq!(app.draft_reads(), 1);
   app.type_message("second draft");
   app.button(MountSlot::ComposerActions).press();
   assert_eq!(app.added().unwrap().content(), "second draft");
   assert!(app.composed().is_empty());
   assert!(app.requests().is_empty());
});

scenario!(shows_the_text_discord_makes_of_it, |app| {
   let _channel = app.dm().open();
   app.type_message("  hello :) \n");
   app.button(MountSlot::ComposerActions).press();
   let smiling = app.added().expect("the preview is in the chat");
   assert_eq!(smiling.content(), "hello 🙂");
   assert!(!smiling.silent());

   app.type_message("@silent 1+1=2");
   app.button(MountSlot::ComposerActions).press();
   let quiet = app.added().expect("the second preview is in the chat");
   assert_eq!(quiet.content(), "1+1=2");
   assert!(quiet.silent());
});

scenario!(shows_nothing_for_what_posts_no_message, |app| {
   let _channel = app.dm().open();
   app.type_message("/shrug 1+1=2");
   app.button(MountSlot::ComposerActions).press();
   app.type_message("@silent");
   app.button(MountSlot::ComposerActions).press();

   assert!(app.added().is_none());
   assert_eq!(app.toasts(), [
      "Commands can't be previewed",
      "Can't preview this, it wouldn't be sent as a message"
   ]);
});

scenario!(shows_it_from_the_account_that_types_it, |app| {
   let _channel = app.dm().open();
   app.type_message("1+1=2");
   app.button(MountSlot::ComposerActions).press();

   let preview = app.added().expect("the preview is in the chat");
   assert_eq!(preview.author(), Some(ME));
   // Discord takes a name in there as news about the account.
   assert_eq!(preview.author_name(), None);
   assert!(preview.mentions().is_empty());
   assert!(preview.only_you_see_it());
});

scenario!(
   shows_a_bots_message_where_discord_would_hear_of_yours,
   |app| {
      let _channel = app.dm().open();
      app.tells_of_local();
      app.type_message("**bold** and <@42>");
      app.button(MountSlot::ComposerActions).press();

      let preview = app.added().expect("the preview is in the chat");
      assert_eq!(preview.content(), "**bold** and <@42>");
      assert_ne!(preview.author(), Some(ME));
      assert_eq!(preview.author_name(), Some("Preview"));
      let said = on_a_phone(&app).then_some(MAY_LACK_FILES);
      assert_eq!(app.toasts(), said.as_slice());
   }
);

scenario!(shows_the_message_it_answers, |app| {
   let _channel = app.dm().open();
   app.type_message("on it");
   app.answer(900, 42, true);
   app.button(MountSlot::ComposerActions).press();
   let pinging = app.added().expect("the preview is in the chat");
   assert_eq!(pinging.answers(), Some(900));
   assert_eq!(pinging.mentions(), [42]);

   app.answer(901, 43, false);
   app.button(MountSlot::ComposerActions).press();
   let quiet = app.added().expect("the second preview is in the chat");
   assert_eq!(quiet.answers(), Some(901));
   assert!(quiet.mentions().is_empty());
});

scenario!(shows_no_answer_to_a_message_only_this_device_has, |app| {
   let _channel = app.dm().open();
   app.type_message("1+1=2");
   app.button(MountSlot::ComposerActions).press();
   let preview = app.added().expect("the preview is in the chat");
   let said = app.toasts();

   app.answer(preview.id(), ME, true);
   app.type_message("on it");
   app.button(MountSlot::ComposerActions).press();
   // All Discord hears of is that the first preview goes.
   assert!(app.added().is_none_or(|gone| gone.id() == preview.id()));
   let refused = "Can't preview this, it wouldn't be sent as a message";
   assert_eq!(app.toasts()[said.len()..], [refused]);
});

scenario!(leaves_out_the_text_and_files_of_another_channel, |app| {
   let _first = app.dm().open();
   app.type_message("left here");
   app.attach_file();
   let _second = app.server().channel().open();
   app.button(MountSlot::ComposerActions).press();

   assert!(app.added().is_none());
   let said = if on_a_phone(&app) {
      "No text to preview, and files can't be"
   } else {
      "Nothing to preview yet"
   };
   assert_eq!(app.toasts(), [said]);
});

scenario!(leaves_out_the_reply_of_another_channel, |app| {
   let _first = app.dm().open();
   app.answer(900, 42, true);
   let _second = app.server().channel().open();
   app.type_message("elsewhere");
   app.button(MountSlot::ComposerActions).press();

   let preview = app.added().expect("the preview is in the chat");
   assert_eq!(preview.answers(), None);
});

scenario!(keeps_the_preview_from_discord, |app| {
   let _channel = app.dm().open();
   app.type_message("1+1=2");
   app.button(MountSlot::ComposerActions).press();

   let preview = app.added().expect("the preview is in the chat");
   // The up arrow in an empty message box edits the last editable message.
   assert!(!preview.editable());
   let id = preview.id();
   let message = format!("/channels/1/messages/{id}");
   assert!(!app.reaches_discord("PATCH", &message, r#"{"content":"x"}"#));
   assert!(!app.reaches_discord("DELETE", &message, ""));
   assert!(!app.reaches_discord("PUT", &format!("/channels/1/messages/pins/{id}"), ""));
   let reply = format!(r#"{{"content":"x","message_reference":{{"message_id":"{id}"}}}}"#);
   assert!(!app.reaches_discord("POST", "/channels/1/messages", &reply));
   assert!(!app.reaches_discord("POST", "/ai/title", r#"{"content":"1+1=2"}"#));
   assert!(app.reaches_discord("PATCH", "/channels/1/messages/900", r#"{"content":"x"}"#));
});

scenario!(says_when_files_are_left_out, |app| {
   let [alone, with_text] = if on_a_phone(&app) {
      ["No text to preview, and files can't be", MAY_LACK_FILES]
   } else {
      ["Files can't be previewed", "Previewed without your files"]
   };
   let _channel = app.dm().open();
   app.attach_file();
   app.button(MountSlot::ComposerActions).press();
   assert_eq!(app.toasts(), [alone]);
   assert!(app.added().is_none());

   app.type_message("see the file");
   app.button(MountSlot::ComposerActions).press();
   assert!(app.added().is_some());
   assert_eq!(app.toasts(), [alone, with_text]);
});

scenario!(previews_the_draft_in_the_pressed_box, |app| {
   let parent = app.dm().open();
   app.type_message("parent draft");
   let thread = app.dm().open_beside(parent);
   app.type_message("thread draft");

   let button = app.button(MountSlot::ComposerActions);
   button.press_in(parent);
   if app.host().desktop() {
      let preview = app.added().unwrap();
      assert_eq!(preview.channel_id(), Some(parent.id()));
      assert_eq!(preview.content(), "parent draft");
   } else {
      assert!(app.added().is_none());
      assert_eq!(app.toasts(), ["No message box to preview"]);
   }
   button.press_in(thread);
   let preview = app.added().unwrap();
   assert_eq!(preview.channel_id(), Some(thread.id()));
   assert_eq!(preview.content(), "thread draft");
});

scenario!(a_cached_channel_does_not_prove_the_box_is_still_visible, |app| {
   let _open = app.dm().open();
   app.type_message("draft");
   app.miss_composer_check();
   app.button(MountSlot::ComposerActions).press();

   assert!(app.added().is_none());
   assert_eq!(app.draft_reads(), 1);
   assert_eq!(app.toasts(), ["Could not confirm the message box is still open"]);
});

scenario!(a_saved_draft_is_not_a_visible_box, |app| {
   let closed = app.dm().open();
   app.type_message("saved draft");
   let _open = app.dm().open();
   app.button(MountSlot::ComposerActions).press_in(closed);

   assert!(app.added().is_none());
   assert_eq!(app.toasts(), ["No message box to preview"]);
   assert_eq!(closed.open().draft().as_deref(), Some("saved draft"));
});

scenario!(adds_nothing_while_the_message_box_is_empty, |app| {
   let _channel = app.dm().open();
   app.type_message("  \n");
   app.button(MountSlot::ComposerActions).press();

   let said = if on_a_phone(&app) {
      "No text to preview, and files can't be"
   } else {
      "Nothing to preview yet"
   };
   assert_eq!(app.toasts(), [said]);
   assert!(app.added().is_none());
});

scenario!(shows_with_the_button_or_a_hold_on_send, |app| {
   let button = MountSlot::ComposerActions;
   assert_eq!(app.slots(), [button]);

   // iPhones take no holds, so they keep the button whatever is asked.
   let (hold, both) = if matches!(app.host(), Host::Ios) {
      (vec![button], vec![button])
   } else {
      (vec![MountSlot::SendHold], vec![MountSlot::SendHold, button])
   };
   assert_eq!(slots_with(&app, "hold"), hold);
   app.restart();
   assert_eq!(app.slots(), hold);
   assert_eq!(slots_with(&app, "both"), both);
   assert_eq!(slots_with(&app, "button"), [button]);
});

scenario!(previews_a_hold_on_send_like_a_press_of_the_button, |app| {
   let slot = slots_with(&app, "hold")[0];
   let _channel = app.dm().open();
   app.type_message("1+1=2");
   app.button(slot).press();
   assert_eq!(
      app.added().expect("the preview is in the chat").content(),
      "1+1=2"
   );

   // What can't be previewed says so, and is not sent either.
   app.type_message("/shrug 1+1=2");
   app.button(slot).press();
   assert_eq!(
      app.toasts().last().map(String::as_str),
      Some("Commands can't be previewed")
   );
   assert!(app.composed().is_empty());
   assert!(app.requests().is_empty());
});

scenario!(says_so_without_a_message_box, |app| {
   app.type_message("left in a channel now closed");
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.toasts(), ["No message box to preview"]);
   assert!(app.added().is_none());
});

scenario!(avoids_an_ambiguous_account, |app| {
   let _channel = app.dm().open();
   app.accounts(42, true);
   app.type_message("private draft");
   app.button(MountSlot::ComposerActions).press();
   assert!(app.added().is_none());
   assert_eq!(app.toasts(), ["Could not preview here"]);
});

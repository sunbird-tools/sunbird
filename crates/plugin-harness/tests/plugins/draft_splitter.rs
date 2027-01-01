use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   scenario,
};

fn open(app: &App) {
   app.button(MountSlot::ComposerActions).press();
}

fn press(app: &App, label: &str) {
   let page = app.page();
   let index = page
      .buttons()
      .iter()
      .position(|&s| s == label)
      .expect(label);
   page.press(index);
}

fn review(app: &App, text: &str) {
   app.page().type_text(0, text);
   press(app, "Review parts");
}

fn two_parts(app: &App, first: &str, last: &str) {
   review(app, &format!("{first}{last}"));
   assert_eq!(app.page().texts()[1], first);
   press(app, "Next");
   assert_eq!(app.page().texts()[1], last);
   press(app, "Edit draft");
}

scenario!(reviews_and_inserts_only_the_selected_part, |app| {
   let channel = app.dm().open();
   open(app);
   assert_eq!(app.page().title(), "Split draft");
   let first = format!("{}\n", "x".repeat(1998));
   let last = "  <@42> ||two words|| https://example.org/  ";
   review(app, &format!("{first}{last}"));
   assert_eq!(app.page().texts(), ["Part 1 of 2 · 1999 / 2000", &first]);
   let previous = app.page();
   press(app, "Next");
   assert_eq!(app.page().texts()[1], last);
   // A delayed press on the previous part must not insert the current one.
   previous.press(previous.buttons().len() - 1);
   assert_eq!(app.composed().len(), 0);
   press(app, "Previous");
   assert_eq!(app.page().texts()[1], first);
   press(app, "Next");
   assert_eq!(app.composed().len(), 0);
   press(app, "Insert part 2");
   app.wait_until("inserting part two", |app| !app.composed().is_empty());
   assert_eq!(channel.draft().as_deref(), Some(last));
   assert_eq!(app.pickers(), 0);

   open(app);
   assert_eq!(app.page().texts()[1], last);
   press(app, "Previous");
   assert_eq!(app.page().texts()[1], first);
   app.page().dismiss();
   assert_eq!(app.composed(), [last]);
   assert_eq!(app.requests().len(), 0);
   assert_eq!(app.fetched().len(), 0);
   assert_eq!(app.copied().len(), 0);
   assert!(app.added().is_none());
});

scenario!(
   resumes_at_the_next_part_without_sending_or_overwriting,
   |app| {
      let channel = app.dm().open();
      open(app);
      let first = "a".repeat(2000);
      review(app, &format!("{first}b"));
      press(app, "Insert part 1");
      assert_eq!(channel.draft().as_deref(), Some(first.as_str()));
      open(app);
      assert_eq!(app.page().texts()[1], "b");
      assert!(app.page().buttons().contains(&"Keep draft"));
      press(app, "Keep draft");
      assert_eq!(channel.draft().as_deref(), Some(first.as_str()));
      app.type_message("");
      open(app);
      press(app, "Insert part 2");
      assert_eq!(channel.draft().as_deref(), Some("b"));
      assert_eq!(app.composed(), [first.as_str(), "b"]);
      assert_eq!(app.requests().len(), 0);
   }
);

scenario!(edits_and_discards_only_the_local_copy, |app| {
   let channel = app.dm().open();
   let original = format!("{}\u{1f600}", "a".repeat(1998));
   app.type_message(&original);
   open(app);
   press(app, "Review parts");
   assert_eq!(app.page().texts()[0], "Part 1 of 1 · 2000 / 2000");
   assert_eq!(app.page().texts()[1], original);
   press(app, "Edit draft");
   review(app, "edited");
   assert_eq!(app.page().texts()[1], "edited");
   press(app, "Edit draft");
   press(app, "Discard");
   open(app);
   press(app, "Review parts");
   assert_eq!(app.page().texts()[1], original);
   assert_eq!(channel.draft(), Some(original));
   assert_eq!(app.composed().len(), 0);
});

scenario!(moves_whole_graphemes_to_the_next_part, |app| {
   let _channel = app.dm().open();
   open(app);
   for (padding, cluster) in [
      (1999, "कि"),
      (1999, "e\u{301}"),
      (1999, "\u{1f600}"),
      (1998, "\u{1f1fa}\u{1f1f8}"),
      (1998, "\u{1f44b}\u{1f3fe}"),
      (1997, "👨‍👩‍👧‍👦"),
      (1999, "1\u{20e3}"),
      (1999, "*\u{fe0f}\u{20e3}"),
      (1998, "#\u{fe0f}\u{20e3}"),
   ] {
      two_parts(app, &"x".repeat(padding), cluster);
   }
   let prefix = "x".repeat(1999);
   two_parts(app, &prefix, " \u{301}b");
   two_parts(app, &prefix, "\r\nb");
   let flag = "\u{1f1fa}\u{1f1f8}";
   two_parts(app, &format!("{}{flag}", "x".repeat(1996)), flag);
});

scenario!(moves_a_masked_link_to_the_next_part_intact, |app| {
   let _channel = app.dm().open();
   open(app);
   for (padding, link) in [
      (995, "[click here](https://example.org)"),
      (996, "[a `]` b](https://example.org)"),
      (996, "[click\nhere](https://example.org)"),
      (996, r"[a [b] c\] d](https://example.org)"),
      (
         980,
         r#"[click here](https://example.org/a_(b) "long title")"#,
      ),
      (980, r#"[click here](https://example.org/a\) "long title")"#),
      (980, r#"[click here](https://example.org "a ) in a title")"#),
   ] {
      two_parts(app, &"x ".repeat(padding), link);
   }
});

scenario!(keeps_spoilers_and_inline_code_intact, |app| {
   let _channel = app.dm().open();
   open(app);
   two_parts(app, &"x ".repeat(998), "||a b||");
   for code in [
      "`abc @everyone`",
      "``abc ` @everyone``",
      "`abc [x]( @everyone`",
   ] {
      two_parts(app, &"x ".repeat(997), code);
   }
});

scenario!(budgets_both_fences_for_a_long_code_line, |app| {
   let _channel = app.dm().open();
   let line = "c".repeat(1990);
   open(app);
   review(app, &format!("```rs\n{line}d\n```"));
   assert_eq!(app.page().texts()[1], format!("```rs\n{line}\n```"));
   press(app, "Next");
   assert_eq!(app.page().texts()[1], "```rs\nd\n```");
});

scenario!(an_unsafe_part_leaves_the_original_in_the_editor, |app| {
   let _channel = app.dm().open();
   open(app);
   for text in [
      "  \n".to_owned(),
      format!("x\nhttps://example.org/{}", "a".repeat(2000)),
      format!("x\n[{}](https://example.org)", "a ".repeat(1000)),
      format!("{}[click here](https://example.org", "x ".repeat(996)),
      format!("x\n||{}||", "a ".repeat(1000)),
      format!("x{}", "\u{301}".repeat(2000)),
      "a".repeat(32 * 1024 + 1),
   ] {
      review(app, &text);
      assert_eq!(app.page().buttons(), ["Discard", "Review parts"]);
   }
   assert_eq!(app.toasts().len(), 7);
   assert_eq!(app.composed().len(), 0);
});

scenario!(
   closing_review_drops_the_draft_and_ignores_old_buttons,
   |app| {
      let channel = app.dm().open();
      open(app);
      review(app, "part");
      let old = app.page();
      old.dismiss();
      app.type_message("new draft");
      open(app);
      old.press(1);
      press(app, "Review parts");
      assert_eq!(app.page().texts()[1], "new draft");
      assert_eq!(channel.draft().as_deref(), Some("new draft"));
      assert_eq!(app.composed().len(), 0);
   }
);

scenario!(keeps_text_typed_while_the_insertion_is_queued, |app| {
   let channel = app.dm().open();
   open(app);
   review(app, "part");
   app.type_before_insert("new text");
   press(app, "Insert part 1");
   assert_eq!(channel.draft().as_deref(), Some("new text"));
   assert_eq!(app.composed().len(), 0);
   assert_eq!(app.toasts(), [
      "Couldn't confirm insertion. Check the box before retrying."
   ]);
   open(app);
   assert_eq!(app.page().texts()[1], "part");
});

scenario!(
   refuses_a_nonempty_box_even_when_it_only_contains_spaces,
   |app| {
      let channel = app.dm().open();
      open(app);
      review(app, "part");
      app.type_message(" ");
      press(app, "Insert part 1");
      assert_eq!(channel.draft().as_deref(), Some(" "));
      assert_eq!(app.composed().len(), 0);
      open(app);
      assert_eq!(app.page().texts()[1], "part");
      assert_eq!(app.page().buttons(), ["Edit draft", "Keep draft"]);
   }
);

scenario!(never_inserts_for_a_different_channel_or_account, |app| {
   let channel = app.dm().open();
   open(app);
   review(app, "part");
   let other = app.dm().open();
   press(app, "Insert part 1");
   assert_eq!(other.draft().as_deref(), Some(""));
   let _open = channel.open();
   open(app);
   review(app, "part");
   app.accounts(42, true);
   press(app, "Insert part 1");
   assert_eq!(app.composed().len(), 0);
});

scenario!(checks_visibility_again_when_inserting, |app| {
   let _channel = app.dm().open();
   open(app);
   review(app, "part");
   app.miss_composer_check();
   press(app, "Insert part 1");
   assert_eq!(app.composed().len(), 0);
   assert_eq!(app.toasts(), ["Can't confirm the active message box."]);
   app.restart();
   open(app);
   assert_eq!(app.page().buttons(), ["Discard", "Review parts"]);
});

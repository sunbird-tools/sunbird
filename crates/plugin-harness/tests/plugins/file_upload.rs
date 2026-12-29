use phoenix_runtime::{
   CommandOutcome,
   MountSlot,
};
use plugin_harness::{
   Api,
   App,
   Channel,
   HeldKeys,
   Host,
   Message,
   RawRequest,
   scenario,
};
use serde_json::json;

const START: &str = "https://poo.wang/api/upload/session";
const PART: &str = "https://poo.wang/api/upload/session/part";
const FINISH: &str = "https://poo.wang/api/upload/session/complete";
const LINK: &str = "https://poo.wang/f/1a2b3c4d5";
const LITTERBOX: &str = "https://litterbox.catbox.moe/resources/internals/api.php";
const RELAY: &str = "https://poo.wang/api/relay";
const SENT: &str = "Sent, and the link is in your clipboard";
const SWITCHED: &str = "You switched accounts, so the link is in your clipboard";

/// Has poo.wang take a file in parts of four bytes and say it is at `link`.
fn taking(app: &App, link: &str) {
   app.web(START, 200, &json!({"token": "signed", "partSize": 4}));
   app.web(PART, 200, &json!({"success": true, "receipt": "kept"}));
   app.web(
      FINISH,
      200,
      &json!({"success": true, "files": [{"id": "1a2b3c4d5", "url": link}]}),
   );
}

/// An open channel where Discord takes `content` as a message.
fn posting(app: &App, content: &str) -> Channel {
   let channel = app.server().channel().open();
   app.reply(message(channel, content), 200);
   channel
}

fn message(channel: Channel, content: &str) -> Api {
   Api::SendMessage {
      channel: channel.id(),
      content: content.to_owned(),
   }
}

/// `/upload` with ten bytes called `name` picked in the dialog.
fn upload(app: &App, name: &str, typed: &str) {
   app.pick_file(name, b"0123456789");
   assert_eq!(app.command("upload", typed), CommandOutcome::Nothing);
}

/// Each request's method and where it went.
fn sent(app: &App) -> Vec<(String, String)> {
   app.raw_requests()
      .into_iter()
      .map(|request| (request.method, request.url))
      .collect()
}

fn body(request: &RawRequest) -> serde_json::Value {
   serde_json::from_slice(&request.body).expect("the request is JSON")
}

scenario!(sends_the_link_of_a_file_it_uploads_in_parts, |app| {
   let channel = posting(app, LINK);
   taking(app, LINK);

   upload(app, "photo.png", "poo.wang");

   assert_eq!(app.toasts(), [SENT]);
   assert_eq!(app.copied(), [LINK]);
   assert_eq!(app.requests(), [message(channel, LINK)]);
   let bars = app.bars();
   assert_eq!(bars.first(), Some(&Some(0.0)));
   assert!(bars.contains(&Some(1.0)));
   assert_eq!(bars.last(), Some(&None));
   let requests = app.raw_requests();
   let [start, first, second, third, finish, _] = &requests[..] else {
      panic!("not an upload and a message: {:?}", sent(app));
   };
   let json_type = ("Content-Type".to_owned(), "application/json".to_owned());
   let native = ("X-Poo-Upload-Client".to_owned(), "native".to_owned());
   assert_eq!(
      (start.url.as_str(), &start.headers),
      (START, &vec![json_type.clone(), native])
   );
   assert_eq!(
      body(start),
      json!({
         "name": "photo.png",
         "type": "image/png",
         "size": 10,
         "burnMode": "Burn after 24 hours",
      })
   );
   let parts = [first, second, third].map(|part| (part.url.clone(), part.body.clone()));
   assert_eq!(parts, [
      (format!("{PART}?index=0"), b"0123".to_vec()),
      (format!("{PART}?index=1"), b"4567".to_vec()),
      (format!("{PART}?index=2"), b"89".to_vec()),
   ]);
   assert_eq!(
      (finish.url.as_str(), &finish.headers),
      (FINISH, &vec![json_type])
   );
   assert_eq!(
      body(finish),
      json!({"token": "signed", "receipts": ["kept", "kept", "kept"]})
   );
});

/// Has Litterbox take a file and poo.wang show it at the address returned, in a
/// message that takes `content` for it.
fn relaying(app: &App, file: &str) -> String {
   let shown = format!("https://poo.wang/r/a1b2c3-lapei-AnGLq_ysxgMd.{file}");
   app.web_text(
      LITTERBOX,
      200,
      &format!("https://litter.catbox.moe/a1b2c3.{file}\n"),
   );
   app.web(RELAY, 200, &json!({"url": shown}));
   shown
}

scenario!(uploads_to_the_host_the_command_names, |app| {
   let shown = relaying(app, "png");
   let channel = posting(app, &shown);

   upload(app, "photo.png", "litterbox");

   assert_eq!(app.requests(), [message(channel, &shown)]);
   let requests = app.raw_requests();
   let form = String::from_utf8_lossy(&requests[0].body);
   let boundary = requests[0]
      .headers
      .iter()
      .find_map(|(_, value)| value.strip_prefix("multipart/form-data; boundary="))
      .expect("a form");
   assert_eq!(
      form,
      format!(
         "--{boundary}\r\nContent-Disposition: form-data; \
          name=\"reqtype\"\r\n\r\nfileupload\r\n--{boundary}\r\nContent-Disposition: form-data; \
          name=\"time\"\r\n\r\n24h\r\n--{boundary}\r\nContent-Disposition: form-data; \
          name=\"fileToUpload\"; filename=\"photo.png\"\r\nContent-Type: \
          application/octet-stream\r\n\r\n0123456789\r\n--{boundary}--\r\n"
      )
   );
   assert_eq!(requests[1].url, RELAY);
   assert_eq!(
      body(&requests[1]),
      json!({"url": "https://litter.catbox.moe/a1b2c3.png", "name": "photo.png", "time": "24h"})
   );
});

scenario!(has_litterbox_keep_a_file_as_long_as_asked, |app| {
   // Discord draws nothing for an archive, so its name shows.
   let shown = relaying(app, "zip");
   let named = format!("[photos.zip]({shown})");
   let channel = posting(app, &named);
   app.setting("keep").pick("72h");

   upload(app, "photos.zip", "");

   assert_eq!(app.requests(), [message(channel, &named)]);
   let form = String::from_utf8_lossy(&app.raw_requests()[0].body).into_owned();
   assert!(form.contains("name=\"time\"\r\n\r\n72h\r\n"));

   // Without poo.wang's address, the file still arrives.
   let picture = "https://litter.catbox.moe/a1b2c3.png";
   app.reply(message(channel, picture), 200);
   app.web_text(LITTERBOX, 200, picture);
   app.web(RELAY, 503, &json!({"error": "off"}));
   upload(app, "photo.png", "");
   assert_eq!(app.requests().last(), Some(&message(channel, picture)));
});

scenario!(has_poo_wang_keep_what_litterbox_does_not, |app| {
   let channel = posting(app, LINK);
   app.setting("keep").pick("72h");
   app.web_text(LITTERBOX, 503, "busy");
   taking(app, LINK);
   upload(app, "photo.png", "");
   assert_eq!(app.requests(), [message(channel, LINK)]);
   let went = sent(app);
   assert_eq!([&went[0].1, &went[1].1], [LITTERBOX, START]);
   assert_eq!(
      body(&app.raw_requests()[1])["burnMode"],
      "Burn after 72 hours"
   );

   // What it never takes isn't sent to it.
   let before = sent(app).len();
   let letter = format!("[letter.docx]({LINK})");
   app.reply(message(channel, &letter), 200);
   taking(app, LINK);
   upload(app, "letter.docx", "");
   assert_eq!(app.requests().last(), Some(&message(channel, &letter)));
   assert_eq!(sent(app)[before].1, START);
});

scenario!(says_why_neither_host_took_a_file, |app| {
   posting(app, LINK);
   app.web_text(LITTERBOX, 503, "busy");
   app.web(START, 413, &json!({"error": "Too large."}));

   upload(app, "photo.png", "");

   let told = app.added().expect("the failure is in the chat");
   assert!(told.content().contains("Litterbox didn't take the file"));
   assert!(told.content().contains("Too large."));
   assert!(app.requests().is_empty());
});

scenario!(tells_in_the_chat_what_failed_and_tries_again, |app| {
   posting(app, LINK);
   app.web(START, 415, &json!({"error": "Blocked file type."}));

   upload(app, "photo.png", "poo.wang");

   let told = app.added().expect("the failure is in the chat");
   assert!(told.content().contains("failed, nothing was sent.**"));
   assert!(told.content().contains("Blocked file type."));
   assert_eq!(app.bars().last(), Some(&None));
   assert!(app.requests().is_empty());

   // Clicks stay Discord's, but for the "Retry" beside its "Dismiss message".
   let id = told.id();
   assert!(!app.click(&Message::new(900).saying("hi"), HeldKeys::default()));
   assert!(!app.click(&Message::new(id), HeldKeys::default()));
   taking(app, LINK);
   assert!(app.click_on(&Message::new(id), HeldKeys::default(), Some(id)));

   assert_eq!(app.toasts(), [SENT]);
   assert_eq!(app.requests().len(), 1);
   assert!(!app.click(&Message::new(id), HeldKeys::default()));
});

scenario!(goes_on_when_a_part_gets_through_later, |app| {
   posting(app, LINK);
   taking(app, LINK);
   app.web(PART, 503, &json!({"error": "busy"}));

   upload(app, "photo.png", "poo.wang");
   taking(app, LINK);
   app.wait_until("the message", |app| app.toasts() == [SENT]);

   let parts = sent(app)
      .iter()
      .filter(|(method, _)| method == "PUT")
      .count();
   assert_eq!(parts, 4);
});

scenario!(sends_no_link_to_another_site, |app| {
   let _ = app.server().channel().open();
   for link in [
      "https://poo.wang.evil.example/f/1a2b3c4d5",
      "https://poo.wang/f/..",
      "https://poo.wang/f/1a2b?to=evil.example",
   ] {
      taking(app, link);
      upload(app, "photo.png", "poo.wang");
      let told = app.added().expect("the failure is in the chat");
      assert!(
         told.content().contains("answered with something else"),
         "{link}"
      );
   }
   assert!(app.requests().is_empty());
   assert!(app.copied().is_empty());
});

scenario!(uploads_nothing_when_no_file_is_picked, |app| {
   let _ = app.server().channel().open();
   assert_eq!(app.command("upload", ""), CommandOutcome::Nothing);
   assert!(app.toasts().is_empty());
   assert!(sent(app).is_empty());
});

scenario!(hides_the_file_name_when_asked, |app| {
   posting(app, LINK);
   taking(app, LINK);
   app.setting("randomName").switch(true);
   app.setting("look").pick("link");

   upload(app, "me at home.tar.gz", "poo.wang");

   let start = body(&app.raw_requests()[0]);
   let name = start["name"].as_str().expect("a name");
   let random = name.strip_suffix(".tar.gz").expect("its ending");
   assert_eq!(random.len(), 12);
   assert!(random.bytes().all(|byte| byte.is_ascii_alphanumeric()));
});

scenario!(leaves_a_file_for_one_opening, |app| {
   // An older poo.wang takes Discord's look at the link for that opening.
   let channel = posting(app, "<https://poo.wang/f/1a2b3c4d5>");
   taking(app, LINK);
   app.setting("keep").pick("once");
   upload(app, "photo.png", "litterbox");
   assert_eq!(app.toasts(), [SENT]);
   assert_eq!(
      body(&app.raw_requests()[0])["burnMode"],
      "Burn after first read"
   );
   // A newer one doesn't, and says so. No picture comes to hide the link.
   let named = format!("[photo.png]({LINK})");
   app.reply(message(channel, &named), 200);
   app.web(
      FINISH,
      200,
      &json!({"success": true, "files": [{"id": "1a2b3c4d5", "url": LINK, "previewable": true}]}),
   );
   upload(app, "photo.png", "");
   assert_eq!(app.requests().last(), Some(&message(channel, &named)));
});

scenario!(names_the_file_where_discord_draws_no_picture, |app| {
   let channel = app.server().channel().open();
   let long = format!("{}.tar.gz", "a".repeat(100));
   let short = format!("{}…{}.tar.gz", "a".repeat(59), "a".repeat(13));
   for (name, label) in [
      ("clip.mp4", "clip.mp4"),
      ("clip.m4v", "clip.m4v"),
      ("song.mp3", "song.mp3"),
      ("drawing.svg", "drawing.svg"),
      ("my_notes (1).txt", "my_notes (1).txt"),
      ("README", "README"),
      ("bun\u{0103} ziua.svg", "bun\u{0103} ziua.svg"),
      ("a[1].zip", "a(1).zip"),
      ("_draft_ *new*.txt", "`_draft_ *new*.txt`"),
      ("a`b`~~c~~||d||.txt", "`a'b'~~c~~||d||.txt`"),
      ("a\\b.txt", "`a\\b.txt`"),
      ("@everyone.txt", "`@everyone.txt`"),
      ("fdp\u{202E}exe.pdf", "fdpexe.pdf"),
      ("\u{2065}", "file"),
      (&long, &short),
   ] {
      let named = format!("[{label}]({LINK})");
      app.reply(message(channel, &named), 200);
      taking(app, LINK);
      upload(app, name, "poo.wang");
      assert_eq!(app.requests().last(), Some(&message(channel, &named)));
   }
   for name in ["a.png", "a.JPG", "a.jpeg", "a.gif", "a.webp", "a.avif"] {
      app.reply(message(channel, LINK), 200);
      taking(app, LINK);
      upload(app, name, "poo.wang");
      assert_eq!(app.requests().last(), Some(&message(channel, LINK)));
   }
});

scenario!(takes_the_address_a_newer_poo_wang_gives, |app| {
   let channel = app.server().channel().open();
   let kept = "https://litter.catbox.moe/a1b2c3.mp4";
   let start = "https://poo.wang/r/a1b2c3-l24hhu3k2-AnGLq_ysxgMd";
   let own = format!("{start}/my%20clip%20%281%29.mp4");
   for (given, link) in [
      (own.clone(), own.as_str()),
      (format!("{start}/a/b.mp4"), kept),
      (format!("{start}/a(b).mp4"), kept),
      (format!("{start}/"), kept),
      ("https://poo.wang/r/../a.mp4".to_owned(), kept),
   ] {
      let named = format!("[my clip (1).mp4]({link})");
      app.reply(message(channel, &named), 200);
      app.web_text(LITTERBOX, 200, kept);
      app.web(RELAY, 200, &json!({"url": given}));
      upload(app, "my clip (1).mp4", "");
      assert_eq!(app.requests().last(), Some(&message(channel, &named)));
   }
});

scenario!(hands_over_a_link_discord_does_not_take, |app| {
   let channel = app.server().channel().open();
   app.reply(message(channel, LINK), 403);
   taking(app, LINK);

   upload(app, "photo.png", "poo.wang");

   assert_eq!(app.copied(), [LINK]);
   let toasts = app.toasts();
   assert!(toasts[0].starts_with("Discord didn't take it"));
   assert!(toasts[0].ends_with("so the link is in your clipboard"));
});

scenario!(sends_as_who_picked_the_file_after_a_switch, |app| {
   let channel = posting(app, LINK);
   taking(app, LINK);
   app.switch_on_fetch(42);

   upload(app, "photo.png", "poo.wang");

   assert_eq!(app.copied(), [LINK]);
   if matches!(app.host(), Host::Android | Host::Ios) {
      // A phone sends as the account in front alone.
      assert_eq!(app.toasts(), [SWITCHED]);
   } else {
      assert_eq!(app.toasts(), [SENT]);
      assert_eq!(app.requests(), [message(channel, LINK)]);
      let requests = app.raw_requests();
      assert_eq!(requests.last().and_then(|last| last.user), Some(app.me()));
   }
});

scenario!(types_no_link_into_the_message_of_another_account, |app| {
   posting(app, LINK);
   taking(app, LINK);
   app.setting("after").pick("insert");
   app.switch_on_fetch(42);

   upload(app, "photo.png", "poo.wang");

   assert_eq!(app.toasts(), [SWITCHED]);
   assert_eq!(app.copied(), [LINK]);
});

scenario!(types_the_link_into_the_message_box_it_was_asked_in, |app| {
   if !matches!(app.host(), Host::Linux | Host::Windows) {
      return;
   }
   let channel = posting(app, LINK);
   let thread = app.dm().open_beside(channel);
   app.setting("after").pick("insert");

   for asked in [thread, channel] {
      taking(app, LINK);
      app.pick_file("photo.png", b"0123456789");
      app.attach_actions()[0].press(asked);
      assert_eq!(app.composed_in(asked), [LINK]);
   }
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(copies_the_link_when_its_message_box_is_gone, |app| {
   posting(app, LINK);
   if matches!(app.host(), Host::Macos) {
      return;
   }
   taking(app, LINK);
   app.setting("after").pick("insert");
   app.pick_file("photo.png", b"0123456789");

   app.attach_actions()[0].press(app.dm());

   assert_eq!(app.composed(), [""; 0]);
   assert_eq!(app.toasts(), [
      "There is no message box to put it in, so the link is in your clipboard"
   ]);
   assert_eq!(app.copied(), [LINK]);
});

scenario!(shows_where_the_setting_says, |app| {
   let channel = posting(app, LINK);
   if matches!(app.host(), Host::Macos) {
      // No `+` menu takes the row here, so the chat bar has the button.
      assert!(app.attach_actions().is_empty());
      assert!(app.has_button(MountSlot::ComposerActions));
   } else {
      assert!(!app.has_button(MountSlot::ComposerActions));
      taking(app, LINK);
      app.pick_file("photo.png", b"0123456789");
      app.attach_actions()[0].press(channel);
      assert_eq!(app.toasts(), [SENT]);
   }

   app.setting("shown").pick("command");
   assert!(app.attach_actions().is_empty());
   assert!(!app.has_button(MountSlot::ComposerActions));

   app.setting("shown").pick("bar");
   assert!(app.attach_actions().is_empty());
   let before = app.requests().len();
   taking(app, LINK);
   app.pick_file("photo.png", b"0123456789");
   app.button(MountSlot::ComposerActions).press();
   assert_eq!(app.requests().len(), before + 1);
});

/// Has Discord refuse `files` for being over nine bytes.
fn refused(app: &App, channel: Channel, files: &[&str]) -> bool {
   let files = files
      .iter()
      .map(|name| (*name, b"0123456789".as_slice()))
      .collect::<Vec<_>>();
   app.refuse_files(channel, 9, &files)
}

scenario!(asks_before_it_uploads_what_discord_refuses, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let shown = relaying(app, "png");
   let channel = posting(app, &shown);

   // Dismissed, which leaves Discord's own dialog away all the same.
   assert!(refused(app, channel, &["photo.png"]));
   assert_eq!(app.raw_requests(), []);

   app.pick(2);
   assert!(refused(app, channel, &["photo.png"]));
   assert_eq!(app.raw_requests(), []);

   app.pick(0);
   assert!(refused(app, channel, &["photo.png"]));
   assert_eq!(app.requests(), [message(channel, &shown)]);
});

scenario!(stops_asking_once_told_to_always_upload, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let shown = relaying(app, "png");
   let channel = posting(app, &shown);

   app.pick(1);
   assert!(refused(app, channel, &["photo.png", "other.png"]));
   // A question would go unanswered here, and nothing would be sent.
   assert!(refused(app, channel, &["photo.png"]));

   assert_eq!(app.requests(), [0; 3].map(|_| message(channel, &shown)));
});

scenario!(leaves_refused_files_to_discord_when_told_to, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let shown = relaying(app, "png");
   let channel = posting(app, &shown);
   app.setting("refused").pick("never");
   assert!(!refused(app, channel, &["photo.png"]));

   app.setting("refused").pick("always");
   assert!(refused(app, channel, &["photo.png"]));
   assert_eq!(app.requests(), [message(channel, &shown)]);
});

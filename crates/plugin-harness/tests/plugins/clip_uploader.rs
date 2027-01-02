use phoenix_runtime::MountSlot;
use plugin_harness::{
   Api,
   App,
   Change,
   Method,
   scenario,
};
use serde_json::json;

fn banners(app: &App) -> Vec<String> {
   app.banners()
      .into_iter()
      .map(|banner| banner.title)
      .collect()
}

scenario!(requires_confirmation_in_the_original_channel, |app| {
   let channel = app.dm().open();
   let other = app.dm();
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   button.press_in(other);
   assert_eq!(app.raw_requests().len(), 0);
   assert_eq!(app.draft_reads(), 0);
   assert!(
      banners(app)
         .iter()
         .any(|s| s.contains("channel or account changed"))
   );
});

scenario!(reserves_only_after_confirmation, |app| {
   let channel = app.dm().open();
   let path = format!("/channels/{}/attachments", channel.id());
   let url = "https://uploads.example/clip.mp4";
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path,
      },
      200,
      &json!({"attachments":[{"upload_url":url,"upload_filename":"mock/clip.mp4"}]}),
   );
   app.web(url, 200, &"");
   app.reply(
      Api::SendMessage {
         channel: channel.id(),
         content: String::new(),
      },
      200,
   );
   app.type_message("  \n\t");
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   assert_eq!(app.draft_reads(), 0);
   button.press_in(channel);
   assert_eq!(app.draft_reads(), 1);
   let calls = app.raw_requests();
   let [reservation, put, message] = calls.as_slice() else {
      panic!("expected three requests")
   };
   let body: serde_json::Value = serde_json::from_slice(&reservation.body).unwrap();
   assert_eq!(body["files"][0]["file_size"], put.body.len());
   assert_eq!(body["files"][0]["is_clip"], true);
   if std::env::var_os("SUNBIRD_TEST_FULL_CLIP").is_some() {
      assert_eq!(put.body.len(), 100 << 20);
   }
   assert_eq!(put.method, "PUT");
   assert_eq!(put.url, url);
   assert_eq!(&put.body[put.body.len() - 20..put.body.len() - 16], b"uuid");
   assert_eq!(message.url, format!("/channels/{}/messages", channel.id()));
   let posted: serde_json::Value = serde_json::from_slice(&message.body).unwrap();
   assert_eq!(posted["content"], "");
   let clip = &posted["attachments"][0];
   assert_eq!(clip["is_clip"], true);
   assert_eq!(clip["uploaded_filename"], "mock/clip.mp4");
   assert_eq!(clip["clip_created_at"], "2015-01-01T00:00:00.000Z");
   assert_eq!(clip["clip_participant_ids"], json!([app.me().to_string()]));
});

scenario!(includes_the_confirmed_channels_latest_draft, |app| {
   let other = app.dm().open();
   app.type_message("different channel");
   let channel = app.dm().open_beside(other);
   app.type_message("draft before choosing the clip");
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   assert_eq!(app.draft_reads(), 0);

   let text = "  First line 🎬\nSecond line  ";
   app.type_message(text);
   let url = "https://uploads.example/clip.mp4";
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path:   format!("/channels/{}/attachments", channel.id()),
      },
      200,
      &json!({"attachments":[{"upload_url":url,"upload_filename":"mock/clip.mp4"}]}),
   );
   app.web(url, 200, &"");
   app.reply(
      Api::SendMessage {
         channel: channel.id(),
         content: text.to_owned(),
      },
      200,
   );
   let _ = other.open_beside(channel);
   button.press_in(channel);
   assert_eq!(app.draft_reads(), 1);
   let requests = app.raw_requests();
   let message = requests.last().unwrap();
   assert_eq!(message.url, format!("/channels/{}/messages", channel.id()));
   let posted: serde_json::Value = serde_json::from_slice(&message.body).unwrap();
   assert_eq!(posted["content"], text);
   assert_eq!(posted["attachments"][0]["is_clip"], true);
   assert_eq!(channel.draft().as_deref(), Some(text));
   assert!(
      banners(app)
         .iter()
         .any(|banner| banner.contains("still in the message box"))
   );
});

scenario!(respects_video_setting, |app| {
   let channel = app.dm().open();
   app.setting("video").switch(false);
   app.button(MountSlot::ComposerActions).press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   assert!(
      banners(app)
         .iter()
         .any(|s| s.contains("Video clips are disabled"))
   );
});

scenario!(cancel_does_not_upload, |app| {
   let channel = app.dm().open();
   app.button(MountSlot::ComposerActions).press_in(channel);
   let cancel = app.button(MountSlot::ComposerActions);
   assert_eq!(cancel.label(), "Cancel prepared clip");
   cancel.press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   assert!(
      banners(app)
         .iter()
         .any(|s| s.contains("Prepared clip cancelled"))
   );
});

scenario!(follows_discord_language_without_resetting_settings, |app| {
   let channel = app.dm().open();
   let slot = MountSlot::ComposerActions;
   assert_eq!(app.button(slot).label(), "Choose a clip");
   app.setting("video").switch(false);

   app.language("tr-TR");
   app.change(Change::Settings);
   assert_eq!(app.button(slot).label(), "Klip seç");
   assert_eq!(app.setting("video").title(), "Video klipleri");
   assert!(app.setting("zip").description().contains(".mp4 uzantısını"));
   app.button(slot).press_in(channel);
   assert!(
      banners(app)
         .iter()
         .any(|text| text == "Video klipleri devre dışı.")
   );

   app.setting("video").switch(true);
   app.button(slot).press_in(channel);
   assert_eq!(app.button(slot).label(), "Hazırlanan klibi iptal et");
   assert!(
      banners(app)
         .iter()
         .any(|text| text.contains("60 saniye içinde"))
   );

   app.language("de");
   app.change(Change::Settings);
   assert_eq!(app.setting("video").title(), "Video clips");
   let cancel = app.button(slot);
   assert_eq!(cancel.label(), "Cancel prepared clip");
   cancel.press_in(channel);
   app.wait_until("the cancelled clip leaves the composer", |app| {
      app.button(MountSlot::ComposerActions).label() == "Choose a clip"
   });
   assert_eq!(app.raw_requests().len(), 0);
});

scenario!(rejects_unencrypted_upload_destination, |app| {
   let channel = app.dm().open();
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path:   format!("/channels/{}/attachments", channel.id()),
      },
      200,
      &json!({"attachments":[{"upload_url":"http://bad.example/clip","upload_filename":"clip"}]}),
   );
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   button.press_in(channel);
   assert!(!app.raw_requests().iter().any(|r| r.method == "PUT"));
   assert!(
      banners(app)
         .iter()
         .any(|s| s.contains("upload address was invalid"))
   );
});

scenario!(failed_put_is_private_and_never_posts_a_message, |app| {
   let channel = app.dm().open();
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path: format!("/channels/{}/attachments",channel.id()),
      },
      200,
      &json!({"attachments":[{"upload_url":"https://uploads.example/test?secret=private","upload_filename":"test"}]}),
   );
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   button.press_in(channel);
   let notices = banners(app).join(" ");
   assert!(notices.contains("Network connection failed"));
   assert!(!notices.contains("private"));
   let requests = app.raw_requests();
   assert_eq!(
      requests
         .iter()
         .map(|r| r.method.as_str())
         .collect::<Vec<_>>(),
      ["POST", "PUT", "DELETE"]
   );
});

scenario!(upload_refusal_includes_http_status, |app| {
   let channel = app.dm().open();
   let url = "https://uploads.example/refused";
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path:   format!("/channels/{}/attachments", channel.id()),
      },
      200,
      &json!({"attachments":[{"upload_url":url,"upload_filename":"test"}]}),
   );
   app.web(url, 403, &"");
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   button.press_in(channel);
   assert!(banners(app).iter().any(|s| s.contains("HTTP 403")));
   assert_eq!(app.raw_requests().last().unwrap().method, "DELETE");
});

scenario!(unreadable_draft_preserves_confirmation, |app| {
   let channel = app.dm().open();
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   let _ = app.dm().open();
   button.press_in(channel);
   assert_eq!(app.raw_requests().len(), 0);
   assert!(banners(app).iter().any(|s| s.contains("Could not read")));
   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Cancel prepared clip"
   );
   let _ = channel.open();
   app.type_message("   ");
   button.press_in(channel);
   assert_eq!(app.raw_requests().len(), 1);
});

fn post_attempt(app: &App, status: Option<u16>) -> Vec<String> {
   let channel = app.dm().open();
   let url = "https://uploads.example/confirmed";
   app.reply_with(
      Api::Other {
         method: Method::Post,
         path:   format!("/channels/{}/attachments", channel.id()),
      },
      200,
      &json!({"attachments":[{"upload_url":url,"upload_filename":"test"}]}),
   );
   app.web(url, 200, &"");
   let message = Api::SendMessage {
      channel: channel.id(),
      content: String::new(),
   };
   if let Some(status) = status {
      app.reply(message, status);
   } else {
      app.timeout(message);
   }
   let button = app.button(MountSlot::ComposerActions);
   button.press_in(channel);
   button.press_in(channel);
   app.raw_requests().into_iter().map(|r| r.method).collect()
}

scenario!(lost_message_response_keeps_the_upload, |app| {
   assert_eq!(post_attempt(app, None), ["POST", "PUT", "POST"]);
   assert!(banners(app).iter().any(|s| s.contains("Check the channel")));
});

scenario!(message_gateway_error_keeps_the_upload, |app| {
   assert_eq!(post_attempt(app, Some(504)), ["POST", "PUT", "POST"]);
   assert!(banners(app).iter().any(|s| s.contains("Check the channel")));
});

scenario!(rejected_message_discards_the_upload, |app| {
   assert_eq!(post_attempt(app, Some(403)), [
      "POST", "PUT", "POST", "DELETE"
   ]);
});

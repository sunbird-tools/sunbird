use plugin_harness::{
   Api,
   App,
   Message,
   Method,
   scenario,
};
use serde_json::json;

const SLOT: &str = "https://upload.example/slot";

fn mine(app: &App) -> Message {
   Message::new(900).in_channel(500).by(app.me())
}

scenario!(shows_only_in_my_own_edit_box, |app| {
   let buttons = app.edit_buttons();
   assert_eq!(buttons.len(), 1);
   assert_eq!(buttons[0].label(), "Add Attachments");
   assert!(buttons[0].shown_on(&mine(app)));
   assert!(!buttons[0].shown_on(&Message::new(901)));
});

scenario!(does_nothing_when_no_file_is_picked, |app| {
   app.edit_buttons()[0].press(&mine(app));
   assert!(app.raw_requests().is_empty());
});

fn api(method: Method, path: &str) -> Api {
   Api::Other {
      method,
      path: path.to_owned(),
   }
}

/// Discord with one file on the message and a slot for the next.
fn discord(app: &App) {
   app.reply_with(
      Api::Messages { channel: 500 },
      200,
      &json!([{"id": "900", "attachments": [{"id": "77"}]}]),
   );
   app.reply_with(
      api(Method::Post, "/channels/500/attachments"),
      200,
      &json!({"attachments": [{"upload_url": SLOT, "upload_filename": "up/cat.png"}]}),
   );
   app.reply(api(Method::Patch, "/channels/500/messages/900"), 200);
}

fn pick(app: &App) {
   app.pick_file("cat.png", b"meow");
   app.edit_buttons()[0].press(&mine(app));
}

scenario!(posts_the_picked_file_and_keeps_the_old_one, |app| {
   discord(app);
   app.web(SLOT, 200, &json!({}));
   pick(app);

   assert!(app.toasts().is_empty(), "{:?}", app.toasts());
   let requests = app.raw_requests();
   let [_, ask, put, patch] = &requests[..] else {
      panic!("not one upload and one edit: {}", requests.len());
   };
   let body = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
   assert_eq!(body(&ask.body)["files"][0]["file_size"], 4);
   assert_eq!(put.body, b"meow");
   assert_eq!(put.headers, [(
      "Content-Type".to_owned(),
      "image/png".to_owned()
   )]);
   assert_eq!(
      body(&patch.body),
      json!({"attachments": [
         {"id": "77"},
         {"id": "0", "filename": "cat.png", "uploaded_filename": "up/cat.png"},
      ]})
   );
});

scenario!(leaves_the_message_alone_when_the_upload_fails, |app| {
   discord(app);
   app.web(SLOT, 403, &json!({}));
   pick(app);

   assert_eq!(app.toasts(), ["Couldn't add it: discord said 403"]);
   assert_eq!(app.raw_requests().len(), 3);
});

scenario!(posts_a_pasted_file, |app| {
   discord(app);
   app.web(SLOT, 200, &json!({}));

   app.edit_buttons()[0].paste("image.png", b"shot", &mine(app));

   let requests = app.raw_requests();
   assert_eq!(requests.len(), 4);
   assert_eq!(requests[2].body, b"shot");
});

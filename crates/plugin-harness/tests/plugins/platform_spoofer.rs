use base64::{
   Engine as _,
   engine::general_purpose::{
      STANDARD,
      STANDARD_NO_PAD,
   },
};
use plugin_harness::{
   App,
   Change,
   Host,
   UserAction,
   scenario,
};
use serde_json::{
   Value,
   json,
};

/// The token of `user`'s sign-in number `issued`.
fn fixture(user: u64, issued: usize) -> String {
   format!(
      "{}.issued{issued}.fixture",
      STANDARD_NO_PAD.encode(user.to_string())
   )
}

fn properties() -> Value {
   json!({"os":"Linux","browser":"Discord Client","client_build_number":9,"design_id":0,"os_version_is_release":true})
}

/// The `X-Super-Properties` the client writes.
fn native() -> String {
   STANDARD.encode(properties().to_string())
}

/// The `os/browser` an `X-Super-Properties` `value` names, every other field
/// of it checked to be the client's own.
fn named(value: &str) -> String {
   let mut sent: Value = serde_json::from_slice(&STANDARD.decode(value).unwrap()).unwrap();
   let name = format!(
      "{}/{}",
      sent["os"].as_str().unwrap(),
      sent["browser"].as_str().unwrap()
   );
   let own = properties();
   sent["os"] = own["os"].clone();
   sent["browser"] = own["browser"].clone();
   assert_eq!(sent, own, "more than os and browser changed");
   name
}

/// `account`'s Identify and API requests present `os` and `browser` with
/// every other field as the client wrote it, and its Resume is untouched.
fn check_identity(app: &App, account: &str, os: &str, browser: &str) {
   let mut expected = properties();
   expected["os"] = json!(os);
   expected["browser"] = json!(browser);
   let mut frame = json!({"op":2,"d":{"token":account,"properties":properties(),"presence":{"status":"dnd"},"capabilities":123}});
   let output = app
      .gateway_sends(&frame.to_string())
      .expect("the frame goes out");
   frame["d"]["properties"] = expected;
   assert_eq!(
      serde_json::from_str::<Value>(&output).unwrap(),
      frame,
      "Identify changed more than its properties"
   );
   assert_eq!(
      named(&app.api_properties("GET", "/users/@me", Some(account), &native())),
      format!("{os}/{browser}"),
      "REST properties"
   );
   let resume = json!({"op":6,"d":{"token":account,"session_id":"active","seq":43}}).to_string();
   assert_eq!(app.gateway_sends(&resume).as_deref(), Some(resume.as_str()));
}

/// Signs the account in for the `issued`th time, the way the client does:
/// its token and what the sign-in request presented.
fn sign_in(app: &App, issued: usize) -> (String, String) {
   let presented = named(&app.api_properties("POST", "/auth/login", None, &native()));
   (fixture(app.me(), issued), presented)
}

fn sign_out(app: &App, account: &str) {
   let _ = app.api_properties("POST", "/auth/logout", Some(account), &native());
}

/// What a pick made by hand says while the account stays signed in as
/// another platform.
fn waits(pick: &str) -> String {
   format!("{pick} applies once you log out and back in")
}

fn platform_row(app: &App) -> UserAction<'_> {
   app.status_actions()
      .into_iter()
      .find(|row| row.label().starts_with("Platform:"))
      .expect("platform row")
}

scenario!(a_token_held_before_keeps_the_real_platform, |app| {
   let account = fixture(app.me(), 0);
   // The saved platform is asked for from the start, and a token the client
   // already held is no sign-in: it stays what it signed in as.
   check_identity(app, &account, "Linux", "Discord Client");
   app.change(Change::SignedIn);
   // A phone where nothing was picked yet shows no pick: the default
   // changes no sign-in there.
   if matches!(app.host(), Host::Android | Host::Ios) {
      assert_eq!(platform_row(app).label(), "Platform: Linux");
      let children = platform_row(app).children(app.me_as_user());
      assert_eq!(
         children
            .iter()
            .filter(|row| row.starts_with('✓') || row.ends_with(')'))
            .collect::<Vec<_>>(),
         ["✓ Linux"]
      );
   }
   app.setting("platform").pick("android");
   // The pick waits, and says so on a phone as well, where it is the first
   // platform asked for.
   assert_eq!(app.toasts(), [waits("Android")]);
   check_identity(app, &account, "Linux", "Discord Client");
   assert_eq!(
      app.gateway_sends(r#"{"op":1,"d":3}"#).as_deref(),
      Some(r#"{"op":1,"d":3}"#)
   );
   // The row is in the menu where you set your status, on a phone too.
   assert!(
      !app
         .user_actions()
         .iter()
         .any(|row| row.label().starts_with("Platform:"))
   );
   assert!(platform_row(app).shown_on(app.me_as_user()));
   // It names the pick, and what the account stays until it signs in again.
   assert_eq!(platform_row(app).label(), "Platform: Android (now Linux)");
   let children = platform_row(app).children(app.me_as_user());
   assert!(children.contains(&"Linux (now)".to_owned()), "{children:?}");
   assert!(
      children.contains(&"✓ Android (after re-login)".to_owned()),
      "{children:?}"
   );
   // What the pick changes: the next sign-in.
   assert_eq!(
      named(&app.super_properties(&native())),
      "Android/Discord Android"
   );
});

scenario!(a_sign_in_presents_the_pick_and_keeps_it, |app| {
   app.setting("platform").pick("playstation");
   let (account, presented) = sign_in(app, 1);
   assert_eq!(presented, "Playstation/Discord Embedded");
   check_identity(app, &account, "Playstation", "Discord Embedded");
   app.change(Change::SignedIn);
   // Another pick changes nothing for the account signed in.
   assert_eq!(platform_row(app).label(), "Platform: PlayStation");
   platform_row(app).press_row(4, app.me_as_user());
   assert_eq!(
      platform_row(app).label(),
      "Platform: Android (now PlayStation)"
   );
   let children = platform_row(app).children(app.me_as_user());
   assert!(
      children.contains(&"PlayStation (now)".to_owned()),
      "{children:?}"
   );
   assert!(
      children.contains(&"✓ Android (after re-login)".to_owned()),
      "{children:?}"
   );
   let said = app.toasts();
   assert_eq!(
      said
         .iter()
         .filter(|toast| **toast == waits("Android"))
         .count(),
      1,
      "{said:?}"
   );
   check_identity(app, &account, "Playstation", "Discord Embedded");
   // Nor for an account which never signed in here.
   check_identity(app, &fixture(app.me() + 1, 0), "Linux", "Discord Client");
   // A plugin which starts again asks for the saved pick, and the account
   // stays what it signed in as.
   app.restart();
   assert!(app.toasts().len() <= said.len(), "a start says nothing");
   check_identity(app, &account, "Playstation", "Discord Embedded");
   // Signing out and back in is what applies the pick.
   sign_out(app, &account);
   let (again, presented) = sign_in(app, 2);
   assert_eq!(presented, "Android/Discord Android");
   check_identity(app, &again, "Android", "Discord Android");
   app.change(Change::SignedIn);
   assert_eq!(platform_row(app).label(), "Platform: Android");
});

scenario!(
   each_platform_signs_in_as_itself_with_the_native_fields,
   |app| {
      let mut account = fixture(app.me(), 0);
      check_identity(app, &account, "Linux", "Discord Client");
      app.change(Change::SignedIn);
      let choices = [
         ("Windows", "Windows", "Discord Client"),
         ("macOS", "Mac OS X", "Discord Client"),
         ("Linux", "Linux", "Discord Client"),
         ("Web", "Other", "Discord Web"),
         ("Android", "Android", "Discord Android"),
         ("iOS", "iOS", "Discord iOS"),
         ("Embedded", "Linux", "Discord Embedded"),
         ("PlayStation", "Playstation", "Discord Embedded"),
         ("Xbox", "Xbox", "Discord Embedded"),
      ];
      for (index, (label, os, browser)) in choices.into_iter().enumerate() {
         platform_row(app).press_row(u32::try_from(index).unwrap(), app.me_as_user());
         sign_out(app, &account);
         let (next, presented) = sign_in(app, index + 1);
         assert_eq!(presented, format!("{os}/{browser}"));
         account = next;
         check_identity(app, &account, os, browser);
         app.change(Change::SignedIn);
         assert_eq!(platform_row(app).label(), format!("Platform: {label}"));
         let children = platform_row(app).children(app.me_as_user());
         assert_eq!(children[index], format!("✓ {label}"));
         assert_eq!(children.iter().filter(|s| s.starts_with('✓')).count(), 1);
         assert!(
            !children
               .iter()
               .any(|s| s.ends_with("(after re-login)") || s.ends_with("(now)")),
            "{children:?}"
         );
      }
   }
);

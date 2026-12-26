use std::fs;

use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Host,
   scenario,
};

scenario!(the_picked_color_reaches_the_badge, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.button(MountSlot::HeaderActions).press();
   let page = app.page();
   assert_eq!(page.badge_color(), Some(0x58_65F2));
   page.pick_color(0x01_2ABC);
   assert_eq!(app.page().badge_color(), Some(0x01_2ABC));
});

/// What `/example-secret typed` answers.
fn secret(app: &App, typed: &str) -> String {
   drop(app.command("example-secret", typed));
   app.toasts().pop().unwrap_or_default()
}

// Check the value in the recording store, not in the command's reply.
fn example_code() -> Option<String> {
   phoenix_runtime::platform().unwrap().secret("example", "code").unwrap()
}

scenario!(a_secret_is_kept_replaced_and_forgotten, |app| {
   assert_eq!(secret(app, "get code"), "(nothing)");
   assert_eq!(secret(app, "set code one"), "kept");
   assert_eq!(secret(app, "set code two"), "kept");
   assert_eq!(secret(app, "get code"), "present");
   assert_eq!(example_code().as_deref(), Some("two"));
   assert_eq!(secret(app, "delete code"), "forgotten");
   assert_eq!(secret(app, "get code"), "(nothing)");
   assert_eq!(secret(app, "get ../code"), "bad-name");
   assert_eq!(secret(app, &format!("set code {}", "x".repeat(1025))), "bad-value");
});

/// A JS plugin that stores what it found as `code`, then keeps its own.
const OTHER: &str = r#"
(async () => {
   const { secrets, storage } = phoenix;
   const refused = [() => secrets.get("../code"), () => secrets.set("code", "")].filter((call) => {
      try {
         call();
      } catch {
         return true;
      }
   });
   const found = await secrets.get("code");
   await secrets.set("code", "of js");
   await secrets.set("gone", "soon");
   await secrets.delete("gone");
   storage.set("seen", [refused.length, found, await secrets.get("code"), await secrets.get("gone")]);
})();
"#;

scenario!(a_secret_stays_with_its_plugin, |app| {
   let stored = phoenix_runtime::state().unwrap().storage_path("other");
   let run_other = |found: &str| {
      phoenix_runtime::save_source("other", OTHER.to_owned()).unwrap();
      let seen = format!(r#"[2,{found},"of js",null]"#);
      app.wait_until("reading its secrets", |_| {
         fs::read_to_string(&stored).is_ok_and(|stored| stored.contains(&seen))
      });
   };

   assert_eq!(secret(app, "set code rust"), "kept");
   run_other("null");
   assert_eq!(secret(app, "get code"), "present");
   assert_eq!(example_code().as_deref(), Some("rust"));

   // Like its storage, they are there for a copy installed later.
   phoenix_runtime::uninstall("other").unwrap();
   assert!(stored.is_file());
   run_other(r#""of js""#);
});

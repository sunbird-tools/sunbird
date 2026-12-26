//! Keeps chosen activities out of what others see, a port of IgnoreActivities
//! for Vencord. Each presence update the client sends loses the activities a
//! line of the list names, by their name or their application's id, and those
//! of the kinds switched off. The custom status always stays.

use std::cell::RefCell;

use exports::sunbird::plugin::gateway_send_handler::Verdict;
use sunbird::plugin::{
   gateway_send::{
      SendHook,
      intercept,
   },
   json::Value,
};
use sunbird_sdk::SendOp;

#[derive(Clone, sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "ignored",
      title = "Activities to hide",
      description = "One per line: the name others see, like Minecraft, or the application's id. \
                     Case doesn't matter. Changes show the next time Discord updates your status",
      default = "",
      multiline
   )]
   ignored:   String,
   #[setting(
      key = "playing",
      title = "Hide every game",
      description = "Hides all Playing activities, not only the ones listed",
      default = false
   )]
   playing:   bool,
   #[setting(key = "streaming", title = "Hide streaming", default = false)]
   streaming: bool,
   #[setting(
      key = "listening",
      title = "Hide listening",
      description = "Like Spotify",
      default = false
   )]
   listening: bool,
   #[setting(key = "watching", title = "Hide watching", default = false)]
   watching:  bool,
   #[setting(key = "competing", title = "Hide competing", default = false)]
   competing: bool,
}

/// Discord's activity types, resources/presence#activity-object-activity-types.
const PLAYING: i64 = 0;
const STREAMING: i64 = 1;
const LISTENING: i64 = 2;
const WATCHING: i64 = 3;
const CUSTOM: i64 = 4;
const COMPETING: i64 = 5;

thread_local! {
   static HOOK: RefCell<Option<SendHook>> = const { RefCell::new(None) };
}

/// The list's lines, trimmed and lowercased, without blanks.
fn entries(list: &str) -> Vec<String> {
   list
      .lines()
      .map(|line| line.trim().to_lowercase())
      .filter(|line| !line.is_empty())
      .collect()
}

/// Whether `activity` should stay out of the presence.
fn hidden(activity: &Value, options: &Options, list: &[String]) -> bool {
   let kind = activity
      .get("type")
      .and_then(|kind| kind.integer())
      .unwrap_or(PLAYING);
   let by_kind = match kind {
      CUSTOM => return false,
      PLAYING => options.playing,
      STREAMING => options.streaming,
      LISTENING => options.listening,
      WATCHING => options.watching,
      COMPETING => options.competing,
      _ => false,
   };
   if by_kind {
      return true;
   }
   let name = activity
      .get("name")
      .and_then(|name| name.text())
      .map(|name| name.trim().to_lowercase());
   let app = activity
      .get("application_id")
      .and_then(|id| id.text().or_else(|| id.unsigned().map(|id| id.to_string())));
   list.iter().any(|entry| {
      name.as_deref() == Some(entry.as_str()) || app.as_deref() == Some(entry.as_str())
   })
}

/// `d` of a presence update without the hidden activities, or none when it
/// keeps them all.
fn filtered(d: &str, options: &Options) -> Option<String> {
   let presence = Value::parse(d)?;
   let activities = presence.get("activities")?.items();
   let list = entries(&options.ignored);
   let kept = activities
      .iter()
      .filter(|activity| !hidden(activity, options, &list))
      .map(Value::to_text)
      .collect::<Vec<_>>();
   if kept.len() == activities.len() {
      return None;
   }
   presence
      .set("activities", &format!("[{}]", kept.join(",")))
      .then(|| presence.to_text())
}

struct IgnoreActivities;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [gateway_send],
   description: "Hides the games and other activities you pick from your status",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for IgnoreActivities {
   async fn init() -> Result<(), String> {
      let hook = intercept(0, SendOp::PresenceUpdate.op())
         .map_err(|err| format!("status updates can't be changed: {err:?}"))?;
      HOOK.set(Some(hook));
      Ok(())
   }

   fn gateway_send(_tag: u32, _op: u32, d: String) -> Verdict {
      filtered(&d, &Options::load()).map_or(Verdict::Keep, Verdict::Replace)
   }
}

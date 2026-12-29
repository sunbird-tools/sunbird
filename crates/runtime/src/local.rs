//! Messages shown only on this device, fed to Phoenix's own message handlers.

use std::{
   collections::BTreeMap,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use serde::Serialize;
use serde_json::value::RawValue;

use crate::{
   DecorationHit,
   gateway,
};

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const EPHEMERAL: u32 = 1 << 6;
/// Fills the snowflake's low 22 bits, so messages added in one millisecond
/// get distinct ids.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How far the bars under messages shown here are, 0 to 1, by message id.
static PROGRESS: Mutex<BTreeMap<u64, f32>> = Mutex::new(BTreeMap::new());

/// The links under messages shown here, by message id.
static ACTIONS: Mutex<BTreeMap<u64, Arc<str>>> = Mutex::new(BTreeMap::new());

fn bars() -> MutexGuard<'static, BTreeMap<u64, f32>> {
   PROGRESS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn actions() -> MutexGuard<'static, BTreeMap<u64, Arc<str>>> {
   ACTIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How far the bar under message `id` is, 0 to 1, when it has one.
#[must_use]
pub fn progress(id: u64) -> Option<f32> {
   bars().get(&id).copied()
}

/// The label of the link under message `id`, when it has one. A press on it is
/// [`action_hit`].
#[must_use]
pub fn action(id: u64) -> Option<Arc<str>> {
   actions().get(&id).cloned()
}

/// A press on the link under message `id`, which stands in for a decorator.
#[must_use]
pub const fn action_hit(id: u64) -> DecorationHit {
   DecorationHit {
      decorator: id,
      piece:     0,
   }
}

/// Whether any message shown here has a bar or a link.
#[must_use]
pub fn any_extras() -> bool {
   !bars().is_empty() || !actions().is_empty()
}

/// Puts the link `label` under message `id`, or takes it off.
pub(crate) fn set_action(id: u64, label: Option<&str>) {
   let label = label
      .map(str::trim)
      .filter(|label| !label.is_empty())
      .map(Arc::<str>::from);
   let before = label.clone().map_or_else(
      || actions().remove(&id),
      |label| actions().insert(id, label),
   );
   if before != label
      && let Some(platform) = crate::platform()
   {
      platform.extras_changed(id);
   }
}

/// Puts a bar filled `done` of the way under message `id`, or takes it off.
pub(crate) fn set_progress(id: u64, done: Option<f32>) {
   let done = done
      .filter(|done| !done.is_nan())
      .map(|done| done.clamp(0.0, 1.0));
   let before = done.map_or_else(|| bars().remove(&id), |done| bars().insert(id, done));
   if before != done
      && let Some(platform) = crate::platform()
   {
      platform.extras_changed(id);
   }
}

#[derive(Serialize)]
struct Author<'a> {
   id:            &'static str,
   username:      &'a str,
   global_name:   &'a str,
   discriminator: &'static str,
   avatar:        Option<()>,
   bot:           bool,
   public_flags:  u32,
}

#[derive(Serialize)]
struct LocalMessage<'a> {
   id:               &'a str,
   nonce:            &'a str,
   channel_id:       &'a str,
   #[serde(skip_serializing_if = "Option::is_none")]
   guild_id:         Option<&'a str>,
   content:          &'a str,
   #[serde(rename = "type")]
   kind:             u32,
   flags:            u32,
   tts:              bool,
   mention_everyone: bool,
   mentions:         [(); 0],
   mention_roles:    [(); 0],
   attachments:      [(); 0],
   embeds:           &'a RawValue,
   components:       [(); 0],
   pinned:           bool,
   timestamp:        &'a str,
   edited_timestamp: Option<()>,
   author:           Author<'a>,
}

#[derive(Serialize)]
struct Deleted<'a> {
   id:         &'a str,
   channel_id: &'a str,
}

#[derive(Serialize)]
struct Changed<'a> {
   id:         &'a str,
   channel_id: &'a str,
   content:    &'a str,
}

/// Who a local message shows as, and where.
pub struct Options<'a> {
   pub author:   &'a str,
   pub guild_id: Option<&'a str>,
   /// A JSON array of embed objects.
   pub embeds:   &'a RawValue,
}

/// Shows `content` in `channel_id` as an ephemeral message from `author` and
/// returns its id. Nothing is sent to Discord.
#[must_use]
pub fn add(channel_id: &str, content: &str, options: &Options<'_>) -> Option<String> {
   add_for(channel_id, content, options, None)
}

pub(crate) fn add_for(
   channel_id: &str,
   content: &str,
   options: &Options<'_>,
   target: Option<gateway::Destination>,
) -> Option<String> {
   let event = gateway::event("MESSAGE_CREATE")?;
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default();
   let millis = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
   let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed) & 0x3F_FFFF;
   let id = (millis.saturating_sub(DISCORD_EPOCH_MS) << 22 | sequence).to_string();
   let timestamp = iso8601(now.as_secs(), now.subsec_millis());
   let message = LocalMessage {
      id: &id,
      nonce: &id,
      channel_id,
      guild_id: options.guild_id,
      content,
      kind: 0,
      flags: EPHEMERAL,
      tts: false,
      mention_everyone: false,
      mentions: [],
      mention_roles: [],
      attachments: [],
      embeds: options.embeds,
      components: [],
      pinned: false,
      timestamp: &timestamp,
      edited_timestamp: None,
      author: Author {
         id:            "0",
         username:      options.author,
         global_name:   options.author,
         discriminator: "0000",
         avatar:        None,
         bot:           true,
         public_flags:  0,
      },
   };
   let json = serde_json::to_string(&message).expect("a local message serializes");
   gateway::enqueue_for(event, json, target);
   Some(id)
}

/// Changes the text of the message [`add_for`] gave `id` to.
pub(crate) fn rewrite(
   channel_id: &str,
   id: &str,
   content: &str,
   target: gateway::Destination,
) -> bool {
   let Some(event) = gateway::event("MESSAGE_UPDATE") else {
      return false;
   };
   let changed = Changed {
      id,
      channel_id,
      content,
   };
   let json = serde_json::to_string(&changed).expect("a local message serializes");
   gateway::enqueue_for(event, json, Some(target));
   true
}

/// Feeds `message`, a JSON message object, to Phoenix as an edit.
#[must_use]
pub fn update(message: String) -> bool {
   let Some(event) = gateway::event("MESSAGE_UPDATE") else {
      return false;
   };
   gateway::enqueue(event, message);
   true
}

#[must_use]
pub fn delete(channel_id: &str, id: &str) -> bool {
   delete_for(channel_id, id, None)
}

pub(crate) fn delete_for(channel_id: &str, id: &str, target: Option<gateway::Destination>) -> bool {
   let Some(event) = gateway::event("MESSAGE_DELETE") else {
      return false;
   };
   let json = serde_json::to_string(&Deleted { id, channel_id }).expect("a delete serializes");
   gateway::enqueue_for(event, json, target);
   true
}

/// `2026-11-22T12:30:00.000Z` for a Unix time.
fn iso8601(secs: u64, millis: u32) -> String {
   let days = secs / 86_400;
   let rest = secs % 86_400;
   // Howard Hinnant's civil_from_days, for days since 1970-01-01.
   let shifted = days + 719_468;
   let era = shifted / 146_097;
   let day_of_era = shifted % 146_097;
   let year_of_era =
      (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
   let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
   let month_index = (5 * day_of_year + 2) / 153;
   let day = day_of_year - (153 * month_index + 2) / 5 + 1;
   let month = if month_index < 10 {
      month_index + 3
   } else {
      month_index - 9
   };
   let year = year_of_era + era * 400 + u64::from(month <= 2);
   format!(
      "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
      rest / 3600,
      rest % 3600 / 60,
      rest % 60
   )
}

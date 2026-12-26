//! Messages shown only on this device, fed to Phoenix's own message handlers.

use std::{
   collections::VecDeque,
   sync::{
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

use serde::{
   Deserialize,
   Serialize,
};
use serde_json::value::RawValue;

use crate::{
   gateway,
   platform::PendingReply,
};

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
const EPHEMERAL: u64 = 1 << 6;
/// Discord lets no one edit a voice message, so the up arrow in an empty
/// message box passes over a message with this flag to your last real one.
/// Without a recording it is drawn like any other.
const VOICE_MESSAGE: u64 = 1 << 13;
/// The type of a message that answers another.
const REPLY: u32 = 19;
/// The low 22 bits of every id made up here. Discord's own hold a worker, a
/// process and a count within one millisecond, which all stay far below these.
/// So the id alone tells a made-up one, also after a restart, when the client
/// repeats what it had saved about it.
const MARK: u64 = 0x3B_6B57;
/// 2026-12-01, before the first of them. Shorter numbers a request holds, like
/// a color, are no ids.
const FIRST: u64 = 1_796_083_200_000 - DISCORD_EPOCH_MS;
/// The millisecond of the last id made up here, so that no two are alike.
static LAST: AtomicU64 = AtomicU64::new(FIRST);
/// The last texts shown here that Discord never got, the latest at the end. A
/// title is asked for what was written just before.
static UNSENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const MOST_UNSENT: usize = 64;

/// A user by id alone. Phoenix draws them as it knows them, and would take any
/// other field as news about them.
#[derive(Serialize)]
struct User<'a> {
   id: &'a str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Author<'a> {
   MadeUp(MadeUp<'a>),
   User(User<'a>),
}

/// A bot no one can look up.
#[derive(Serialize)]
struct MadeUp<'a> {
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
   id:                String,
   nonce:             String,
   channel_id:        &'a str,
   #[serde(skip_serializing_if = "Option::is_none")]
   guild_id:          Option<&'a str>,
   content:           &'a str,
   #[serde(rename = "type")]
   kind:              u32,
   flags:             u64,
   tts:               bool,
   mention_everyone:  bool,
   mentions:          Vec<User<'a>>,
   mention_roles:     [(); 0],
   attachments:       [(); 0],
   embeds:            &'a RawValue,
   components:        [(); 0],
   pinned:            bool,
   timestamp:         String,
   edited_timestamp:  Option<()>,
   author:            Author<'a>,
   #[serde(skip_serializing_if = "Option::is_none")]
   message_reference: Option<&'a Reference>,
}

/// The parts of a message its sender's client posts that show in the chat.
#[derive(Deserialize)]
pub(crate) struct Posted {
   pub content:       String,
   #[serde(default)]
   flags:             u64,
   #[serde(default)]
   tts:               bool,
   message_reference: Option<Reference>,
   allowed_mentions:  Option<AllowedMentions>,
}

/// The message a reply answers.
#[derive(Serialize, Deserialize)]
pub(crate) struct Reference {
   #[serde(rename = "message_id")]
   pub message: String,
   #[serde(rename = "channel_id")]
   pub channel: String,
   #[serde(rename = "guild_id", skip_serializing_if = "Option::is_none")]
   pub guild:   Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AllowedMentions {
   #[serde(default)]
   pub parse:        Vec<String>,
   pub replied_user: Option<bool>,
}

impl AllowedMentions {
   /// What the client posts when a reply is not to ping whom it answers.
   pub fn without_reply() -> Self {
      Self {
         parse:        ["users", "roles", "everyone"].map(str::to_owned).to_vec(),
         replied_user: Some(false),
      }
   }
}

#[derive(Serialize)]
struct Deleted<'a> {
   id:         &'a str,
   channel_id: &'a str,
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
   let author = Author::MadeUp(MadeUp {
      id:            "0",
      username:      options.author,
      global_name:   options.author,
      discriminator: "0000",
      avatar:        None,
      bot:           true,
      public_flags:  0,
   });
   show(
      channel_id,
      options.guild_id,
      options.embeds,
      author,
      target,
      |message| {
         message.content = content;
      },
   )
}

/// Shows `posted` in `channel_id` as Discord would once `account` sent it, and
/// returns its id. `reply` is the message it was written to answer. Nothing is
/// sent to Discord.
pub(crate) fn preview(
   account: u64,
   channel_id: &str,
   guild_id: Option<&str>,
   posted: &Posted,
   reply: Option<&PendingReply>,
   target: gateway::Destination,
) -> Option<String> {
   let account = account.to_string();
   let embeds = RawValue::from_string("[]".to_owned()).ok()?;
   let author = Author::User(User { id: &account });
   show(
      channel_id,
      guild_id,
      &embeds,
      author,
      Some(target),
      |message| {
         message.content = &posted.content;
         message.flags |= posted.flags | VOICE_MESSAGE;
         message.tts = posted.tts;
         let Some(reference) = &posted.message_reference else {
            return;
         };
         message.kind = REPLY;
         message.message_reference = Some(reference);
         let pings = posted
            .allowed_mentions
            .as_ref()
            .is_none_or(|allowed| allowed.replied_user != Some(false));
         if let Some(reply) = reply.filter(|reply| pings && reply.message_id == reference.message) {
            message.mentions.push(User {
               id: &reply.author_id,
            });
         }
      },
   )
}

fn show<'a>(
   channel_id: &'a str,
   guild_id: Option<&'a str>,
   embeds: &'a RawValue,
   author: Author<'a>,
   target: Option<gateway::Destination>,
   fill: impl FnOnce(&mut LocalMessage<'a>),
) -> Option<String> {
   let event = gateway::event("MESSAGE_CREATE")?;
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default();
   let millis = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
   let id = next_id(millis.saturating_sub(DISCORD_EPOCH_MS));
   let mut message = LocalMessage {
      id: id.to_string(),
      nonce: id.to_string(),
      channel_id,
      guild_id,
      content: "",
      kind: 0,
      flags: EPHEMERAL,
      tts: false,
      mention_everyone: false,
      mentions: Vec::new(),
      mention_roles: [],
      attachments: [],
      embeds,
      components: [],
      pinned: false,
      timestamp: iso8601(now.as_secs(), now.subsec_millis()),
      edited_timestamp: None,
      author,
      message_reference: None,
   };
   fill(&mut message);
   let json = serde_json::to_string(&message).expect("a local message serializes");
   keep(message.content);
   gateway::enqueue_for(event, json, target);
   Some(message.id)
}

/// An id for a message shown here `millis` after Discord's epoch.
pub fn next_id(millis: u64) -> u64 {
   let next = |last: u64| millis.max(last + 1);
   next(LAST.update(Ordering::Relaxed, Ordering::Relaxed, next)) << 22 | MARK
}

/// Whether message `id` is one only this device has.
#[must_use]
pub const fn made_up(id: u64) -> bool {
   id & 0x3F_FFFF == MARK && id >> 22 > FIRST
}

/// Whether the message in `json` is one only this device has. An id its text
/// quotes says nothing of the message.
pub(crate) fn made_up_message(json: &str) -> bool {
   #[derive(Deserialize)]
   struct Message {
      id: serde_json::Value,
   }
   serde_json::from_str::<Message>(json).is_ok_and(|Message { id }| {
      id.as_u64()
         .or_else(|| id.as_str()?.parse().ok())
         .is_some_and(made_up)
   })
}

fn unsent() -> MutexGuard<'static, VecDeque<String>> {
   UNSENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts `text` at the end of `kept`, which loses its oldest when full.
fn add_latest(kept: &mut VecDeque<String>, text: &str) {
   kept.retain(|known| known != text);
   if kept.len() == MOST_UNSENT {
      kept.pop_front();
   }
   kept.push_back(text.to_owned());
}

/// Notes a text that only this device has.
pub fn keep(text: &str) {
   add_latest(&mut unsent(), text);
}

/// The text of a message, or of one to suggest a title for.
#[derive(Deserialize)]
struct Said {
   content: String,
}

/// Whether Discord's answer to `method path` can tell [`said`] of a text shown
/// here.
pub(crate) fn may_say(method: &str, path: &str) -> bool {
   method == "POST" && path.ends_with("/messages") && !unsent().is_empty()
}

/// Notes the message Discord answered a send with. A title for its text needs
/// no holding back.
pub(crate) fn said(message: &[u8]) {
   if let Ok(said) = serde_json::from_slice::<Said>(message) {
      unsent().retain(|kept| *kept != said.content);
   }
}

/// `path` with its percent escapes read, as Discord reads them.
fn unescaped(path: &str) -> Vec<u8> {
   let mut read = Vec::with_capacity(path.len());
   let mut rest = path.as_bytes();
   while let [byte, after @ ..] = rest {
      let code = after
         .first_chunk::<2>()
         .filter(|_| *byte == b'%')
         .and_then(|hex| u8::from_str_radix(str::from_utf8(hex).ok()?, 16).ok());
      read.push(code.unwrap_or(*byte));
      rest = if code.is_some() { &after[2..] } else { after };
   }
   read
}

/// Whether a request to `path` with `body` is about a message shown only here.
pub(crate) fn named_in(path: &str, body: &[u8]) -> bool {
   // Discord suggests a thread's title from the text alone, without an id.
   let titled = path
      .starts_with("/ai/title")
      .then(|| serde_json::from_slice::<Said>(body).ok())
      .flatten();
   // An id in escapes is the same one to Discord. Few requests have any.
   let address = if path.contains('%') {
      unescaped(path)
   } else {
      Vec::new()
   };
   let decoded = body
      .windows(2)
      .any(|pair| pair == br"\u")
      .then(|| serde_json::from_slice::<serde_json::Value>(body).ok())
      .flatten()
      .map_or_default(|json| json.to_string());
   [
      path.as_bytes(),
      body,
      address.as_slice(),
      decoded.as_bytes(),
   ]
   .into_iter()
   .flat_map(|text| text.split(|byte| !byte.is_ascii_digit()))
   .filter_map(|digits| str::from_utf8(digits).ok()?.parse().ok())
   .any(made_up)
      || titled.is_some_and(|titled| unsent().contains(&titled.content))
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

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_made_up_id_tells_by_itself() {
      const NOW: u64 = FIRST + 86_400_000;
      let (first, second) = (next_id(NOW), next_id(NOW));
      assert!(made_up(first) && made_up(second));
      assert!(first < second);
      // Discord's own ids of that millisecond, and numbers that are no ids.
      assert!(!made_up(NOW << 22));
      assert!(!made_up(NOW << 22 | 2 << 17 | 5 << 12 | 0xCA));
      assert!(!made_up(NOW << 22 | 0x3F_FFFF));
      assert!(!made_up(MARK));
   }

   #[test]
   fn a_request_naming_a_message_shown_here_is_told_apart() {
      let id = next_id(0);
      assert!(named_in(&format!("/channels/1/messages/{id}"), b""));
      assert!(named_in(
         &format!("/channels/1/messages/pins/{id}?x=2"),
         b""
      ));
      let reply = format!(r#"{{"message_reference":{{"message_id":"{id}"}}}}"#);
      assert!(named_in("/channels/1/messages", reply.as_bytes()));

      let escaped =
         |escape: fn(u8) -> String| id.to_string().bytes().map(escape).collect::<Vec<_>>();
      let reply = format!(
         r#"{{"message_reference":{{"message_id":"{}"}}}}"#,
         escaped(|digit| format!("\\u{digit:04x}")).concat()
      );
      assert!(named_in("/channels/1/messages", reply.as_bytes()));
      let path = escaped(|digit| format!("%{digit:02x}")).concat();
      assert!(named_in(&format!("/channels/1/messages/{path}"), b""));

      assert!(!named_in(&format!("/channels/1/messages/{}", id + 1), b""));
      assert!(!named_in(
         "/channels/1/messages?around=%",
         br#"{"content":"\u0031"}"#
      ));
      // A longer number that only holds the id's digits is another id.
      assert!(!named_in(&format!("/channels/1/messages/9{id}"), b"{}"));
      assert!(!named_in("/channels/1/messages", b"\xFF\x00 not text"));
   }

   #[test]
   fn a_message_quoting_an_id_shown_here_is_discords() {
      let id = next_id(0);
      assert!(made_up_message(&format!(
         r#"{{"id":"{id}","content":"hi"}}"#
      )));
      assert!(!made_up_message(&format!(
         r#"{{"id":"900","content":"see {id}"}}"#
      )));
      assert!(!made_up_message("not json"));
   }

   #[test]
   fn only_the_last_unsent_texts_are_kept() {
      let mut kept = VecDeque::new();
      for index in 0..MOST_UNSENT + 2 {
         add_latest(&mut kept, &index.to_string());
      }
      add_latest(&mut kept, "5");
      assert_eq!(kept.len(), MOST_UNSENT);
      assert_eq!(kept.front().map(String::as_str), Some("2"));
      assert_eq!(kept.back().map(String::as_str), Some("5"));
   }

   #[test]
   fn a_text_is_no_secret_once_discord_has_it() {
      let text = br#"{"content":"only here"}"#;
      keep("only here");
      assert!(named_in("/ai/title", text));
      assert!(!named_in("/ai/title", br#"{"content":"said to all"}"#));
      // Sending the same text for real is no request about the preview.
      assert!(!named_in("/channels/1/messages", text));

      // Neither a dismissal nor Discord's refusal of a send gives it away.
      let _ = delete_for("1", &next_id(0).to_string(), None);
      said(br#"{"message":"Missing Permissions","code":50013}"#);
      assert!(named_in("/ai/title", text));
      said(br#"{"id":"5","content":"only here"}"#);
      assert!(!named_in("/ai/title", text));
   }
}

//! Shows when the message a reply answers was sent, like Vencord's
//! `ReplyTimestamp`, next to the reply's author. A message's id tells its time,
//! so this works for one that is deleted or not loaded too.

use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   entities::Message,
   host::local_offset,
   log::{
      Level,
      write,
   },
   stores::drawn_message,
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::Decoration;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "hours24",
      title = "24-hour time",
      description = "Show 17:30 in place of 5:30 PM",
      default = false
   )]
   hours24: bool,
}

/// After message-latency's icon and text, which are 0 and 1, so neither pair is
/// split.
const PRIORITY: i32 = 2;
const DISCORD_EPOCH: u64 = 1_420_070_400_000;
const DAY: i64 = 86_400;
/// Discord's message type for a reply.
const REPLY: u64 = 19;
const MUTED: u32 = 0xFF80_848E;
const ARROW: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M9.7 5.3a1 1 0 0 1 0 1.4L6.4 10H13a8 8 0 0 1 8 8v1a1 1 0 1 1-2 0v-1a6 6 0 0 0-6-6H6.4l3.3 3.3a1 1 0 1 1-1.4 1.4l-5-5a1 1 0 0 1 0-1.4l5-5a1 1 0 0 1 1.4 0z"/></svg>"#;
const MONTHS: [&str; 12] = [
   "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

thread_local! {
   static HEADER: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   /// Whether the log already says that times can't be shown.
   static WARNED: Cell<bool> = const { Cell::new(false) };
}

/// The message `message` replies to.
fn replied_to(message: &Message) -> Option<u64> {
   let kind = message.json().get("type")?.unsigned()?;
   (kind == REPLY).then(|| message.reply_to()).flatten()
}

/// When message `id` was sent, in seconds of local time, or none when the time
/// zone can't be read.
fn sent_at(id: u64) -> Option<i64> {
   let at = (id >> 22) + DISCORD_EPOCH;
   #[expect(clippy::cast_possible_wrap, reason = "a time in seconds")]
   let secs = (at / 1000) as i64;
   let offset = local_offset(at);
   if offset.is_none() && !WARNED.replace(true) {
      write(Level::Warn, "no times are shown: the time zone can't be read");
   }
   Some(secs + i64::from(offset?))
}

/// The year, month (from 0) and day `days` after 1970 began, by Howard
/// Hinnant's `civil_from_days`.
fn civil(days: i64) -> (i64, usize, i64) {
   let days = days + 719_468;
   let era = days.div_euclid(146_097);
   let of_era = days.rem_euclid(146_097);
   let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
   let of_year = of_era - (365 * year + year / 4 - year / 100);
   let shifted = (5 * of_year + 2) / 153;
   let day = of_year - (153 * shifted + 2) / 5 + 1;
   let month = usize::try_from((shifted + 2) % 12).unwrap_or(0);
   let year = year + era * 400 + i64::from(month < 2);
   (year, month, day)
}

/// `at` as text for a reply sent at `reply`, both local: only the time on the
/// same day, the day too on another one.
fn time(at: i64, reply: i64, hours24: bool) -> String {
   let minutes = at.rem_euclid(DAY) / 60;
   let (hour, minute) = (minutes / 60, minutes % 60);
   let clock = if hours24 {
      format!("{hour:02}:{minute:02}")
   } else {
      let half = if hour < 12 { "AM" } else { "PM" };
      format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
   };
   let (day, reply_day) = (at.div_euclid(DAY), reply.div_euclid(DAY));
   if day == reply_day {
      return clock;
   }
   let (year, month, date) = civil(day);
   let month = MONTHS[month];
   if civil(reply_day).0 == year {
      format!("{month} {date}, {clock}")
   } else {
      format!("{month} {date}, {year}, {clock}")
   }
}

struct ReplyTimestamp;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [gateway],
   description: "Shows when the message a reply answers was sent",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for ReplyTimestamp {
   async fn init() -> Result<(), String> {
      HEADER.set(Some(decorate(0, Decoration::MessageHeader.name(), PRIORITY)?));
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, _options: Options) {
      HEADER.with_borrow(|header| {
         if let Some(decorator) = header {
            decorator.invalidate(None);
         }
      });
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      let replied = replied_to(&drawn_message(id)?)?;
      let text = time(sent_at(replied)?, sent_at(id)?, Options::load().hours24);
      let arrow = Glyph {
         art:   GlyphArt::Svg(ARROW.to_owned()),
         color: Some(MUTED),
         uri:   None,
      };
      Some(Rendered {
         pieces: vec![
            Piece {
               text:  String::new(),
               color: None,
               icons: vec![arrow],
            },
            Piece {
               text,
               color: Some(MUTED),
               icons: Vec::new(),
            },
         ],
         tint:   None,
      })
   }
}

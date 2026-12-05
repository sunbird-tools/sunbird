//! Like Vencord's SendTimestamps: a clock in the message box opens a picker
//! that types a Discord timestamp, which everyone sees in their own time zone,
//! and `` `17:30` `` in a message becomes one when it is sent.

use std::cell::RefCell;

use exports::sunbird::plugin::{
   messages_handler::Verdict,
   ui_handler::Event,
};
use sunbird::plugin::{
   host::{
      local_offset,
      now,
   },
   messages::{
      SendHook,
      hook_send,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Align,
      Badge,
      Button,
      ButtonStyle,
      Component,
      Control,
      Dialog,
      DialogSize,
      Entry,
      Input,
      InputStyle,
      Justify,
      Layout,
      Mounted,
      Node,
      Picker,
      Space,
      Stack,
      Surface,
      Text,
      TextStyle,
      Width,
      copy,
      insert_composer,
      mount,
      open_dialog,
      toast,
   },
};
use sunbird_sdk::Slot;

const CLOCK: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                     fill-rule=\"evenodd\" d=\"M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20Zm0 2a8 8 0 \
                     1 1 0 16a8 8 0 1 1 0-16Zm-1 3h2v5.6l3.7 2.2-1 1.7L11 13.7Z\"/></svg>";
const DAY: i64 = 86_400;
const MINUTES_PER_DAY: i64 = DAY / 60;
const MONTHS: [&str; 12] = [
   "January",
   "February",
   "March",
   "April",
   "May",
   "June",
   "July",
   "August",
   "September",
   "October",
   "November",
   "December",
];
const WEEKDAYS: [&str; 7] = [
   "Sunday",
   "Monday",
   "Tuesday",
   "Wednesday",
   "Thursday",
   "Friday",
   "Saturday",
];

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "replace",
      title = "Turn times in messages into timestamps",
      description = "`17:30` or `5:30 PM` in backticks becomes a timestamp when you send it",
      default = true
   )]
   replace: bool,
   #[setting(
      key = "picks",
      title = "Quick picks",
      description = "Separated by commas, like +15m, +2h, 21:00, tomorrow 9:00 or friday 18:00. \
                     Name one with =, like Lunch = 12:30",
      default = "+15m, +1h, tonight 21:00, tomorrow 9:00"
   )]
   picks:   String,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Clock,
   Page,
   Pick1,
   Pick2,
   Pick3,
   Pick4,
   Pick5,
   Pick6,
   Pick7,
   Pick8,
   Date,
   Time,
   Format,
   Cancel,
   Insert,
   Send,
}

/// The quick pick buttons, in order. Picks past the last are left out.
const PICKS: [Hook; 8] = [
   Hook::Pick1,
   Hook::Pick2,
   Hook::Pick3,
   Hook::Pick4,
   Hook::Pick5,
   Hook::Pick6,
   Hook::Pick7,
   Hook::Pick8,
];

/// The formats Discord draws, by their letter.
const FORMATS: [(char, &str); 7] = [
   ('R', "Relative"),
   ('t', "Short time"),
   ('T', "Long time"),
   ('d', "Short date"),
   ('D', "Long date"),
   ('f', "Date and time"),
   ('F', "Full"),
];

/// A local date and time of day, in days since 1970-01-01 and minutes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct When {
   day:    i64,
   minute: i64,
}

impl When {
   /// Local time at `unix` seconds.
   fn at(unix: i64) -> Self {
      let local = unix + offset_at(unix) * 60;
      Self {
         day:    local.div_euclid(DAY),
         minute: local.rem_euclid(DAY) / 60,
      }
   }

   /// The Unix time this local time is, through the offset in force then.
   fn unix(self) -> i64 {
      let local = self.day * DAY + self.minute * 60;
      let guess = local - offset_at(local) * 60;
      local - offset_at(guess) * 60
   }

   /// Whether this local time happens, unlike one the clocks skip when they
   /// go forward, which [`unix`](Self::unix) moves to another time.
   fn exists(self) -> bool {
      Self::at(self.unix()) == self
   }

   fn date_text(self) -> String {
      let (year, month, day) = civil_from_days(self.day);
      format!("{year:04}-{month:02}-{day:02}")
   }

   fn time_text(self) -> String {
      format!("{:02}:{:02}", self.minute / 60, self.minute % 60)
   }
}

/// Minutes local time is ahead of UTC at `unix` seconds.
fn offset_at(unix: i64) -> i64 {
   u64::try_from(unix.saturating_mul(1000)).map_or(0, |ms| i64::from(local_offset(ms)))
}

fn unix_now() -> i64 {
   i64::try_from(now() / 1000).unwrap_or(0)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
   let year = if month <= 2 { year - 1 } else { year };
   let era = year.div_euclid(400);
   let year_of_era = year - era * 400;
   let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
   let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
   era * 146_097 + day_of_era - 719_468
}

const fn civil_from_days(days: i64) -> (i64, i64, i64) {
   let days = days + 719_468;
   let era = days.div_euclid(146_097);
   let day_of_era = days - era * 146_097;
   let year_of_era =
      (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
   let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
   let shifted = (5 * day_of_year + 2) / 153;
   let day = day_of_year - (153 * shifted + 2) / 5 + 1;
   let month = if shifted < 10 {
      shifted + 3
   } else {
      shifted - 9
   };
   let year = year_of_era + era * 400;
   (if month <= 2 { year + 1 } else { year }, month, day)
}

/// `2026-12-24` or `24/12/2026`, a day that exists. 1970-01-01 is refused
/// too: east of UTC its early hours fall before the epoch, where the host has
/// no offset to give.
fn parse_date(text: &str) -> Option<i64> {
   let text = text.trim();
   let parts = text
      .split(['-', '/', '.'])
      .map(|part| part.trim().parse::<i64>().ok())
      .collect::<Option<Vec<i64>>>()?;
   let [first, second, third] = parts[..] else {
      return None;
   };
   let (year, month, day) = if text.contains('-') {
      (first, second, third)
   } else {
      (third, second, first)
   };
   if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
      return None;
   }
   let days = days_from_civil(year, month, day);
   (days > 0 && civil_from_days(days) == (year, month, day)).then_some(days)
}

/// `21:00`, `9:30 PM` or `21h30`, as minutes into the day.
fn parse_time(text: &str) -> Option<i64> {
   let lower = text.trim().to_ascii_lowercase();
   let (clock, pm) = match lower
      .strip_suffix("pm")
      .or_else(|| lower.strip_suffix("p.m."))
   {
      Some(rest) => (rest.trim(), Some(true)),
      None => {
         match lower
            .strip_suffix("am")
            .or_else(|| lower.strip_suffix("a.m."))
         {
            Some(rest) => (rest.trim(), Some(false)),
            None => (lower.as_str(), None),
         }
      },
   };
   let (hours, minutes) = clock.split_once([':', 'h']).unwrap_or((clock, ""));
   let mut hours = hours.trim().parse::<i64>().ok()?;
   let minutes = if minutes.trim().is_empty() {
      0
   } else {
      minutes.trim().parse::<i64>().ok()?
   };
   if let Some(pm) = pm {
      if !(1..=12).contains(&hours) {
         return None;
      }
      hours = hours % 12 + if pm { 12 } else { 0 };
   }
   ((0..24).contains(&hours) && (0..60).contains(&minutes)).then(|| hours * 60 + minutes)
}

/// Where a quick pick lands, as read from the settings.
#[derive(Clone, Copy)]
enum Rule {
   /// This many seconds from now.
   In(i64),
   At {
      day:    Day,
      minute: i64,
   },
}

#[derive(Clone, Copy)]
enum Day {
   /// Today, or tomorrow once the time has passed.
   Next,
   Today,
   Tomorrow,
   /// The next of this weekday, 0 for Sunday. Today while the time is still
   /// to come.
   Weekday(i64),
}

/// `15m`, `2 hours` or `1h30m`, as seconds and words like `1 hour 30 min`.
fn parse_span(text: &str) -> Option<(i64, String)> {
   let mut seconds = 0i64;
   let mut words = Vec::new();
   let mut rest = text.trim();
   while !rest.is_empty() {
      let digits = rest
         .find(|c: char| !c.is_ascii_digit())
         .unwrap_or(rest.len());
      let count = rest[..digits].parse::<i64>().ok()?;
      rest = rest[digits..].trim_start();
      let letters = rest
         .find(|c: char| !c.is_ascii_alphabetic())
         .unwrap_or(rest.len());
      let (unit, name) = match &rest[..letters] {
         "m" | "min" | "mins" | "minute" | "minutes" => (60, "min"),
         "h" | "hr" | "hrs" | "hour" | "hours" => (3600, "hour"),
         "d" | "day" | "days" => (DAY, "day"),
         "w" | "week" | "weeks" => (7 * DAY, "week"),
         _ => return None,
      };
      rest = rest[letters..].trim_start();
      seconds = seconds.checked_add(count.checked_mul(unit)?)?;
      let plural = if count == 1 || name == "min" { "" } else { "s" };
      words.push(format!("{count} {name}{plural}"));
   }
   (1..=100 * 365 * DAY)
      .contains(&seconds)
      .then(|| (seconds, words.join(" ")))
}

/// `today`, `tonight`, `tomorrow`, `friday` or `fri`, and how a label names it.
fn parse_day(word: &str) -> Option<(Day, &'static str)> {
   match word {
      "today" => Some((Day::Today, "Today")),
      "tonight" => Some((Day::Today, "Tonight")),
      "tomorrow" => Some((Day::Tomorrow, "Tomorrow")),
      _ => {
         WEEKDAYS
            .iter()
            .zip(0..)
            .find(|(name, _)| {
               let name = name.to_ascii_lowercase();
               word == name || (word.len() >= 3 && name.starts_with(word))
            })
            .map(|(name, weekday)| (Day::Weekday(weekday), *name))
      },
   }
}

/// One of the quick picks in the settings, as its button's label and where it
/// lands. `Lunch = 12:30` names the button.
fn parse_pick(line: &str) -> Option<(String, Rule)> {
   let (name, spec) = line
      .split_once('=')
      .map_or((None, line), |(name, spec)| (Some(name.trim()), spec));
   let spec = spec.trim().to_ascii_lowercase();
   let (label, rule) =
      if let Some(span) = spec.strip_prefix('+').or_else(|| spec.strip_prefix("in ")) {
         let (seconds, words) = parse_span(span)?;
         (format!("In {words}"), Rule::In(seconds))
      } else {
         let dated = spec
            .split_once(' ')
            .and_then(|(word, time)| parse_day(word).map(|day| (day, time)));
         let ((day, named), time) = dated.unwrap_or(((Day::Next, "At"), spec.as_str()));
         let minute = parse_time(time)?;
         (
            format!("{named} {}:{:02}", minute / 60, minute % 60),
            Rule::At { day, minute },
         )
      };
   let label = name
      .filter(|name| !name.is_empty())
      .map_or(label, str::to_owned);
   Some((label, rule))
}

/// The quick picks set in the settings, one per button at most.
fn quick_picks() -> Vec<(String, Rule)> {
   Options::load()
      .picks
      .split([',', '\n'])
      .filter_map(parse_pick)
      .take(PICKS.len())
      .collect()
}

/// Where `rule` lands from now.
fn land(rule: Rule) -> When {
   let now = unix_now();
   let today = When::at(now).day;
   match rule {
      Rule::In(seconds) => When::at(now + seconds),
      Rule::At { day, minute } => {
         let to_come = |day| When { day, minute }.unix() > now;
         let day = match day {
            Day::Today => today,
            Day::Tomorrow => today + 1,
            Day::Next if to_come(today) => today,
            Day::Next => today + 1,
            Day::Weekday(weekday) => {
               (today..today + 7)
                  .find(|&day| (day + 4).rem_euclid(7) == weekday && (day > today || to_come(day)))
                  .unwrap_or(today + 7)
            },
         };
         When { day, minute }
      },
   }
}

/// About what Discord shows for `unix` in `format`, in English.
fn shown(unix: i64, format: char) -> String {
   let when = When::at(unix);
   let (year, month, day) = civil_from_days(when.day);
   let month_name = usize::try_from(month - 1)
      .ok()
      .and_then(|index| MONTHS.get(index))
      .copied()
      .unwrap_or_default();
   let weekday = usize::try_from((when.day + 4).rem_euclid(7))
      .ok()
      .and_then(|index| WEEKDAYS.get(index))
      .copied()
      .unwrap_or_default();
   let time = when.time_text();
   match format {
      'R' => relative(unix - unix_now()),
      't' => time,
      'T' => format!("{time}:00"),
      'd' => format!("{day:02}/{month:02}/{year}"),
      'D' => format!("{day} {month_name} {year}"),
      'f' => format!("{day} {month_name} {year} {time}"),
      _ => format!("{weekday}, {day} {month_name} {year} {time}"),
   }
}

/// `in 3 hours` or `2 days ago`, rounded like Discord's relative times.
fn relative(seconds: i64) -> String {
   let span = seconds.abs();
   let (count, unit) = match span {
      0..45 => {
         return if seconds < 0 {
            "a few seconds ago".to_owned()
         } else {
            "in a few seconds".to_owned()
         };
      },
      45..2700 => ((span + 30) / 60, "minute"),
      2700..79_200 => ((span + 1800) / 3600, "hour"),
      79_200..2_246_400 => ((span + DAY / 2) / DAY, "day"),
      2_246_400..27_648_000 => ((span + 15 * DAY) / (30 * DAY), "month"),
      _ => ((span + 182 * DAY) / (365 * DAY), "year"),
   };
   let count = count.max(1);
   let plural = if count == 1 { "" } else { "s" };
   if seconds < 0 {
      format!("{count} {unit}{plural} ago")
   } else {
      format!("in {count} {unit}{plural}")
   }
}

/// `` `17:30` `` or `` `5:30 PM` `` in `text` as timestamps of the next time
/// it comes, today or tomorrow.
fn replace_times(text: &str) -> String {
   let mut out = String::with_capacity(text.len());
   let mut rest = text;
   while let Some(open) = rest.find('`') {
      let (before, after) = rest.split_at(open);
      out.push_str(before);
      let Some(close) = after[1..].find('`') else {
         out.push_str(after);
         return out;
      };
      let inner = &after[1..=close];
      let looks_like_time =
         inner.chars().next().is_some_and(|c| c.is_ascii_digit()) && inner.contains([':', 'h']);
      match parse_time(inner).filter(|_| looks_like_time) {
         Some(minute) => {
            let mut when = When {
               day: When::at(unix_now()).day,
               minute,
            };
            // A time the clocks skip today next comes tomorrow, like one
            // already past.
            if !when.exists() || when.unix() <= unix_now() {
               when.day += 1;
            }
            out.push_str(&format!("<t:{}:t>", when.unix()));
         },
         None => out.push_str(&after[..close + 2]),
      }
      rest = &after[close + 2..];
   }
   out.push_str(rest);
   out
}

/// The open picker and the nodes it changes.
struct Chooser {
   _dialog: Mounted,
   date:    Node,
   time:    Node,
   formats: Node,
   code:    Node,
   shown:   Node,
   insert:  Node,
   /// The last date and time the fields read as.
   when:     When,
   /// Whether the date field doesn't read as a date now.
   bad_date: bool,
   /// Whether the time field doesn't read as a time now.
   bad_time: bool,
   format:   char,
   /// Where each quick pick button lands, in the order of [`PICKS`].
   picks:   Vec<Rule>,
}

impl Chooser {
   /// Whether both fields read as a date and a time that happens.
   fn valid(&self) -> bool {
      !self.bad_date && !self.bad_time && self.when.exists()
   }

   fn code(&self) -> String {
      format!("<t:{}:{}>", self.when.unix(), self.format)
   }

   /// Redraws the formats, the preview and Insert for the current pick.
   fn refresh(&self) {
      let unix = self.when.unix();
      let valid = self.valid();
      let _ = self
         .formats
         .update_control(&formats(valid.then_some(unix), self.format));
      let (code, shown) = if valid {
         (self.code(), self::shown(unix, self.format))
      } else if self.bad_date || self.bad_time {
         (
            "Enter a date like 2026-12-24 and a time like 21:00".to_owned(),
            String::new(),
         )
      } else {
         (
            "The clocks skip this time when they go forward".to_owned(),
            String::new(),
         )
      };
      let _ = self.code.update(&Component::Text(Text {
         value: code,
         style: TextStyle::Body,
         color: None,
      }));
      let _ = self.shown.update_control(&Control::Badge(Badge {
         text:  shown,
         color: Some(BADGE),
      }));
      let _ = self
         .insert
         .update(&Component::Button(footer_button("Insert", true, !valid)));
   }

   /// Shows `when` in both fields as well.
   fn set(&mut self, when: When) {
      self.when = when;
      self.bad_date = false;
      self.bad_time = false;
      self.date.set_input(&when.date_text());
      self.time.set_input(&when.time_text());
      self.refresh();
   }
}

struct Held {
   _clock: (Node, Mounted),
   _send:  SendHook,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
   static CHOOSER: RefCell<Option<Chooser>> = const { RefCell::new(None) };
}

/// Behind the preview's rendering, Discord's dark mention pill.
const BADGE: u32 = 0x003B_3D44;

fn node(tag: Hook, component: &Component) -> Result<Node, String> {
   Node::create(tag.into(), component).map_err(|err| err.name().to_owned())
}

fn control(tag: Hook, control: &Control) -> Result<Node, String> {
   Node::create_control(tag.into(), control).map_err(|err| err.name().to_owned())
}

fn stack(row: bool, gap: Space) -> Component {
   let stack = Stack {
      gap,
      align: if row { Align::Center } else { Align::Stretch },
      wrap: row,
   };
   if row {
      Component::Row(stack)
   } else {
      Component::Column(stack)
   }
}

fn layout(justify: Justify, grow: bool, padding: Space, surface: Surface) -> Layout {
   Layout {
      justify,
      grow,
      width: Width::Fill,
      padding,
      surface,
   }
}

fn label(text: &str) -> Result<Node, String> {
   node(
      Hook::Page,
      &Component::Text(Text {
         value: text.to_owned(),
         style: TextStyle::Label,
         color: None,
      }),
   )
}

fn button(tag: Hook, label: &str, style: ButtonStyle) -> Result<Node, String> {
   node(
      tag,
      &Component::Button(Button {
         label: label.to_owned(),
         icon: None,
         style,
         active: false,
         disabled: false,
      }),
   )
}

fn footer_button(label: &str, primary: bool, disabled: bool) -> Button {
   Button {
      label: label.to_owned(),
      icon: None,
      style: if primary {
         ButtonStyle::Primary
      } else {
         ButtonStyle::Secondary
      },
      active: false,
      disabled,
   }
}

/// The date or time field, by `tag`.
fn field(tag: Hook, initial: &str) -> Result<Node, String> {
   let placeholder = if tag == Hook::Date {
      "2026-12-24"
   } else {
      "21:00"
   };
   node(
      tag,
      &Component::Input(Input {
         initial:     initial.to_owned(),
         placeholder: placeholder.to_owned(),
         style:       InputStyle::Plain,
         multiline:   false,
      }),
   )
}

/// The format list, each format showing `unix` in it when the fields read.
fn formats(unix: Option<i64>, selected: char) -> Control {
   Control::Radio(Picker {
      entries:     FORMATS
         .iter()
         .map(|&(letter, name)| {
            Entry {
               value:       letter.to_string(),
               label:       name.to_owned(),
               description: None,
               detail:      unix.map(|unix| shown(unix, letter)),
               icon:        None,
               disabled:    false,
            }
         })
         .collect(),
      selected:    Some(selected.to_string()),
      placeholder: String::new(),
   })
}

/// The next full hour of local time, which isn't a full UTC hour in zones
/// like +05:30.
fn next_hour() -> When {
   let now = When::at(unix_now());
   let minute = (now.minute / 60 + 1) * 60;
   When {
      day:    now.day + minute / MINUTES_PER_DAY,
      minute: minute % MINUTES_PER_DAY,
   }
}

fn open_chooser() -> Result<(), String> {
   let when = next_hour();
   let root = node(Hook::Page, &stack(false, Space::Md))?;

   let picks = quick_picks();
   if !picks.is_empty() {
      root.insert(&label("Quick picks")?, None);
      let row = node(Hook::Page, &stack(true, Space::Sm))?;
      for ((text, _), tag) in picks.iter().zip(PICKS) {
         row.insert(&button(tag, text, ButtonStyle::Pill)?, None);
      }
      root.insert(&row, None);
   }

   let fields = node(
      Hook::Page,
      &Component::Row(Stack {
         gap:   Space::Md,
         align: Align::Start,
         wrap:  false,
      }),
   )?;
   fields.set_layout(layout(Justify::Start, false, Space::None, Surface::None));
   let mut inputs = Vec::new();
   for (title, tag, text) in [
      ("Date", Hook::Date, when.date_text()),
      ("Time", Hook::Time, when.time_text()),
   ] {
      let column = node(Hook::Page, &stack(false, Space::Xs))?;
      column.set_layout(layout(Justify::Start, true, Space::None, Surface::None));
      column.insert(&label(title)?, None);
      let input = field(tag, &text)?;
      column.insert(&input, None);
      fields.insert(&column, None);
      inputs.push(input);
   }
   root.insert(&fields, None);
   let (Some(time), Some(date)) = (inputs.pop(), inputs.pop()) else {
      return Err("no fields".to_owned());
   };

   root.insert(&label("Format")?, None);
   let formats = control(Hook::Format, &formats(Some(when.unix()), 'R'))?;
   root.insert(&formats, None);

   root.insert(&label("Inserted in your message")?, None);
   let preview = node(Hook::Page, &stack(false, Space::Sm))?;
   let preview_row = node(
      Hook::Page,
      &Component::Row(Stack {
         gap:   Space::Sm,
         align: Align::Center,
         wrap:  false,
      }),
   )?;
   preview_row.set_layout(layout(Justify::Between, false, Space::Sm, Surface::Inset));
   let code = node(
      Hook::Page,
      &Component::Text(Text {
         value: String::new(),
         style: TextStyle::Body,
         color: None,
      }),
   )?;
   let shown = control(
      Hook::Page,
      &Control::Badge(Badge {
         text:  String::new(),
         color: Some(BADGE),
      }),
   )?;
   preview_row.insert(&code, None);
   preview_row.insert(&shown, None);
   preview.insert(&preview_row, None);
   root.insert(&preview, None);

   let footer = node(Hook::Page, &stack(true, Space::Sm))?;
   footer.insert(
      &node(
         Hook::Cancel,
         &Component::Button(footer_button("Cancel", false, false)),
      )?,
      None,
   );
   let insert = node(
      Hook::Insert,
      &Component::Button(footer_button("Insert", true, false)),
   )?;
   footer.insert(&insert, None);

   let dialog = open_dialog(
      &Dialog {
         title:    "Insert a timestamp".to_owned(),
         icon:     Some(Icon::Svg(CLOCK.to_owned())),
         subtitle: None,
         size:     DialogSize::Small,
      },
      &root,
      Some(&footer),
   )
   .map_err(|err| err.name().to_owned())?;
   let chooser = Chooser {
      _dialog: dialog,
      date,
      time,
      formats,
      code,
      shown,
      insert,
      when,
      bad_date: false,
      bad_time: false,
      format: 'R',
      picks: picks.into_iter().map(|(_, rule)| rule).collect(),
   };
   chooser.refresh();
   CHOOSER.set(Some(chooser));
   Ok(())
}

/// Types the picked timestamp in the message box, or copies it where the box
/// can't be typed in, and closes the picker.
fn insert() {
   let Some(chooser) = CHOOSER.take() else {
      return;
   };
   if !chooser.valid() {
      CHOOSER.set(Some(chooser));
      return;
   }
   let code = chooser.code();
   if insert_composer(&code).is_err() {
      let _ = copy(&code);
      toast("Timestamp copied, paste it in your message");
   }
}

/// Moves the pick with the quick pick `tag`.
fn pick(tag: Hook, chooser: &mut Chooser) {
   let rule = PICKS
      .iter()
      .position(|&pick| pick == tag)
      .and_then(|index| chooser.picks.get(index).copied());
   if let Some(rule) = rule {
      chooser.set(land(rule));
   }
}

/// Reads a field after the user typed in it.
fn typed(tag: Hook, text: &str, chooser: &mut Chooser) {
   if tag == Hook::Date {
      let day = parse_date(text);
      chooser.bad_date = day.is_none();
      chooser.when.day = day.unwrap_or(chooser.when.day);
   } else {
      let minute = parse_time(text);
      chooser.bad_time = minute.is_none();
      chooser.when.minute = minute.unwrap_or(chooser.when.minute);
   }
   chooser.refresh();
}

struct SendTimestamps;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [messages],
   description: "Adds a clock to the message box that types a timestamp, and turns `17:30` in a message into one",
   version: "1.0.0",
   author: "acasamit",
)]
impl Plugin for SendTimestamps {
   async fn init() -> Result<(), String> {
      let clock = node(
         Hook::Clock,
         &Component::Button(Button {
            label:    "Insert a timestamp".to_owned(),
            icon:     Some(Icon::Svg(CLOCK.to_owned())),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      )?;
      let mounted =
         mount(Slot::ComposerActions.name(), &clock).map_err(|err| err.name().to_owned())?;
      HELD.set(Some(Held {
         _clock: (clock, mounted),
         _send:  hook_send(Hook::Send.into()),
      }));
      Ok(())
   }

   async fn ui_event(tag: Hook, event: Event, _place: Place) {
      match (tag, event) {
         (Hook::Clock, Event::Press) => {
            if let Err(err) = open_chooser() {
               toast(&format!("Could not open the timestamp picker: {err}"));
            }
         },
         (Hook::Page, Event::Dismissed) | (Hook::Cancel, Event::Press) => drop(CHOOSER.take()),
         (Hook::Insert, Event::Press) => insert(),
         (Hook::Date | Hook::Time, Event::Input(text) | Event::Submit(text)) => {
            CHOOSER.with_borrow_mut(|chooser| {
               if let Some(chooser) = chooser {
                  typed(tag, &text, chooser);
               }
            });
         },
         (Hook::Format, Event::Input(letter)) => {
            CHOOSER.with_borrow_mut(|chooser| {
               if let Some(chooser) = chooser
                  && let Some(letter) = letter.chars().next()
               {
                  chooser.format = letter;
                  chooser.refresh();
               }
            });
         },
         (_, Event::Press) => {
            CHOOSER.with_borrow_mut(|chooser| {
               if let Some(chooser) = chooser {
                  pick(tag, chooser);
               }
            });
         },
         _ => {},
      }
   }

   fn send(_tag: Hook, text: String, _place: Place) -> Verdict {
      if !Options::load().replace || !text.contains('`') {
         return Verdict::Keep;
      }
      let replaced = replace_times(&text);
      if replaced == text {
         Verdict::Keep
      } else {
         Verdict::Replace(replaced)
      }
   }
}

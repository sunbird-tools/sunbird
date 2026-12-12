use std::{
   cell::RefCell,
   collections::HashMap,
};

use sunbird::plugin::{
   discord::get,
   host::{
      current_user,
      defer,
      local_offset,
      now,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   ui::{
      Action,
      Choice,
      Decorator,
      MenuAction,
      MenuTarget,
      Piece,
      Rendered,
      add_menu_action,
      add_profile_section,
      toast,
   },
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "showRequests",
      title = "Show pending friend requests",
      description = "Show when a friend request you sent or received is from",
      default = true
   )]
   show_requests: bool,
   #[setting(
      key = "showDuration",
      title = "Show how long",
      description = "Add how long ago it was, like (3 years)",
      default = true
   )]
   show_duration: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Profile,
   Menu,
}

/// Relationship types, as `/users/@me/relationships` numbers them.
const FRIEND: u64 = 1;
const INCOMING: u64 = 3;
const OUTGOING: u64 = 4;

/// How long the list is trusted before a profile of someone it lacks asks
/// again.
const FRESH_MS: u64 = 60_000;
const DAY_MS: u64 = 86_400_000;
const MONTHS: [&str; 12] = [
   "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy)]
struct Relationship {
   kind:  u64,
   /// When it started, in milliseconds since the Unix epoch.
   since: u64,
}

#[derive(Default)]
struct State {
   relationships: HashMap<u64, Relationship>,
   /// When `relationships` came, 0 before it has.
   fetched_at:    u64,
   /// Whether a fetch is running, so draws meanwhile start none.
   fetching:      bool,
   /// Counts account switches, so a fetch the account before started cannot
   /// fill the list once another account is in front.
   account:       u64,
   section:       Option<Decorator>,
   _menu:         Option<Action>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Milliseconds since the Unix epoch for an RFC 3339 time like Discord's
/// `2021-03-12T18:20:00.123000+00:00`. Fractions of a second are dropped.
fn parse_time(text: &str) -> Option<u64> {
   let b = text.as_bytes();
   if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
      return None;
   }
   let num = |range: std::ops::Range<usize>| -> Option<i64> {
      str::from_utf8(&b[range]).ok()?.parse().ok()
   };
   let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
   let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
   if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
      return None;
   }
   let mut rest = &text[19..];
   if let Some(fraction) = rest.strip_prefix('.') {
      rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
   }
   // `Z`, nothing, or `±HH:MM` east of UTC.
   let offset = match rest.as_bytes() {
      [] | [b'Z' | b'z'] => 0,
      [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
         let digits = [*h1, *h2, *m1, *m2];
         let hh = str::from_utf8(&digits[..2]).ok()?.parse::<i64>().ok()?;
         let mm = str::from_utf8(&digits[2..]).ok()?.parse::<i64>().ok()?;
         let east = hh * 3600 + mm * 60;
         if *sign == b'+' { east } else { -east }
      },
      _ => return None,
   };
   let secs =
      days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset;
   u64::try_from(secs).ok().map(|secs| secs * 1000)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
   let y = if month <= 2 { year - 1 } else { year };
   let era = y.div_euclid(400);
   let yoe = y - era * 400;
   let m = if month > 2 { month - 3 } else { month + 9 };
   let doy = (153 * m + 2) / 5 + day - 1;
   let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
   era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01, as (year, month 1-12, day 1-31).
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
   let z = days + 719_468;
   let era = z.div_euclid(146_097);
   let doe = z - era * 146_097;
   let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
   let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
   let mp = (5 * doy + 2) / 153;
   let day = doy - (153 * mp + 2) / 5 + 1;
   let month = if mp < 10 { mp + 3 } else { mp - 9 };
   let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
   (year, month, day)
}

/// The device's local calendar date at `ms`.
fn local_date(ms: u64) -> (i64, i64, i64) {
   let offset = i64::from(local_offset(ms).unwrap_or(0));
   let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX) + offset;
   civil_from_days(secs.div_euclid(86_400))
}

fn date(ms: u64) -> String {
   let (year, month, day) = local_date(ms);
   let name = usize::try_from(month - 1)
      .ok()
      .and_then(|i| MONTHS.get(i))
      .unwrap_or(&"");
   format!("{day} {name} {year}")
}

/// "3 years", "5 months", "12 days" or "today", rounded down by calendar
/// months like a birthday.
fn duration(since: u64, now: u64) -> String {
   let (y0, m0, d0) = local_date(since);
   let (y1, m1, d1) = local_date(now);
   let mut months = (y1 - y0) * 12 + (m1 - m0);
   if d1 < d0 {
      months -= 1;
   }
   let plural = |n: i64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
   if months >= 12 {
      return plural(months / 12, "year");
   }
   if months >= 1 {
      return plural(months, "month");
   }
   match now.saturating_sub(since) / DAY_MS {
      0 => "today".to_owned(),
      days => plural(i64::try_from(days).unwrap_or(i64::MAX), "day"),
   }
}

/// What the profile section or menu says about `relationship`, if anything.
fn describe(relationship: Relationship, options: &Options, now: u64) -> Option<String> {
   let when = date(relationship.since);
   let ago = if options.show_duration {
      format!(" ({})", duration(relationship.since, now))
   } else {
      String::new()
   };
   match relationship.kind {
      FRIEND => Some(format!("Friends since {when}{ago}")),
      INCOMING if options.show_requests => {
         Some(format!("They sent you a friend request on {when}{ago}"))
      },
      OUTGOING if options.show_requests => {
         Some(format!("You sent a friend request on {when}{ago}"))
      },
      _ => None,
   }
}

fn text(text: String) -> Rendered {
   Rendered {
      pieces: vec![Piece {
         text,
         color: None,
         icons: Vec::new(),
      }],
      tint:   None,
   }
}

/// Every relationship the account has, from `/users/@me/relationships`.
async fn fetch() -> Result<HashMap<u64, Relationship>, String> {
   let res = get("/users/@me/relationships".to_owned())
      .await
      .map_err(|err| err.name().to_owned())?;
   if res.status != 200 {
      return Err(format!("HTTP {}", res.status));
   }
   let list = Value::parse(&res.body).ok_or("the relationship list is not JSON")?;
   let mut relationships = HashMap::new();
   for row in list.items() {
      let id = row
         .get("id")
         .or_else(|| row.get("user").and_then(|user| user.get("id")))
         .and_then(|id| id.text())
         .and_then(|id| id.parse::<u64>().ok());
      let kind = row.get("type").and_then(|kind| kind.unsigned());
      let since = row
         .get("since")
         .and_then(|since| since.text())
         .and_then(|since| parse_time(&since));
      if let (Some(id), Some(kind), Some(since)) = (id, kind, since) {
         relationships.insert(id, Relationship { kind, since });
      }
   }
   Ok(relationships)
}

/// The relationship with `user` as last fetched. Starts a fetch, through
/// `deferred`, when the list is older than [`FRESH_MS`], so a new friend, a
/// block or an accepted request shows on the next look after that.
fn lookup(tag: Hook, user: u64) -> Option<Relationship> {
   let (known, stale) = STATE.with_borrow_mut(|state| {
      let known = state.relationships.get(&user).copied();
      let stale = !state.fetching && now().saturating_sub(state.fetched_at) > FRESH_MS;
      state.fetching |= stale;
      (known, stale)
   });
   if stale {
      defer(tag.into(), user);
   }
   known
}

/// Fetches the list for the account in front and keeps it, unless another
/// account came to the front meanwhile, whose own fetch then wins.
async fn refresh() {
   let account = STATE.with_borrow(|state| state.account);
   let fetched = fetch().await;
   STATE.with_borrow_mut(|state| {
      if state.account != account {
         return;
      }
      match fetched {
         Ok(relationships) => state.relationships = relationships,
         Err(err) => write(Level::Warn, &format!("friends-since: {err}")),
      }
      // A failed fetch waits as long as a fresh list before the next try.
      state.fetched_at = now();
      state.fetching = false;
      if let Some(section) = &state.section {
         section.invalidate(None);
      }
   });
}

struct FriendsSince;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [discord_read],
   description: "Shows since when you have been friends with someone, on their profile on phones and in the menu on them on desktop",
   version: "1.0.0",
   author: "zac",
   tags: Hook,
)]
impl Plugin for FriendsSince {
   async fn init() -> Result<(), String> {
      // Phones draw profile sections and desktop has none; desktop has menus on
      // people and phones have none. Each refuses the other's.
      let section = add_profile_section(Hook::Profile.into(), "Friendship", 0).ok();
      let row = MenuAction {
         row:         Choice {
            label:  "Friends Since".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    Vec::new(),
      };
      let menu = add_menu_action(Hook::Menu.into(), MenuTarget::User, &row).ok();
      if section.is_none() && menu.is_none() {
         return Err("neither profile sections nor menus on people are available".to_owned());
      }
      STATE.with_borrow_mut(|state| {
         *state = State {
            section,
            _menu: menu,
            fetching: true,
            ..State::default()
         };
      });
      // Fetch now, so a menu opened right away already knows who is a friend.
      defer(Hook::Profile.into(), 0);
      Ok(())
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      if tag != Hook::Profile || current_user() == Some(id) {
         return None;
      }
      let relationship = lookup(tag, id)?;
      describe(relationship, &Options::load(), now()).map(text)
   }

   async fn deferred(_tag: Hook, _id: u64) {
      refresh().await;
   }

   async fn account_switched(_user: u64) {
      // The account before's friends say nothing about this one: forget them,
      // stop drawing them, and read this account's own.
      STATE.with_borrow_mut(|state| {
         state.account += 1;
         state.relationships.clear();
         state.fetched_at = 0;
         state.fetching = true;
         if let Some(section) = &state.section {
            section.invalidate(None);
         }
      });
      refresh().await;
   }

   fn menu_action_visible(tag: Hook, target: MenuTarget, id: u64) -> bool {
      if target != MenuTarget::User {
         return false;
      }
      lookup(tag, id)
         .is_some_and(|relationship| describe(relationship, &Options::load(), now()).is_some())
   }

   async fn menu_action(_tag: Hook, _child: Option<u32>, _target: MenuTarget, id: u64) {
      let said = STATE
         .with_borrow(|state| state.relationships.get(&id).copied())
         .and_then(|relationship| describe(relationship, &Options::load(), now()));
      if let Some(said) = said {
         toast(&said);
      }
   }
}

use std::{
   cell::RefCell,
   collections::HashSet,
};

use exports::sunbird::plugin::commands_handler::Outcome;
use sunbird::plugin::{
   commands::{
      Command,
      register,
   },
   discord::get,
   discord_write::{
      Write,
      WriteMethod,
      command,
      send,
   },
   entities::Message,
   host::{
      current_user,
      now,
      sleep,
   },
   json::{
      Kind,
      Value,
   },
   settings,
   stores::{
      Cell,
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Action,
      Choice,
      MessageAction,
      add_message_action,
      choose,
      toast,
   },
};

const DEFAULT_SERIES: &str = "Fire: 🔥💀😭\nHype: 🔥💯🚀🙌\nSad: 😭💔🥀\nLove: \
                              \u{2764}\u{fe0f}🥰😍💕\nParty: 🎉🥳🎊\nClown: 🤡🎪🎈";

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "series",
      title = "Series",
      description = "One per line as Name: emojis. Server emojis go by :name:, and a line \
                     starting with ! sends super reactions",
      default = DEFAULT_SERIES,
      multiline
   )]
   series:  String,
   #[setting(
      key = "words",
      title = "Words to spell",
      description = "Comma-separated, like W, OK, YES",
      default = "W, L, OK, YES, NO"
   )]
   words:   String,
   #[setting(
      key = "burst",
      title = "Super reactions",
      description = "Sends every series as super reactions. Needs Nitro",
      default = false
   )]
   burst:   bool,
   #[setting(
      key = "speed",
      title = "Speed",
      description = "Fast can run into Discord's rate limit",
      default = Speed::Normal
   )]
   speed:   Speed,
   #[setting(
      key = "shuffle",
      title = "Shuffle",
      description = "Reacts in a random order each time",
      default = false
   )]
   shuffle: bool,
   #[setting(
      key = "save",
      title = "Save as Series in the message menu",
      description = "Adds a message's emojis and reactions to your series",
      default = true
   )]
   save:    bool,
   #[setting(
      key = "undo",
      title = "Remove My Reactions in the message menu",
      description = "Takes back your reactions on a message",
      default = true
   )]
   undo:    bool,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Speed {
   #[choice(value = "normal", label = "Normal")]
   Normal,
   #[choice(value = "fast", label = "Fast")]
   Fast,
   #[choice(value = "slow", label = "Slow")]
   Slow,
}

impl Speed {
   /// Discord takes about four reactions a second in a channel.
   const fn gap_ms(self) -> u32 {
      match self {
         Self::Fast => 250,
         Self::Normal => 400,
         Self::Slow => 800,
      }
   }
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Series,
   Save,
   Undo,
   React,
   Spell,
}

/// A message takes 20 different reactions.
const MAX_REACTIONS: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Type {
   Normal,
   Burst,
}

impl Type {
   const fn code(self) -> u8 {
      match self {
         Self::Normal => 0,
         Self::Burst => 1,
      }
   }
}

struct Series {
   name:  String,
   text:  String,
   burst: bool,
}

impl Series {
   fn label(&self) -> String {
      let label = if self.name == self.text || self.name.starts_with("Spell ") {
         self.name.clone()
      } else {
         format!("{}  {}", self.name, self.text)
      };
      if self.burst {
         format!("Super {label}")
      } else {
         label
      }
   }
}

#[derive(Default)]
struct Held {
   series:  Option<Action>,
   save:    Option<Action>,
   undo:    Option<Action>,
   _react:  Option<Command>,
   _spell:  Option<Command>,
   /// What the series row lists, in order.
   entries: Vec<Series>,
   /// Messages being reacted to, so a second press waits for the first.
   busy:    HashSet<u64>,
}

thread_local! {
   static HELD: RefCell<Held> = RefCell::new(Held::default());
}

const ZWJ: char = '\u{200d}';

/// Variation selectors, keycaps, skin tones and tag characters join the emoji
/// before them.
const fn joins(char: char) -> bool {
   matches!(char, '\u{fe0e}' | '\u{fe0f}' | '\u{20e3}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}')
}

const fn flag(char: char) -> bool {
   matches!(char, '\u{1f1e6}'..='\u{1f1ff}')
}

/// Close enough to Extended_Pictographic to pick emojis out of a message's
/// text.
const fn pictographic(char: char) -> bool {
   matches!(
      char,
      '\u{a9}'
         | '\u{ae}'
         | '\u{203c}'
         | '\u{2049}'
         | '\u{2122}'
         | '\u{2139}'
         | '\u{2194}'..='\u{21aa}'
         | '\u{231a}'..='\u{23ff}'
         | '\u{24c2}'
         | '\u{25aa}'..='\u{27bf}'
         | '\u{2934}'..='\u{2935}'
         | '\u{2b05}'..='\u{2b55}'
         | '\u{3030}'
         | '\u{303d}'
         | '\u{3297}'
         | '\u{3299}'
         | '\u{1f000}'..='\u{1faff}'
   )
}

/// The emoji opening `text`, with its joiners, skin tones and flag pair.
fn cluster(text: &str) -> &str {
   let mut chars = text.char_indices();
   let Some((_, first)) = chars.next() else {
      return text;
   };
   let mut end = first.len_utf8();
   let mut last = first;
   let mut flags = usize::from(flag(first));
   for (at, char) in chars {
      let pair = flags == 1 && flag(char);
      if !(last == ZWJ || char == ZWJ || joins(char) || pair) {
         break;
      }
      flags += usize::from(flag(char));
      end = at + char.len_utf8();
      last = char;
   }
   &text[..end]
}

enum Token {
   /// What the reaction API takes (`name:id`, or the emoji itself) and how a
   /// message writes it.
   Emoji { key: String, tag: String },
   /// A server emoji to look up by name.
   Named(String),
}

fn emoji_name(text: &str) -> usize {
   text
      .find(|char: char| !(char.is_ascii_alphanumeric() || char == '_' || char == '~'))
      .unwrap_or(text.len())
}

/// `<:name:id>` or `<a:name:id>` opening `text`, and its length.
fn custom(text: &str) -> Option<(Token, usize)> {
   let inner = text.strip_prefix('<')?;
   let (animated, rest) = inner.strip_prefix("a:").map_or_else(
      || (false, inner.strip_prefix(':')),
      |rest| (true, Some(rest)),
   );
   let rest = rest?;
   let name = &rest[..emoji_name(rest)];
   let digits = rest[name.len()..].strip_prefix(':')?;
   let id = &digits[..digits.find(|char: char| !char.is_ascii_digit())?];
   if name.is_empty() || id.is_empty() || !digits[id.len()..].starts_with('>') {
      return None;
   }
   let length = text.len() - digits.len() + id.len() + 1;
   let tag = format!("<{}:{name}:{id}>", if animated { "a" } else { "" });
   Some((
      Token::Emoji {
         key: format!("{name}:{id}"),
         tag,
      },
      length,
   ))
}

/// `:name:` opening `text`, and its length.
fn named(text: &str) -> Option<(Token, usize)> {
   let rest = text.strip_prefix(':')?;
   let name = &rest[..emoji_name(rest)];
   (!name.is_empty() && rest[name.len()..].starts_with(':'))
      .then(|| (Token::Named(name.to_owned()), name.len() + 2))
}

/// The emojis in `text`. With `emoji_only`, other characters and `:name:`s are
/// skipped, as in a message's text.
fn tokenize(text: &str, emoji_only: bool) -> Vec<Token> {
   let mut tokens = Vec::new();
   let mut rest = text.trim();
   while !rest.is_empty() {
      let (token, length) = custom(rest)
         .or_else(|| named(rest).filter(|_| !emoji_only))
         .map_or_else(
            || {
               let emoji = cluster(rest);
               let keep = !emoji_only
                  || emoji
                     .chars()
                     .any(|char| pictographic(char) || flag(char) || char == '\u{20e3}');
               let token = keep.then(|| {
                  Token::Emoji {
                     key: emoji.to_owned(),
                     tag: emoji.to_owned(),
                  }
               });
               (token, emoji.len())
            },
            |(token, length)| (Some(token), length),
         );
      tokens.extend(token);
      rest = rest[length..].trim_start();
   }
   tokens
}

/// A leading `!` asks for super reactions.
fn super_of(text: &str) -> (bool, &str) {
   text
      .strip_prefix('!')
      .map_or((false, text), |rest| (true, rest.trim_start()))
}

fn series_list(options: &Options) -> Vec<Series> {
   options
      .series
      .lines()
      .filter_map(|line| {
         let (burst, text) = super_of(line.trim());
         let series = match text.split_once(": ") {
            Some((name, emojis)) if !name.contains(['<', ':']) => {
               Series {
                  name: name.trim().to_owned(),
                  text: emojis.trim().to_owned(),
                  burst,
               }
            },
            _ => {
               Series {
                  name: text.to_owned(),
                  text: text.to_owned(),
                  burst,
               }
            },
         };
         (!tokenize(&series.text, false).is_empty()).then_some(series)
      })
      .collect()
}

/// Look-alikes for when a word repeats a letter, since a message takes each
/// emoji once.
const LOOKALIKES: &[(char, &[&str])] = &[
   ('A', &["🅰\u{fe0f}"]),
   ('B', &["🅱\u{fe0f}"]),
   ('C', &["©\u{fe0f}"]),
   ('E', &["📧"]),
   ('H', &["♓"]),
   ('I', &["ℹ\u{fe0f}"]),
   ('M', &["Ⓜ\u{fe0f}", "♏"]),
   ('N', &["♑"]),
   ('O', &["🅾\u{fe0f}", "⭕"]),
   ('P', &["🅿\u{fe0f}"]),
   ('R', &["®\u{fe0f}"]),
   ('S', &["💲"]),
   ('T', &["✝\u{fe0f}"]),
   ('U', &["⛎"]),
   ('V', &["♈"]),
   ('X', &["❌", "✖\u{fe0f}"]),
   ('Z', &["💤"]),
   ('!', &["❗", "❕", "‼\u{fe0f}"]),
   ('?', &["❓", "❔", "⁉\u{fe0f}"]),
   ('#', &["#\u{fe0f}\u{20e3}"]),
   ('*', &["*\u{fe0f}\u{20e3}"]),
   ('+', &["➕"]),
   ('-', &["➖"]),
];

fn letters(char: char) -> Vec<String> {
   let lookalikes = LOOKALIKES
      .iter()
      .find(|(letter, _)| *letter == char)
      .map_or(&[][..], |(_, emojis)| emojis)
      .iter()
      .map(|&emoji| emoji.to_owned());
   let own = if char.is_ascii_uppercase() {
      char::from_u32(0x1F1E6 + u32::from(char) - u32::from('A')).map(String::from)
   } else if char.is_ascii_digit() {
      Some(format!("{char}\u{fe0f}\u{20e3}"))
   } else {
      None
   };
   own.into_iter().chain(lookalikes).collect()
}

/// `word` as a series, its letters spaced so flags don't pair them.
fn spell(word: &str, burst: bool) -> Result<Series, String> {
   let word = word.to_uppercase();
   let mut used: Vec<String> = Vec::new();
   for char in word.chars().filter(|char| !char.is_whitespace()) {
      let options = letters(char);
      if options.is_empty() {
         return Err(format!("No emoji spells \"{char}\""));
      }
      let Some(emoji) = options.into_iter().find(|option| !used.contains(option)) else {
         return Err(format!(
            "Each emoji goes on a message once, and \"{char}\" has no more look-alikes"
         ));
      };
      used.push(emoji);
   }
   if used.is_empty() {
      return Err("Nothing to spell".to_owned());
   }
   Ok(Series {
      name: format!("Spell {word}"),
      text: used.join(" "),
      burst,
   })
}

fn spelled(options: &Options) -> Vec<Series> {
   options
      .words
      .split(',')
      .filter_map(|word| {
         let (burst, text) = super_of(word.trim());
         spell(text, burst).ok()
      })
      .collect()
}

fn cell_text(cell: &Cell) -> Option<&str> {
   match cell {
      Cell::Text(text) => Some(text),
      _ => None,
   }
}

/// Server emojis by lower-cased name as `name:id`, preferring `guild`'s (the
/// only ones that work without Nitro), then the exact spelling.
async fn server_emojis(names: &[String], guild: Option<u64>) -> Vec<(String, String)> {
   let extract = "SELECT substr(k, 1, 20), json_extract(CAST(v AS TEXT), '$.emojis') FROM guilds";
   // Older Android SQLite builds lack json_extract.
   let whole = "SELECT substr(k, 1, 20), CAST(v AS TEXT) FROM guilds";
   let rows = match sql(extract.to_owned(), Vec::new()).await {
      Ok(rows) => rows.rows,
      Err(_) => {
         sql(whole.to_owned(), Vec::new())
            .await
            .map(|rows| rows.rows)
            .unwrap_or_default()
      },
   };
   let mut best: Vec<(String, String, u8)> = Vec::new();
   for row in &rows {
      let [key, emojis] = row.as_slice() else {
         continue;
      };
      let here = cell_text(key).and_then(|key| key.parse::<u64>().ok()) == guild && guild.is_some();
      let Some(emojis) = cell_text(emojis).and_then(Value::parse) else {
         continue;
      };
      let emojis = match emojis.kind() {
         Kind::Object => {
            emojis
               .get("emojis")
               .map(|list| list.items())
               .unwrap_or_default()
         },
         _ => emojis.items(),
      };
      for emoji in emojis {
         let id = emoji.get("id").and_then(|id| id.unsigned());
         let name = emoji.get("name").and_then(|name| name.text());
         let (Some(id), Some(name)) = (id, name) else {
            continue;
         };
         let lower = name.to_lowercase();
         let Some(wanted) = names.iter().find(|wanted| wanted.to_lowercase() == lower) else {
            continue;
         };
         let rank = u8::from(!here) * 2 + u8::from(name != *wanted);
         match best.iter_mut().find(|(seen, ..)| *seen == lower) {
            Some(slot) if slot.2 <= rank => {},
            Some(slot) => *slot = (lower, format!("{name}:{id}"), rank),
            None => best.push((lower, format!("{name}:{id}"), rank)),
         }
      }
   }
   best.into_iter().map(|(name, key, _)| (name, key)).collect()
}

async fn resolve(text: &str, guild: Option<u64>) -> Result<Vec<String>, String> {
   let tokens = tokenize(text, false);
   let names: Vec<String> = tokens
      .iter()
      .filter_map(|token| {
         match token {
            Token::Named(name) => Some(name.clone()),
            Token::Emoji { .. } => None,
         }
      })
      .collect();
   let found = if names.is_empty() {
      Vec::new()
   } else {
      server_emojis(&names, guild).await
   };
   let mut keys = Vec::new();
   for token in tokens {
      let key = match token {
         Token::Emoji { key, .. } => key,
         Token::Named(name) => {
            let lower = name.to_lowercase();
            found
               .iter()
               .find(|(seen, _)| *seen == lower)
               .map(|(_, key)| key.clone())
               .ok_or_else(|| format!("None of your servers has :{name}:"))?
         },
      };
      if !keys.contains(&key) {
         keys.push(key);
      }
   }
   if keys.is_empty() {
      return Err("No emojis in that series".to_owned());
   }
   Ok(keys)
}

fn encode(text: &str) -> String {
   text
      .bytes()
      .map(|byte| {
         if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':') {
            char::from(byte).to_string()
         } else {
            format!("%{byte:02X}")
         }
      })
      .collect()
}

fn shuffle<T>(items: &mut [T]) {
   let mut state = now() | 1;
   for at in (1..items.len()).rev() {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      #[expect(clippy::cast_possible_truncation, reason = "below items.len()")]
      items.swap(at, (state % (at as u64 + 1)) as usize);
   }
}

fn reason(body: &str) -> Option<String> {
   Value::parse(body)?.get("message")?.text()
}

async fn send_one(path: String, method: WriteMethod) -> Result<(), String> {
   let write = || {
      Write {
         method,
         path: path.clone(),
         body: None,
      }
   };
   let mut response = send(write()).await.map_err(|err| format!("{err:?}"))?;
   if response.status == 429 {
      let wait = Value::parse(&response.body)
         .and_then(|body| body.get("retry_after")?.number())
         .unwrap_or(1.0);
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "clamped"
      )]
      sleep((wait * 1000.0).clamp(0.0, 60_000.0) as u32).await;
      response = send(write()).await.map_err(|err| format!("{err:?}"))?;
   }
   if (200..300).contains(&response.status) {
      Ok(())
   } else {
      Err(reason(&response.body).unwrap_or_else(|| format!("HTTP {}", response.status)))
   }
}

/// Adds or removes `reactions` one after another, telling where it stopped.
async fn each(channel: u64, message: u64, reactions: &[(String, Type)], add: bool) {
   if !HELD.with_borrow_mut(|held| held.busy.insert(message)) {
      toast("Still reacting to this message");
      return;
   }
   let base = format!("/channels/{channel}/messages/{message}/reactions");
   let gap = Options::load().speed.gap_ms();
   for (index, (key, kind)) in reactions.iter().enumerate() {
      if index > 0 {
         sleep(gap).await;
      }
      let (path, method) = if add {
         let query = if *kind == Type::Burst { "?type=1" } else { "" };
         (
            format!("{base}/{}/@me{query}", encode(key)),
            WriteMethod::Put,
         )
      } else {
         (
            format!("{base}/{}/{}/@me", encode(key), kind.code()),
            WriteMethod::Delete,
         )
      };
      if let Err(err) = send_one(path, method).await {
         toast(&format!(
            "Stopped at {} of {}: {err}",
            index + 1,
            reactions.len()
         ));
         break;
      }
   }
   HELD.with_borrow_mut(|held| held.busy.remove(&message));
}

async fn react(
   channel: u64,
   message: u64,
   guild: Option<u64>,
   series: &Series,
) -> Result<(), String> {
   let options = Options::load();
   let mut keys = resolve(&series.text, guild).await?;
   if keys.len() > MAX_REACTIONS {
      toast(&format!("Only the first {MAX_REACTIONS} fit on a message"));
   }
   if options.shuffle {
      shuffle(&mut keys);
   }
   let kind = if series.burst || options.burst {
      Type::Burst
   } else {
      Type::Normal
   };
   let reactions: Vec<_> = keys
      .into_iter()
      .take(MAX_REACTIONS)
      .map(|key| (key, kind))
      .collect();
   each(channel, message, &reactions, true).await;
   Ok(())
}

/// The message as cached, else as Discord sends it now.
async fn json_of(message: &Message, channel: u64, id: u64) -> Option<Value> {
   let cached = message.json();
   if cached.kind() == Kind::Object {
      return Some(cached);
   }
   let response = get(format!("/channels/{channel}/messages?around={id}&limit=1"))
      .await
      .ok()?;
   Value::parse(&response.body)?
      .items()
      .into_iter()
      .find(|found| found.get("id").and_then(|id| id.unsigned()) == Some(id))
}

struct Reaction {
   key:   String,
   tag:   String,
   me:    bool,
   burst: bool,
}

fn reactions(message: &Value) -> Vec<Reaction> {
   let Some(list) = message.get("reactions") else {
      return Vec::new();
   };
   list
      .items()
      .into_iter()
      .filter_map(|reaction| {
         let emoji = reaction.get("emoji")?;
         let name = emoji.get("name").and_then(|name| name.text())?;
         let id = emoji.get("id").and_then(|id| id.unsigned());
         let animated = emoji.get("animated").and_then(|on| on.boolean()) == Some(true);
         let flag = |key: &str| reaction.get(key).and_then(|on| on.boolean()) == Some(true);
         Some(Reaction {
            key:   id.map_or_else(|| name.clone(), |id| format!("{name}:{id}")),
            tag:   id.map_or_else(
               || name.clone(),
               |id| format!("<{}:{name}:{id}>", if animated { "a" } else { "" }),
            ),
            me:    flag("me"),
            burst: flag("me_burst"),
         })
      })
      .collect()
}

/// The emojis written in a message, then those on it.
fn emojis_of(message: &Value) -> Vec<String> {
   let content = message
      .get("content")
      .and_then(|content| content.text())
      .unwrap_or_default();
   let written = tokenize(&content, true).into_iter().filter_map(|token| {
      match token {
         Token::Emoji { tag, .. } => Some(tag),
         Token::Named(_) => None,
      }
   });
   let mut emojis: Vec<String> = Vec::new();
   for tag in written.chain(reactions(message).into_iter().map(|reaction| reaction.tag)) {
      if !emojis.contains(&tag) {
         emojis.push(tag);
      }
   }
   emojis
}

async fn unreact(message: &Message) {
   let (Some(channel), Some(id)) = (message.channel(), message.id()) else {
      return;
   };
   let Some(json) = json_of(message, channel, id).await else {
      toast("Could not read this message");
      return;
   };
   let mine: Vec<_> = reactions(&json)
      .into_iter()
      .flat_map(|reaction| {
         let normal = reaction.me.then(|| (reaction.key.clone(), Type::Normal));
         let burst = reaction.burst.then_some((reaction.key, Type::Burst));
         normal.into_iter().chain(burst)
      })
      .collect();
   if mine.is_empty() {
      toast("You have no reactions here");
      return;
   }
   each(channel, id, &mine, false).await;
}

async fn save(message: &Message) {
   let (Some(channel), Some(id)) = (message.channel(), message.id()) else {
      return;
   };
   let emojis = json_of(message, channel, id)
      .await
      .map(|json| emojis_of(&json))
      .unwrap_or_default();
   if emojis.is_empty() {
      toast("No emojis on this message");
      return;
   }
   let options = Options::load();
   let taken: Vec<String> = series_list(&options)
      .into_iter()
      .map(|series| series.name)
      .collect();
   let name = (1..)
      .map(|number| format!("Saved {number}"))
      .find(|name| !taken.contains(name))
      .unwrap_or_default();
   let line = format!(
      "{name}: {}",
      emojis
         .into_iter()
         .take(MAX_REACTIONS)
         .collect::<Vec<_>>()
         .join(" ")
   );
   let series = match options.series.trim_end() {
      "" => line,
      kept => format!("{kept}\n{line}"),
   };
   if !settings::set("series", &settings::Value::Text(series)) {
      toast("Saving needs a newer Sunbird");
      return;
   }
   refresh(&Options::load());
   toast(&format!("Saved as \"{name}\""));
}

fn row(label: &str, icon: &str, danger: bool) -> Choice {
   Choice {
      label: label.to_owned(),
      icon: Some(Icon::Mana(icon.to_owned())),
      danger,
   }
}

fn action(tag: Hook, row: Choice, conditional: bool, children: Vec<Choice>) -> Option<Action> {
   add_message_action(tag.into(), &MessageAction {
      row,
      priority: 0,
      conditional,
      children,
   })
   .ok()
}

/// Adds the message menu rows the settings ask for, replacing what was there.
fn refresh(options: &Options) {
   let entries: Vec<Series> = series_list(options)
      .into_iter()
      .chain(spelled(options))
      .collect();
   let children = entries
      .iter()
      .map(|series| {
         Choice {
            label:  series.label(),
            icon:   None,
            danger: false,
         }
      })
      .collect();
   HELD.with_borrow_mut(|held| {
      held.series = None;
      held.save = None;
      held.undo = None;
      if !entries.is_empty() {
         held.series = action(
            Hook::Series,
            row("Add Reaction Series", "EmojiGrinningFaceWithBigEyes", false),
            false,
            children,
         );
      }
      if options.save {
         held.save = action(
            Hook::Save,
            row("Save as Series", "EmojiSmilingFaceWithSmilingEyes", false),
            true,
            Vec::new(),
         );
      }
      if options.undo {
         held.undo = action(
            Hook::Undo,
            row("Remove My Reactions", "XSmall", true),
            true,
            Vec::new(),
         );
      }
      held.entries = entries;
   });
}

/// The series row's entry `child`, or the one picked from a list on phones,
/// which show no submenus.
async fn entry(child: Option<u32>) -> Option<Series> {
   let child = match child {
      Some(child) => child,
      None => {
         let rows: Vec<Choice> = HELD.with_borrow(|held| {
            held
               .entries
               .iter()
               .map(|series| row(&series.label(), "EmojiGrinningFaceWithBigEyes", false))
               .collect()
         });
         choose(Some("Add Reaction Series".to_owned()), None, rows).await?
      },
   };
   HELD.with_borrow(|held| {
      held
         .entries
         .get(usize::try_from(child).ok()?)
         .map(|series| {
            Series {
               name:  series.name.clone(),
               text:  series.text.clone(),
               burst: series.burst,
            }
         })
   })
}

/// The message a command reacts to: the one being replied to, or else the
/// latest one someone else sent.
async fn target(channel: u64) -> Option<u64> {
   let reply = command(
      "get_pending_reply".to_owned(),
      format!("{{\"channel_id\":\"{channel}\"}}"),
   )
   .await
   .ok()
   .and_then(|json| Value::parse(&json)?.get("message_id")?.unsigned());
   if reply.is_some() {
      return reply;
   }
   let me = current_user();
   let response = get(format!("/channels/{channel}/messages?limit=20"))
      .await
      .ok()?;
   Value::parse(&response.body)?
      .items()
      .into_iter()
      .find_map(|message| {
         let author = message.get("author")?.get("id")?.unsigned();
         (author != me)
            .then(|| message.get("id")?.unsigned())
            .flatten()
      })
}

async fn run(place: Place, series: Result<Series, String>) -> Outcome {
   let Some(channel) = place.channel else {
      return Outcome::None;
   };
   let series = match series {
      Ok(series) => series,
      Err(err) => return Outcome::Reply(err),
   };
   let Some(message) = target(channel).await else {
      return Outcome::Reply("No message to react to".to_owned());
   };
   match react(channel, message, place.guild, &series).await {
      Ok(()) => Outcome::None,
      Err(err) => Outcome::Reply(err),
   }
}

struct EmojiSpam;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_write],
   description: "Reacts to a message with a whole series of emojis at once, or spells a word in \
                 letter emojis",
   version: "1.0.0",
   author: "vimjoyer",
   min_sunbird: "2026.12.04.1627",
)]
impl Plugin for EmojiSpam {
   async fn init() -> Result<(), String> {
      refresh(&Options::load());
      let react = register(
         Hook::React.into(),
         "react",
         "Reacts with a series by name, or with the emojis you type. ! makes it super",
         None,
      )
      .ok();
      let spell = register(
         Hook::Spell.into(),
         "spell",
         "Spells a word in letter reactions. ! makes it super",
         None,
      )
      .ok();
      HELD.with_borrow_mut(|held| {
         held._react = react;
         held._spell = spell;
      });
      Ok(())
   }

   async fn setting_changed(key: OptionsKey, options: Options) {
      if matches!(
         key,
         OptionsKey::Series | OptionsKey::Words | OptionsKey::Save | OptionsKey::Undo
      ) {
         refresh(&options);
      }
   }

   fn action_visible(tag: Hook, message: &Message) -> bool {
      let json = message.json();
      if json.kind() != Kind::Object {
         return true;
      }
      match tag {
         Hook::Save => !emojis_of(&json).is_empty(),
         Hook::Undo => {
            reactions(&json)
               .iter()
               .any(|reaction| reaction.me || reaction.burst)
         },
         _ => true,
      }
   }

   async fn message_action(tag: Hook, child: Option<u32>, message: &Message) {
      match tag {
         Hook::Series => {
            let (Some(channel), Some(id)) = (message.channel(), message.id()) else {
               return;
            };
            let Some(series) = entry(child).await else {
               return;
            };
            if let Err(err) = react(channel, id, message.guild(), &series).await {
               toast(&err);
            }
         },
         Hook::Save => save(message).await,
         Hook::Undo => unreact(message).await,
         Hook::React | Hook::Spell => {},
      }
   }

   async fn command(tag: Hook, args: String, place: Place) -> Outcome {
      let (burst, text) = super_of(args.trim());
      let series = match tag {
         Hook::Spell => spell(text, burst),
         _ => {
            let list = series_list(&Options::load());
            let named = list
               .into_iter()
               .find(|series| text.is_empty() || series.name.eq_ignore_ascii_case(text));
            match named {
               Some(series) => {
                  Ok(Series {
                     burst: burst || series.burst,
                     ..series
                  })
               },
               None if !text.is_empty() => {
                  Ok(Series {
                     name: text.to_owned(),
                     text: text.to_owned(),
                     burst,
                  })
               },
               None => Err("Add a series in the plugin's settings first".to_owned()),
            }
         },
      };
      run(place, series).await
   }
}

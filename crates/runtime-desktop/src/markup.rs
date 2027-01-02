//! Discord markup under messages: `message-content-markup` decorations and
//! accessories returning `markup: true`. The text is parsed and its names read
//! from Phoenix's cache once, off the UI thread where it can be, and
//! [`crate::gpui::wrap_with_accessories`] draws it on every frame.

use std::{
   collections::HashSet,
   hash::{
      BuildHasher,
      BuildHasherDefault,
      DefaultHasher,
   },
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::markup::{
   self,
   Clock,
   Markup,
   Names,
   Server,
};

use crate::mana_theme::{
   color_to_hsla,
   read_token,
   sunbird_palette,
};

/// A message's markup and the names it shows.
#[derive(Debug, PartialEq, Eq)]
pub struct Prepared {
   pub markup:  Markup,
   pub names:   Names,
   source_hash: u64,
}

const SPOILER_HASH: BuildHasherDefault<DefaultHasher> = BuildHasherDefault::new();

impl Prepared {
   /// Dialogs share message zero, and one message can have several accessories.
   /// Hash the text once at preparation so redraws only hash four numbers.
   pub fn spoiler_key(&self, message: u64, line: usize, span: usize) -> u64 {
      SPOILER_HASH
         .hash_one((message, self.source_hash, line, span))
         .max(1)
   }
}

/// `text` parsed as markup under message `message_id`, with the names its
/// mentions show in the message's server. `None` for empty text.
pub fn prepare(text: &str, message_id: u64) -> Option<Arc<Prepared>> {
   if text.trim().is_empty() {
      return None;
   }
   let markup = markup::parse(text);
   let names = markup::names_for(&markup, message_id, live_guild(message_id));
   Some(Arc::new(Prepared {
      markup,
      names,
      source_hash: SPOILER_HASH.hash_one(text),
   }))
}

/// `text` prepared for a plugin's dialog or floating panel, using the active
/// server context so nicknames and role mentions resolve with their real names
/// and colors. Redrawn every frame, so each `(server, text)` pair is cached.
pub fn prepare_dialog(text: &str) -> Option<Arc<Prepared>> {
   static PREPARED: Mutex<Vec<(Server, String, Arc<Prepared>)>> = Mutex::new(Vec::new());
   if text.trim().is_empty() {
      return None;
   }
   let server = active_server();
   let mut held = PREPARED.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((_, _, prepared)) = held.iter().find(|(s, t, _)| *s == server && t == text) {
      return Some(Arc::clone(prepared));
   }
   let markup = markup::parse(text);
   let names = markup::names_for(&markup, 0, server);
   let prepared = Arc::new(Prepared {
      markup,
      names,
      source_hash: SPOILER_HASH.hash_one(text),
   });
   if held.len() >= 128 {
      held.clear();
   }
   held.push((server, text.to_owned(), Arc::clone(&prepared)));
   drop(held);
   Some(prepared)
}

/// The currently active server on screen, for dialogs and floating panels.
fn active_server() -> Server {
   #[derive(serde::Deserialize)]
   struct Selected {
      channel_id: String,
   }
   let Some(database) = phoenix_runtime::state()
      .and_then(|state| phoenix_runtime::store::database(&state.files_dir()).ok())
   else {
      return Server::Unknown;
   };
   #[cfg(any(x86_desktop, arm64_desktop))]
   let drawn = crate::composer::input::drawn_channel();
   #[cfg(not(any(x86_desktop, arm64_desktop)))]
   let drawn = None::<u64>;
   let channel = drawn.or_else(|| {
      phoenix_runtime::store::meta(&database, "selected")
         .ok()
         .flatten()
         .and_then(|raw| serde_json::from_str::<Selected>(&raw).ok())
         .and_then(|selected| selected.channel_id.parse().ok())
   });
   let Some(channel) = channel else {
      return Server::Unknown;
   };
   crate::here_guild::guild(&database, channel).map_or(Server::Direct, Server::In)
}

/// The guild holding `channel`, or `None` for DMs / uncached channels.
pub fn channel_guild_for_link(channel: u64) -> Option<u64> {
   let database = phoenix_runtime::state()
      .and_then(|state| phoenix_runtime::store::database(&state.files_dir()).ok())?;
   crate::here_guild::guild(&database, channel)
}

/// The server of message `id` from the row that drew it last.
fn live_guild(id: u64) -> Server {
   live_server(id, |channel| {
      let state = phoenix_runtime::state()?;
      let database = phoenix_runtime::store::database(&state.files_dir()).ok()?;
      Some(markup::channel_guild(&database, channel).map_or(Server::Direct, Server::In))
   })
   .unwrap_or(Server::Unknown)
}

pub fn live_server(id: u64, resolve: impl FnOnce(u64) -> Option<Server>) -> Option<Server> {
   #[derive(serde::Deserialize)]
   struct Placed {
      channel_id: Option<String>,
      guild_id:   Option<String>,
   }
   let json = crate::rows::json(id)?;
   let placed = serde_json::from_str::<Placed>(&json).ok()?;
   if let Some(guild) = placed.guild_id.and_then(|guild| guild.parse().ok()) {
      return Some(Server::In(guild));
   }
   resolve(placed.channel_id?.parse().ok()?)
}

/// The local clock, its hour cycle read once.
pub fn clock() -> Clock {
   static HOUR12: OnceLock<bool> = OnceLock::new();
   Clock::local(*HOUR12.get_or_init(markup::hour12))
}

/// Seconds since the epoch, for relative timestamps.
pub fn now() -> i64 {
   std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

/// Spoilers pressed open, by [`Prepared::spoiler_key`].
static REVEALED: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

/// Spoilers kept open before all close again, so the set stays bounded.
const REVEALED_LIMIT: usize = 4096;

pub fn revealed(key: u64) -> bool {
   REVEALED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .is_some_and(|open| open.contains(&key))
}

pub fn reveal(key: u64) {
   let mut guard = REVEALED.lock().unwrap_or_else(PoisonError::into_inner);
   let open = guard.get_or_insert_with(HashSet::new);
   if open.len() >= REVEALED_LIMIT {
      open.clear();
   }
   open.insert(key);
   drop(guard);
}

/// The colors markup draws with, as GPUI `[h, s, l, a]`.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
   pub text:                 [f32; 4],
   pub muted:                [f32; 4],
   pub link:                 [f32; 4],
   pub mention_fg:           [f32; 4],
   pub mention_bg:           [f32; 4],
   pub mention_hover_bg:     [f32; 4],
   pub mention_hover_fg:     [f32; 4],
   pub code_bg:              [f32; 4],
   pub border:               [f32; 4],
   pub quote:                [f32; 4],
   pub spoiler_hidden:       [f32; 4],
   pub spoiler_hidden_hover: [f32; 4],
   pub spoiler_revealed:     [f32; 4],
}

static CACHED_PALETTE: Mutex<Option<(Instant, Palette)>> = Mutex::new(None);

/// Clears the cached markup palette immediately when Discord's theme changes
/// (Light, Dark, Ash, Darker, Onyx, Nitro, or Custom Themes) so mentions,
/// links, code blocks, quotes, and spoilers repaint in sync on the same frame.
pub fn invalidate_palette() {
   *CACHED_PALETTE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Discord's palette for markup, read again at most once a second since a
/// token read copies the theme's table.
pub fn palette() -> Palette {
   let mut cached = CACHED_PALETTE.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((at, palette)) = *cached
      && at.elapsed() < Duration::from_secs(1)
   {
      return palette;
   }
   let base = sunbird_palette();
   let pick = |names: &[&str], fallback: [f32; 4]| {
      names
         .iter()
         .find_map(|name| read_token(name))
         .map_or(fallback, |color| color_to_hsla(color, None))
   };
   let text = color_to_hsla(base.text, None);
   let muted = color_to_hsla(base.text_muted, None);
   let accent = color_to_hsla(base.accent, None);
   let palette = Palette {
      text,
      muted,
      link: pick(&["text-link"], accent),
      mention_fg: pick(&["mention-foreground"], text),
      mention_bg: pick(&["mention-background"], [accent[0], accent[1], accent[2], 0.3]),
      mention_hover_bg: pick(&["background-brand"], accent),
      mention_hover_fg: [0.0, 0.0, 1.0, 1.0],
      code_bg: pick(&["background-code"], color_to_hsla(base.bg_code, None)),
      border: color_to_hsla(base.border, None),
      quote: pick(&["border-strong", "border-normal"], [muted[0], muted[1], muted[2], 0.5]),
      spoiler_hidden: pick(&["spoiler-hidden-background"], color_to_hsla(base.bg_code, None)),
      spoiler_hidden_hover: pick(
         &["spoiler-hidden-background-hover", "background-mod-strong"],
         color_to_hsla(base.bg_code, Some(0.85)),
      ),
      spoiler_revealed: pick(
         &["spoiler-revealed-background"],
         color_to_hsla(base.bg_code, Some(0.6)),
      ),
   };
   *cached = Some((Instant::now(), palette));
   palette
}

#[test]
fn spoiler_reveals_follow_the_same_text_and_position_across_redraws() {
   let key = |text: &str, message, line, span| {
      prepare(text, message)
         .unwrap()
         .spoiler_key(message, line, span)
   };
   let first = key("||one||", 0, 0, 0);
   assert_ne!(first, 0);
   assert_eq!(first, key("||one||", 0, 0, 0));
   assert_ne!(first, key("||two||", 0, 0, 0));
   assert_ne!(first, key("||one||", 42, 0, 0));
   assert_ne!(key("||one||", 42, 0, 0), key("||two||", 42, 0, 0));
   // A line increment used to alias an ID increment of 2^15.
   let lines = "||one||\n||two||";
   assert_ne!(key(lines, 42, 1, 0), key(lines, 42 + (1 << 15), 0, 0));
}

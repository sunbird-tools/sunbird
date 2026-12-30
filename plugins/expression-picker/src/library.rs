//! What there is to pick: the standard emoji, the servers' emojis and stickers
//! out of the client's cache, and the account's favorites and habits.

use std::collections::HashMap;

use crate::sunbird::plugin::{
   discord::{
      get,
      signed_in,
   },
   host::current_user,
   json::Value,
   stores::{
      Cell,
      sql,
   },
   ui::hooked_picks,
};

/// One picture that can be picked.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Pick {
   /// A standard emoji, by its place in [`Library::standard`].
   Standard(usize),
   Emoji(usize),
   Sticker(usize),
   Gif(Gif),
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Gif {
   /// What a message sends to show it.
   pub url:    String,
   /// A picture the panel can draw.
   pub src:    String,
   pub title:  String,
   pub width:  u32,
   pub height: u32,
}

pub struct Standard {
   /// The name of Discord's own picture of it.
   pub art:   &'static str,
   pub text:  &'static str,
   /// Its names, the one Discord shows first.
   pub names: &'static str,
   pub words: &'static str,
   pub group: u8,
}

pub struct Custom {
   pub id:       u64,
   pub name:     String,
   /// Further words it is found by.
   pub words:    String,
   pub server:   usize,
   pub animated: bool,
   /// Whether it is an animation this plugin draws a frame of (Lottie).
   pub drawn:    bool,
   /// Whether it needs Nitro here.
   pub locked:   bool,
}

/// Where custom ones come from: a server, or a pack of Discord's own stickers.
pub struct Server {
   pub id:     u64,
   pub name:   String,
   pub locked: bool,
   /// Whether it is a pack.
   pub pack:   bool,
}

#[derive(Default)]
pub struct Library {
   pub standard:      Vec<Standard>,
   pub emojis:        Vec<Custom>,
   pub stickers:      Vec<Custom>,
   /// The ones with emojis or stickers, those that need Nitro last, then the
   /// packs.
   pub servers:       Vec<Server>,
   pub used:          Vec<Pick>,
   pub used_stickers: Vec<Pick>,
   pub fav_emojis:    Vec<Pick>,
   pub fav_stickers:  Vec<Pick>,
   pub fav_gifs:      Vec<Gif>,
   /// Whether a plugin sends emojis, and stickers, without Nitro.
   pub open:          (bool, bool),
}

/// The standard emoji, one a line: the name of its picture, itself, its names,
/// other words for it and its group. Names and words are from emojibase (MIT).
const EMOJI: &str = include_str!("emoji.txt");

pub const GROUPS: [(u8, &str); 9] = [
   (0, "Smileys"),
   (1, "People"),
   (3, "Nature"),
   (4, "Food"),
   (5, "Travel"),
   (6, "Activities"),
   (7, "Objects"),
   (8, "Symbols"),
   (9, "Flags"),
];

fn standard() -> Vec<Standard> {
   EMOJI
      .lines()
      .filter_map(|line| {
         let mut parts = line.split('\t');
         Some(Standard {
            art:   parts.next()?,
            text:  parts.next()?,
            names: parts.next()?,
            words: parts.next()?,
            group: parts.next()?.parse().ok()?,
         })
      })
      .collect()
}

fn text(cell: Option<&Cell>) -> Option<String> {
   match cell? {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      Cell::Integer(number) => Some(number.to_string()),
      Cell::Real(_) | Cell::Null => None,
   }
}

fn id(cell: Option<&Cell>) -> Option<u64> {
   text(cell)?.trim_start_matches('0').parse().ok()
}

async fn rows(query: &str, args: Vec<String>) -> Vec<Vec<Cell>> {
   sql(query.to_owned(), args)
      .await
      .map(|found| found.rows)
      .unwrap_or_default()
}

/// All rows of `query`, of which one answer holds at most `PAGE`.
async fn all_rows(query: &str) -> Vec<Vec<Cell>> {
   const PAGE: usize = 10_000;

   let mut all = Vec::new();
   loop {
      let page = rows(
         &format!("{query} LIMIT {PAGE} OFFSET {}", all.len()),
         Vec::new(),
      )
      .await;
      let last = page.len() < PAGE;
      all.extend(page);
      if last {
         return all;
      }
   }
}

async fn blob(query: &str) -> Option<Vec<u8>> {
   match rows(query, Vec::new())
      .await
      .into_iter()
      .next()?
      .into_iter()
      .next()?
   {
      Cell::Blob(bytes) => Some(bytes),
      _ => None,
   }
}

/// Each server's place in the user's own list, out of `PreloadedUserSettings`:
/// `guild_folders` (14) holds `folders` (1), each with its `guild_ids` (1).
fn server_order(proto: &[u8]) -> HashMap<u64, usize> {
   let mut order = HashMap::new();
   let mut add = |id: u64| {
      let next = order.len();
      order.entry(id).or_insert(next);
   };
   for (number, field) in fields(proto) {
      let (14, Field::Bytes(list)) = (number, field) else {
         continue;
      };
      for (number, field) in fields(list) {
         let (1, Field::Bytes(folder)) = (number, field) else {
            continue;
         };
         for (number, field) in fields(folder) {
            match (number, field) {
               (1, Field::Fixed(id)) => add(id),
               (1, Field::Bytes(ids)) => {
                  for id in ids.as_chunks::<8>().0 {
                     add(u64::from_le_bytes(*id));
                  }
               },
               _ => {},
            }
         }
      }
   }
   order
}

const SERVERS: &str =
   "SELECT g.k, json_extract(CAST(g.v AS TEXT), '$.properties.name') FROM guilds g";
const EMOJIS: &str = "SELECT e.k, json_extract(j.value, '$.id'), json_extract(j.value, '$.name'), \
                      json_extract(j.value, '$.animated') FROM guild_emojis e, json_each(CAST(e.v \
                      AS TEXT)) j WHERE COALESCE(json_extract(j.value, '$.available'), 1) = 1";
/// No picture exists of a Lottie sticker (3), only its drawing.
const STICKERS: &str =
   "SELECT s.k, json_extract(j.value, '$.id'), json_extract(j.value, '$.name'), \
    json_extract(j.value, '$.format_type'), COALESCE(json_extract(j.value, '$.tags'), '') || ' ' \
    || COALESCE(json_extract(j.value, '$.description'), '') FROM guild_stickers s, \
    json_each(CAST(s.v AS TEXT)) j WHERE COALESCE(json_extract(j.value, '$.available'), 1) = 1";
/// The account's settings, for its servers' order.
const ORDER: &str = "SELECT v FROM user_settings_proto WHERE k = 'settings.preloaded'";
const NITRO: &str = "SELECT json_extract(CAST(v AS TEXT), '$.premium_type') FROM users WHERE \
                     CAST(k AS INTEGER) = CAST(? AS INTEGER)";
const HABITS: &str = "SELECT v FROM user_settings_proto WHERE k = 'settings.frecency'";

/// Reads everything for a message box in server `here`.
pub async fn read(here: Option<u64>) -> Library {
   let mut library = Library {
      standard: standard(),
      ..Library::default()
   };
   let user = current_user().or_else(|| signed_in().first().copied());
   let nitro = match user {
      Some(user) => {
         rows(NITRO, vec![user.to_string()])
            .await
            .first()
            .is_some_and(|row| matches!(row.first(), Some(Cell::Integer(kind)) if *kind > 0))
      },
      None => false,
   };
   let mut servers = rows(SERVERS, Vec::new())
      .await
      .iter()
      .filter_map(|row| {
         let id = id(row.first())?;
         Some(Server {
            id,
            name: text(row.get(1))?,
            locked: !nitro && here != Some(id),
            pack: false,
         })
      })
      .collect::<Vec<_>>();
   let emojis = all_rows(EMOJIS).await;
   let stickers = all_rows(STICKERS).await;
   let order = blob(ORDER)
      .await
      .map(|proto| server_order(&proto))
      .unwrap_or_default();
   let filled = emojis
      .iter()
      .chain(&stickers)
      .filter_map(|row| id(row.first()))
      .collect::<std::collections::HashSet<_>>();
   servers.retain(|server| filled.contains(&server.id));
   let open = hooked_picks();
   servers.sort_by_key(|server| {
      (
         server.locked && !(open.emojis || open.stickers),
         here != Some(server.id),
         order.get(&server.id).copied().unwrap_or(usize::MAX),
         server.name.to_lowercase(),
      )
   });
   let place = servers
      .iter()
      .enumerate()
      .map(|(at, server)| (server.id, at))
      .collect::<HashMap<_, _>>();
   let custom = |row: &Vec<Cell>, sticker: bool| {
      let server = *place.get(&id(row.first())?)?;
      // An emoji's is whether it moves, a sticker's its format.
      let kind = match row.get(3) {
         Some(Cell::Integer(kind)) => *kind,
         _ => 0,
      };
      let animated = kind == if sticker { 4 } else { 1 };
      Some(Custom {
         id: id(row.get(1))?,
         name: text(row.get(2))?,
         words: text(row.get(4)).unwrap_or_default().to_lowercase(),
         server,
         animated,
         drawn: sticker && kind == 3,
         locked: servers[server].locked || (animated && !sticker && !nitro),
      })
   };
   library.emojis = emojis.iter().filter_map(|row| custom(row, false)).collect();
   library.stickers = stickers
      .iter()
      .filter_map(|row| custom(row, true))
      .collect();
   library.emojis.sort_by_key(|emoji| emoji.server);
   library.stickers.sort_by_key(|sticker| sticker.server);
   library.servers = servers;
   if let Some(proto) = blob(HABITS).await {
      library.learn(&proto);
   }
   library.open = (open.emojis, open.stickers);
   library
}

impl Library {
   /// The account's favorites and most used emojis, out of Discord's
   /// `FrecencyUserSettings`.
   fn learn(&mut self, proto: &[u8]) {
      let mut names = HashMap::new();
      for (at, emoji) in self.standard.iter().enumerate() {
         for name in emoji.names.split(' ') {
            names.entry(name.to_owned()).or_insert(Pick::Standard(at));
         }
      }
      for (at, emoji) in self.emojis.iter().enumerate() {
         names.insert(emoji.id.to_string(), Pick::Emoji(at));
      }
      let stickers = self
         .stickers
         .iter()
         .enumerate()
         .map(|(at, sticker)| (sticker.id, Pick::Sticker(at)))
         .collect::<HashMap<_, _>>();
      let named = |bytes: &[u8]| {
         std::str::from_utf8(bytes)
            .ok()
            .and_then(|name| names.get(name))
      };
      let mut used = Vec::new();
      let mut used_stickers = Vec::new();
      let mut gifs = Vec::new();
      for (number, field) in fields(proto) {
         let Field::Bytes(section) = field else {
            continue;
         };
         for (key, entry) in fields(section) {
            match (number, key, entry) {
               (2, 1, Field::Bytes(entry)) => gifs.extend(favorite_gif(entry)),
               (3, 1, Field::Fixed(id)) => self.fav_stickers.extend(stickers.get(&id).cloned()),
               (3, 1, Field::Bytes(ids)) => {
                  self.fav_stickers.extend(
                     ids.as_chunks::<8>()
                        .0
                        .iter()
                        .filter_map(|id| stickers.get(&u64::from_le_bytes(*id)).cloned()),
                  );
               },
               (4, 1, Field::Bytes(entry)) => {
                  let (mut pick, mut score) = (None, (0, 0));
                  for (part, value) in fields(entry) {
                     match (part, value) {
                        (1, Field::Fixed(id)) => pick = stickers.get(&id).cloned(),
                        (2, Field::Bytes(item)) => score = weight(item),
                        _ => {},
                     }
                  }
                  used_stickers.extend(pick.map(|pick| (score, pick)));
               },
               (5, 1, Field::Bytes(name)) => self.fav_emojis.extend(named(name).cloned()),
               (6, 1, Field::Bytes(entry)) => {
                  let (mut pick, mut score) = (None, (0, 0));
                  for (part, value) in fields(entry) {
                     match (part, value) {
                        (1, Field::Bytes(name)) => pick = named(name).cloned(),
                        (2, Field::Bytes(item)) => score = weight(item),
                        _ => {},
                     }
                  }
                  used.extend(pick.map(|pick| (score, pick)));
               },
               _ => {},
            }
         }
      }
      used.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
      self.used = used.into_iter().map(|(_, pick)| pick).collect();
      used_stickers.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
      self.used_stickers = used_stickers.into_iter().map(|(_, pick)| pick).collect();
      gifs.sort_by_key(|(order, _)| std::cmp::Reverse(*order));
      self.fav_gifs = gifs.into_iter().map(|(_, gif)| gif).collect();
   }

   /// Whether `pick` needs Nitro and no plugin sends it without.
   pub fn locked(&self, pick: &Pick) -> bool {
      let open = if matches!(pick, Pick::Sticker(_)) {
         self.open.1
      } else {
         self.open.0
      };
      !open && self.custom(pick).is_some_and(|custom| custom.locked)
   }

   /// Whether nothing of `server` can be sent.
   pub fn shut(&self, server: &Server) -> bool {
      server.locked && !self.open.0 && !self.open.1
   }

   /// Adds Discord's own sticker packs, after the servers.
   pub fn add_packs(&mut self, packs: &[Pack]) {
      if self.servers.iter().any(|server| server.pack) {
         return;
      }
      for pack in packs {
         let server = self.servers.len();
         self.servers.push(Server {
            id:     pack.id,
            name:   pack.name.clone(),
            locked: false,
            pack:   true,
         });
         self
            .stickers
            .extend(pack.stickers.iter().map(|(id, name, words, drawn)| {
               Custom {
                  id: *id,
                  name: name.clone(),
                  words: words.clone(),
                  server,
                  animated: false,
                  drawn: *drawn,
                  locked: false,
               }
            }));
      }
   }

   pub fn custom(&self, pick: &Pick) -> Option<&Custom> {
      match pick {
         Pick::Emoji(at) => self.emojis.get(*at),
         Pick::Sticker(at) => self.stickers.get(*at),
         Pick::Standard(_) | Pick::Gif(_) => None,
      }
   }
}

/// A pack of Discord's own stickers: each one's id, name and words, and
/// whether it is a drawing.
pub struct Pack {
   pub id:       u64,
   pub name:     String,
   pub stickers: Vec<(u64, String, String, bool)>,
}

/// Discord's own packs, which anyone can send from.
pub async fn packs() -> Result<Vec<Pack>, String> {
   let response = get("/sticker-packs?locale=en-US".to_owned())
      .await
      .map_err(|err| format!("{err:?}"))?;
   if response.status != 200 {
      return Err(format!("status {}", response.status));
   }
   let packs = Value::parse(&response.body)
      .and_then(|all| all.get("sticker_packs"))
      .ok_or("no packs")?;
   Ok(packs
      .items()
      .iter()
      .filter_map(|pack| {
         let stickers = pack
            .get("stickers")?
            .items()
            .iter()
            .filter_map(|sticker| {
               let text = |key: &str| sticker.get(key).and_then(|value| value.text());
               let words = format!(
                  "{} {}",
                  text("tags").unwrap_or_default(),
                  text("description").unwrap_or_default()
               );
               let kind = sticker.get("format_type").and_then(|kind| kind.unsigned());
               Some((
                  sticker.get("id")?.unsigned()?,
                  text("name")?,
                  words.to_lowercase(),
                  kind == Some(3),
               ))
            })
            .collect::<Vec<_>>();
         (!stickers.is_empty()).then_some(Pack {
            id: pack.get("id")?.unsigned()?,
            name: pack.get("name")?.text()?,
            stickers,
         })
      })
      .collect())
}

/// How much an emoji is used: Discord's own score, then the count of uses.
fn weight(item: &[u8]) -> (u32, u64) {
   let (mut score, mut uses) = (0, 0);
   for (number, field) in fields(item) {
      match (number, field) {
         (1, Field::Varint(count)) => uses = count,
         (3, Field::Varint(value)) => score = value,
         _ => {},
      }
   }
   // A negative score comes sign-extended.
   (i32::try_from(score).map_or(0, i32::unsigned_abs), uses)
}

fn favorite_gif(entry: &[u8]) -> Option<(u64, Gif)> {
   let mut gif = Gif::default();
   let mut order = 0;
   for (number, field) in fields(entry) {
      match (number, field) {
         (1, Field::Bytes(url)) => gif.url = String::from_utf8(url.to_vec()).ok()?,
         (2, Field::Bytes(details)) => {
            for (number, field) in fields(details) {
               match (number, field) {
                  (2, Field::Bytes(src)) => gif.src = String::from_utf8(src.to_vec()).ok()?,
                  (3, Field::Varint(width)) => gif.width = u32::try_from(width).ok()?,
                  (4, Field::Varint(height)) => gif.height = u32::try_from(height).ok()?,
                  (5, Field::Varint(at)) => order = at,
                  _ => {},
               }
            }
         },
         _ => {},
      }
   }
   gif.src = still(&gif.src);
   (!gif.url.is_empty()).then_some((order, gif))
}

/// A picture for what Discord keeps as a video, by the names Tenor gives both.
pub fn still(src: &str) -> String {
   let src = src
      .strip_prefix("//")
      .map_or_else(|| src.to_owned(), |rest| format!("https://{rest}"));
   if src.contains("tenor.co") && src.ends_with(".mp4") {
      for video in ["AAAPo/", "AAAP1/", "AAAP2/", "AAAPw/", "AAAP3/", "AAAPs/"] {
         if src.contains(video) {
            return src.replace(video, "AAAAM/").replace(".mp4", ".gif");
         }
      }
   }
   src
}

enum Field<'a> {
   Varint(u64),
   Bytes(&'a [u8]),
   Fixed(u64),
}

/// Each field of `proto` in order, stopping at the first that does not decode.
fn fields(mut proto: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
   std::iter::from_fn(move || {
      let key = varint(&mut proto)?;
      let field = match key & 7 {
         0 => Field::Varint(varint(&mut proto)?),
         1 => {
            let (bytes, rest) = proto.split_first_chunk::<8>()?;
            proto = rest;
            Field::Fixed(u64::from_le_bytes(*bytes))
         },
         5 => {
            let (bytes, rest) = proto.split_first_chunk::<4>()?;
            proto = rest;
            Field::Fixed(u64::from(u32::from_le_bytes(*bytes)))
         },
         2 => {
            let len = usize::try_from(varint(&mut proto)?).ok()?;
            let (bytes, rest) = proto.split_at_checked(len)?;
            proto = rest;
            Field::Bytes(bytes)
         },
         _ => return None,
      };
      Some((key >> 3, field))
   })
}

fn varint(proto: &mut &[u8]) -> Option<u64> {
   let mut value = 0u64;
   for shift in (0..64).step_by(7) {
      let (&byte, rest) = proto.split_first()?;
      *proto = rest;
      value |= u64::from(byte & 0x7F) << shift;
      if byte < 0x80 {
         return Some(value);
      }
   }
   None
}

/// Whether every word of `query` starts one of `names`' or `words`' words.
pub fn matches(query: &[String], names: &str, words: &str) -> bool {
   let split = |c: char| !c.is_alphanumeric();
   query.iter().all(|wanted| {
      names
         .split(split)
         .chain(words.split(split))
         .any(|word| word.starts_with(wanted.as_str()))
   })
}

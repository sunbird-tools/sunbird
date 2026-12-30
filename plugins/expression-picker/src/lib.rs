//! One button in the message box for emoji, stickers and GIFs, and one panel
//! that searches all three.

mod art;
mod gifs;
mod icons;
mod library;
mod lottie;

use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler::Event;
use library::{
   Custom,
   GROUPS,
   Gif,
   Library,
   Pack,
   Pick,
};
use sunbird::plugin::{
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   host::{
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   tweaks::{
      Held,
      hide,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Align,
      Button,
      ButtonStyle,
      Component,
      Gallery,
      Image,
      Input,
      InputStyle,
      Mounted,
      Node,
      Popover,
      Shortcut,
      Space,
      Stack,
      Text,
      TextStyle,
      Tile,
      add_shortcut,
      insert_composer,
      keys_held,
      mount,
      open_popover,
      toast,
   },
};
use sunbird_sdk::Slot;

// What a press or a change came from. Results follow from `RESULT` on.
const OPEN: u32 = 1;
const ROOT: u32 = 2;
const SEARCH: u32 = 3;
const NEXT_TAB: u32 = 4;
const TAB_BEFORE: u32 = 5;
const TAKE_FIRST: u32 = 6;
const TAB: u32 = 10;
const PROVIDER: u32 = 20;
const FROM: u32 = 100;
const RESULT: u32 = 100_000;
/// Results of one drawing, so a press on an older one is told apart.
const SPAN: u32 = 100_000;
const DRAWINGS: u32 = 1000;

const WIDTH: u32 = 560;
const HEIGHT: u32 = 600;
const RAIL: u32 = 56;
/// What the header leaves for the galleries.
const BODY: u32 = 492;
const MAIN: u32 = WIDTH - 2 - RAIL;
const PAD: u32 = 10;
const INNER: u32 = MAIN - 2 * PAD;
/// How many picks are remembered.
const HISTORY: usize = 16;
const RECENT: &str = "recent";
const QUIET_MS: u32 = 250;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
   All,
   Emoji,
   Stickers,
   Gifs,
}

impl Tab {
   const EACH: [Self; 4] = [Self::All, Self::Emoji, Self::Stickers, Self::Gifs];

   const fn name(self) -> &'static str {
      match self {
         Self::All => "All",
         Self::Emoji => "Emoji",
         Self::Stickers => "Stickers",
         Self::Gifs => "GIFs",
      }
   }

   const fn icon(self) -> &'static str {
      match self {
         Self::All => icons::ALL,
         Self::Emoji => icons::EMOJI,
         Self::Stickers => icons::STICKER,
         Self::Gifs => icons::GIF,
      }
   }
}

/// Where the panel picks from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
   Everywhere,
   Favorites,
   Server(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Provider {
   #[choice(value = "tenor", label = "Tenor")]
   Tenor,
   #[choice(value = "giphy", label = "Giphy")]
   Giphy,
   #[choice(value = "klipy", label = "Klipy (Discord's own)")]
   Klipy,
}

impl Provider {
   const EACH: [Self; 3] = [Self::Tenor, Self::Giphy, Self::Klipy];

   const fn name(self) -> &'static str {
      match self {
         Self::Tenor => "Tenor",
         Self::Giphy => "Giphy",
         Self::Klipy => "Klipy",
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "provider",
      title = "GIF source",
      description = "Where GIFs come from until you pick another in the panel",
      default = Provider::Tenor
   )]
   provider: Provider,
   #[setting(
      key = "hideButtons",
      title = "Hide Discord's own buttons",
      description = "Take the GIF, sticker and emoji buttons out of the message box",
      default = true
   )]
   hide:     bool,
}

/// The open panel.
struct Panel {
   library:  Library,
   tab:      Tab,
   from:     Origin,
   query:    String,
   gifs:     Vec<Gif>,
   /// What `gifs` are of, or None while they are fetched.
   gifs_of:  Option<(Provider, String)>,
   problem:  bool,
   shown:    Vec<Pick>,
   blank:    Blank,
   tabs:     Vec<Node>,
   rail:     Rail,
   body:     Node,
   main:     Option<Node>,
   _keep:    Vec<Node>,
   _mounted: Mounted,
}

thread_local! {
   static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static HIDDEN: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
   static KEYS: RefCell<Vec<Mounted>> = const { RefCell::new(Vec::new()) };
   static SOURCE: Cell<Provider> = const { Cell::new(Provider::Tenor) };
   /// The channel whose message box the panel was opened from.
   static TARGET: Cell<Option<u64>> = const { Cell::new(None) };
   static DRAWING: Cell<u32> = const { Cell::new(0) };
   static TYPED: Cell<u32> = const { Cell::new(0) };
   /// Discord's own sticker packs, once they were fetched.
   static PACKS: RefCell<Vec<Pack>> = const { RefCell::new(Vec::new()) };
}

fn svg(picture: &str) -> Icon {
   Icon::Svg(picture.to_owned())
}

fn node(tag: u32, component: &Component) -> Option<Node> {
   Node::create(tag, component)
      .inspect_err(|err| write(Level::Warn, &format!("a node: {}", err.name())))
      .ok()
}

fn stack(gap: Space, align: Align) -> Stack {
   Stack {
      gap,
      align,
      wrap: false,
   }
}

fn row(gap: Space) -> Option<Node> {
   node(0, &Component::Row(stack(gap, Align::Center)))
}

fn column(gap: Space) -> Option<Node> {
   node(0, &Component::Column(stack(gap, Align::Stretch)))
}

fn words(value: &str, style: TextStyle) -> Option<Node> {
   node(
      0,
      &Component::Text(Text {
         value: value.to_owned(),
         style,
         color: None,
      }),
   )
}

fn picture(url: String, width: u32, height: u32) -> Option<Node> {
   node(0, &Component::Image(Image { url, width, height }))
}

fn plain(label: &str, width: u32, height: u32, active: bool) -> Tile {
   Tile {
      label: label.to_owned(),
      width,
      height,
      active,
      faded: false,
      corner: None,
   }
}

fn tile(tag: u32, tile: &Tile, children: &[Option<Node>]) -> Option<Node> {
   let made = Node::create_tile(tag, tile)
      .inspect_err(|err| write(Level::Warn, &format!("a tile: {}", err.name())))
      .ok()?;
   for child in children.iter().flatten() {
      made.insert(child, None);
   }
   Some(made)
}

fn button() -> Component {
   Component::Button(Button {
      label:    "Emoji, stickers and GIFs".to_owned(),
      icon:     Some(svg(icons::FACE)),
      style:    ButtonStyle::Icon,
      active:   false,
      disabled: false,
   })
}

/// Hides Discord's three buttons, and puts this one where the last of them was.
fn hide_buttons(on: bool) {
   const BUTTONS: [&str; 3] = [
      "#composer-scroller #gif-favorited-tip",
      "#composer-scroller #sticker",
      "#composer-scroller #emoji-tooltip #emoji",
   ];
   let held = if on {
      BUTTONS
         .into_iter()
         .filter_map(|one| hide(one).ok())
         .collect()
   } else {
      Vec::new()
   };
   HIDDEN.set(held);
   BUTTON.with_borrow(|button| {
      if let Some((node, _)) = button {
         let _ = node.set_order(if on { i32::MAX } else { 0 });
      }
   });
}

/// The keys the open panel takes: Tab and Shift+Tab go through the tabs, and
/// Enter uses the first result.
fn keys() -> Vec<Mounted> {
   [
      ("tab", false, NEXT_TAB),
      ("tab", true, TAB_BEFORE),
      ("enter", false, TAKE_FIRST),
   ]
   .into_iter()
   .filter_map(|(key, shift, tag)| {
      let key = Shortcut {
         key: key.to_owned(),
         ctrl: false,
         shift,
         alt: false,
      };
      add_shortcut(tag, &key).ok()
   })
   .collect()
}

/// Shows the tab `step` after the one shown, going around.
fn step_tab(step: usize) {
   change(|panel| {
      if let Some(at) = Tab::EACH.iter().position(|&tab| tab == panel.tab) {
         panel.tab = Tab::EACH[(at + step) % Tab::EACH.len()];
      }
   });
}

/// Whether the panel marks its first result, as it does while searching.
fn marks_first() -> bool {
   PANEL.with_borrow(|panel| {
      panel
         .as_ref()
         .is_some_and(|panel| !panel.query.trim().is_empty())
   })
}

/// The largest size of `width` by `height` that fits `most_wide` by
/// `most_tall`.
fn fit(width: u32, height: u32, most_wide: u32, most_tall: u32) -> (u32, u32) {
   if width == 0 || height == 0 {
      return (most_wide, most_tall);
   }
   let tall = (most_wide * height / width).max(1);
   if tall <= most_tall {
      (most_wide, tall)
   } else {
      ((most_tall * width / height).max(1), most_tall)
   }
}

fn emoji_url(emoji: &Custom, size: u32) -> String {
   let moving = if emoji.animated { "&animated=true" } else { "" };
   format!(
      "https://cdn.discordapp.com/emojis/{}.webp?size={size}{moving}",
      emoji.id
   )
}

fn sticker_url(sticker: &Custom) -> String {
   // A GIF sticker has no still picture under .png.
   let kind = if sticker.animated { "gif" } else { "png" };
   format!(
      "https://media.discordapp.net/stickers/{}.{kind}?size=160",
      sticker.id
   )
}

/// `sticker_url`, still and small, as a moving one is a megabyte.
/// None while an animation is still to be drawn.
fn sticker_picture(sticker: &Custom) -> Option<String> {
   if sticker.drawn {
      art::of(sticker.id)
   } else if sticker.animated {
      Some(sticker_url(sticker))
   } else {
      Some(format!("{}&passthrough=false", sticker_url(sticker)))
   }
}

/// How large a sticker is drawn in its tile.
const STICKER: u32 = 100;

/// The tiles still without their sticker's picture, with its id and size.
type Blank = Vec<(u64, Node, u32)>;

/// The results of one drawing as they are laid out.
struct Results<'a> {
   library: &'a Library,
   gallery: Node,
   shown:   Vec<Pick>,
   blank:   Blank,
   drawing: u32,
   /// Whether Enter takes the first one.
   search:  bool,
}

impl Results<'_> {
   fn title(&self, icon: &str, name: &str, trailing: Vec<Option<Node>>) {
      let Some(line) = row(Space::Sm) else {
         return;
      };
      let icon = node(0, &Component::Icon(svg(icon)));
      let name = words(name, TextStyle::Heading);
      for part in [icon, name].into_iter().chain(trailing).flatten() {
         line.insert(&part, None);
      }
      self.gallery.insert(&line, None);
   }

   fn note(&self, text: &str) {
      if let Some(line) = words(text, TextStyle::Muted) {
         self.gallery.insert(&line, None);
      }
   }

   /// Puts `pick` in, `size` the tile and `inside` the picture in it.
   fn put(&mut self, pick: Pick, size: (u32, u32), inside: u32) {
      let library = self.library;
      let (label, url, picture_size) = match &pick {
         Pick::Standard(at) => {
            let emoji = &library.standard[*at];
            let name = emoji.names.split(' ').next().unwrap_or_default();
            (
               format!(":{name}:"),
               Some(format!("emoji/{}.svg", emoji.art)),
               (inside, inside),
            )
         },
         Pick::Emoji(at) => {
            let emoji = &library.emojis[*at];
            (
               format!(
                  ":{}: from {}",
                  emoji.name, library.servers[emoji.server].name
               ),
               Some(emoji_url(emoji, if inside > 48 { 96 } else { 64 })),
               (inside, inside),
            )
         },
         Pick::Sticker(at) => {
            let sticker = &library.stickers[*at];
            (
               format!(
                  "{} from {}",
                  sticker.name, library.servers[sticker.server].name
               ),
               sticker_picture(sticker),
               (inside, inside),
            )
         },
         Pick::Gif(gif) => {
            (
               gif.title.clone(),
               Some(gif.src.clone()),
               (size.0 - 6, size.1 - 6),
            )
         },
      };
      let first = self.shown.is_empty();
      let look = Tile {
         label,
         width: size.0,
         height: size.1,
         active: self.search && first,
         faded: library.locked(&pick),
         corner: None,
      };
      let Ok(at) = u32::try_from(self.shown.len()) else {
         return;
      };
      if at >= SPAN {
         return;
      }
      let tag = RESULT + self.drawing * SPAN + at;
      let wanted = url.is_none();
      let inside = url.and_then(|url| picture(url, picture_size.0, picture_size.1));
      if let Some(made) = tile(tag, &look, &[inside]) {
         self.gallery.insert(&made, None);
         if wanted && let Pick::Sticker(at) = &pick {
            self
               .blank
               .push((library.stickers[*at].id, made, picture_size.0));
         }
         self.shown.push(pick);
      }
   }

   fn emojis(&mut self, picks: impl IntoIterator<Item = Pick>) {
      for pick in picks {
         self.put(pick, (46, 44), 34);
      }
   }

   fn stickers(&mut self, picks: impl IntoIterator<Item = Pick>) {
      for pick in picks {
         self.put(pick, (118, 112), STICKER);
      }
   }

   fn gifs(&mut self, gifs: impl IntoIterator<Item = Gif>) {
      for gif in gifs {
         let wide = (INNER - 2) / 2;
         let size = (wide, fit(gif.width, gif.height, wide - 6, 260).1 + 6);
         self.put(Pick::Gif(gif), size, 0);
      }
   }
}

/// The picks of one kind the panel shows, the servers' own first.
fn pool(panel: &Panel, tab: Tab, query: &[String]) -> Vec<Pick> {
   let library = &panel.library;
   let customs = match tab {
      Tab::Emoji => &library.emojis,
      Tab::Stickers => &library.stickers,
      Tab::All | Tab::Gifs => return Vec::new(),
   };
   let wrap = if tab == Tab::Emoji {
      Pick::Emoji
   } else {
      Pick::Sticker
   };
   let fits = |pick: &Pick| {
      query.is_empty()
         || match pick {
            Pick::Standard(at) => {
               let emoji = &library.standard[*at];
               library::matches(query, emoji.names, emoji.words)
            },
            pick => {
               library.custom(pick).is_some_and(|custom| {
                  library::matches(query, &spaced(&custom.name), &custom.words)
               })
            },
         }
   };
   let favorites = match panel.from {
      Origin::Favorites if tab == Tab::Emoji => Some(&library.fav_emojis),
      Origin::Favorites => Some(&library.fav_stickers),
      _ => None,
   };
   if let Some(favorites) = favorites {
      return favorites
         .iter()
         .filter(|pick| fits(pick))
         .cloned()
         .collect();
   }
   let mut picks = customs
      .iter()
      .enumerate()
      .filter(|&(custom_at, custom)| {
         match panel.from {
            Origin::Server(at) => custom.server == at,
            // Without a search, what needs Nitro is only shown in its server.
            _ => !library.locked(&wrap(custom_at)) || !query.is_empty(),
         }
      })
      .map(|(at, _)| wrap(at))
      .filter(|pick| fits(pick))
      .collect::<Vec<_>>();
   picks.sort_by_key(|pick| library.locked(pick));
   if tab == Tab::Emoji && panel.from == Origin::Everywhere {
      let standard = (0..library.standard.len())
         .map(Pick::Standard)
         .filter(|pick| fits(pick));
      // An emoji whose first name is what was typed comes before the servers'.
      let exact = query.join("_");
      let (mut best, rest): (Vec<_>, Vec<_>) = standard.partition(|pick| {
         !query.is_empty()
            && matches!(pick, Pick::Standard(at) if library.standard[*at].names.split(' ').any(|name| name == exact))
      });
      best.append(&mut picks);
      best.extend(rest);
      picks = best;
   }
   picks
}

/// `name` with a space where a word starts, as in `catLaugh` or `cat2`.
fn spaced(name: &str) -> String {
   let mut out = String::with_capacity(name.len() + 4);
   let mut before = ' ';
   for c in name.chars() {
      if c.is_uppercase() && before.is_lowercase() {
         out.push(' ');
      }
      out.extend(c.to_lowercase());
      before = c;
   }
   out
}

fn split(query: &str) -> Vec<String> {
   query
      .to_lowercase()
      .split(|c: char| !c.is_alphanumeric())
      .filter(|word| !word.is_empty())
      .map(str::to_owned)
      .collect()
}

fn sources() -> Vec<Option<Node>> {
   Provider::EACH
      .into_iter()
      .zip(PROVIDER..)
      .map(|(provider, tag)| {
         let look = plain("", 58, 26, provider == SOURCE.get());
         tile(tag, &look, &[words(provider.name(), TextStyle::Body)])
      })
      .collect()
}

fn see_all(tab: usize) -> Option<Node> {
   let tag = TAB + u32::try_from(tab).ok()?;
   tile(tag, &plain("", 64, 26, false), &[words(
      "See all",
      TextStyle::Muted,
   )])
}

/// Draws the results, the tabs and the rail as the panel now is.
fn draw() {
   PANEL.with_borrow_mut(|panel| {
      let Some(panel) = panel else {
         return;
      };
      for (tab, made) in Tab::EACH.into_iter().zip(&panel.tabs) {
         let _ = made.update_tile(&plain("", 130, 34, tab == panel.tab));
      }
      for (from, made) in &panel.rail.tiles {
         let _ = made.update_tile(&rail_tile(&panel.library, *from, *from == panel.from));
      }
      let gallery = Gallery {
         width:  MAIN,
         height: BODY,
         gap:    2,
         pad:    PAD,
         bar:    true,
      };
      let Ok(gallery) = Node::create_gallery(0, gallery) else {
         return;
      };
      let drawing = (DRAWING.get() + 1) % DRAWINGS;
      DRAWING.set(drawing);
      let query = split(&panel.query);
      let mut results = Results {
         library: &panel.library,
         gallery,
         shown: Vec::new(),
         blank: Vec::new(),
         drawing,
         search: !panel.query.trim().is_empty(),
      };
      fill(panel, &query, &mut results);
      let Results {
         gallery,
         shown,
         blank,
         ..
      } = results;
      if let Some(old) = panel.main.take() {
         panel.body.remove(&old);
      }
      panel.body.insert(&gallery, None);
      panel.main = Some(gallery);
      panel.shown = shown;
      panel.blank = blank;
   });
}

fn fill(panel: &Panel, query: &[String], results: &mut Results<'_>) {
   let library = &panel.library;
   let brief = panel.tab == Tab::All && panel.from == Origin::Everywhere && !results.search;
   if brief {
      let recent = history(library);
      if !recent.is_empty() {
         results.title(icons::RECENT, "Recent", Vec::new());
         let mut room = INNER;
         for pick in recent {
            let size = match &pick {
               Pick::Gif(gif) => (fit(gif.width, gif.height, 110, 58).0.max(48), 58),
               Pick::Sticker(_) => (62, 58),
               _ => (50, 58),
            };
            let Some(left) = room.checked_sub(size.0 + 2) else {
               break;
            };
            room = left;
            let inside = if matches!(pick, Pick::Sticker(_)) {
               54
            } else {
               38
            };
            results.put(pick, size, inside);
         }
      }
   }
   for (at, tab) in Tab::EACH.into_iter().enumerate().skip(1) {
      if panel.tab != Tab::All && panel.tab != tab {
         continue;
      }
      if tab == Tab::Gifs {
         gifs_of(panel, results);
         continue;
      }
      let picks = pool(panel, tab, query);
      if picks.is_empty() {
         continue;
      }
      if brief {
         results.title(tab.icon(), tab.name(), vec![
            column(Space::None),
            see_all(at),
         ]);
         if tab == Tab::Emoji {
            let used = library
               .used
               .iter()
               .chain(&picks)
               .fold(Vec::new(), |mut some, pick| {
                  if some.len() < 20 && !some.contains(pick) {
                     some.push(pick.clone());
                  }
                  some
               });
            results.emojis(used);
         } else {
            let used = library.used_stickers.iter().chain(&picks);
            results.stickers(used.fold(Vec::new(), |mut some, pick| {
               if some.len() < 4 && !some.contains(pick) {
                  some.push(pick.clone());
               }
               some
            }));
         }
      } else if panel.tab == tab && panel.from == Origin::Everywhere && !results.search {
         by_origin(library, tab, picks, results);
      } else {
         results.title(tab.icon(), tab.name(), Vec::new());
         let most = if panel.tab == Tab::All {
            60
         } else {
            usize::MAX
         };
         if tab == Tab::Emoji {
            results.emojis(picks.into_iter().take(most));
         } else {
            results.stickers(picks.into_iter().take(most.min(80)));
         }
      }
   }
   if results.shown.is_empty() && panel.gifs_of.is_some() {
      results.note(match panel.from {
         _ if results.search => "Nothing like this. Try a feeling, like happy or tired",
         Origin::Favorites => "No favorites yet",
         Origin::Server(_) => "This server has none of these",
         Origin::Everywhere => "Nothing here yet",
      });
   }
}

/// All of one kind, a title over each server and each group of standard emoji.
fn by_origin(library: &Library, tab: Tab, picks: Vec<Pick>, results: &mut Results<'_>) {
   if tab == Tab::Emoji && !library.used.is_empty() {
      results.title(icons::RECENT, "Frequently used", Vec::new());
      results.emojis(library.used.iter().take(20).cloned());
   }
   if tab == Tab::Stickers && !library.used_stickers.is_empty() {
      results.title(icons::RECENT, "Frequently used", Vec::new());
      results.stickers(library.used_stickers.iter().take(8).cloned());
   }
   let mut under = None;
   for pick in picks {
      let origin = match &pick {
         Pick::Standard(at) => {
            let group = library.standard[*at].group;
            GROUPS
               .iter()
               .find(|(at, _)| *at == group)
               .map(|(_, name)| *name)
         },
         pick => {
            library
               .custom(pick)
               .map(|custom| library.servers[custom.server].name.as_str())
         },
      };
      if origin != under {
         results.title(tab.icon(), origin.unwrap_or_default(), Vec::new());
         under = origin;
      }
      if tab == Tab::Emoji {
         results.emojis([pick]);
      } else {
         results.stickers([pick]);
      }
   }
}

fn gifs_of(panel: &Panel, results: &mut Results<'_>) {
   match panel.from {
      Origin::Server(_) => {},
      Origin::Favorites => {
         let gifs = &panel.library.fav_gifs;
         if !gifs.is_empty() && !results.search {
            results.title(icons::GIF, "GIFs", Vec::new());
            results.gifs(gifs.iter().cloned());
         }
      },
      Origin::Everywhere => {
         results.title(icons::GIF, "GIFs", sources());
         let current = (SOURCE.get(), panel.query.trim().to_owned());
         if panel.gifs_of.as_ref() == Some(&current) {
            if panel.problem {
               results.note("The GIF source did not answer");
            }
            results.gifs(panel.gifs.iter().cloned());
         } else {
            results.note("Looking for GIFs");
         }
      },
   }
}

fn rail_tile(library: &Library, from: Origin, active: bool) -> Tile {
   let (label, locked) = match from {
      Origin::Everywhere => ("Everything, recent first", false),
      Origin::Favorites => ("Favorites", false),
      Origin::Server(at) => {
         let server = &library.servers[at];
         (server.name.as_str(), library.shut(server))
      },
   };
   Tile {
      label: if locked {
         format!("{label} (needs Nitro)")
      } else {
         label.to_owned()
      },
      width: 42,
      height: 42,
      active,
      faded: locked,
      corner: locked.then(|| svg(icons::LOCK)),
   }
}

/// How large a pack's sticker is drawn in the rail.
const COVER: u32 = 34;

/// Where to pick from, down the left side.
struct Rail {
   gallery: Node,
   tiles:   Vec<(Origin, Node)>,
   /// The packs still without a picture: their sticker, and which tile.
   waiting: Vec<(u64, usize)>,
}

/// The rail's tiles in a gallery of their own.
fn rail(library: &Library) -> Option<Rail> {
   let gallery = Node::create_gallery(0, Gallery {
      width:  RAIL,
      height: BODY,
      gap:    4,
      pad:    7,
      bar:    false,
   })
   .ok()?;
   let places = [Origin::Everywhere, Origin::Favorites]
      .into_iter()
      .chain((0..library.servers.len()).map(Origin::Server));
   let mut tiles = Vec::new();
   let mut waiting = Vec::new();
   for (from, tag) in places.zip(FROM..RESULT) {
      let mut later = None;
      let inside = match from {
         Origin::Everywhere => node(0, &Component::Icon(svg(icons::RECENT))),
         Origin::Favorites => node(0, &Component::Icon(svg(icons::FAV))),
         Origin::Server(at) => {
            let server = &library.servers[at];
            let cover = library.stickers.iter().find(|sticker| sticker.server == at);
            let own = match cover.filter(|_| server.pack) {
               Some(cover) => {
                  let url = sticker_picture(cover);
                  if url.is_none() {
                     later = Some(cover.id);
                  }
                  url.and_then(|url| picture(url, COVER, COVER))
               },
               None => Node::create_server_icon(0, server.id, 30).ok(),
            };
            if own.is_some() || later.is_some() {
               own
            } else {
               let letter = server.name.chars().next().unwrap_or('?').to_string();
               words(&letter, TextStyle::Heading)
            }
         },
      };
      let made = tile(tag, &rail_tile(library, from, false), &[inside])?;
      gallery.insert(&made, None);
      if let Some(id) = later {
         waiting.push((id, tiles.len()));
      }
      tiles.push((from, made));
   }
   Some(Rail {
      gallery,
      tiles,
      waiting,
   })
}

/// Opens the panel over the message box.
async fn open(place: Place) {
   TARGET.set(place.channel);
   let mut library = library::read(place.guild).await;
   PACKS.with_borrow(|packs| library.add_packs(packs));
   if show(library).is_none() {
      toast("This Discord version can't show the panel yet");
      return;
   }
   draw();
   look_for_gifs(false).await;
   look_for_packs().await;
   look_for_art().await;
}

/// Fills the tiles that wait for a drawn sticker, those further up first.
async fn look_for_art() {
   thread_local! {
      static BUSY: Cell<bool> = const { Cell::new(false) };
   }
   if BUSY.replace(true) {
      return;
   }
   loop {
      let ids = PANEL.with_borrow(|panel| {
         let mut ids = Vec::new();
         for id in panel.iter().flat_map(|panel| {
            let shown = panel.blank.iter().map(|(id, ..)| *id);
            shown.chain(panel.rail.waiting.iter().map(|(id, _)| *id))
         }) {
            if art::missing(id) && !ids.contains(&id) && ids.len() < art::BATCH {
               ids.push(id);
            }
         }
         ids
      });
      if ids.is_empty() {
         break;
      }
      art::get(&ids).await;
      PANEL.with_borrow_mut(|panel| {
         let Some(panel) = panel else {
            return;
         };
         panel.blank.retain(|(id, tile, size)| {
            let Some(made) = art::of(*id).and_then(|url| picture(url, *size, *size)) else {
               return true;
            };
            tile.insert(&made, None);
            false
         });
         let Rail { tiles, waiting, .. } = &mut panel.rail;
         waiting.retain(|(id, at)| {
            let made = art::of(*id).and_then(|url| picture(url, COVER, COVER));
            let Some((made, (_, tile))) = made.zip(tiles.get(*at)) else {
               return true;
            };
            tile.insert(&made, None);
            false
         });
      });
   }
   BUSY.set(false);
}

/// Fetches Discord's own stickers the first time and adds them to the panel.
async fn look_for_packs() {
   if PACKS.with_borrow(|packs| !packs.is_empty()) {
      return;
   }
   match library::packs().await {
      Ok(packs) => PACKS.set(packs),
      Err(err) => {
         write(Level::Warn, &format!("Discord's own stickers: {err}"));
         return;
      },
   }
   PANEL.with_borrow_mut(|panel| {
      let Some(panel) = panel else {
         return;
      };
      PACKS.with_borrow(|packs| panel.library.add_packs(packs));
      if let Some(rail) = rail(&panel.library) {
         panel.body.remove(&panel.rail.gallery);
         panel.body.insert(&rail.gallery, panel.main.as_ref());
         panel.rail = rail;
      }
   });
   draw();
}

fn show(library: Library) -> Option<()> {
   let header = column(Space::Sm)?;
   let search = node(
      SEARCH,
      &Component::Input(Input {
         initial:     String::new(),
         placeholder: "Search emoji, stickers and GIFs".to_owned(),
         style:       InputStyle::Search,
         multiline:   false,
      }),
   )?;
   header.insert(&search, None);
   let strip = row(Space::Xs)?;
   let mut tabs = Vec::new();
   for (tab, tag) in Tab::EACH.into_iter().zip(TAB..) {
      let icon = node(0, &Component::Icon(svg(tab.icon())));
      let look = plain("", 130, 34, tab == Tab::All);
      let made = tile(tag, &look, &[icon, words(tab.name(), TextStyle::Body)])?;
      strip.insert(&made, None);
      tabs.push(made);
   }
   header.insert(&strip, None);
   let root = node(ROOT, &Component::Column(stack(Space::None, Align::Stretch)))?;
   let body = node(0, &Component::Row(stack(Space::None, Align::Stretch)))?;
   let rail = rail(&library)?;
   body.insert(&rail.gallery, None);
   root.insert(&body, None);
   #[expect(clippy::cast_precision_loss, reason = "a few hundred pixels")]
   let popover = Popover {
      width:  WIDTH as f32,
      height: HEIGHT as f32,
      pad:    0.0,
      at:     None,
   };
   let mounted = open_popover(popover, &root, Some(&header))
      .inspect_err(|err| write(Level::Warn, &format!("the panel: {}", err.name())))
      .ok()?;
   PANEL.set(Some(Panel {
      library,
      tab: Tab::All,
      from: Origin::Everywhere,
      query: String::new(),
      gifs: Vec::new(),
      gifs_of: None,
      problem: false,
      shown: Vec::new(),
      blank: Vec::new(),
      tabs,
      rail,
      body,
      main: None,
      _keep: vec![header, search, strip, root],
      _mounted: mounted,
   }));
   Some(())
}

/// Fetches the GIFs the panel now asks for, after the typing pauses.
async fn look_for_gifs(typing: bool) {
   let turn = TYPED.get().wrapping_add(1);
   TYPED.set(turn);
   if typing {
      sleep(QUIET_MS).await;
   }
   let wanted = PANEL.with_borrow(|panel| {
      let panel = panel.as_ref()?;
      let wanted = (SOURCE.get(), panel.query.trim().to_owned());
      (panel.gifs_of.as_ref() != Some(&wanted)).then_some(wanted)
   });
   let Some((provider, query)) = wanted.filter(|_| TYPED.get() == turn) else {
      return;
   };
   let found = gifs::find(provider, &query).await;
   if TYPED.get() != turn {
      return;
   }
   PANEL.with_borrow_mut(|panel| {
      if let Some(panel) = panel {
         panel.problem = found.is_err();
         panel.gifs = found.unwrap_or_else(|err| {
            write(Level::Warn, &format!("{}: {err}", provider.name()));
            Vec::new()
         });
         panel.gifs_of = Some((provider, query));
      }
   });
   draw();
}

/// Changes the panel and draws it anew.
fn change(change: impl FnOnce(&mut Panel)) {
   PANEL.with_borrow_mut(|panel| {
      if let Some(panel) = panel {
         change(panel);
      }
   });
   draw();
}

/// How a pick is kept between two uses: `e:` a standard emoji's text, `c:` and
/// `s:` a custom one's id, `g:` a GIF's fields.
fn key(library: &Library, pick: &Pick) -> String {
   match pick {
      Pick::Standard(at) => format!("e:{}", library.standard[*at].text),
      Pick::Emoji(at) => format!("c:{}", library.emojis[*at].id),
      Pick::Sticker(at) => format!("s:{}", library.stickers[*at].id),
      Pick::Gif(gif) => {
         format!(
            "g:{}\t{}\t{}\t{}\t{}",
            gif.url, gif.src, gif.width, gif.height, gif.title
         )
      },
   }
}

fn pick_of(library: &Library, key: &str) -> Option<Pick> {
   let (kind, rest) = key.split_once(':')?;
   let by_id = |all: &[Custom]| {
      let id = rest.parse::<u64>().ok()?;
      all.iter().position(|custom| custom.id == id)
   };
   match kind {
      "e" => {
         library
            .standard
            .iter()
            .position(|emoji| emoji.text == rest)
            .map(Pick::Standard)
      },
      "c" => by_id(&library.emojis).map(Pick::Emoji),
      "s" => by_id(&library.stickers).map(Pick::Sticker),
      "g" => {
         let mut parts = rest.split('\t');
         Some(Pick::Gif(Gif {
            url:    parts.next()?.to_owned(),
            src:    parts.next()?.to_owned(),
            width:  parts.next()?.parse().ok()?,
            height: parts.next()?.parse().ok()?,
            title:  parts.next()?.to_owned(),
         }))
      },
      _ => None,
   }
}

fn kept() -> Vec<String> {
   storage::get(RECENT)
      .and_then(|text| Value::parse(&text))
      .map(|kept| kept.items().iter().filter_map(Value::text).collect())
      .unwrap_or_default()
}

/// The last picks made here, then the emojis the account uses most.
fn history(library: &Library) -> Vec<Pick> {
   let mut picks = Vec::new();
   let kept = kept();
   for pick in kept
      .iter()
      .filter_map(|key| pick_of(library, key))
      .chain(library.used.iter().cloned())
   {
      if !picks.contains(&pick) {
         picks.push(pick);
      }
      if picks.len() == HISTORY {
         break;
      }
   }
   picks
}

fn remember(key: String) {
   let mut keys = kept();
   keys.retain(|known| *known != key);
   keys.insert(0, key);
   keys.truncate(HISTORY);
   let json = keys
      .iter()
      .map(|key| {
         let mut out = String::from('"');
         for c in key.chars() {
            match c {
               '"' | '\\' => out.extend(['\\', c]),
               '\t' => out.push_str("\\t"),
               c if c.is_control() => {},
               c => out.push(c),
            }
         }
         out.push('"');
         out
      })
      .collect::<Vec<_>>()
      .join(",");
   if storage::set(RECENT, &format!("[{json}]")).is_err() {
      write(Level::Warn, "the last picks could not be saved");
   }
}

enum Use {
   Insert(String),
   Send(&'static str, String),
}

/// What pressing result `at` does, and how it is remembered.
fn chosen(at: usize) -> Option<(Use, String)> {
   PANEL.with_borrow(|panel| {
      let panel = panel.as_ref()?;
      let pick = panel.shown.get(at)?;
      let library = &panel.library;
      let used = match pick {
         Pick::Standard(at) => Use::Insert(library.standard[*at].text.to_owned()),
         Pick::Emoji(at) => {
            let emoji = &library.emojis[*at];
            let kind = if emoji.animated { "a" } else { "" };
            Use::Insert(format!("<{kind}:{}:{}>", emoji.name, emoji.id))
         },
         Pick::Sticker(at) => {
            let sticker = &library.stickers[*at];
            // What needs Nitro goes out as its picture, as FakeNitro sends it.
            let fields = if sticker.locked {
               format!(r#""content":"{}""#, sticker_url(sticker))
            } else {
               format!(r#""content":"","sticker_ids":["{}"]"#, sticker.id)
            };
            Use::Send("sticker", fields)
         },
         Pick::Gif(gif) => {
            let url = gif.url.replace(['"', '\\'], "");
            Use::Send("GIF", format!(r#""content":"{url}""#))
         },
      };
      Some((used, key(library, pick)))
   })
}

async fn take(at: usize) {
   let Some((used, key)) = chosen(at) else {
      return;
   };
   let stay = keys_held().is_some_and(|held| held.shift);
   remember(key);
   if !stay {
      PANEL.set(None);
   }
   match used {
      Use::Insert(text) => {
         if insert_composer(&format!("{text} ")).is_err() {
            toast("There is no message box to put it in");
         }
      },
      Use::Send(what, fields) => {
         let Some(channel) = TARGET.get() else {
            toast("There is no channel to send it to");
            return;
         };
         // Snowflakes of now, so Discord drops a second copy of the same send.
         let nonce = (now().saturating_sub(1_420_070_400_000)) << 22;
         let sent = send(Write {
            method: WriteMethod::Post,
            path:   format!("/channels/{channel}/messages"),
            body:   Some(format!(r#"{{{fields},"nonce":"{nonce}","tts":false}}"#)),
         })
         .await;
         if !matches!(&sent, Ok(response) if (200..300).contains(&response.status)) {
            toast(&format!("Discord did not take the {what}"));
         }
      },
   }
}

struct ExpressionPicker;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [database, discord_write, gateway, http],
   description: "One button and one search for emoji, stickers and GIFs",
   version: "1.0.0",
   author: "DarkPhilosophy",
   platform: "desktop",
)]
impl Plugin for ExpressionPicker {
   async fn init() -> Result<(), String> {
      let options = Options::load();
      SOURCE.set(options.provider);
      let node = Node::create(OPEN, &button())?;
      let mounted = mount(Slot::ComposerActions.name(), &node)?;
      BUTTON.set(Some((node, mounted)));
      hide_buttons(options.hide);
      KEYS.set(keys());
      art::prepare().await;
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      SOURCE.set(options.provider);
      hide_buttons(options.hide);
   }

   async fn ui_event(tag: u32, event: Event, place: Place) {
      match (tag, event) {
         (OPEN, Event::Press) => open(place).await,
         (ROOT, Event::Dismissed) => PANEL.set(None),
         (SEARCH, Event::Input(text)) => {
            change(|panel| panel.query = text);
            look_for_gifs(true).await;
            look_for_art().await;
         },
         (NEXT_TAB | TAB_BEFORE, Event::Press) => {
            step_tab(if tag == NEXT_TAB {
               1
            } else {
               Tab::EACH.len() - 1
            });
            look_for_art().await;
         },
         (TAKE_FIRST, Event::Press) if marks_first() => take(0).await,
         (tag, Event::Press) if (TAB..PROVIDER).contains(&tag) => {
            if let Some(&tab) = Tab::EACH.get((tag - TAB) as usize) {
               change(|panel| panel.tab = tab);
               look_for_art().await;
            }
         },
         (tag, Event::Press) if (PROVIDER..FROM).contains(&tag) => {
            if let Some(&provider) = Provider::EACH.get((tag - PROVIDER) as usize) {
               SOURCE.set(provider);
               draw();
               look_for_gifs(false).await;
            }
         },
         (tag, Event::Press) if (FROM..RESULT).contains(&tag) => {
            change(|panel| {
               if let Some((from, _)) = panel.rail.tiles.get((tag - FROM) as usize) {
                  panel.from = *from;
               }
            });
            look_for_art().await;
         },
         (tag, Event::Press) if tag >= RESULT => {
            let at = tag - RESULT;
            if at / SPAN == DRAWING.get() {
               take((at % SPAN) as usize).await;
            }
         },
         _ => {},
      }
   }
}

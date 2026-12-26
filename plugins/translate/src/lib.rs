use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use exports::sunbird::plugin::{
   discord_write_handler,
   ui_handler,
};
use sunbird::plugin::{
   discord::{
      Interceptor,
      Method as ApiMethod,
      Request as ApiRequest,
      Response as ApiResponse,
      Route,
   },
   discord_write::{
      self,
      intercept_requests,
      intercept_responses,
   },
   entities::{
      Body,
      Message,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      running_on,
      sleep,
   },
   http::{
      Method as HttpMethod,
      Request as HttpRequest,
      fetch,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   rewrite::enqueue,
   settings,
   storage,
   stores::{
      self,
      find_message,
      sql,
   },
   types::{
      Icon,
      Place,
      Platform,
   },
   ui::{
      Action,
      Align,
      ClickSpot,
      clicked_on,
      Button,
      ButtonStyle,
      Toggle,
      Choice as UiChoice,
      Component,
      Decorator,
      Dialog,
      DialogSize,
      Glyph,
      GlyphArt,
      MenuAction,
      MenuTarget,
      MessageAction,
      Mounted,
      Node,
      Piece,
      Rendered,
      Select,
      SelectEntry,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      add_menu_action,
      add_message_action,
      add_message_button,
      add_message_click,
      decorate,
      mount,
      open_dialog,
      toast,
   },
};
use sunbird_sdk::{
   Api,
   Decoration,
   Event,
   Slot,
};

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Service {
   #[choice(value = "google", label = "Google Translate")]
   Google,
   #[choice(value = "kagi", label = "Kagi, standard quality")]
   Kagi,
   #[choice(
      value = "kagi-best",
      label = "Kagi, best quality (about 10x the usage)"
   )]
   KagiBest,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "everywhere",
      title = "Every channel",
      description = "New messages in DMs and every server are translated. A few server messages \
                     are translated at a time, and the rest of a busy server's are skipped",
      default = false
   )]
   everywhere:     bool,
   #[setting(
      key = "channels",
      title = "Channels",
      description = "Channel IDs whose new messages are translated, separated by commas. On \
                     desktop, Translate new messages in a channel's menu adds it here",
      default = ""
   )]
   channels:     String,
   #[setting(
      key = "servers",
      title = "Servers",
      description = "Server IDs whose new messages are translated in every channel, separated by \
                     commas. On desktop, Translate new messages in a server's menu adds it here. \
                     A few are translated at a time, and the rest of a busy server's are skipped",
      default = ""
   )]
   servers:      String,
   #[setting(
      key = "target",
      title = "Target language",
      description = "Language code to translate into, like en or de",
      default = "en"
   )]
   target:         String,
   #[setting(
      key = "service",
      title = "Service",
      description = "New messages go only to this service. Translate in the message menu uses \
                     Google when Kagi has no token or runs out of quota",
      default = Service::Google
   )]
   service:        Service,
   #[setting(
      key = "kagiToken",
      title = "Kagi session token",
      description = "The token from the Session Link in kagi.com/settings/user_details",
      default = "",
      secret
   )]
   kagi_token:     String,
   #[setting(
      key = "hoverButton",
      title = "Hover button",
      description = "Also show Translate in the toolbar over a hovered message (Desktop)",
      default = false
   )]
   hover_button:   bool,
   #[setting(
      key = "replace",
      title = "Show the translation in place",
      description = "A message shows one version, the translation first. Click its \
                     translate icon to switch to the original and back",
      default = true
   )]
   replace:        bool,
   #[setting(
      key = "translateSent",
      title = "Translate my messages before sending",
      description = "In every chat, or only in the servers and channels listed above once you \
                     list some, your messages and edits go out in the language below, and you keep \
                     seeing them as you typed them. The chat bar button changes this too",
      default = false
   )]
   translate_sent: bool,
   #[setting(
      key = "sentTarget",
      title = "Language my messages go out in",
      description = "Language code, like en or de",
      default = "en"
   )]
   sent_target:    String,
}

const GOOGLE_KEY: &str = "AIzaSyDLEeFI5OtFBwYBIoK_jj5m32rZK5CkCXA";
const MAX_NOTES: usize = 512;
/// Messages kept in two versions at most. Past it the oldest goes back to the
/// text Discord holds.
const MAX_VERSIONS: usize = 2048;
/// How many more are kept while giving them back fails.
const MAX_STUCK: usize = 64;
/// New messages from listed servers outside the listed channels translated at
/// once. The rest are skipped, so a busy server never holds the callbacks
/// listed channels need.
const MAX_UNLISTED: usize = 4;
/// Drawn messages that wait to be translated at most. Past it the oldest
/// goes, which the chat has scrolled past.
const MAX_DRAWN: usize = 128;
/// Drawn messages translated at once.
const DRAWN_AT_ONCE: usize = 3;
/// Drawn messages remembered as looked at.
const MAX_SEEN: usize = 4096;
/// How often a drawn message Discord's cache lacks is looked for again, and
/// how long after the last time.
const MAX_LOOKS: u8 = 4;
const LOOK_AGAIN_MS: u32 = 1500;
/// How long drawn messages wait once the service failed, twice as long with
/// each failure in a row up to the longest wait. Past that many failures
/// they wait to be drawn again.
const RETRY_MS: u32 = 2000;
const RETRY_MAX_MS: u32 = 60_000;
const MAX_RETRIES: u8 = 6;

/// The translate icon.
const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 96 960 960"><path fill="currentColor" d="m475 976 181-480h82l186 480h-87l-41-126H604l-47 126h-82Zm151-196h142l-70-194h-2l-70 194Zm-466 76-55-55 204-204q-38-44-67.5-88.5T190 416h87q17 33 37.5 62.5T361 539q45-47 75-97.5T487 336H40v-80h280v-80h80v80h280v80H567q-22 69-58.5 135.5T419 598l98 99-30 81-127-122-200 200Z"/></svg>"#;
/// Discord's own translate icon, which Android draws: phones take no SVG.
const ICON_ANDROID: &str =
   "res://design_components_icon_native_redesign_generated_images_languageicon";
/// The icon's color while the translation shows, and while the original does.
const SHOWING_TRANSLATION: u32 = 0xFF5865F2;
const SHOWING_ORIGINAL_COLOR: u32 = 0xFF80848E;
/// Decorator tags: the note under the message and the icon in its header.
const NOTE: u32 = 0;
const HEADER: u32 = 1;

/// The languages the Translate submenu offers, by code.
const LANGUAGES: [(&str, &str); 16] = [
   ("en", "English"),
   ("ro", "Romanian"),
   ("de", "German"),
   ("fr", "French"),
   ("es", "Spanish"),
   ("it", "Italian"),
   ("pt", "Portuguese"),
   ("nl", "Dutch"),
   ("pl", "Polish"),
   ("ru", "Russian"),
   ("uk", "Ukrainian"),
   ("tr", "Turkish"),
   ("ar", "Arabic"),
   ("ja", "Japanese"),
   ("ko", "Korean"),
   ("zh-CN", "Chinese"),
];

#[derive(sunbird_sdk::FromJson)]
struct SupportedLanguages {
   #[json(rename = "sourceLanguages", default)]
   source_languages: Vec<SourceLanguage>,
}

#[derive(sunbird_sdk::FromJson)]
struct SourceLanguage {
   language: String,
   name:     String,
}

#[derive(sunbird_sdk::FromJson)]
struct GoogleResponse {
   translation:     String,
   #[json(rename = "sourceLanguage")]
   source_language: String,
}

#[derive(sunbird_sdk::FromJson)]
struct KagiResponse {
   translation:       String,
   #[json(rename = "detected_language")]
   detected_language: Option<KagiLanguage>,
}

#[derive(sunbird_sdk::FromJson)]
struct KagiLanguage {
   iso:   String,
   label: String,
}

#[derive(sunbird_sdk::ToJson)]
struct KagiBody {
   text:            String,
   #[json(rename = "source_lang")]
   source_lang:     String,
   #[json(rename = "target_lang")]
   target_lang:     String,
   #[json(rename = "skip_definition")]
   skip_definition: bool,
   model:           String,
}

struct Translation {
   text:  String,
   from:  String,
   label: String,
}

/// Storage keys of what the chat bar dialog picks, which the plugin settings
/// start from.
const INCOMING: &str = "incoming";
const OUTGOING: &str = "outgoing";
const INCOMING_FROM: &str = "incomingFrom";
const OUTGOING_FROM: &str = "outgoingFrom";
/// The source language entry that lets the service detect it.
const DETECT: &str = "auto";
/// Whether incoming messages are translated in no chat, the picked ones
/// included. [`EVERYWHERE`] goes over it.
const NOWHERE: &str = "nowhereChosen";
const IN_PLACE: &str = "inPlace";
/// The settings that let text go to the service. The dialog changes them
/// there, so it and the settings page never disagree on what is sent.
const AUTO_OUT: &str = "translateSent";
const EVERYWHERE: &str = "everywhere";

/// UI tags.
const BUTTON: u32 = 10;
const DIALOG: u32 = 11;
const PICK_IN: u32 = 12;
const PICK_OUT: u32 = 13;
const TICK_AUTO_OUT: u32 = 15;
const AUTO_TITLE: &str = "Auto Translate";
const TICK_IN_PLACE: u32 = 16;
const DONE: u32 = 17;
const PICK_SCOPE: u32 = 18;
/// Where incoming messages are translated: no chat, every one, or the picked
/// ones.
const NO_CHAT: &str = "none";
const EVERY_CHAT: &str = "all";
const PICKED_CHATS: &str = "picked";
const PICK_IN_FROM: u32 = 19;
const PICK_OUT_FROM: u32 = 20;
const PICK_SERVER: u32 = 21;
const PICK_PLACE: u32 = 22;
/// The Remove buttons of the dialog's picked servers and channels, by row.
const REMOVE: u32 = 1000;
/// `deferred` tags.
const CLICK: u32 = 0;
const SEND: u32 = 1;
/// Translates the drawn messages that wait.
const DRAW: u32 = 2;
/// Looks again for a drawn message Discord's cache did not hold yet.
const AGAIN: u32 = 3;
/// Translates the drawn messages that wait again, once the service had time.
const RETRY: u32 = 4;

/// The languages, translation of your messages and display the user picked,
/// in the chat bar dialog or else the plugin settings.
struct Prefs {
   incoming:      String,
   outgoing:      String,
   incoming_from: String,
   outgoing_from: String,
   auto_out:   bool,
   in_place:   bool,
   everywhere: bool,
}

fn stored_text(key: &str) -> Option<String> {
   let json = storage::get(key)?;
   let text = json.trim().strip_prefix('"')?.strip_suffix('"')?;
   (!text.is_empty()).then(|| text.to_owned())
}

fn stored_flag(key: &str) -> Option<bool> {
   match storage::get(key)?.trim() {
      "true" => Some(true),
      "false" => Some(false),
      _ => None,
   }
}

impl Prefs {
   fn load() -> Self {
      let options = Options::load();
      let target = options.target.trim();
      let target = if target.is_empty() { "en" } else { target };
      Self {
         incoming: stored_text(INCOMING).unwrap_or_else(|| target.to_owned()),
         outgoing: stored_text(OUTGOING).unwrap_or_else(|| {
            let sent = options.sent_target.trim();
            if sent.is_empty() {
               "en".to_owned()
            } else {
               sent.to_owned()
            }
         }),
         auto_out: options.translate_sent,
         in_place: stored_flag(IN_PLACE).unwrap_or(options.replace),
         everywhere: options.everywhere,
         incoming_from: stored_text(INCOMING_FROM).unwrap_or_else(|| DETECT.to_owned()),
         outgoing_from: stored_text(OUTGOING_FROM).unwrap_or_else(|| DETECT.to_owned()),
      }
   }
}

fn store_text(key: &str, value: &str) {
   let json = format!("\"{}\"", value.replace(['\\', '"'], ""));
   if storage::set(key, &json).is_err() {
      write(Level::Warn, &format!("saving {key} failed"));
   }
}

fn store_flag(key: &str, on: bool) {
   if storage::set(key, if on { "true" } else { "false" }).is_err() {
      write(Level::Warn, &format!("saving {key} failed"));
   }
}

fn keep_switch(key: &str, on: bool) {
   if !settings::set(key, &settings::Value::Switch(on)) {
      write(Level::Warn, &format!("saving {key} failed"));
   }
}

fn language_name_of(code: &str) -> &str {
   LANGUAGES
      .iter()
      .find(|(known, _)| known.eq_ignore_ascii_case(code))
      .map_or(code, |(_, name)| *name)
}

fn language_list(selected: &str, detect: bool) -> Select {
   let detect = detect.then(|| SelectEntry {
      value: DETECT.to_owned(),
      label: "Detect language".to_owned(),
   });
   Select {
      entries:  detect
         .into_iter()
         .chain(LANGUAGES.iter().map(|(code, name)| SelectEntry {
            value: (*code).to_owned(),
            label: (*name).to_owned(),
         }))
         .collect(),
      selected: Some(selected.to_owned()),
   }
}


/// The chat bar button, lit while your messages are translated before
/// they go out.
fn button_look(prefs: &Prefs) -> Component {
   let label = if prefs.auto_out {
      format!(
         "Translate (your messages go out in {})",
         language_name_of(&prefs.outgoing)
      )
   } else {
      "Translate".to_owned()
   };
   Component::Button(Button {
      label,
      icon: Some(Icon::Svg(ICON.to_owned())),
      style: ButtonStyle::Icon,
      active: prefs.auto_out,
      disabled: false,
   })
}

/// Whether this is a desktop client, which has a message box to put a
/// button in.
fn desktop() -> bool {
   matches!(
      running_on(),
      Platform::Windows | Platform::Linux | Platform::Macos
   )
}

/// Whether this client draws a message's mark, which tells its version
/// without a line of text: desktop, and Android with Discord's own icon.
fn marks() -> bool {
   desktop() || matches!(running_on(), Platform::Android)
}

fn mount_button() {
   let made = Node::create(BUTTON, &button_look(&Prefs::load()))
      .and_then(|node| mount(Slot::ComposerActions.name(), &node).map(|mounted| (node, mounted)));
   match made {
      Ok(button) => CHAT_BUTTON.set(Some(button)),
      Err(err) => write(Level::Info, &format!("no chat bar button: {}", err.name())),
   }
}

fn redraw_button() {
   let prefs = Prefs::load();
   CHAT_BUTTON.with_borrow(|button| {
      if let Some((node, _)) = button.as_ref() {
         let _ = node.update(&button_look(&prefs));
      }
   });
   AUTO_SWITCH.with_borrow(|slot| {
      if let Some(node) = slot.as_ref() {
         let _ = node.update(&switch(AUTO_TITLE, prefs.auto_out));
      }
   });
}

fn switch(label: &str, on: bool) -> Component {
   Component::Toggle(Toggle {
      label: label.to_owned(),
      on,
   })
}

/// Has your messages go out as typed once no place is listed, true when they
/// went out translated: with none they do in every chat, which is not what
/// taking the last one off asks for.
fn stop_sending_without_places() -> bool {
   let stops =
      Prefs::load().auto_out && chosen(SERVERS).is_empty() && chosen(CHANNELS).is_empty();
   if stops {
      keep_switch(AUTO_OUT, false);
   }
   stops
}

fn muted(text: &str) -> Result<Node, UiError> {
   Node::create(
      DIALOG,
      &Component::Text(Text {
         value: text.to_owned(),
         style: TextStyle::Muted,
         color: None,
      }),
   )
}

fn label(text: &str) -> Result<Node, UiError> {
   Node::create(
      DIALOG,
      &Component::Text(Text {
         value: text.to_owned(),
         style: TextStyle::Label,
         color: None,
      }),
   )
}

/// A picked server or channel, as the dialog lists it.
struct Picked {
   key:  &'static str,
   id:   u64,
   name: String,
}

fn text_at(row: &[stores::Cell], at: usize) -> Option<String> {
   match row.get(at)? {
      stores::Cell::Text(text) => Some(text.clone()),
      stores::Cell::Integer(number) => Some(number.to_string()),
      _ => None,
   }
}

/// Every server's ID and name, by name.
async fn server_names() -> Vec<(u64, String)> {
   let rows = sql(
      "SELECT k, json_extract(CAST(v AS TEXT), '$.properties.name'), \
       json_extract(CAST(v AS TEXT), '$.name') FROM guilds"
         .to_owned(),
      Vec::new(),
   )
   .await
   .map(|rows| rows.rows)
   .unwrap_or_default();
   let mut servers = rows
      .iter()
      .filter_map(|row| {
         let id = text_at(row, 0)?.trim_start_matches('0').parse().ok()?;
         let name = text_at(row, 1).or_else(|| text_at(row, 2))?;
         Some((id, name))
      })
      .collect::<Vec<_>>();
   servers.sort_by_key(|(_, name)| name.to_lowercase());
   servers
}

/// The text channels of `server`, as Discord orders them.
async fn channel_names(server: u64) -> Vec<(u64, String)> {
   let rows = sql(
      "SELECT k, json_extract(CAST(v AS TEXT), '$.name'), \
       json_extract(CAST(v AS TEXT), '$.type'), json_extract(CAST(v AS TEXT), '$.position') \
       FROM channels WHERE k LIKE ?1"
         .to_owned(),
      vec![format!("{server:020}:%")],
   )
   .await
   .map(|rows| rows.rows)
   .unwrap_or_default();
   let mut channels = rows
      .iter()
      .filter_map(|row| {
         let key = text_at(row, 0)?;
         let id = key.split_once(':')?.1.trim_start_matches('0').parse().ok()?;
         // Text, announcement and forum channels hold messages to translate.
         let kind = text_at(row, 2)?.parse::<u32>().ok()?;
         if !matches!(kind, 0 | 5 | 15) {
            return None;
         }
         let position = text_at(row, 3).and_then(|at| at.parse::<i64>().ok()).unwrap_or(0);
         Some((position, id, text_at(row, 1)?))
      })
      .collect::<Vec<_>>();
   channels.sort_by_key(|(position, ..)| *position);
   channels.into_iter().map(|(_, id, name)| (id, name)).collect()
}

/// The name of channel `id`, with its server's.
async fn channel_label(id: u64, servers: &[(u64, String)]) -> String {
   let rows = sql(
      "SELECT k, json_extract(CAST(v AS TEXT), '$.name') FROM channels WHERE k LIKE ?1 LIMIT 1"
         .to_owned(),
      vec![format!("%:{id:020}")],
   )
   .await
   .map(|rows| rows.rows)
   .unwrap_or_default();
   let Some(row) = rows.first() else {
      return format!("Channel {id}");
   };
   let name = text_at(row, 1).unwrap_or_else(|| id.to_string());
   let server = text_at(row, 0)
      .and_then(|key| key.split_once(':')?.0.trim_start_matches('0').parse::<u64>().ok())
      .and_then(|server| servers.iter().find(|(known, _)| *known == server))
      .map(|(_, name)| name.clone());
   match server {
      Some(server) => format!("#{name} in {server}"),
      None => format!("#{name}"),
   }
}

thread_local! {
   /// The rows the dialog lists, in order, so a Remove button finds its own.
   static LISTED: RefCell<Vec<Picked>> = const { RefCell::new(Vec::new()) };
   /// The open dialog's column, and the part of it with the servers and
   /// channels.
   static PLACES: RefCell<Option<(Node, Node)>> = const { RefCell::new(None) };
   /// The server the dialog's second dropdown lists the channels of.
   static PICKING: Cell<Option<u64>> = const { Cell::new(None) };
   /// The open dialog's switch for translating what you send.
   static AUTO_SWITCH: RefCell<Option<Node>> = const { RefCell::new(None) };
}

fn button(tag: u32, label: &str, style: ButtonStyle) -> Result<Node, UiError> {
   Node::create(tag, &Component::Button(Button {
      label: label.to_owned(),
      icon: None,
      style,
      active: false,
      disabled: false,
   }))
}

fn row() -> Result<Node, UiError> {
   Node::create(
      DIALOG,
      &Component::Row(Stack {
         gap:   Space::Sm,
         align: Align::Center,
         wrap:  false,
      }),
   )
}

/// The picked servers and channels, each with a Remove button, and the
/// dropdowns that add one: a server, then the whole server or one channel.
/// Over them is the choice between no chat, every one and only these, and
/// what adds one shows with the last alone.
async fn places(root: &Node, everywhere: bool) -> Result<(), UiError> {
   let servers = server_names().await;
   let mut listed = Vec::new();
   for id in chosen(SERVERS) {
      let name = servers
         .iter()
         .find(|(known, _)| *known == id)
         .map_or_else(|| format!("Server {id}"), |(_, name)| name.clone());
      listed.push(Picked { key: SERVERS, id, name: format!("{name}, every channel") });
   }
   for id in chosen(CHANNELS) {
      listed.push(Picked { key: CHANNELS, id, name: channel_label(id, &servers).await });
   }
   let picks = if everywhere {
      EVERY_CHAT
   } else if stored_flag(NOWHERE).unwrap_or(listed.is_empty()) {
      NO_CHAT
   } else {
      PICKED_CHATS
   };
   root.insert(&label("Translate incoming messages in")?, None);
   let scope = Select {
      entries:  [
         (NO_CHAT, "None"),
         (EVERY_CHAT, "Every channel"),
         (PICKED_CHATS, "Select channels"),
      ]
      .map(|(value, label)| {
         SelectEntry {
            value: value.to_owned(),
            label: label.to_owned(),
         }
      })
      .to_vec(),
      selected: Some(picks.to_owned()),
   };
   // A desktop build without Discord's radio group still has its dropdown.
   let scope = Node::create_radio(PICK_SCOPE, &scope)
      .or_else(|_| Node::create_select(PICK_SCOPE, &scope))?;
   root.insert(&scope, None);
   if picks != PICKED_CHATS && !listed.is_empty() {
      root.insert(&muted("Your own messages go out translated only in these")?, None);
   } else if picks == PICKED_CHATS && listed.is_empty() {
      root.insert(&muted("None picked yet. Add one below, or from the menu of a server or channel")?, None);
   }
   for (at, place) in listed.iter().enumerate() {
      let line = row()?;
      line.insert(
         &Node::create(DIALOG, &Component::Text(Text {
            value: place.name.clone(),
            style: TextStyle::Body,
            color: None,
         }))?,
         None,
      );
      let at = u32::try_from(at).unwrap_or(u32::MAX - REMOVE);
      line.insert(&button(REMOVE + at, "Remove", ButtonStyle::Secondary)?, None);
      root.insert(&line, None);
   }
   LISTED.set(listed);
   if picks != PICKED_CHATS {
      return Ok(());
   }
   let picking = PICKING.get();
   let entries = servers
      .iter()
      .map(|(id, name)| {
         SelectEntry {
            value: id.to_string(),
            label: name.clone(),
         }
      })
      .collect();
   root.insert(&label("Add a server, or a channel of it")?, None);
   root.insert(
      &Node::create_select(PICK_SERVER, &Select {
         entries,
         selected: picking.map(|id| id.to_string()),
      })?,
      None,
   );
   if let Some(server) = picking {
      let mut entries = vec![SelectEntry {
         value: "server".to_owned(),
         label: "Every channel of this server".to_owned(),
      }];
      entries.extend(channel_names(server).await.into_iter().map(|(id, name)| SelectEntry {
         value: id.to_string(),
         label: format!("#{name}"),
      }));
      root.insert(&label("What to translate in it")?, None);
      root.insert(
         &Node::create_select(PICK_PLACE, &Select {
            entries,
            selected: None,
         })?,
         None,
      );
   }
   Ok(())
}

/// Draws the servers and channels of the open dialog again, in their place:
/// opened anew, the dialog would close and scroll back to its top.
async fn redraw_places() {
   if let Err(err) = swap_places().await {
      write(Level::Warn, &format!("no list of servers and channels: {}", err.name()));
   }
}

async fn swap_places() -> Result<(), UiError> {
   let section = Node::create(
      DIALOG,
      &Component::Column(Stack {
         gap:   Space::Sm,
         align: Align::Stretch,
         wrap:  false,
      }),
   )?;
   places(&section, Prefs::load().everywhere).await?;
   PLACES.with_borrow_mut(|shown| {
      // Closed while the names were read.
      if let Some((root, old)) = shown {
         root.insert(&section, Some(old));
         root.remove(old);
         *old = section;
      }
   });
   Ok(())
}

/// The Translate dialog: the languages, the switches, and the servers
/// and channels translated.
async fn open_settings() -> Result<(), UiError> {
   let prefs = Prefs::load();
   let column = Stack {
      gap:   Space::Sm,
      align: Align::Stretch,
      wrap:  false,
   };
   let root = Node::create(DIALOG, &Component::Column(column))?;
   for (text, tag, selected, detect) in [
      ("Language incoming messages are translated from", PICK_IN_FROM, &prefs.incoming_from, true),
      ("Language incoming messages are translated to", PICK_IN, &prefs.incoming, false),
      ("Language your messages are translated from", PICK_OUT_FROM, &prefs.outgoing_from, true),
      ("Language your messages are translated to", PICK_OUT, &prefs.outgoing, false),
   ] {
      root.insert(&label(text)?, None);
      root.insert(&Node::create_select(tag, &language_list(selected, detect))?, None);
   }
   root.insert(&Node::create(DIALOG, &Component::Divider)?, None);
   for (tag, title, about, on) in [
      (
         TICK_AUTO_OUT,
         AUTO_TITLE,
         "Automatically translate your messages before sending, in every chat, or only in the \
          servers and channels below once you list some. The translate button in the chat bar \
          toggles this too",
         prefs.auto_out,
      ),
      (
         TICK_IN_PLACE,
         "Immersive Mode",
         "Show the translated version by default. A message always shows one version; click the \
          translate icon next to its name to switch between original and translation.",
         prefs.in_place,
      ),
   ] {
      let node = Node::create(tag, &switch(title, on))?;
      root.insert(&node, None);
      root.insert(&muted(about)?, None);
      if tag == TICK_AUTO_OUT {
         AUTO_SWITCH.set(Some(node));
      }
   }
   root.insert(&Node::create(DIALOG, &Component::Divider)?, None);
   let section = Node::create(DIALOG, &Component::Column(column))?;
   places(&section, prefs.everywhere).await?;
   root.insert(&section, None);
   let footer = Node::create(
      DIALOG,
      &Component::Row(Stack {
         gap:   Space::Sm,
         align: Align::Center,
         wrap:  false,
      }),
   )?;
   footer.insert(
      &Node::create(
         DONE,
         &Component::Button(Button {
            label:    "Done".to_owned(),
            icon:     None,
            style:    ButtonStyle::Primary,
            active:   false,
            disabled: false,
         }),
      )?,
      None,
   );
   let dialog = open_dialog(
      &Dialog {
         title:    "Translate".to_owned(),
         subtitle: None,
         size:     DialogSize::Small,
      },
      &root,
      Some(&footer),
   )?;
   SETTINGS_DIALOG.set(Some(dialog));
   PLACES.set(Some((root, section)));
   Ok(())
}

const NO_PLACE_LEFT: &str = "No place is left, so your messages go out as typed";
const TURNED_OFF: &str = "translating your messages was turned off, sent as typed";

/// Lets your held-back message or edit go out as Discord built it, every
/// field kept, with only its text in the outgoing language. A failed
/// translation, a channel outside the listed servers, or turning it off
/// meanwhile lets it go as typed, so a message is never lost.
async fn release_translated(token: u64, held: Held) {
   let translated = async {
      let server = if held.listed {
         None
      } else {
         server_of(held.channel).await
      };
      if !sends_translated(held.channel, server) {
         write(
            Level::Info,
            "this channel is not listed, nor its server, sent as typed",
         );
         return None;
      }
      let draft = Value::parse(&held.body)?;
      let typed = draft.get("content")?.text()?;
      let prefs = Prefs::load();
      // It can be turned off while the text is held, up to its answer.
      if !prefs.auto_out {
         write(Level::Info, TURNED_OFF);
         return None;
      }
      let options = Options::load();
      match translate(
         typed.trim(),
         &prefs.outgoing_from,
         &prefs.outgoing,
         options.service,
         &options.kagi_token,
         false,
      )
      .await
      {
         _ if !Prefs::load().auto_out => {
            write(Level::Info, TURNED_OFF);
            None
         },
         Ok(translation) if base_language(&translation.from) != base_language(&prefs.outgoing) => {
            write(
               Level::Info,
               &format!(
                  "sending your message translated {} -> {}",
                  translation.from, prefs.outgoing
               ),
            );
            SENT.with_borrow_mut(|sent| {
               if sent.len() >= 64 {
                  sent.pop_front();
               }
               sent.push_back(Sent {
                  message: held.message,
                  nonce: draft.get("nonce").and_then(|nonce| nonce.text()),
                  typed: typed.trim().to_owned(),
                  sent:  translation.text.trim().to_owned(),
                  label: translation.label.clone(),
                  into:  language_name_of(&prefs.outgoing).to_owned(),
               });
            });
            draft
               .set("content", &json_string(&translation.text))
               .then(|| draft.to_text())
         },
         Ok(translation) => {
            write(
               Level::Info,
               &format!(
                  "your message is already in {}, sent as typed",
                  translation.from
               ),
            );
            None
         },
         Err(err) => {
            write(
               Level::Warn,
               &format!("translating your message: {err}, sent as typed"),
            );
            None
         },
      }
   }
   .await;
   discord_write::release_request(token, translated.as_deref());
}

fn json_string(text: &str) -> String {
   let mut out = String::with_capacity(text.len() + 2);
   out.push('"');
   for c in text.chars() {
      match c {
         '"' => out.push_str("\\\""),
         '\\' => out.push_str("\\\\"),
         '\n' => out.push_str("\\n"),
         '\r' => out.push_str("\\r"),
         '\t' => out.push_str("\\t"),
         c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
         c => out.push(c),
      }
   }
   out.push('"');
   out
}

thread_local! {
   static NOTES: RefCell<Vec<(u64, String)>> = const { RefCell::new(Vec::new()) };
   static LANGUAGE_NAMES: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
   static DECORATOR: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   static HEADER_DECORATOR: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   static HOOKS: RefCell<Vec<Subscription>> = const { RefCell::new(Vec::new()) };
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   static HOVER_BUTTON: RefCell<Option<Action>> = const { RefCell::new(None) };
   static ORIGINAL_ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   /// Messages drawn in either of two versions.
   static ORIGINALS: RefCell<Vec<Versions>> = const { RefCell::new(Vec::new()) };
   /// Translated messages showing their original.
   static SHOWING_ORIGINAL: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
   static CLICKS: RefCell<Option<Mounted>> = const { RefCell::new(None) };
   static CHAT_BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static SETTINGS_DIALOG: RefCell<Option<Mounted>> = const { RefCell::new(None) };
   /// Your messages and edits held back to go out translated, by hold token.
   static OUTBOX: RefCell<Vec<(u64, Held)>> = const { RefCell::new(Vec::new()) };
   /// Asks for the pages of history Discord fetches.
   static HISTORY: RefCell<Option<Interceptor>> = const { RefCell::new(None) };
   static OUTGOING_HOOKS: RefCell<Vec<Interceptor>> = const { RefCell::new(Vec::new()) };
   static NEXT_SEND: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
   /// What your last messages went out as, so they never come back
   /// translated, even when the account in front is not told apart.
   static SENT: RefCell<std::collections::VecDeque<Sent>> = const { RefCell::new(std::collections::VecDeque::new()) };
   static UNLISTED: Cell<usize> = const { Cell::new(0) };
   /// The messages being translated: how many translations of each run, and
   /// the text its newest edit since gave it.
   static FETCHING: RefCell<HashMap<u64, (usize, Option<String>)>> = RefCell::new(HashMap::new());
   /// Drawn messages nothing looked at yet, oldest first.
   static DRAWN: RefCell<VecDeque<u64>> = const { RefCell::new(VecDeque::new()) };
   /// Drawn messages already looked at, so each is translated once however
   /// often it is drawn.
   static SEEN: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
   /// The texts that needed no translation, by message: what the client kept
   /// can be a translation given before, and Discord's own text comes later.
   static LEFT: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
   /// The texts Discord's history gave messages since, until they are looked
   /// at: the client's cache takes them some time after.
   static FETCHED: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
   static PUMPS: Cell<usize> = const { Cell::new(0) };
   /// How often in a row the service failed a drawn message.
   static FAILURES: Cell<u8> = const { Cell::new(0) };
   /// Whether the drawn messages wait for the service to answer again.
   static RESTING: Cell<bool> = const { Cell::new(false) };
   /// How often each drawn message the cache lacked was looked for.
   static LOOKS: RefCell<HashMap<u64, u8>> = RefCell::new(HashMap::new());
   /// The ones of them that wait to be looked for again, together.
   static LATER: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
   static MENUS: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
}

/// The settings listing the servers and channels whose new messages are
/// translated. Their menus edit the same lists.
const SERVERS: &str = "servers";
const CHANNELS: &str = "channels";

/// The menu rows that add or take off the server or channel they are on.
const ADD_SERVER: u32 = 10;
const DROP_SERVER: u32 = 11;
const ADD_CHANNEL: u32 = 12;
const DROP_CHANNEL: u32 = 13;

/// The IDs listed in setting `key`.
fn chosen(key: &str) -> Vec<u64> {
   let options = Options::load();
   ids(if key == SERVERS {
      &options.servers
   } else {
      &options.channels
   })
}

fn ids(list: &str) -> Vec<u64> {
   list
      .split(',')
      .filter_map(|part| part.trim().parse::<u64>().ok())
      .collect()
}

fn keep_chosen(key: &str, ids: &[u64]) {
   let list = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
   settings::set(key, &settings::Value::Text(list));
}

/// Adds `id` to setting `key`'s list, or takes it off.
fn pick(key: &str, id: u64, on: bool) {
   let mut list = chosen(key);
   list.retain(|known| *known != id);
   if on {
      list.push(id);
      // One picked while no chat was is meant to be translated.
      store_flag(NOWHERE, false);
   }
   keep_chosen(key, &list);
   look_again();
}

/// Moves IDs an earlier build kept in storage from the menus into their
/// setting. The stored list goes on a later start, one that finds them all in
/// the setting: before that it is not known to be saved.
fn adopt_stored(key: &str) {
   let Some(json) = storage::get(key) else {
      return;
   };
   let mut list = chosen(key);
   let saved = list.len();
   for id in ids(json.trim().trim_matches('"')) {
      if !list.contains(&id) {
         list.push(id);
      }
   }
   if list.len() == saved {
      storage::delete(key);
   } else {
      keep_chosen(key, &list);
   }
}

/// Has a stored list [`adopt_stored`] left follow its setting, or the next
/// start would bring back a place taken off since.
fn follow_setting(key: &str) {
   if storage::get(key).is_some() {
      let list = chosen(key).iter().map(u64::to_string).collect::<Vec<_>>();
      store_text(key, &list.join(","));
   }
}

/// Moves a switch an earlier build kept in storage as `old` into setting
/// `key`.
fn adopt_switch(old: &str, key: &str) {
   if let Some(on) = stored_flag(old) {
      keep_switch(key, on);
      storage::delete(old);
   }
}

fn menu_row(tag: u32, target: MenuTarget, label: &str) -> Option<Action> {
   let action = MenuAction {
      row:         UiChoice {
         label:  label.to_owned(),
         icon:   None,
         danger: false,
      },
      priority:    0,
      conditional: true,
      children:    vec![],
   };
   match add_menu_action(tag, target, &action) {
      Ok(row) => Some(row),
      // Phones have no server or channel menu.
      Err(UiError::NotOnThisPlatform) => None,
      Err(err) => {
         write(Level::Warn, &format!("no {label} row: {}", err.name()));
         None
      },
   }
}

/// A translation of a new message from a listed server outside the listed
/// channels, counted while it runs.
struct Unlisted;

impl Unlisted {
   fn start() -> Option<Self> {
      UNLISTED.with(|running| {
         (running.get() < MAX_UNLISTED).then(|| {
            running.set(running.get() + 1);
            Self
         })
      })
   }
}

impl Drop for Unlisted {
   fn drop(&mut self) {
      UNLISTED.with(|running| running.set(running.get().saturating_sub(1)));
   }
}

/// A translation of a message, counted while it runs so an edit that comes
/// meanwhile reaches it: what the client stores can lag behind the gateway.
struct Fetching(u64);

impl Fetching {
   fn start(id: u64) -> Self {
      FETCHING.with_borrow_mut(|fetching| fetching.entry(id).or_default().0 += 1);
      Self(id)
   }

   /// Hands `content`, the message's new text, to every translation of it.
   /// True when one besides this runs.
   fn edited(&self, content: &str) -> bool {
      FETCHING.with_borrow_mut(|fetching| {
         let (running, edit) = fetching.entry(self.0).or_default();
         *edit = Some(content.to_owned());
         *running > 1
      })
   }

   /// The text the newest edit gave the message since its translation began.
   fn edit(&self) -> Option<String> {
      FETCHING.with_borrow(|fetching| fetching.get(&self.0)?.1.clone())
   }
}

impl Drop for Fetching {
   fn drop(&mut self) {
      FETCHING.with_borrow_mut(|fetching| {
         if let Some((running, _)) = fetching.get_mut(&self.0) {
            *running -= 1;
            if *running == 0 {
               fetching.remove(&self.0);
            }
         }
      });
   }
}

/// Whether the picked chats are left alone too.
fn picks_nothing() -> bool {
   stored_flag(NOWHERE).unwrap_or_default()
}

/// Whether new messages are translated anywhere, which is when drawn ones
/// are looked at too.
fn translates_somewhere() -> bool {
   let options = Options::load();
   options.everywhere
      || !picks_nothing() && !(ids(&options.servers).is_empty() && ids(&options.channels).is_empty())
}

/// Whether the messages of `channel` are translated as they come in: every
/// chat, a picked channel, or one of a picked server, which `guild` names
/// when the message carries it.
async fn translated_here(channel: u64, guild: Option<u64>) -> bool {
   if Prefs::load().everywhere {
      return true;
   }
   if picks_nothing() {
      return false;
   }
   if chosen(CHANNELS).contains(&channel) {
      return true;
   }
   let servers = chosen(SERVERS);
   if servers.is_empty() {
      return false;
   }
   let guild = match guild {
      Some(guild) => Some(guild),
      None => server_of(channel).await,
   };
   guild.is_some_and(|guild| servers.contains(&guild))
}

/// Has a message drawn for the first time looked at, so the ones a chat
/// already held when it opened are translated like the ones that come in.
fn note_drawn(id: u64) {
   if SEEN.with_borrow(|seen| seen.contains(&id)) || !translates_somewhere() {
      return;
   }
   SEEN.with_borrow_mut(|seen| {
      if seen.len() >= MAX_SEEN {
         seen.clear();
      }
      seen.insert(id);
   });
   look_at(id);
}

/// Has message `id` looked at after the ones that wait already.
fn look_at(id: u64) {
   let dropped = DRAWN.with_borrow_mut(|drawn| {
      let dropped = (drawn.len() >= MAX_DRAWN)
         .then(|| drawn.pop_front())
         .flatten();
      drawn.push_back(id);
      dropped
   });
   // One the chat scrolled past is looked at when it is drawn again.
   if let Some(dropped) = dropped {
      SEEN.with_borrow_mut(|seen| seen.remove(&dropped));
   }
   defer(DRAW, id);
}

/// Has the messages on screen looked at again, once where new messages are
/// translated changed.
fn look_again() {
   SEEN.with_borrow_mut(HashSet::clear);
   LEFT.with_borrow_mut(HashMap::clear);
   // Phones ask for the mark on some rows only, and for the note on all.
   for decorator in [&HEADER_DECORATOR, &DECORATOR] {
      decorator.with_borrow(|slot| {
         if let Some(decorator) = slot.as_ref() {
            decorator.invalidate(None);
         }
      });
   }
}

/// Has drawn message `id` looked for again in a while, a few times: phones
/// read it from Discord's cache, which takes a message some time after the
/// chat draws it. Past them it waits to be drawn again. All that wait share
/// one timer, so a screenful of them holds one callback.
fn look_later(id: u64) {
   let again = LOOKS.with_borrow_mut(|looks| {
      if looks.len() >= MAX_DRAWN {
         looks.clear();
      }
      let looked = looks.entry(id).or_default();
      *looked += 1;
      *looked <= MAX_LOOKS
   });
   if !again {
      LOOKS.with_borrow_mut(|looks| looks.remove(&id));
      SEEN.with_borrow_mut(|seen| seen.remove(&id));
      return;
   }
   let (first, dropped) = LATER.with_borrow_mut(|later| {
      let dropped = (later.len() >= MAX_DRAWN).then(|| later.remove(0));
      later.push(id);
      (later.len() == 1, dropped)
   });
   if let Some(dropped) = dropped {
      SEEN.with_borrow_mut(|seen| seen.remove(&dropped));
   }
   if first {
      defer(AGAIN, 0);
   }
}

/// One run of [`translate_drawn`], counted while it works.
struct Pump;

impl Pump {
   fn start() -> Option<Self> {
      PUMPS.with(|running| {
         (running.get() < DRAWN_AT_ONCE).then(|| {
            running.set(running.get() + 1);
            Self
         })
      })
   }
}

impl Drop for Pump {
   fn drop(&mut self) {
      PUMPS.with(|running| running.set(running.get().saturating_sub(1)));
   }
}

/// Translates the drawn messages that wait, a few at once: a chat opens with
/// a screenful of them.
async fn translate_drawn() {
   if RESTING.get() {
      return;
   }
   let Some(_pump) = Pump::start() else {
      return;
   };
   while let Some(id) = DRAWN.with_borrow_mut(VecDeque::pop_front) {
      let failed_before = FAILURES.get() > 0;
      if !translate_drawn_one(id).await {
         rest(id);
         return;
      }
      // The service answers again: the rest go at the usual pace.
      if failed_before && FAILURES.get() == 0 {
         for _ in 1..DRAWN_AT_ONCE {
            defer(DRAW, id);
         }
      }
   }
}

/// Keeps drawn message `id` and the ones behind it for later, the service
/// being down or out of quota: the chat draws a message once, so one given up
/// here would stay as it is. Past [`MAX_RETRIES`] failures in a row they
/// wait to be drawn again after all.
fn rest(id: u64) {
   DRAWN.with_borrow_mut(|drawn| drawn.push_front(id));
   // Another of the messages translated at once already set the wait.
   if RESTING.replace(true) {
      return;
   }
   let failures = FAILURES.get().saturating_add(1);
   if failures > MAX_RETRIES {
      FAILURES.set(0);
      RESTING.set(false);
      let waiting = DRAWN.with_borrow_mut(std::mem::take);
      write(
         Level::Warn,
         &format!(
            "the translation service keeps failing, {} drawn messages wait to be drawn again",
            waiting.len()
         ),
      );
      SEEN.with_borrow_mut(|seen| {
         for id in waiting {
            seen.remove(&id);
         }
      });
      return;
   }
   FAILURES.set(failures);
   let wait = RETRY_MS
      .saturating_mul(1 << (failures - 1))
      .min(RETRY_MAX_MS);
   write(
      Level::Info,
      &format!(
         "the translation service failed, {} drawn messages wait {wait} ms",
         DRAWN.with_borrow(VecDeque::len)
      ),
   );
   defer(RETRY, wait.into());
}

/// Translates drawn message `id` where new messages are translated. False
/// when the translation service failed.
async fn translate_drawn_one(id: u64) -> bool {
   if has_versions(id) {
      return true;
   }
   // From before the read, whose text an edit can outrun.
   let fetching = Fetching::start(id);
   let Some(message) = find_message(id).await else {
      look_later(id);
      return true;
   };
   LOOKS.with_borrow_mut(|looks| looks.remove(&id));
   if let Some(text) = FETCHED.with_borrow_mut(|fetched| fetched.remove(&id))
      && fetching.edit().is_none()
   {
      fetching.edited(&text);
   }
   let Some(channel) = message.channel() else {
      return true;
   };
   let author = message.author().and_then(|author| author.id());
   // No one sent a message a plugin shows on this device, which Discord
   // gives no author id: a preview of yours would come back translated.
   if author == Some(0) {
      return true;
   }
   let me = current_user();
   if me.is_some() && author == me {
      return true;
   }
   if !translated_here(channel, message.guild()).await {
      return true;
   }
   translate_message(&message, true, None).await
}

/// A message or edit of yours that went out translated.
struct Sent {
   /// The message an edit is of.
   message: Option<u64>,
   /// The nonce Discord gave the draft, which comes back on the message.
   nonce: Option<String>,
   typed: String,
   sent:  String,
   /// The language you typed in.
   label: String,
   /// The language it went out in.
   into:  String,
}

/// Your message or edit held back until it is translated: the body Discord
/// built, and its channel, listed or else maybe in a listed server.
struct Held {
   body:    String,
   channel: u64,
   /// The message an edit is of.
   message: Option<u64>,
   listed:  bool,
}

/// A message drawn in one of two versions, a click switching between them.
struct Versions {
   id:          u64,
   channel:     u64,
   guild:       Option<u64>,
   original:    String,
   translation: String,
   /// The original's language.
   label:       String,
   /// For a message of yours, the language it went out in: its original is
   /// what you typed, and its translation what was sent.
   sent_in:     Option<String>,
}

impl Versions {
   /// What the note under the message says while it shows the original or
   /// the translation.
   fn note(&self, showing_original: bool) -> String {
      match (&self.sent_in, showing_original) {
         (Some(into), true) => format!("Sent in {into}. Click to show it as sent"),
         (Some(into), false) => format!("As sent in {into}. Click to show what you wrote"),
         (None, true) => "Original. Click to show the translation".to_owned(),
         (None, false) => translated_note(&self.label),
      }
   }

   /// The version that shows, then the other one.
   fn shown(&self, showing_original: bool) -> (&str, &str) {
      if showing_original {
         (&self.original, &self.translation)
      } else {
         (&self.translation, &self.original)
      }
   }

   /// The version Discord itself has: what was sent.
   fn held(&self) -> &str {
      if self.sent_in.is_some() {
         &self.translation
      } else {
         &self.original
      }
   }
}

/// What a message or edit of yours that went out translated was typed as, the
/// language of that and the one it went out in.
struct SentAs {
   typed:   String,
   label:   String,
   into:    String,
   /// The message it is an edit of.
   edit_of: Option<u64>,
   /// Where in [`SENT`] it is.
   found:   usize,
}

/// What `message` of yours was typed as, the language of that and the one it
/// went out in. `edited` when it comes from an update, which only an edit of
/// that very message answers to, once: later updates of it leave the version
/// you switched to.
fn sent_as(message: &Message, content: &str, edited: bool) -> Option<SentAs> {
   let me = current_user();
   let author = message.author().and_then(|author| author.id());
   let other = author.is_some() && author != me;
   if other && me.is_some() {
      return None;
   }
   let nonce = message.nonce();
   let edit_of = if edited { message.id() } else { None };
   SENT.with_borrow(|list| {
      let mut entries = list
         .iter()
         .enumerate()
         .filter(|(_, entry)| entry.message == edit_of)
         .collect::<Vec<_>>();
      // The updates of a message come in the order its edits went out. Of new
      // messages, the newest is the likeliest.
      if !edited {
         entries.reverse();
      }
      let (found, entry) = *entries
         .iter()
         .find(|(_, entry)| nonce.is_some() && entry.nonce == nonce)
         .or_else(|| {
            // Two messages can go out as the same text, and someone else can
            // say it too: it only tells where no nonce does.
            entries.iter().find(|(_, entry)| {
               !other && (nonce.is_none() || entry.nonce.is_none()) && entry.sent == content.trim()
            })
         })?;
      Some(SentAs {
         typed:   entry.typed.clone(),
         label:   entry.label.clone(),
         into:    entry.into.clone(),
         edit_of,
         found,
      })
   })
}

impl SentAs {
   /// Drops the edit once it shows as typed, and the ones before it that it
   /// replaced, any Discord refused among them. One after it still waits for
   /// its own update.
   fn settle(&self) {
      if self.edit_of.is_none() {
         return;
      }
      SENT.with_borrow_mut(|list| {
         let mut at = 0;
         list.retain(|entry| {
            at += 1;
            at > self.found + 1 || entry.message != self.edit_of
         });
      });
   }
}

/// Shows a message you sent translated as you typed it, with what went out
/// a click away, whatever the client drew from your draft. True when it is
/// one of yours that went out translated, which what Discord holds tells: a
/// request that could not wait for its translation went out as typed.
fn show_sent(message: &Message, edited: bool) -> bool {
   let content = message.content().unwrap_or_default();
   let Some(sent) = sent_as(message, &content, edited) else {
      return false;
   };
   if content.trim() == sent.typed {
      sent.settle();
      write(Level::Info, "your message went out as typed, not translated");
      return false;
   }
   let Some(id) = message.id() else {
      return true;
   };
   let Some(channel) = message.channel() else {
      return true;
   };
   let guild = message.guild();
   // The translation is the text Discord holds. An edit that fails here is
   // tried again with the message's next update.
   if !has_room(id) || !give_text(id, channel, guild, &sent.typed) {
      write(
         Level::Warn,
         &format!("showing your message {id} as you typed it failed"),
      );
      return true;
   }
   sent.settle();
   keep_versions(
      Versions {
         id,
         channel,
         guild,
         original: sent.typed,
         translation: content,
         label: sent.label,
         sent_in: Some(sent.into),
      },
      true,
   );
   write(
      Level::Info,
      &format!("showing your message {id} as you typed it"),
   );
   true
}

/// The server `channel` is in, from the `<server>:<channel>` key Phoenix
/// keeps it under, where DMs have server 0.
async fn server_of(channel: u64) -> Option<u64> {
   let rows = sql(
      "SELECT k FROM channels WHERE k LIKE ?1 LIMIT 1".to_owned(),
      vec![format!("%:{channel:020}")],
   )
   .await
   .ok()?;
   let Some(stores::Cell::Text(key)) = rows.rows.into_iter().next()?.into_iter().next() else {
      return None;
   };
   key.split_once(':')?
      .0
      .parse()
      .ok()
      .filter(|server| *server != 0)
}

/// Whether your messages in `channel` of `server` go out translated: in every
/// chat while no place is listed, else only in the listed ones. What
/// [`EVERYWHERE`] says is about the messages that come in.
fn sends_translated(channel: u64, server: Option<u64>) -> bool {
   let (servers, channels) = (chosen(SERVERS), chosen(CHANNELS));
   (servers.is_empty() && channels.is_empty())
      || channels.contains(&channel)
      || server.is_some_and(|server| servers.contains(&server))
}

fn base_language(code: &str) -> String {
   code.split('-').next().unwrap_or(code).to_ascii_lowercase()
}

async fn language_names() -> HashMap<String, String> {
   if let Some(map) = LANGUAGE_NAMES.with_borrow(|map| map.clone()) {
      return map;
   }
   let response = fetch(HttpRequest {
      method:  HttpMethod::Get,
      url:     format!("https://translate-pa.googleapis.com/v1/supportedLanguages?client=gtx&display_language=en&key={GOOGLE_KEY}"),
      headers: vec![],
      body:    None,
   })
   .await;
   let Ok(response) = response else {
      return HashMap::new();
   };
   let body = String::from_utf8_lossy(&response.body);
   let Some(parsed) = SupportedLanguages::parse(&body) else {
      return HashMap::new();
   };
   let map = parsed
      .source_languages
      .into_iter()
      .map(|entry| (entry.language, entry.name))
      .collect::<HashMap<_, _>>();
   LANGUAGE_NAMES.with_borrow_mut(|slot| *slot = Some(map.clone()));
   map
}

async fn language_name(code: &str) -> String {
   let map = language_names().await;
   map.get(code).cloned().unwrap_or_else(|| code.to_owned())
}

async fn google(text: &str, source: &str, target: &str) -> Result<Translation, String> {
   let query = [
      ("params.client", "gtx"),
      ("dataTypes", "TRANSLATION"),
      ("key", GOOGLE_KEY),
      ("query.sourceLanguage", source),
      ("query.targetLanguage", target),
      ("query.text", text),
   ]
   .iter()
   .map(|(name, value)| format!("{name}={}", url_encode(value)))
   .collect::<Vec<_>>()
   .join("&");
   let response = fetch(HttpRequest {
      method:  HttpMethod::Get,
      url:     format!("https://translate-pa.googleapis.com/v1/translate?{query}"),
      headers: vec![],
      body:    None,
   })
   .await?;
   if response.status != 200 {
      return Err(format!("Google answered {}", response.status));
   }
   let body = String::from_utf8_lossy(&response.body);
   let Some(parsed) = GoogleResponse::parse(&body) else {
      return Err("Google answered something that is not JSON".to_owned());
   };
   let label = language_name(&parsed.source_language).await;
   Ok(Translation {
      text: parsed.translation,
      from: parsed.source_language,
      label,
   })
}

/// Translates through Kagi. With `fallback`, a spent quota goes to Google.
async fn kagi(
   token: &str,
   best: bool,
   text: &str,
   source: &str,
   target: &str,
   fallback: bool,
) -> Result<Translation, String> {
   let body = KagiBody {
      text:            text.to_owned(),
      source_lang:     source.to_owned(),
      target_lang:     target.to_owned(),
      skip_definition: true,
      model:           if best {
         "best".to_owned()
      } else {
         "standard".to_owned()
      },
   }
   .to_json();
   let response = fetch(HttpRequest {
      method:  HttpMethod::Post,
      url:     format!(
         "https://translate.kagi.com/api/translate?token={}",
         url_encode(token)
      ),
      headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
      body:    Some(body.into_bytes()),
   })
   .await?;
   match response.status {
      200 => {},
      429 if fallback => {
         write(Level::Warn, "Kagi quota exceeded, using Google");
         return google(text, source, target).await;
      },
      429 => return Err("Kagi quota exceeded".to_owned()),
      401 | 403 => return Err("Kagi rejected the session token".to_owned()),
      status => {
         let text = String::from_utf8_lossy(&response.body).into_owned();
         return Err(format!("Kagi answered {status}: {text}"));
      },
   }
   let body = String::from_utf8_lossy(&response.body);
   let Some(parsed) = KagiResponse::parse(&body) else {
      return Err("Kagi answered something that is not JSON".to_owned());
   };
   let detected = parsed.detected_language;
   Ok(Translation {
      text:  parsed.translation,
      from:  detected
         .as_ref()
         .map(|lang| lang.iso.clone())
         .unwrap_or_default(),
      label: detected.map(|lang| lang.label).unwrap_or_default(),
   })
}

/// Translates through `service`. With `fallback`, Kagi without a token or
/// quota goes to Google instead.
async fn translate(
   text: &str,
   source: &str,
   target: &str,
   service: Service,
   token: &str,
   fallback: bool,
) -> Result<Translation, String> {
   let best = match service {
      Service::Google => return google(text, source, target).await,
      Service::Kagi => false,
      Service::KagiBest => true,
   };
   if !token.trim().is_empty() {
      return kagi(token.trim(), best, text, source, target, fallback).await;
   }
   if !fallback {
      return Err("Kagi is selected without a session token".to_owned());
   }
   write(
      Level::Warn,
      "Kagi is selected without a session token, using Google",
   );
   google(text, source, target).await
}

fn url_encode(value: &str) -> String {
   let mut out = String::with_capacity(value.len());
   for byte in value.as_bytes() {
      match *byte {
         b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
            out.push(*byte as char)
         },
         _ => out.push_str(&format!("%{byte:02X}")),
      }
   }
   out
}

fn redraw_header(id: u64) {
   HEADER_DECORATOR.with_borrow(|slot| {
      if let Some(decorator) = slot.as_ref() {
         decorator.invalidate(Some(id));
      }
   });
}

/// Says which version of message `id` shows. Where the mark tells it, which
/// takes no line, a note left under the message goes.
fn say_version(id: u64, note: String) {
   if marks() {
      clear_note(id);
   } else {
      show_under(id, note);
   }
}

fn clear_note(id: u64) {
   let had = NOTES.with_borrow_mut(|notes| {
      let before = notes.len();
      notes.retain(|(key, _)| *key != id);
      notes.len() != before
   });
   if had {
      DECORATOR.with_borrow(|slot| {
         if let Some(decorator) = slot.as_ref() {
            decorator.invalidate(Some(id));
         }
      });
   }
}

fn show_under(id: u64, text: String) {
   NOTES.with_borrow_mut(|notes| {
      notes.retain(|(key, _)| *key != id);
      notes.push((id, text));
      if notes.len() > MAX_NOTES {
         notes.remove(0);
      }
   });
   DECORATOR.with_borrow(|slot| {
      if let Some(decorator) = slot.as_ref() {
         decorator.invalidate(Some(id));
      }
   });
}

/// Gives Discord `text` as the text of message `id` and nothing else of it.
/// An update changes only what it names, so the files and embeds the message
/// has by now stay as they are, whatever an edit or another plugin did to
/// them since this plugin last saw it.
fn give_text(id: u64, channel: u64, guild: Option<u64>, text: &str) -> bool {
   let guild = guild.map_or_else(String::new, |guild| format!(",\"guild_id\":\"{guild}\""));
   let update = format!(
      "{{\"id\":\"{id}\",\"channel_id\":\"{channel}\"{guild},\"content\":{}}}",
      json_string(text)
   );
   enqueue(Event::MessageUpdate.name(), &update).is_ok()
}

/// Puts the translation in place of the text, keeping both versions so a
/// click switches between them. False when Discord could not be given the
/// edit.
fn replace_text(message: &Message, original: &str, text: &str, label: &str) -> bool {
   let (Some(id), Some(channel)) = (message.id(), message.channel()) else {
      return false;
   };
   let guild = message.guild();
   if !has_room(id) || !give_text(id, channel, guild, text) {
      return false;
   }
   keep_versions(
      Versions {
         id,
         channel,
         guild,
         original: original.to_owned(),
         translation: text.to_owned(),
         label: label.to_owned(),
         sent_in: None,
      },
      false,
   );
   true
}

/// Remembers both versions of a message Discord was just given one of, the
/// original when `showing_original`, and says which one shows.
fn keep_versions(versions: Versions, showing_original: bool) {
   let id = versions.id;
   let note = versions.note(showing_original);
   ORIGINALS.with_borrow_mut(|originals| {
      originals.retain(|known| known.id != id);
      originals.push(versions);
   });
   set_shows_original(id, showing_original);
   say_version(id, note);
   redraw_header(id);
   give_back_oldest();
}

fn shows_original(id: u64) -> bool {
   SHOWING_ORIGINAL.with_borrow(|shown| shown.contains(&id))
}

fn set_shows_original(id: u64, on: bool) {
   SHOWING_ORIGINAL.with_borrow_mut(|shown| {
      shown.retain(|key| *key != id);
      if on {
         shown.push(id);
      }
   });
}

/// The first message that shows the text Discord holds, whose versions can go
/// with nothing given back.
fn first_settled(originals: &[Versions]) -> Option<u64> {
   originals
      .iter()
      .find(|versions| versions.shown(shows_original(versions.id)).0 == versions.held())
      .map(|versions| versions.id)
}

/// Whether message `id` can be kept in two versions. Not while
/// [`MAX_STUCK`] more than [`MAX_VERSIONS`] wait to be given back their text:
/// dropping one of those would leave it translated with nothing to switch it.
fn has_room(id: u64) -> bool {
   ORIGINALS.with_borrow(|originals| {
      originals.len() < MAX_VERSIONS + MAX_STUCK
         || originals.iter().any(|known| known.id == id)
         || first_settled(originals).is_some()
   })
}

/// Past [`MAX_VERSIONS`], shows the oldest messages as Discord holds them:
/// once its versions are gone, nothing could switch one back. One that fails
/// goes behind the rest, to be tried again when its turn comes, and one that
/// needs nothing given back goes in its place.
fn give_back_oldest() {
   loop {
      let oldest = ORIGINALS.with_borrow(|originals| {
         let versions = originals.first().filter(|_| originals.len() > MAX_VERSIONS)?;
         let (shown, _) = versions.shown(shows_original(versions.id));
         let held = versions.held();
         let given =
            shown == held || give_text(versions.id, versions.channel, versions.guild, held);
         Some((versions.id, given))
      });
      let Some((id, given)) = oldest else {
         return;
      };
      if given {
         forget(id);
         continue;
      }
      write(
         Level::Warn,
         &format!("giving {id} back the text Discord holds failed, tried again later"),
      );
      ORIGINALS.with_borrow_mut(|originals| originals.rotate_left(1));
      if let Some(settled) = ORIGINALS.with_borrow(|originals| first_settled(originals)) {
         forget(settled);
      }
      return;
   }
}

/// Drops both versions of message `id`, and what said which one shows.
fn forget(id: u64) -> Option<Versions> {
   let versions = ORIGINALS.with_borrow_mut(|originals| {
      let at = originals.iter().position(|known| known.id == id)?;
      Some(originals.remove(at))
   })?;
   set_shows_original(id, false);
   clear_note(id);
   redraw_header(id);
   Some(versions)
}

/// Whether `content`, which an update gave message `id`, is one of its two
/// versions and so no edit. Discord puts back the one it holds as an embed
/// unfurls, and the version that showed is given again. That one coming back
/// changes nothing, so this ends there.
fn is_version(id: u64, content: &str) -> bool {
   let content = content.trim();
   ORIGINALS.with_borrow(|originals| {
      let Some(versions) = originals.iter().find(|known| known.id == id) else {
         return false;
      };
      let (shown, other) = versions.shown(shows_original(id));
      if content == shown.trim() {
         return true;
      }
      if content != other.trim() {
         return false;
      }
      if !give_text(id, versions.channel, versions.guild, shown) {
         write(
            Level::Warn,
            &format!("showing the version of {id} again failed"),
         );
      }
      true
   })
}

/// Keeps `text` for message `id` in `texts`, which start over once they are
/// as many as the messages looked at.
fn keep_text(
   texts: &'static std::thread::LocalKey<RefCell<HashMap<u64, String>>>,
   id: u64,
   text: &str,
) {
   texts.with_borrow_mut(|texts| {
      if texts.len() >= MAX_SEEN {
         texts.clear();
      }
      texts.insert(id, text.to_owned());
   });
}

/// Has the text Discord's history gives message `id`, which shows in no
/// version, be the one that is translated. The client can have kept the
/// translation given before it last closed, which was looked at as a message
/// that needs none.
fn look_at_fetched(id: u64, content: &str) {
   if !translates_somewhere() || LEFT.with_borrow(|left| left.get(&id).is_some_and(|text| text == content)) {
      return;
   }
   // One already running translates the new text.
   if Fetching::start(id).edited(content) {
      return;
   }
   keep_text(&FETCHED, id, content);
   if LEFT.with_borrow_mut(|left| left.remove(&id)).is_some() {
      look_at(id);
   }
}

/// Has a page of history Discord fetched show each message in the version you
/// last saw. The chat draws a message from the client's cache first, and the
/// page that comes after would put its own text back over the translation.
fn show_versions(body: &Body) {
   for message in body.messages() {
      let (Some(id), Some(content)) = (message.id(), message.content()) else {
         continue;
      };
      let content = content.trim();
      let wanted = ORIGINALS.with_borrow(|originals| {
         let versions = originals.iter().find(|known| known.id == id)?;
         let (shown, _) = versions.shown(shows_original(id));
         Some((content == versions.held().trim()).then(|| shown.to_owned()))
      });
      match wanted {
         None => look_at_fetched(id, content),
         Some(Some(shown)) => {
            if shown.trim() != content
               && let Err(err) = message.set_content(&shown)
            {
               write(
                  Level::Warn,
                  &format!("showing the version of {id} in history: {}", err.name()),
               );
            }
         },
         // Edited while the client was away.
         Some(None) => {
            forget(id);
            SEEN.with_borrow_mut(|seen| seen.remove(&id));
            look_at_fetched(id, content);
         },
      }
   }
}

fn translated_note(label: &str) -> String {
   format!("Translated from {label}. Click to show the original")
}

fn has_versions(id: u64) -> bool {
   ORIGINALS.with_borrow(|originals| originals.iter().any(|known| known.id == id))
}

/// Shows the other version of a translated message: the original when the
/// translation shows, the translation when the original does.
fn toggle(id: u64) {
   let showing_original = shows_original(id);
   let switched = ORIGINALS.with_borrow(|originals| {
      let versions = originals.iter().find(|known| known.id == id)?;
      let (_, other) = versions.shown(showing_original);
      Some((
         give_text(id, versions.channel, versions.guild, other),
         versions.note(!showing_original),
      ))
   });
   let Some((true, note)) = switched else {
      write(
         Level::Warn,
         &format!("switching the version of {id} failed"),
      );
      return;
   };
   set_shows_original(id, !showing_original);
   say_version(id, note);
   redraw_header(id);
}

/// Translates `message` and shows the result. An `automatic` translation of
/// a new or drawn message stays with the selected service and only logs what
/// went wrong. False when the service failed.
async fn translate_message(message: &Message, automatic: bool, to: Option<&str>) -> bool {
   let Some(id) = message.id() else {
      return true;
   };
   let fetching = Fetching::start(id);
   let mut content = message.content().unwrap_or_default();
   let options = Options::load();
   let prefs = Prefs::load();
   let target = to.unwrap_or_else(|| prefs.incoming.trim());
   let target = if target.is_empty() { "en" } else { target };
   let translated = loop {
      if let Some(edit) = fetching.edit() {
         content = edit;
      }
      if content.trim().is_empty() {
         return true;
      }
      let translated = translate(
         content.trim(),
         &prefs.incoming_from,
         target,
         options.service,
         &options.kagi_token,
         !automatic,
      )
      .await;
      // The translation of a text edited meanwhile would undo the edit.
      if fetching.edit().is_none_or(|edit| edit == content) {
         break translated;
      }
      // The new text is only the service's while the chat still is.
      if automatic
         && let Some(channel) = message.channel()
         && !translated_here(channel, message.guild()).await
      {
         return true;
      }
   };
   let translation = match translated {
      Ok(translation) => {
         FAILURES.set(0);
         translation
      },
      Err(err) => {
         if !automatic {
            show_under(id, format!("Translation failed: {err}"));
         } else {
            write(Level::Warn, &format!("translating {id}: {err}"));
         }
         return false;
      },
   };
   if base_language(&translation.from) == base_language(target)
      || translation.text.trim() == content.trim()
   {
      if !automatic {
         let name = language_name(&base_language(target)).await;
         show_under(id, format!("Already in {name}"));
      } else {
         keep_text(&LEFT, id, content.trim());
      }
      return true;
   }
   if prefs.in_place {
      if replace_text(message, &content, &translation.text, &translation.label) {
         write(Level::Info, &format!("replaced {id} with its translation"));
         return true;
      }
      write(
         Level::Warn,
         &format!("replacing {id} failed, shown under it"),
      );
   }
   show_under(id, format!("{} ({})", translation.text, translation.label));
   true
}

/// Translates `message`, new or just edited, where new messages are.
async fn translate_new(message: &Message, channel: u64, guild: Option<u64>) {
   let me = current_user();
   if me.is_some() && message.author().and_then(|author| author.id()) == me {
      return;
   }
   let everywhere = Prefs::load().everywhere;
   if !everywhere && picks_nothing() {
      return;
   }
   let listed = chosen(CHANNELS).contains(&channel) || (everywhere && guild.is_none());
   if !listed && !everywhere && !guild.is_some_and(|guild| chosen(SERVERS).contains(&guild)) {
      return;
   }
   let running = if listed {
      None
   } else {
      let Some(running) = Unlisted::start() else {
         write(
            Level::Warn,
            &format!(
               "skipped {}: {MAX_UNLISTED} server messages are already translating",
               message.id().unwrap_or_default()
            ),
         );
         return;
      };
      Some(running)
   };
   translate_message(message, true, None).await;
   drop(running);
}

/// The Translate row, with a submenu of `languages`. Without one it is also the
/// hover button, with its tooltip and icon.
fn translate_action(languages: Vec<UiChoice>) -> MessageAction {
   MessageAction {
      row:         UiChoice {
         label:  "Translate".to_owned(),
         icon:   Some(Icon::Mana("Language".to_owned())),
         danger: false,
      },
      priority:    0,
      conditional: true,
      children:    languages,
   }
}

/// Adds or removes the hover button. Phones have none, so a refusal only logs.
fn show_button(on: bool) {
   if !on {
      HOVER_BUTTON.set(None);
      return;
   }
   if HOVER_BUTTON.with_borrow(Option::is_some) {
      return;
   }
   match add_message_button(0, &translate_action(vec![])) {
      Ok(button) => HOVER_BUTTON.set(Some(button)),
      Err(err) => write(Level::Warn, &format!("no hover button: {err:?}")),
   }
}

struct Translate;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [gateway, rewrite, http, discord_write],
   description: "Translates messages from the message menu, or every message in selected servers and channels, using Kagi or Google",
   version: "0.5.0",
   author: "amaanq",
   // The first loader with settings.set, which the menus write through.
   min_sunbird: "2026.12.22.1726",
)]
impl Plugin for Translate {
   async fn init() -> Result<(), String> {
      adopt_stored(SERVERS);
      adopt_stored(CHANNELS);
      adopt_switch("autoOutgoing", AUTO_OUT);
      adopt_switch("everywhereChosen", EVERYWHERE);
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      // Updates come back for your translated edits, which show as you typed
      // them, and tell when a message kept in two versions changed.
      let subscriptions = vec![
         subscribe(0, Event::MessageCreate.name(), all)?,
         subscribe(0, Event::MessageUpdate.name(), all)?,
      ];
      let decorator = decorate(NOTE, Decoration::MessageContent.name(), 0)?;
      // Hosts from before `message-mark` draw the icon as a header piece.
      let mark = decorate(HEADER, Decoration::MessageMark.name(), 0)
         .or_else(|_| decorate(HEADER, Decoration::MessageHeader.name(), 0))?;
      HEADER_DECORATOR.set(Some(mark));
      let original = add_message_action(1, &MessageAction {
         row:         UiChoice {
            label:  "Switch original / translation".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    vec![],
      })?;
      let languages = LANGUAGES
         .iter()
         .map(|(_, name)| {
            UiChoice {
               label:  (*name).to_owned(),
               icon:   None,
               danger: false,
            }
         })
         .collect();
      let action = add_message_action(0, &translate_action(languages))?;
      DECORATOR.set(Some(decorator));
      HOOKS.set(subscriptions);
      ACTION.set(Some(action));
      ORIGINAL_ACTION.set(Some(original));
      mount_button();
      OUTGOING_HOOKS.set(vec![
         intercept_requests(0, &Route {
            method:   Some(ApiMethod::Post),
            endpoint: Api::Messages.into(),
         }),
         intercept_requests(0, &Route {
            method:   Some(ApiMethod::Patch),
            endpoint: Api::Message.into(),
         }),
      ]);
      HISTORY.set(Some(intercept_responses(0, &Route {
         method:   Some(ApiMethod::Get),
         endpoint: Api::Messages.into(),
      })));
      match add_message_click(CLICK) {
         Ok(mounted) => CLICKS.set(Some(mounted)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("no click to switch versions: {}", err.name()),
            )
         },
      }
      MENUS.set(
         [
            (ADD_SERVER, MenuTarget::Guild, "Translate new messages"),
            (
               DROP_SERVER,
               MenuTarget::Guild,
               "Stop translating new messages",
            ),
            (ADD_CHANNEL, MenuTarget::Channel, "Translate new messages"),
            (
               DROP_CHANNEL,
               MenuTarget::Channel,
               "Stop translating new messages",
            ),
         ]
         .into_iter()
         .filter_map(|(tag, target, label)| menu_row(tag, target, label))
         .collect(),
      );
      show_button(Options::load().hover_button);
      Ok(())
   }

   fn menu_action_visible(tag: u32, _target: MenuTarget, id: u64) -> bool {
      match tag {
         ADD_SERVER => !chosen(SERVERS).contains(&id),
         DROP_SERVER => chosen(SERVERS).contains(&id),
         ADD_CHANNEL => !chosen(CHANNELS).contains(&id),
         DROP_CHANNEL => chosen(CHANNELS).contains(&id),
         _ => false,
      }
   }

   async fn menu_action(tag: u32, _child: Option<u32>, _target: MenuTarget, id: u64) {
      let (key, on, done) = match tag {
         ADD_SERVER => (SERVERS, true, "New messages in this server are translated"),
         DROP_SERVER => (SERVERS, false, "Stopped translating this server"),
         ADD_CHANNEL => {
            (
               CHANNELS,
               true,
               "New messages in this channel are translated",
            )
         },
         DROP_CHANNEL => (CHANNELS, false, "Stopped translating this channel"),
         _ => return,
      };
      pick(key, id, on);
      if stop_sending_without_places() {
         toast(&format!("{done}. {NO_PLACE_LEFT}"));
         return;
      }
      toast(done);
   }

   /// The settings page and the chat bar dialog change the same choices, so
   /// whichever changed one last wins.
   async fn setting_changed(key: OptionsKey, options: Options) {
      match key {
         // Off is also what the dialog sets for no chat at all.
         OptionsKey::Everywhere if options.everywhere => store_flag(NOWHERE, false),
         OptionsKey::Servers | OptionsKey::Channels => {
            // Also what the dialog's Remove buttons come to.
            if stop_sending_without_places() {
               toast(NO_PLACE_LEFT);
            }
            store_flag(NOWHERE, false);
            follow_setting(SERVERS);
            follow_setting(CHANNELS);
         },
         OptionsKey::Target => store_text(INCOMING, options.target.trim()),
         OptionsKey::SentTarget => store_text(OUTGOING, options.sent_target.trim()),
         OptionsKey::Replace => store_flag(IN_PLACE, options.replace),
         OptionsKey::HoverButton => return show_button(options.hover_button),
         _ => {},
      }
      look_again();
      redraw_button();
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let Some(message) = payload.message() else {
         return;
      };
      let Some(channel) = message.channel() else {
         return;
      };
      if payload.event() != Event::MessageUpdate.name() {
         if !show_sent(&message, false) {
            translate_new(&message, channel, message.guild()).await;
         }
         return;
      }
      // An update without text leaves the text as it is.
      let (Some(id), Some(content)) = (message.id(), message.content()) else {
         return;
      };
      if show_sent(&message, true) || is_version(id, &content) {
         return;
      }
      for texts in [&LEFT, &FETCHED] {
         texts.with_borrow_mut(|texts| texts.remove(&id));
      }
      // Held until it is translated, for the redraw below looks at it too.
      let fetching = Fetching::start(id);
      let running = fetching.edited(&content);
      let Some(old) = forget(id) else {
         return;
      };
      // One already running translates the new text.
      if !running && old.sent_in.is_none() {
         translate_new(&message, channel, message.guild().or(old.guild)).await;
      }
   }

   fn action_visible(tag: u32, message: &Message) -> bool {
      let Some(id) = message.id() else {
         return false;
      };
      let replaced = has_versions(id);
      match tag {
         0 => {
            !replaced
               && message
                  .content()
                  .is_some_and(|content| !content.trim().is_empty())
         },
         1 => replaced,
         _ => false,
      }
   }

   async fn message_action(tag: u32, child: Option<u32>, message: &Message) {
      match tag {
         0 => {
            let to = child
               .and_then(|index| LANGUAGES.get(index as usize))
               .map(|(code, _)| *code);
            translate_message(message, false, to).await;
         },
         1 => {
            if let Some(id) = message.id() {
               toggle(id);
            }
         },
         _ => {},
      }
   }

   fn message_clicked(_tag: u32, message: &Message) -> bool {
      // Only the mark, or the note where none is drawn, switches versions: a
      // click on the text stays Discord's and other plugins'.
      if clicked_on() != ClickSpot::Decoration {
         return false;
      }
      let Some(id) = message.id().filter(|id| has_versions(*id)) else {
         return false;
      };
      defer(CLICK, id);
      true
   }

   async fn deferred(tag: u32, id: u64) {
      match tag {
         CLICK => toggle(id),
         DRAW => translate_drawn().await,
         RETRY => {
            sleep(u32::try_from(id).unwrap_or(RETRY_MAX_MS)).await;
            RESTING.set(false);
            translate_drawn().await;
         },
         AGAIN => {
            sleep(LOOK_AGAIN_MS).await;
            let later = LATER.with_borrow_mut(std::mem::take);
            write(
               Level::Info,
               &format!("looking again for {} drawn messages Discord's cache lacked", later.len()),
            );
            DRAWN.with_borrow_mut(|drawn| drawn.extend(later));
            translate_drawn().await;
         },
         SEND => {
            let held = OUTBOX.with_borrow_mut(|outbox| {
               let index = outbox.iter().position(|(key, ..)| *key == id)?;
               Some(outbox.remove(index))
            });
            if let Some((token, held)) = held {
               release_translated(token, held).await;
            }
         },
         _ => {},
      }
   }

   /// Holds back your message or edit when it should go out translated: only
   /// its text changes, so its files go out with it. One without text goes
   /// out as it is.
   fn discord_request(
      _tag: u32,
      request: ApiRequest,
      body: &Body,
   ) -> discord_write_handler::RequestVerdict {
      let keep = discord_write_handler::RequestVerdict::Keep;
      if !matches!(request.method, ApiMethod::Post | ApiMethod::Patch) {
         return keep;
      }
      if !Prefs::load().auto_out {
         return keep;
      }
      let Some(channel) = request.channel else {
         return keep;
      };
      // A channel's server takes a query, so the release checks it.
      let listed = sends_translated(channel, None);
      if !listed && chosen(SERVERS).is_empty() {
         return keep;
      }
      let Some(text) = body.text() else {
         return keep;
      };
      let Some(draft) = Value::parse(&text) else {
         return keep;
      };
      let typed = draft
         .get("content")
         .and_then(|content| content.text())
         .unwrap_or_default();
      if typed.trim().is_empty() {
         return keep;
      }
      let id = NEXT_SEND.get();
      // Where the request cannot wait, like on phones, it goes out as typed.
      if !discord_write::hold_request(id) {
         write(
            Level::Info,
            "this request cannot wait for a translation, sent as typed",
         );
         return keep;
      }
      NEXT_SEND.set(id + 1);
      OUTBOX.with_borrow_mut(|outbox| {
         outbox.push((id, Held {
            body: text,
            channel,
            message: request.message,
            listed,
         }));
      });
      defer(SEND, id);
      keep
   }

   async fn discord_rewrite_response(
      _tag: u32,
      _request: ApiRequest,
      status: u16,
      body: &Body,
   ) -> Option<ApiResponse> {
      if status == 200 {
         show_versions(body);
      }
      None
   }

   async fn ui_event(tag: u32, event: ui_handler::Event, _place: Place) {
      use ui_handler::Event;
      match (tag, event) {
         (BUTTON, Event::Press) => {
            if let Err(err) = open_settings().await {
               write(Level::Warn, &format!("no translate dialog: {}", err.name()));
            }
         },
         (PICK_IN, Event::Input(code)) => {
            store_text(INCOMING, &code);
            look_again();
         },
         (PICK_OUT, Event::Input(code)) => store_text(OUTGOING, &code),
         (TICK_AUTO_OUT, Event::Toggled(on)) => keep_switch(AUTO_OUT, on),
         (TICK_IN_PLACE, Event::Toggled(on)) => store_flag(IN_PLACE, on),
         (PICK_SCOPE, Event::Input(scope)) => {
            keep_switch(EVERYWHERE, scope == EVERY_CHAT);
            store_flag(NOWHERE, scope == NO_CHAT);
            PICKING.set(None);
            look_again();
            redraw_places().await;
         },
         (PICK_IN_FROM, Event::Input(code)) => {
            store_text(INCOMING_FROM, &code);
            look_again();
         },
         (PICK_OUT_FROM, Event::Input(code)) => store_text(OUTGOING_FROM, &code),
         (PICK_SERVER, Event::Input(server)) => {
            PICKING.set(server.parse().ok());
            redraw_places().await;
         },
         (PICK_PLACE, Event::Input(place)) => {
            let Some(server) = PICKING.get() else {
               return;
            };
            if place == "server" {
               pick(SERVERS, server, true);
            } else if let Ok(channel) = place.parse() {
               pick(CHANNELS, channel, true);
            } else {
               return;
            }
            look_again();
            PICKING.set(None);
            redraw_places().await;
         },
         (tag, Event::Press) if tag >= REMOVE => {
            let place = LISTED.with_borrow(|listed| {
               listed
                  .get(usize::try_from(tag - REMOVE).unwrap_or(usize::MAX))
                  .map(|place| (place.key, place.id))
            });
            if let Some((key, id)) = place {
               pick(key, id, false);
            }
            redraw_places().await;
         },
         (DONE, Event::Press) | (DIALOG, Event::Dismissed) => {
            SETTINGS_DIALOG.with_borrow_mut(|dialog| drop(dialog.take()));
            PLACES.with_borrow_mut(|shown| drop(shown.take()));
            AUTO_SWITCH.set(None);
         },
         _ => {},
      }
      redraw_button();
   }

   fn render(tag: u32, id: u64) -> Option<Rendered> {
      if tag == HEADER {
         if !has_versions(id) {
            note_drawn(id);
            return None;
         }
         let original = shows_original(id);
         return Some(Rendered {
            pieces: vec![Piece {
               text:  String::new(),
               color: None,
               icons: vec![Glyph {
                  art:   GlyphArt::Svg(ICON.to_owned()),
                  color: Some(if original {
                     SHOWING_ORIGINAL_COLOR
                  } else {
                     SHOWING_TRANSLATION
                  }),
                  uri:   matches!(running_on(), Platform::Android)
                     .then(|| ICON_ANDROID.to_owned()),
               }],
            }],
            tint:   None,
         });
      }
      let note = NOTES.with_borrow(|notes| {
         notes
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, text)| text.clone())
      });
      let Some(text) = note else {
         // Phones ask for the mark on some rows only, and for this on all.
         if !has_versions(id) {
            note_drawn(id);
         }
         return None;
      };
      Some(Rendered {
         pieces: vec![Piece {
            text,
            color: None,
            icons: vec![],
         }],
         tint:   None,
      })
   }
}

use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   discord::{
      GoLiveSources,
      Share,
      last_share,
      share_sources,
   },
   discord_write::{
      set_account_switch,
      share_screen,
      stop_stream,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   global_shortcuts::{
      add_shortcut,
      record_shortcut,
   },
   host::{
      current_user,
      now,
      sleep,
   },
   json,
   settings::{
      self,
      Choice,
      Kind,
      Select,
      Spec,
      SwitchSpec,
      Value,
      define,
   },
   storage,
   stores,
   types::Place,
   ui::{
      Mounted,
      Shortcut,
      toast,
   },
};
use sunbird_sdk::{
   AccountSwitch,
   Event,
   FromJson,
   ToJson,
   USER_SETTINGS,
   UserSettings,
};

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Screen,
   Device,
   Game,
   Stop,
   NextScreen,
   SwitchSource,
   Audio,
   Preview,
   /// The account's voice state from the gateway.
   Voice,
}

impl Hook {
   /// The shortcuts, in the order the page lists them.
   const BINDS: [Self; 8] = [
      Self::Screen,
      Self::Device,
      Self::Game,
      Self::Stop,
      Self::NextScreen,
      Self::SwitchSource,
      Self::Audio,
      Self::Preview,
   ];

   /// The setting's key, which also keeps the shortcut in storage.
   const fn key(self) -> &'static str {
      match self {
         Self::Screen => "bind:screen",
         Self::Device => "bind:device",
         Self::Game => "bind:game",
         Self::Stop => "bind:stop",
         Self::SwitchSource => "bind:switch-source",
         Self::NextScreen => "bind:next-screen",
         Self::Audio => "bind:audio",
         Self::Preview => "bind:preview",
         Self::Voice => "",
      }
   }

   const fn title(self) -> &'static str {
      match self {
         Self::Screen => "Toggle Stream Screen",
         Self::Device => "Toggle Stream Device",
         Self::Game => "Toggle Stream Game",
         Self::Stop => "Stop Stream",
         Self::SwitchSource => "Toggle Switch Source",
         Self::NextScreen => "Next Screen",
         Self::Audio => "Toggle Audio",
         Self::Preview => "Toggle Preview",
         Self::Voice => "",
      }
   }

   const fn note(self) -> &'static str {
      match self {
         Self::Screen => "Starts or stops streaming the default display",
         Self::Device => "Starts or stops streaming the default camera or capture card",
         Self::Game => "Starts or stops streaming the window in front, such as a running game",
         Self::Stop => "Stops the current stream",
         Self::SwitchSource => {
            "Switches a screen stream to the window in front, and a window or camera stream to the \
             default display"
         },
         Self::NextScreen => {
            "Switches a screen stream to the next display, and any other stream to the default \
             display"
         },
         Self::Audio => "Turns sound sharing on the current stream on or off",
         Self::Preview => "Turns the stream preview on or off, which restarts a running stream",
         Self::Voice => "",
      }
   }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
   Screen,
   Device,
   Game,
}

impl Source {
   const fn name(self) -> &'static str {
      match self {
         Self::Screen => "screen",
         Self::Device => "device",
         Self::Game => "game",
      }
   }

   /// Where Toggle Switch Source goes from here.
   const fn next(self) -> Self {
      match self {
         Self::Screen => Self::Game,
         Self::Device | Self::Game => Self::Screen,
      }
   }

   /// What a share of `id` captures. A window is taken for the game, the
   /// only window this plugin shares.
   fn of(id: &str) -> Option<Self> {
      if id.starts_with("screen-handle:") {
         Some(Self::Screen)
      } else if id.starts_with("camera:") {
         Some(Self::Device)
      } else if id.starts_with("window:") {
         Some(Self::Game)
      } else {
         None
      }
   }
}

const AUDIO: &str = "audio";
const PREVIEW: &str = "preview";
const DISPLAY: &str = "display";
const DEVICE: &str = "device";
const IF_STREAMING: &str = "if-streaming";
const TOASTS: &str = "toasts";
const RESTART_GAP_MS: u32 = 1_000;
const RESTART_CHECK_MS: u32 = 1_500;
/// Discord writes its cache every 2.5 s or so (3.8 s at the 90th
/// percentile), so a read sooner than this after a setting change can still
/// hold the old value.
const CACHE_LAG_MS: u64 = 5_000;

/// The account's voice call, as this client's gateway events tell it.
#[derive(Clone, Default, PartialEq, Eq)]
struct Voice {
   guild:     Option<String>,
   channel:   Option<String>,
   streaming: bool,
}

#[derive(Default)]
struct Account {
   me:      Option<String>,
   session: Option<String>,
   voice:   Voice,
}

thread_local! {
   static BINDS: RefCell<Vec<Mounted>> = const { RefCell::new(Vec::new()) };
   static HOOKS: RefCell<Vec<Subscription>> = const { RefCell::new(Vec::new()) };
   static ACCOUNT: RefCell<Account> = RefCell::new(Account::default());
   /// The bind whose shortcut is being recorded.
   static RECORDING: Cell<Option<Hook>> = const { Cell::new(None) };
   /// Counts recordings started, so only the latest one saves what it got.
   static RECORDINGS: Cell<u32> = const { Cell::new(0) };
   /// Whether a shortcut's action is still running, so a quick second press
   /// can't start or stop a stream under it.
   static BUSY: Cell<bool> = const { Cell::new(false) };
   /// The preview setting this plugin wrote last and when, which the cache
   /// may not hold yet.
   static PREVIEWS_WRITTEN: Cell<Option<(bool, u64)>> = const { Cell::new(None) };
}

#[derive(PartialEq, Eq, FromJson, ToJson)]
struct Keys {
   key:   String,
   ctrl:  bool,
   shift: bool,
   alt:   bool,
}

fn notice(text: &str) {
   if !matches!(settings::get(TOASTS), Value::Switch(false)) {
      toast(text);
   }
}

fn stored_keys(bind: Hook) -> Option<Keys> {
   storage::get(bind.key()).and_then(|text| Keys::parse(&text))
}

fn shown(keys: &Keys) -> String {
   let mut text = String::new();
   for (held, name) in [
      (keys.ctrl, "Ctrl+"),
      (keys.shift, "Shift+"),
      (keys.alt, "Alt+"),
   ] {
      if held {
         text.push_str(name);
      }
   }
   let mut chars = keys.key.chars();
   if let Some(first) = chars.next() {
      text.extend(first.to_uppercase());
      text.push_str(chars.as_str());
   }
   text
}

fn audio_on() -> bool {
   storage::get(AUDIO).is_none_or(|text| text != "false")
}

/// The account's call, or None outside one.
fn call() -> Option<Voice> {
   let voice = ACCOUNT.with_borrow(|account| account.voice.clone());
   voice.channel.is_some().then_some(voice)
}

async fn sources() -> Option<GoLiveSources> {
   share_sources().await.ok()
}

async fn previews_disabled() -> Option<bool> {
   if let Some((written, at)) = PREVIEWS_WRITTEN.get()
      && now().saturating_sub(at) < CACHE_LAG_MS
   {
      return Some(written);
   }
   let rows = stores::sql(USER_SETTINGS.to_owned(), Vec::new())
      .await
      .ok()?;
   match rows.rows.first().and_then(|row| row.first()) {
      Some(stores::Cell::Blob(proto)) => Some(UserSettings::new(proto).disables_stream_previews()),
      _ => None,
   }
}

fn selected(key: &str) -> String {
   match settings::get(key) {
      Value::Text(text) => text,
      _ => String::new(),
   }
}

/// Where [`chosen`] keeps select `key`'s value.
fn chosen_key(key: &str) -> String {
   format!("chosen:{key}")
}

/// The Default Display or Default Device choice. Storage keeps it too, since
/// a select whose option is gone, as an unplugged camera's is when the plugin
/// starts, reads as Default.
fn chosen(key: &str) -> String {
   storage::get(&chosen_key(key))
      .and_then(|text| String::parse(&text))
      .unwrap_or_else(|| selected(key))
}

/// The Default Display setting's index among `count` displays: the first when
/// it is Default, and an error when the display it names is gone, so another
/// one is never shared in its place.
fn default_display(count: usize) -> Result<usize, String> {
   let chosen = chosen(DISPLAY);
   if chosen.is_empty() {
      return if count == 0 {
         Err("No available sources for type screen!".to_owned())
      } else {
         Ok(0)
      };
   }
   chosen
      .parse::<usize>()
      .ok()
      .and_then(|number| number.checked_sub(1))
      .filter(|&at| at < count)
      .ok_or_else(|| format!("Display {chosen} isn't connected"))
}

/// The id Discord shares `source` under, from the default display or camera
/// or the window in front.
async fn source_id(source: Source) -> Result<String, String> {
   let none = || format!("No available sources for type {}!", source.name());
   let listed = sources().await.ok_or_else(none)?;
   match source {
      Source::Screen => {
         let at = default_display(listed.screens.len())?;
         listed
            .screens
            .get(at)
            .map(|screen| screen.id.clone())
            .ok_or_else(none)
      },
      Source::Device => {
         let wanted = chosen(DEVICE);
         // Only Default falls back, so an unplugged capture card never
         // shares a webcam instead.
         let camera = if wanted.is_empty() {
            listed.cameras.first().ok_or_else(none)?
         } else {
            listed
               .cameras
               .iter()
               .find(|camera| camera.id == wanted)
               .ok_or_else(|| "The chosen camera isn't connected".to_owned())?
         };
         Ok(camera.id.clone())
      },
      Source::Game => listed.front_window.map(|window| window.id).ok_or_else(none),
   }
}

/// Shares `id`, or switches the running stream to it, with the Share Audio
/// setting's sound.
async fn share(id: &str) -> Result<(), String> {
   share_screen(id.to_owned(), Some(audio_on())).await
}

async fn start_source(source: Source) -> Result<(), String> {
   let id = source_id(source).await?;
   share(&id).await
}

/// What the running stream shares, however it started or last switched.
fn running(voice: &Voice) -> Option<Share> {
   voice.streaming.then(last_share).flatten()
}

const UNKNOWN_SHARE: &str = "Discord didn't say what the stream shares, so it wasn't switched";

async fn start(source: Source) {
   let Some(voice) = call() else {
      return notice("No active call to start screenshare!");
   };
   if voice.streaming {
      if selected(IF_STREAMING) == "switch" {
         let shared = running(&voice).and_then(|share| Source::of(&share.source));
         let next = if shared == Some(source) {
            source.next()
         } else {
            source
         };
         return switch_to(next).await;
      }
      return stop().await;
   }
   match start_source(source).await {
      Ok(()) => notice("Screenshare started!"),
      Err(err) => notice(&format!("Screenshare failed: {err}")),
   }
}

async fn switch_to(source: Source) {
   match start_source(source).await {
      Ok(()) => {
         notice(&format!(
            "Screenshare source switched to {}!",
            source.name()
         ))
      },
      Err(err) => notice(&format!("Screenshare failed: {err}")),
   }
}

/// The key Discord gives the account's stream in `voice`'s call.
fn stream_key(voice: &Voice) -> Option<String> {
   let user = ACCOUNT
      .with_borrow(|account| account.me.clone())
      .or_else(|| current_user().map(|id| id.to_string()))?;
   let channel = voice.channel.as_ref()?;
   Some(match &voice.guild {
      Some(guild) => format!("guild:{guild}:{channel}:{user}"),
      None => format!("call:{channel}:{user}"),
   })
}

async fn stop() {
   let Some(voice) = call().filter(|voice| voice.streaming) else {
      return notice("No active screenshare to stop!");
   };
   let Some(key) = stream_key(&voice) else {
      return notice("No active screenshare to stop!");
   };
   match stop_stream(key).await {
      Ok(()) => notice("Screenshare stopped!"),
      Err(err) => notice(&format!("Couldn't stop the screenshare: {err}")),
   }
}

async fn switch_source() {
   let Some(voice) = call().filter(|voice| voice.streaming) else {
      return notice("No active screenshare to switch source on!");
   };
   let Some(from) = running(&voice).and_then(|share| Source::of(&share.source)) else {
      return notice(UNKNOWN_SHARE);
   };
   switch_to(from.next()).await;
}

async fn next_screen() {
   let Some(voice) = call().filter(|voice| voice.streaming) else {
      return notice("No active screenshare to switch display on!");
   };
   let Some(running) = running(&voice) else {
      return notice(UNKNOWN_SHARE);
   };
   let Some(listed) = sources().await.map(|listed| listed.screens) else {
      return notice("Screenshare failed: Couldn't list the displays");
   };
   if listed.is_empty() {
      return notice("Screenshare failed: No available sources for type screen!");
   }
   let at = match Source::of(&running.source) {
      Some(Source::Screen) => {
         if listed.len() < 2 {
            return notice("No other display to switch to!");
         }
         listed
            .iter()
            .position(|screen| screen.id == running.source)
            .map_or(0, |at| (at + 1) % listed.len())
      },
      Some(Source::Device | Source::Game) => {
         match default_display(listed.len()) {
            Ok(at) => at,
            Err(err) => return notice(&format!("Screenshare failed: {err}")),
         }
      },
      None => return notice(UNKNOWN_SHARE),
   };
   let Some(id) = listed.get(at).map(|screen| screen.id.clone()) else {
      return notice("No other display to switch to!");
   };
   match share(&id).await {
      Ok(()) => notice(&format!("Screenshare switched to Display {}!", at + 1)),
      Err(err) => notice(&format!("Screenshare failed: {err}")),
   }
}

async fn toggle_audio() {
   let voice = call();
   let live = voice.as_ref().and_then(running);
   // A running share flips the sound it has, which a share from Discord's
   // picker didn't take from Share Audio.
   let on = !live.as_ref().map_or_else(audio_on, |share| share.sound);
   if let Err(err) = storage::set(AUDIO, if on { "true" } else { "false" }) {
      return notice(&format!("Couldn't save Share Audio: {}", err.name()));
   }
   let toggled = format!(
      "Stream Audio sharing {}!",
      if on { "enabled" } else { "disabled" }
   );
   match live {
      // Sharing the same source again changes the stream's sound in place.
      Some(share) => {
         if let Err(err) = share_screen(share.source, Some(on)).await {
            notice(&format!("{toggled} Couldn't update the screenshare: {err}"));
         } else {
            notice(&toggled);
         }
      },
      None if voice.is_some_and(|voice| voice.streaming) => {
         notice(&format!(
            "{toggled} Discord didn't say what the stream shares, so it kept its sound"
         ));
      },
      None => notice(&toggled),
   }
   define_page().await;
}

async fn toggle_preview() {
   let Some(disabled) = previews_disabled().await else {
      return notice("Couldn't read Discord's stream preview setting");
   };
   if let Err(err) = set_account_switch(
      AccountSwitch::DisableStreamPreviews.name().to_owned(),
      !disabled,
   )
   .await
   {
      return notice(&format!("Couldn't change the stream preview: {err}"));
   }
   PREVIEWS_WRITTEN.set(Some((!disabled, now())));
   define_page().await;
   let toggled = format!(
      "Stream Preview {}!",
      if disabled { "enabled" } else { "disabled" }
   );
   // Read once the setting is saved, right before the stop, so a share
   // switched meanwhile starts again with what it shares now.
   let Some(voice) = call().filter(|voice| voice.streaming) else {
      return notice(&toggled);
   };
   // Discord reads the preview setting only when a stream starts, so a running
   // one starts again with the source and sound it has. Without them it
   // couldn't start again, so it is left running.
   let (Some(was), Some(key)) = (running(&voice), stream_key(&voice)) else {
      return notice(&format!(
         "{toggled} It applies when the screenshare starts again"
      ));
   };
   if let Err(err) = stop_stream(key).await {
      return notice(&format!("Couldn't update the screenshare: {err}"));
   }
   // A start under the same stream key before Discord's server has the stop
   // gets deleted with the old stream (measured on 2.0.100825).
   sleep(RESTART_GAP_MS).await;
   // The stream belongs to the call it was stopped in, and a share started
   // meanwhile is the user's.
   if !same_call(&voice) || !same_share(last_share().as_ref(), &was) {
      return notice(&format!(
         "{toggled} The call or stream changed, so it wasn't restarted"
      ));
   }
   if let Err(err) = share_screen(was.source.clone(), Some(was.sound)).await {
      return notice(&format!("Couldn't update the screenshare: {err}"));
   }
   sleep(RESTART_CHECK_MS).await;
   match call() {
      // A share switched meanwhile runs too, and isn't the one restarted.
      Some(now) if now.streaming && same_call(&voice) => {
         if same_share(last_share().as_ref(), &was) {
            notice(&toggled);
         } else {
            notice(&format!(
               "{toggled} The screenshare changed meanwhile, so the restart wasn't confirmed"
            ));
         }
      },
      // A start that failed looks the same as a stop pressed meanwhile, so
      // starting again could undo the user's stop.
      _ => {
         notice(&format!(
            "{toggled} The screenshare isn't running, so the restart wasn't confirmed"
         ))
      },
   }
}

fn same_call(then: &Voice) -> bool {
   call().is_some_and(|now| now.guild == then.guild && now.channel == then.channel)
}

fn same_share(now: Option<&Share>, then: &Share) -> bool {
   now.is_some_and(|now| now.source == then.source && now.sound == then.sound)
}

/// Runs `action` unless another one still runs.
async fn act(action: impl Future<Output = ()>) {
   if BUSY.replace(true) {
      return;
   }
   action.await;
   BUSY.set(false);
}

/// Holds every recorded shortcut again.
fn hold_binds() {
   let mut held = Vec::new();
   for bind in Hook::BINDS {
      let Some(keys) = stored_keys(bind) else {
         continue;
      };
      let shortcut = Shortcut {
         key:   keys.key,
         ctrl:  keys.ctrl,
         shift: keys.shift,
         alt:   keys.alt,
      };
      match add_shortcut(bind.into(), &shortcut) {
         Ok(mounted) => held.push(mounted),
         Err(err) => {
            toast(&format!(
               "Couldn't hold the {} shortcut: {}",
               bind.title(),
               err.name()
            ))
         },
      }
   }
   BINDS.set(held);
}

async fn record(bind: Hook) {
   // Pressing another shortcut's button takes the recording over, and the
   // host answers the older wait with nothing.
   let this = RECORDINGS.get().wrapping_add(1);
   RECORDINGS.set(this);
   RECORDING.set(Some(bind));
   define_page().await;
   // A later button press took over while the page redrew, and its own
   // recording must not be replaced.
   if RECORDINGS.get() != this {
      return;
   }
   let recorded = record_shortcut().await;
   if RECORDINGS.get() != this {
      return;
   }
   match recorded {
      Ok(Some(shortcut))
         if shortcut.key == "backspace" && !shortcut.ctrl && !shortcut.shift && !shortcut.alt =>
      {
         storage::delete(bind.key());
      },
      Ok(Some(shortcut)) => {
         let keys = Keys {
            key:   shortcut.key,
            ctrl:  shortcut.ctrl,
            shift: shortcut.shift,
            alt:   shortcut.alt,
         };
         // One shortcut runs one action, so it leaves the bind that had it.
         for other in Hook::BINDS {
            if other != bind && stored_keys(other).as_ref() == Some(&keys) {
               storage::delete(other.key());
               toast(&format!(
                  "{} moved from {} to {}",
                  shown(&keys),
                  other.title(),
                  bind.title()
               ));
            }
         }
         if let Err(err) = storage::set(bind.key(), &keys.to_json()) {
            toast(&format!("Couldn't save the shortcut: {}", err.name()));
         }
      },
      Ok(None) => {},
      Err(err) => toast(&format!("Couldn't record a shortcut: {}", err.name())),
   }
   RECORDING.set(None);
   hold_binds();
   define_page().await;
}

fn choice(value: String, label: String) -> Choice {
   Choice { value, label }
}

async fn define_page() {
   let listed = sources().await;
   let mut displays = vec![choice(String::new(), "Default".to_owned())];
   let mut cameras = vec![choice(String::new(), "Default".to_owned())];
   if let Some(listed) = listed {
      for (at, screen) in listed.screens.into_iter().enumerate() {
         let number = at + 1;
         displays.push(choice(
            number.to_string(),
            format!("Display {number} - {}", screen.name),
         ));
      }
      for camera in listed.cameras {
         cameras.push(choice(camera.id, camera.name));
      }
   }
   // A chosen source that is gone stays chosen, and sharing it fails, rather
   // than the setting falling back to Default.
   let display = chosen(DISPLAY);
   if !displays.iter().any(|listed| listed.value == display) {
      let label = format!("Display {display} (not connected)");
      displays.push(choice(display, label));
   }
   let camera = chosen(DEVICE);
   if !cameras.iter().any(|listed| listed.value == camera) {
      cameras.push(choice(camera, "Chosen camera (not connected)".to_owned()));
   }
   let on_off = |on: bool| if on { "On" } else { "Off" };
   let preview = match previews_disabled().await {
      Some(disabled) => on_off(disabled),
      None => "Unknown",
   };
   // Read after the queries above, since a recording can start or end while
   // they wait.
   let mut specs = Vec::new();
   for bind in Hook::BINDS {
      // The button shows the shortcut, as the original's recorder does.
      let label = if RECORDING.get() == Some(bind) {
         "Press keys... (Esc cancels, Backspace clears)".to_owned()
      } else {
         stored_keys(bind).map_or_else(|| "Set shortcut".to_owned(), |keys| shown(&keys))
      };
      specs.push(Spec {
         key:         bind.key().to_owned(),
         title:       label,
         description: Some(format!("{}\n{}", bind.title(), bind.note())),
         kind:        Kind::Button(None),
      });
   }
   specs.extend([
      Spec {
         key:         DISPLAY.to_owned(),
         title:       "Default Display".to_owned(),
         description: Some("The screen Toggle Stream Screen shares".to_owned()),
         kind:        Kind::Select(Select {
            options: displays,
            default: String::new(),
         }),
      },
      Spec {
         key:         DEVICE.to_owned(),
         title:       "Default Device".to_owned(),
         description: Some("The camera or capture card Toggle Stream Device shares".to_owned()),
         kind:        Kind::Select(Select {
            options: cameras,
            default: String::new(),
         }),
      },
      Spec {
         key:         PREVIEW.to_owned(),
         title:       "Disable Preview".to_owned(),
         description: Some(format!(
            "Discord's own stream preview setting, which applies when a stream starts. Press to \
             change. {preview}"
         )),
         kind:        Kind::Button(None),
      },
      Spec {
         key:         AUDIO.to_owned(),
         title:       "Share Audio".to_owned(),
         description: Some(format!(
            "Shares the stream's sound. Press to change. {}",
            on_off(audio_on())
         )),
         kind:        Kind::Button(None),
      },
      Spec {
         key:         IF_STREAMING.to_owned(),
         title:       "Keybind Behavior If Already Streaming".to_owned(),
         description: Some("What a stream shortcut does while you already stream".to_owned()),
         kind:        Kind::Select(Select {
            options: vec![
               choice("stop".to_owned(), "Stop Stream".to_owned()),
               choice("switch".to_owned(), "Toggle Source".to_owned()),
            ],
            default: "stop".to_owned(),
         }),
      },
      Spec {
         key:         TOASTS.to_owned(),
         title:       "Show Toasts".to_owned(),
         description: Some("Says what each shortcut did".to_owned()),
         kind:        Kind::Switch(SwitchSpec {
            default: true,
            holds:   None,
         }),
      },
   ]);
   define(&specs);
}

fn text(value: Option<json::Value>) -> Option<String> {
   value.and_then(|value| value.text())
}

fn on(value: Option<json::Value>) -> bool {
   value.and_then(|value| value.boolean()) == Some(true)
}

/// Follows the account's call from READY's voice states and the account's
/// own voice state updates. One from another session means this client left.
fn follow(payload: &Payload) {
   let json = payload.json();
   ACCOUNT.with_borrow_mut(|account| {
      if payload.event() == Event::Ready.name() {
         account.me = text(json.get("user").and_then(|user| user.get("id"))).or(account.me.take());
         account.session = text(json.get("session_id"));
         let me = account.me.clone();
         let session = account.session.clone();
         account.voice = json
            .get("guilds")
            .into_iter()
            .flat_map(|guilds| guilds.items())
            .find_map(|guild| {
               let state = guild
                  .get("voice_states")?
                  .items()
                  .into_iter()
                  .find(|state| {
                     text(state.get("user_id")) == me && text(state.get("session_id")) == session
                  })?;
               Some(Voice {
                  guild:     text(guild.get("id")),
                  channel:   text(state.get("channel_id")),
                  streaming: on(state.get("self_stream")),
               })
            })
            .unwrap_or_default();
         return;
      }
      if account.me.is_none() || text(json.get("user_id")) != account.me {
         return;
      }
      let session = text(json.get("session_id"));
      // Without READY, as when the plugin starts after it, the session is
      // unknown and every update is taken for this client's.
      account.voice = if account.session.is_some() && session != account.session {
         Voice::default()
      } else {
         Voice {
            guild:     text(json.get("guild_id")),
            channel:   text(json.get("channel_id")),
            streaming: on(json.get("self_stream")),
         }
      };
   });
}

struct ShortcutScreenshare;

#[sunbird_sdk::plugin(
   grants: [discord_write, gateway, global_shortcuts],
   description: "Starts, stops and switches a screen share from global shortcuts: a screen, a camera or the window in front (Windows x86-64)",
   version: "1.0.0",
   author: "andruhan123YT, port of ShortcutScreenshareScreen by nicola02nb",
   platform: "windows-x86_64",
   tags: Hook,
)]
impl Plugin for ShortcutScreenshare {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let hooks = [Event::Ready, Event::VoiceStateUpdate]
         .into_iter()
         .map(|event| subscribe(Hook::Voice.into(), event.name(), all))
         .collect::<Result<Vec<_>, _>>()?;
      HOOKS.set(hooks);
      ACCOUNT.with_borrow_mut(|account| account.me = current_user().map(|id| id.to_string()));
      hold_binds();
      define_page().await;
      Ok(())
   }

   async fn setting_changed(key: String, value: Value) {
      if let (DISPLAY | DEVICE, Value::Text(value)) = (key.as_str(), value)
         && let Err(err) = storage::set(&chosen_key(&key), &value.to_json())
      {
         toast(&format!("Couldn't save the choice: {}", err.name()));
      }
   }

   async fn setting_pressed(key: String) {
      match key.as_str() {
         AUDIO => act(toggle_audio()).await,
         PREVIEW => act(toggle_preview()).await,
         _ => {
            if let Some(bind) = Hook::BINDS.into_iter().find(|bind| bind.key() == key) {
               record(bind).await;
            }
         },
      }
   }

   async fn gateway_event(_tag: Hook, payload: &Payload) {
      follow(payload);
   }

   async fn ui_event(tag: Hook, event: ui_handler::Event, _place: Place) {
      if !matches!(event, ui_handler::Event::Press) {
         return;
      }
      match tag {
         Hook::Screen => act(start(Source::Screen)).await,
         Hook::Device => act(start(Source::Device)).await,
         Hook::Game => act(start(Source::Game)).await,
         Hook::Stop => act(stop()).await,
         Hook::SwitchSource => act(switch_source()).await,
         Hook::NextScreen => act(next_screen()).await,
         Hook::Audio => act(toggle_audio()).await,
         Hook::Preview => act(toggle_preview()).await,
         Hook::Voice => {},
      }
   }
}

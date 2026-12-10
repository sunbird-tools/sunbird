use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   discord_write::command,
   host::{
      current_user,
      sleep,
   },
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
   types::Place,
   ui::{
      Mounted,
      Shortcut,
      add_global_shortcut,
      record_shortcut,
      toast,
   },
};
use sunbird_sdk::{
   FromJson,
   ToJson,
};

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Bind {
   Screen,
   Device,
   Game,
   Stop,
   NextScreen,
   SwitchSource,
   Audio,
   Preview,
}

impl Bind {
   const ALL: [Self; 8] = [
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
      }
   }

   const fn note(self) -> &'static str {
      match self {
         Self::Screen => "Starts or stops streaming the default display",
         Self::Device => "Starts or stops streaming the default camera or capture card",
         Self::Game => "Starts or stops streaming the running game",
         Self::Stop => "Stops the current stream",
         Self::SwitchSource => {
            "Switches a screen stream to the running game, and a game or camera stream to the \
             default display"
         },
         Self::NextScreen => {
            "Switches a screen stream to the next display, and any other stream to the default \
             display"
         },
         Self::Audio => "Turns sound sharing on the current stream on or off",
         Self::Preview => "Turns the stream preview on or off, which restarts a running stream",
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
const PREVIEW_SETTING: &str = "voice_and_video.disable_stream_previews";
const RESTART_GAP_MS: u32 = 1_000;
const RESTART_CHECK_MS: u32 = 1_500;

thread_local! {
   static BINDS: RefCell<Vec<Mounted>> = const { RefCell::new(Vec::new()) };
   /// The bind whose shortcut is being recorded.
   static RECORDING: Cell<Option<Bind>> = const { Cell::new(None) };
   /// Counts recordings started, so only the latest one saves what it got.
   static RECORDINGS: Cell<u32> = const { Cell::new(0) };
   /// Whether a shortcut's action is still running, so a quick second press
   /// can't start or stop a stream under it.
   static BUSY: Cell<bool> = const { Cell::new(false) };
}

#[derive(PartialEq, Eq, FromJson, ToJson)]
struct Keys {
   key:   String,
   ctrl:  bool,
   shift: bool,
   alt:   bool,
}

#[derive(FromJson)]
struct VoiceState {
   connected:  bool,
   streaming:  bool,
   guild_id:   Option<String>,
   channel_id: Option<String>,
   /// What the running stream shares, which Sunbird adds where it can pick
   /// a stream's source.
   share:      Option<Share>,
}

#[derive(Clone, PartialEq, Eq, FromJson)]
struct Share {
   source: String,
   sound:  bool,
}

#[derive(FromJson)]
struct Screen {
   id:   String,
   name: String,
}

#[derive(FromJson)]
struct Devices {
   video_input: Vec<Device>,
}

#[derive(FromJson)]
struct Device {
   id:   String,
   name: String,
}

#[derive(FromJson)]
struct Game {
   window_handle: Option<u64>,
   hidden:        bool,
   last_focused:  Option<u64>,
}

#[derive(FromJson)]
struct Started {
   stream_key: String,
}

#[derive(FromJson)]
struct UserSettings {
   disable_stream_previews: bool,
}

#[derive(ToJson)]
struct StartArgs<'a> {
   source: &'a str,
   sound:  bool,
}

#[derive(ToJson)]
struct StopArgs<'a> {
   stream_key: &'a str,
}

#[derive(ToJson)]
struct SettingArgs {
   key:   &'static str,
   value: bool,
}

fn notice(text: &str) {
   if !matches!(settings::get(TOASTS), Value::Switch(false)) {
      toast(text);
   }
}

fn stored_keys(bind: Bind) -> Option<Keys> {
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

async fn voice_state() -> Option<VoiceState> {
   VoiceState::parse(
      &command("voice_state".to_owned(), "{}".to_owned())
         .await
         .ok()?,
   )
}

async fn screens() -> Option<Vec<Screen>> {
   let reply = command("voice_screens".to_owned(), "{}".to_owned()).await;
   Vec::<Screen>::parse(&reply.ok()?)
}

async fn devices() -> Option<Vec<Device>> {
   let reply = command("voice_devices".to_owned(), "{}".to_owned()).await;
   Devices::parse(&reply.ok()?).map(|listed| listed.video_input)
}

async fn previews_disabled() -> Option<bool> {
   let reply = command("get_settings".to_owned(), "{}".to_owned())
      .await
      .ok()?;
   UserSettings::parse(&reply).map(|settings| settings.disable_stream_previews)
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
/// or the game in front.
async fn source_id(source: Source) -> Result<String, String> {
   let none = || format!("No available sources for type {}!", source.name());
   match source {
      Source::Screen => {
         let listed = screens().await.ok_or_else(none)?;
         let at = default_display(listed.len())?;
         listed
            .get(at)
            .map(|screen| screen.id.clone())
            .ok_or_else(none)
      },
      Source::Device => {
         let listed = devices().await.ok_or_else(none)?;
         let wanted = chosen(DEVICE);
         // Only Default falls back, so an unplugged capture card never
         // shares a webcam instead.
         let device = if wanted.is_empty() {
            listed.first().ok_or_else(none)?
         } else {
            listed
               .iter()
               .find(|device| format!("camera:{}", device.id) == wanted)
               .ok_or_else(|| "The chosen camera isn't connected".to_owned())?
         };
         Ok(format!("camera:{}", device.id))
      },
      Source::Game => {
         let reply = command("running_games".to_owned(), "{}".to_owned())
            .await
            .map_err(|_| none())?;
         let game = Vec::<Game>::parse(&reply)
            .ok_or_else(none)?
            .into_iter()
            .filter(|game| !game.hidden)
            .filter_map(|game| Some((game.window_handle?, game.last_focused.unwrap_or(0))))
            .max_by_key(|&(_, focused)| focused)
            .ok_or_else(none)?;
         Ok(format!("window:{}", game.0))
      },
   }
}

/// Shares `id` with `sound`, or switches the running stream to it.
async fn share_with(id: &str, sound: bool) -> Result<(), String> {
   let args = StartArgs { source: id, sound };
   let reply = command("start_stream".to_owned(), args.to_json()).await?;
   Started::parse(&reply)
      .filter(|started| !started.stream_key.is_empty())
      .map(|_| ())
      .ok_or_else(|| "start_stream answered without a stream key".to_owned())
}

/// Shares `id`, or switches the running stream to it, with the Share Audio
/// setting's sound.
async fn share(id: &str) -> Result<(), String> {
   share_with(id, audio_on()).await
}

/// Changes the running stream's sound and keeps the source Discord shares,
/// however the stream started or last switched.
async fn set_sound(sound: bool) -> Result<(), String> {
   #[derive(ToJson)]
   struct SoundArgs {
      sound: bool,
   }
   let reply = command("start_stream".to_owned(), SoundArgs { sound }.to_json()).await?;
   Started::parse(&reply)
      .filter(|started| !started.stream_key.is_empty())
      .map(|_| ())
      .ok_or_else(|| "start_stream answered without a stream key".to_owned())
}

async fn start_source(source: Source) -> Result<(), String> {
   let id = source_id(source).await?;
   share(&id).await
}

/// What the running stream shares, however it started or last switched.
fn shared(voice: &VoiceState) -> Option<Source> {
   voice
      .share
      .as_ref()
      .and_then(|share| Source::of(&share.source))
}

const UNKNOWN_SHARE: &str = "Discord didn't say what the stream shares, so it wasn't switched";

async fn start(source: Source) {
   let Some(voice) = voice_state().await else {
      return notice("Screenshare failed: Discord didn't answer");
   };
   if !voice.connected {
      return notice("No active call to start screenshare!");
   }
   if voice.streaming {
      if selected(IF_STREAMING) == "switch" {
         let next = if shared(&voice) == Some(source) {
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

/// The key Discord gives the account's stream in its call.
fn stream_key(voice: &VoiceState) -> Option<String> {
   let user = current_user()?;
   let channel = voice.channel_id.as_ref()?;
   Some(match &voice.guild_id {
      Some(guild) => format!("guild:{guild}:{channel}:{user}"),
      None => format!("call:{channel}:{user}"),
   })
}

async fn stop() {
   let Some(voice) = voice_state().await else {
      return notice("Screenshare failed: Discord didn't answer");
   };
   if !voice.streaming {
      return notice("No active screenshare to stop!");
   }
   let Some(key) = stream_key(&voice) else {
      return notice("No active screenshare to stop!");
   };
   let args = StopArgs { stream_key: &key };
   match command("stop_stream".to_owned(), args.to_json()).await {
      Ok(_) => notice("Screenshare stopped!"),
      Err(err) => notice(&format!("Couldn't stop the screenshare: {err}")),
   }
}

async fn switch_source() {
   let Some(voice) = voice_state().await else {
      return notice("Screenshare failed: Discord didn't answer");
   };
   if !voice.streaming {
      return notice("No active screenshare to switch source on!");
   }
   let Some(from) = shared(&voice) else {
      return notice(UNKNOWN_SHARE);
   };
   switch_to(from.next()).await;
}

async fn next_screen() {
   let Some(voice) = voice_state().await else {
      return notice("Screenshare failed: Discord didn't answer");
   };
   if !voice.streaming {
      return notice("No active screenshare to switch display on!");
   }
   let Some(running) = voice.share else {
      return notice(UNKNOWN_SHARE);
   };
   let Some(listed) = screens().await else {
      return notice("Screenshare failed: Discord didn't list the displays");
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
   let voice = voice_state().await;
   let live = voice
      .as_ref()
      .filter(|voice| voice.streaming)
      .and_then(|voice| voice.share.as_ref());
   // A running share flips the sound it has, which a share from Discord's
   // picker didn't take from Share Audio.
   let on = !live.map_or_else(audio_on, |share| share.sound);
   if let Err(err) = storage::set(AUDIO, if on { "true" } else { "false" }) {
      return notice(&format!("Couldn't save Share Audio: {err:?}"));
   }
   let toggled = format!(
      "Stream Audio sharing {}!",
      if on { "enabled" } else { "disabled" }
   );
   // Discord changes a running stream's sound in place, from any source.
   match (&voice, live) {
      (Some(_), Some(_)) => {
         if let Err(err) = set_sound(on).await {
            notice(&format!("{toggled} Couldn't update the screenshare: {err}"));
         } else {
            notice(&toggled);
         }
      },
      (Some(voice), None) if voice.streaming => {
         notice(&format!(
            "{toggled} Discord didn't say what the stream shares, so it kept its sound"
         ));
      },
      (Some(_), None) => notice(&toggled),
      (None, _) => {
         notice(&format!(
            "{toggled} Discord didn't answer, so a running screenshare kept its sound"
         ));
      },
   }
   define_page().await;
}

async fn toggle_preview() {
   let Some(disabled) = previews_disabled().await else {
      return notice("Couldn't read Discord's stream preview setting");
   };
   let args = SettingArgs {
      key:   PREVIEW_SETTING,
      value: !disabled,
   };
   if let Err(err) = command("set_setting".to_owned(), args.to_json()).await {
      return notice(&format!("Couldn't change the stream preview: {err}"));
   }
   define_page().await;
   let toggled = format!(
      "Stream Preview {}!",
      if disabled { "enabled" } else { "disabled" }
   );
   // Read once the setting is saved, right before the stop, so a share
   // switched meanwhile starts again with what it shares now.
   let Some(voice) = voice_state().await else {
      return notice(&format!(
         "{toggled} Discord didn't answer, so it applies when the screenshare starts again"
      ));
   };
   if !voice.streaming {
      return notice(&toggled);
   }
   // Discord reads the preview setting only when a stream starts, so a running
   // one starts again with the source and sound it has. Without them it
   // couldn't start again, so it is left running.
   let (Some(running), Some(key)) = (voice.share.clone(), stream_key(&voice)) else {
      return notice(&format!(
         "{toggled} It applies when the screenshare starts again"
      ));
   };
   let stop = StopArgs { stream_key: &key };
   if let Err(err) = command("stop_stream".to_owned(), stop.to_json()).await {
      return notice(&format!("Couldn't update the screenshare: {err}"));
   }
   // A start under the same stream key before Discord's server has the stop
   // gets deleted with the old stream (measured on 2.0.100825).
   sleep(RESTART_GAP_MS).await;
   // The stream belongs to the call it was stopped in.
   if voice_state()
      .await
      .is_none_or(|now| !same_call(&now, &voice) || now.streaming)
   {
      return notice(&format!(
         "{toggled} The call or stream changed, so it wasn't restarted"
      ));
   }
   if let Err(err) = share_with(&running.source, running.sound).await {
      return notice(&format!("Couldn't update the screenshare: {err}"));
   }
   sleep(RESTART_CHECK_MS).await;
   match voice_state().await {
      // A share switched meanwhile runs too, and isn't the one restarted.
      Some(now) if now.streaming && same_call(&now, &voice) => {
         if now.share.as_ref() == Some(&running) {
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

fn same_call(now: &VoiceState, then: &VoiceState) -> bool {
   now.connected && now.guild_id == then.guild_id && now.channel_id == then.channel_id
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
   for bind in Bind::ALL {
      let Some(keys) = stored_keys(bind) else {
         continue;
      };
      let shortcut = Shortcut {
         key:   keys.key,
         ctrl:  keys.ctrl,
         shift: keys.shift,
         alt:   keys.alt,
      };
      match add_global_shortcut(bind.into(), &shortcut) {
         Ok(mounted) => held.push(mounted),
         Err(err) => {
            toast(&format!(
               "Couldn't hold the {} shortcut: {err:?}",
               bind.title()
            ))
         },
      }
   }
   BINDS.set(held);
}

async fn record(bind: Bind) {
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
         for other in Bind::ALL {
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
            toast(&format!("Couldn't save the shortcut: {err:?}"));
         }
      },
      Ok(None) => {},
      Err(err) => toast(&format!("Couldn't record a shortcut: {err:?}")),
   }
   RECORDING.set(None);
   hold_binds();
   define_page().await;
}

fn choice(value: String, label: String) -> Choice {
   Choice { value, label }
}

async fn define_page() {
   let mut displays = vec![choice(String::new(), "Default".to_owned())];
   for (at, screen) in screens().await.into_iter().flatten().enumerate() {
      let number = at + 1;
      displays.push(choice(
         number.to_string(),
         format!("Display {number} - {}", screen.name),
      ));
   }
   // A chosen source that is gone stays chosen, and sharing it fails, rather
   // than the setting falling back to Default.
   let display = chosen(DISPLAY);
   if !displays.iter().any(|listed| listed.value == display) {
      let label = format!("Display {display} (not connected)");
      displays.push(choice(display, label));
   }
   let mut cameras = vec![choice(String::new(), "Default".to_owned())];
   for device in devices().await.into_iter().flatten() {
      cameras.push(choice(format!("camera:{}", device.id), device.name));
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
   for bind in Bind::ALL {
      // The button shows the shortcut, as the original's recorder does.
      let label = if RECORDING.get() == Some(bind) {
         "Press keys... (Esc cancels, Backspace clears)".to_owned()
      } else {
         stored_keys(bind).map_or_else(|| "Set shortcut".to_owned(), |keys| shown(&keys))
      };
      specs.push(Spec {
         key:         bind.key().to_owned(),
         title:       label,
         description: Some(format!("{}: {}", bind.title(), bind.note())),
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

struct ShortcutScreenshare;

#[sunbird_sdk::plugin(
   grants: [discord_write],
   description: "Starts, stops and switches a screen share from global shortcuts: a screen, a camera or the running game (Windows x86-64)",
   version: "1.0.0",
   author: "andruhan123YT, port of ShortcutScreenshareScreen by nicola02nb",
   platform: "windows-x86_64",
   tags: Bind,
)]
impl Plugin for ShortcutScreenshare {
   async fn init() -> Result<(), String> {
      hold_binds();
      define_page().await;
      Ok(())
   }

   async fn setting_changed(key: String, value: Value) {
      if let (DISPLAY | DEVICE, Value::Text(value)) = (key.as_str(), value)
         && let Err(err) = storage::set(&chosen_key(&key), &value.to_json())
      {
         toast(&format!("Couldn't save the choice: {err:?}"));
      }
   }

   async fn setting_pressed(key: String) {
      match key.as_str() {
         AUDIO => act(toggle_audio()).await,
         PREVIEW => act(toggle_preview()).await,
         _ => {
            if let Some(bind) = Bind::ALL.into_iter().find(|bind| bind.key() == key) {
               record(bind).await;
            }
         },
      }
   }

   async fn ui_event(tag: Bind, event: ui_handler::Event, _place: Place) {
      if !matches!(event, ui_handler::Event::Press) {
         return;
      }
      match tag {
         Bind::Screen => act(start(Source::Screen)).await,
         Bind::Device => act(start(Source::Device)).await,
         Bind::Game => act(start(Source::Game)).await,
         Bind::Stop => act(stop()).await,
         Bind::SwitchSource => act(switch_source()).await,
         Bind::NextScreen => act(next_screen()).await,
         Bind::Audio => act(toggle_audio()).await,
         Bind::Preview => act(toggle_preview()).await,
      }
   }
}

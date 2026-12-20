use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::gateway_send_handler::Verdict;
use sunbird::plugin::{
   appearance::{
      Look,
      LookError,
      add_element_rules,
   },
   gateway_send::{
      SendHook,
      intercept,
   },
   host,
   json::Value,
   log::{
      Level,
      write,
   },
};

/// Voice State Update, sent each time Discord's own mute or deafen changes.
const VOICE_STATE: u32 = 4;
const PURPLE: &str = "#a855f7";

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "windowMs",
      title = "Double-click window (ms)",
      description = "Maximum time between two clicks on Mute or Deafen to switch its fake state",
      default = 500.0
   )]
   window_ms: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Toggle {
   Mute,
   Deafen,
}

impl Toggle {
   const fn key(self) -> &'static str {
      match self {
         Self::Mute => "self_mute",
         Self::Deafen => "self_deaf",
      }
   }

   /// What marks Discord's own button faked: Desktop's icon, Android's mute
   /// icon in the voice panel and the knob of its Deafen switch.
   fn css(self) -> String {
      match self {
         Self::Mute => format!("#mute-button svg, #panel-mute svg {{ color: {PURPLE}; }}\n"),
         Self::Deafen => format!(
            "#deafen-button svg {{ color: {PURPLE}; }}\n#Deafen > div > div:last-child > div > div \
             {{ background: {PURPLE}; }}\n"
         ),
      }
   }
}

/// Mute and deafen as one frame left them.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Flags {
   mute:   bool,
   deafen: bool,
}

impl Flags {
   const fn get(self, toggle: Toggle) -> bool {
      match toggle {
         Toggle::Mute => self.mute,
         Toggle::Deafen => self.deafen,
      }
   }

   const fn set(&mut self, toggle: Toggle, on: bool) {
      match toggle {
         Toggle::Mute => self.mute = on,
         Toggle::Deafen => self.deafen = on,
      }
   }
}

thread_local! {
   static HOOK: RefCell<Option<SendHook>> = const { RefCell::new(None) };
   static PAINTED: RefCell<Option<Look>> = const { RefCell::new(None) };
   /// The toggles [`PAINTED`] paints, until a paint that failed is tried again.
   static PAINTED_FOR: Cell<Flags> = const { Cell::new(Flags { mute: false, deafen: false }) };
   /// Which toggles Discord's server is told are on whatever the client sends.
   static FAKED: Cell<Flags> = const { Cell::new(Flags { mute: false, deafen: false }) };
   /// What the client itself last sent, before any rewrite, neither on before its first frame
   /// so that the first double click after the plugin starts counts.
   static SENT: Cell<Flags> = const { Cell::new(Flags { mute: false, deafen: false }) };
   /// The toggle the client last turned on, and when.
   static TURNED_ON: Cell<Option<(Toggle, u64)>> = const { Cell::new(None) };
}

/// Which toggle the client changed between two frames, Deafen first, since
/// deafening also mutes.
fn changed(before: Flags, now: Flags) -> Option<Toggle> {
   [Toggle::Deafen, Toggle::Mute]
      .into_iter()
      .find(|&toggle| before.get(toggle) != now.get(toggle))
}

/// Paints Discord's own buttons of the toggles faked. A client that cannot
/// counts as painted, and a failure is tried again at the next frame.
fn paint(faked: Flags) {
   let css = [Toggle::Mute, Toggle::Deafen]
      .into_iter()
      .filter(|&toggle| faked.get(toggle))
      .map(Toggle::css)
      .collect::<String>();
   let look = if css.is_empty() { Ok(None) } else { add_element_rules(&css).map(Some) };
   match look {
      Ok(look) => PAINTED.set(look),
      Err(LookError::NotOnThisPlatform) => PAINTED.set(None),
      Err(LookError::Failed(why)) => {
         write(Level::Warn, &format!("the buttons stay unpainted: {why}"));
         PAINTED.set(None);
         return;
      },
   }
   PAINTED_FOR.set(faked);
}

/// Switches `toggle`'s fake state after the client turned it on and off again
/// within the window.
fn double_clicked(toggle: Toggle, on: bool, now: u64) -> bool {
   if on {
      TURNED_ON.set(Some((toggle, now)));
      return false;
   }
   let window = Options::load().window_ms.clamp(1.0, 5_000.0) as u64;
   // `host::now` is wall-clock time, so a clock set back never counts as a
   // double click.
   TURNED_ON.take().is_some_and(|(last, at)| {
      last == toggle && now.checked_sub(at).is_some_and(|elapsed| elapsed <= window)
   })
}

struct FakeDeafen;

#[sunbird_sdk::plugin(
   platform: ["desktop", "android-arm64"],
   settings: Options,
   grants: [gateway_send],
   description: "Double-click Mute or Deafen to keep others seeing you muted or deafened while you \
                 still speak or hear. The button turns purple while it is faked",
   version: "0.1.0",
   author: "Erdem",
   // The first loader with `add-element-rules` and Android's send hooks.
   min_sunbird: "2026.12.20.1036",
)]
impl Plugin for FakeDeafen {
   async fn init() -> Result<(), String> {
      let hook = intercept(0, VOICE_STATE).map_err(|_| "voice state updates are refused")?;
      HOOK.set(Some(hook));
      Ok(())
   }

   fn gateway_send(_tag: Tag, _op: u32, d: String) -> Verdict {
      let Some(state) = Value::parse(&d) else {
         return Verdict::Keep;
      };
      let flag = |toggle: Toggle| {
         state
            .get(toggle.key())
            .and_then(|flag| flag.boolean())
            .unwrap_or(false)
      };
      let sent = Flags {
         mute:   flag(Toggle::Mute),
         deafen: flag(Toggle::Deafen),
      };
      let mut faked = FAKED.get();
      if let Some(toggle) = changed(SENT.replace(sent), sent)
         && double_clicked(toggle, sent.get(toggle), host::now())
      {
         let on = !faked.get(toggle);
         faked.set(toggle, on);
         FAKED.set(faked);
      }
      if PAINTED_FOR.get() != faked {
         paint(faked);
      }
      // Discord's own deafen always mutes too.
      let wanted = Flags {
         mute:   sent.mute || faked.mute || faked.deafen,
         deafen: sent.deafen || faked.deafen,
      };
      let mut rewritten = false;
      for toggle in [Toggle::Mute, Toggle::Deafen] {
         if wanted.get(toggle) && !sent.get(toggle) {
            rewritten |= state.set(toggle.key(), "true");
         }
      }
      if rewritten {
         Verdict::Replace(state.to_text())
      } else {
         Verdict::Keep
      }
   }
}

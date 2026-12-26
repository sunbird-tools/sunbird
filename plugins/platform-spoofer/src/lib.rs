//! One setting for the platform picker and the settings page.
//!
//! Discord ends a token which speaks as another platform than its sign-in
//! did, so the platform is chosen for a sign-in: the host presents the saved
//! one whenever an account signs in, and that account keeps it until it
//! signs out. The menu shows the pick, as the settings page does, and while
//! the pick waits for the next sign-in also what the account in front is
//! still signed in as.
//!
//! A phone presents a platform only once one was picked on that phone. Part
//! of what the app sends there with the token never passes Sunbird, such as
//! the messages it fetches for a notification, so the default alone must
//! never change a sign-in.

use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   gateway_send::{
      ClientPlatform,
      PlatformSpoof,
      current_platform,
      spoof_platform,
   },
   host::{
      current_user,
      running_on,
   },
   log::{
      Level,
      write,
   },
   settings,
   storage,
   types::Platform as Device,
   ui::{
      Action,
      Choice as Row,
      MenuAction,
      MenuTarget,
      UiError,
      add_menu_action,
      add_status_action,
      toast,
   },
};
use sunbird_sdk::Event;

#[derive(Clone, Copy, PartialEq, Eq, Debug, sunbird_sdk::Choice)]
enum Platform {
   #[choice(value = "windows", label = "Windows")]
   Windows,
   #[choice(value = "macos", label = "macOS")]
   Macos,
   #[choice(value = "linux", label = "Linux")]
   Linux,
   #[choice(value = "web", label = "Web")]
   Web,
   #[choice(value = "android", label = "Android")]
   Android,
   #[choice(value = "ios", label = "iOS")]
   Ios,
   #[choice(value = "embedded", label = "Embedded")]
   Embedded,
   #[choice(value = "playstation", label = "PlayStation")]
   Playstation,
   #[choice(value = "xbox", label = "Xbox")]
   Xbox,
}

impl Platform {
   const ALL: [Self; 9] = [
      Self::Windows,
      Self::Macos,
      Self::Linux,
      Self::Web,
      Self::Android,
      Self::Ios,
      Self::Embedded,
      Self::Playstation,
      Self::Xbox,
   ];

   /// The `os` and `browser` Discord's own clients send, `os` `None` where
   /// the real one stays.
   const fn properties(self) -> (Option<&'static str>, &'static str) {
      match self {
         Self::Windows => (Some("Windows"), "Discord Client"),
         Self::Macos => (Some("Mac OS X"), "Discord Client"),
         Self::Linux => (Some("Linux"), "Discord Client"),
         Self::Web => (Some("Other"), "Discord Web"),
         Self::Android => (Some("Android"), "Discord Android"),
         Self::Ios => (Some("iOS"), "Discord iOS"),
         Self::Embedded => (None, "Discord Embedded"),
         Self::Playstation => (Some("Playstation"), "Discord Embedded"),
         Self::Xbox => (Some("Xbox"), "Discord Embedded"),
      }
   }

   /// How it is saved.
   const fn value(self) -> &'static str {
      match self {
         Self::Windows => "windows",
         Self::Macos => "macos",
         Self::Linux => "linux",
         Self::Web => "web",
         Self::Android => "android",
         Self::Ios => "ios",
         Self::Embedded => "embedded",
         Self::Playstation => "playstation",
         Self::Xbox => "xbox",
      }
   }

   /// How the menu names it.
   const fn label(self) -> &'static str {
      match self {
         Self::Windows => "Windows",
         Self::Macos => "macOS",
         Self::Linux => "Linux",
         Self::Web => "Web",
         Self::Android => "Android",
         Self::Ios => "iOS",
         Self::Embedded => "Embedded",
         Self::Playstation => "PlayStation",
         Self::Xbox => "Xbox",
      }
   }

   fn parse(value: &str) -> Option<Self> {
      Self::ALL
         .into_iter()
         .find(|platform| platform.value() == value)
   }

   /// The one whose `os` and `browser` `presented` carries.
   fn presenting(presented: &ClientPlatform) -> Option<Self> {
      Self::ALL.into_iter().find(|platform| {
         let (os, browser) = platform.properties();
         presented.os.as_deref() == os && presented.browser == browser
      })
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "platform",
      title = "Platform",
      description = "The platform to appear as on Discord, also under Platform in the menu \
                     where you set your status. It is chosen when you sign in: after changing \
                     it, log out and back in. A phone appears as one only after you picked it \
                     on that phone",
      default = Platform::Windows
   )]
   platform: Platform,
}

/// Older builds wrote the menu selection separately from settings.
const LEGACY_CHOSEN: &str = "chosen";
/// Kept once a platform was picked on this device.
const PICKED_HERE: &str = "picked-here";
/// The "Platform: …" row in the menu where you set your status.
const MENU: u32 = 1;
/// The gateway's `READY`, which follows every sign-in.
const READY: u32 = 2;

thread_local! {
   static SPOOF: RefCell<Option<PlatformSpoof>> = const { RefCell::new(None) };
   /// The platform the host was last asked for.
   static ASKED: Cell<Option<Platform>> = const { Cell::new(None) };
   /// The row and what it shows: its label and the pick it marks.
   static ROW: RefCell<Option<((String, Platform), Action)>> = const { RefCell::new(None) };
   static SWITCHED: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

fn save(platform: Platform) {
   settings::set(
      "platform",
      &settings::Value::Text(platform.value().to_owned()),
   );
}

/// What the account in front is signed in as, not a pick which waits for
/// the next sign-in.
fn shown() -> Platform {
   current_platform()
      .as_ref()
      .and_then(Platform::presenting)
      .unwrap_or_else(|| Options::load().platform)
}

/// Whether sign-ins present the saved platform: everywhere but on a phone
/// where none was picked yet.
fn armed() -> bool {
   !matches!(running_on(), Device::Android | Device::Ios) || storage::get(PICKED_HERE).is_some()
}

/// The pick sign-ins present. A phone where none was made yet has none
/// but what the account is signed in as: the default changes nothing there.
fn picked() -> Platform {
   if armed() {
      Options::load().platform
   } else {
      shown()
   }
}

/// Asks the host to present `platform` at every sign-in from now on. The
/// new request is made before the old one is dropped, so the host never
/// sees none.
fn pick(platform: Platform) {
   let (os, browser) = platform.properties();
   let spoof = spoof_platform(&ClientPlatform {
      os:      os.map(str::to_owned),
      browser: browser.to_owned(),
   });
   SPOOF.set(Some(spoof));
   ASKED.set(Some(platform));
   mount_row();
   write(
      Level::Info,
      &format!("platform for sign-ins: {}", platform.label()),
   );
}

/// A pick made by hand, which says when it waits: an account signed in as
/// another platform stays on it until it signs in again. The same pick
/// handed over twice, as a settings change repeats a menu pick, says it once.
fn choose(platform: Platform) {
   // A pick made on this device, which a phone waits for.
   if storage::set(PICKED_HERE, "true").is_err() {
      write(Level::Warn, "the pick is not kept for the next start");
   }
   let again = ASKED.get() == Some(platform);
   pick(platform);
   if again || current_user().is_none() {
      return;
   }
   let Some(signed_in) = current_platform() else {
      return;
   };
   if Platform::presenting(&signed_in) == Some(platform) {
      return;
   }
   // A phone shows two short lines of a toast.
   toast(&format!(
      "{} applies once you log out and back in",
      platform.label()
   ));
}

/// The menu where you set your status gets "Platform: …" under Invisible,
/// its submenu listing every one, on a phone in the account sheet; a build
/// without that menu gets it in the menu on yourself.
fn mount_row() {
   let current = shown();
   let picked = picked();
   // The pick, as the settings page shows it: the row naming another
   // platform than the one picked reads as a pick that was lost.
   let label = if current == picked {
      format!("Platform: {}", picked.label())
   } else {
      format!("Platform: {} (now {})", picked.label(), current.label())
   };
   let shows = (label, picked);
   if ROW.with_borrow(|row| row.as_ref().is_some_and(|(shown, _)| *shown == shows)) {
      return;
   }
   let action = MenuAction {
      row:         Row {
         label:  shows.0.clone(),
         icon:   None,
         danger: false,
      },
      priority:    0,
      conditional: true,
      children:    rows(current, picked),
   };
   // The old row goes first, so the menu never shows two.
   ROW.with_borrow_mut(|row| drop(row.take()));
   let added = add_status_action(MENU, &action).or_else(|err| {
      match err {
         UiError::NotOnThisPlatform => add_menu_action(MENU, MenuTarget::User, &action),
         err => Err(err),
      }
   });
   match added {
      Ok(row) => {
         write(Level::Info, &format!("row: {}", shows.0));
         ROW.set(Some((shows, row)));
      },
      // A build with neither menu: the settings page picks it there.
      Err(UiError::NotOnThisPlatform) => {},
      Err(err) => write(Level::Warn, &format!("no Platform row: {}", err.name())),
   }
}

/// The check mark is on the pick, which says so while it waits for the next
/// sign-in, as does what the account is signed in as until then.
fn rows(current: Platform, picked: Platform) -> Vec<Row> {
   Platform::ALL
      .into_iter()
      .map(|platform| {
         Row {
            label:  if platform == picked && platform == current {
               format!("✓ {}", platform.label())
            } else if platform == picked {
               format!("✓ {} (after re-login)", platform.label())
            } else if platform == current {
               format!("{} (now)", platform.label())
            } else {
               platform.label().to_owned()
            },
            icon:   None,
            danger: false,
         }
      })
      .collect()
}

struct PlatformSpoofer;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [gateway, gateway_send],
   description: "Appear as another platform, like mobile or a console",
   version: "1.0.0",
   author: "DarkPhilosophy",
   // The first loader with the WIT functions this calls.
   min_sunbird: "2026.12.23.0029",
)]
impl Plugin for PlatformSpoofer {
   async fn init() -> Result<(), String> {
      if let Some(legacy) = storage::get(LEGACY_CHOSEN) {
         if let Some(platform) = Platform::parse(legacy.trim().trim_matches('"')) {
            save(platform);
         }
         storage::delete(LEGACY_CHOSEN);
      }
      // Before the client's first request, so a sign-in presents the saved
      // platform from its first step.
      if armed() {
         pick(Options::load().platform);
      } else {
         write(
            Level::Info,
            "platform for sign-ins: the real one, until one is picked on this phone",
         );
      }
      let every = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      SWITCHED.set(Some(
         subscribe(READY, Event::Ready.name(), every)
            .map_err(|_| "could not subscribe to READY".to_owned())?,
      ));
      Ok(())
   }

   /// READY follows every sign-in: the row names what the account signed in
   /// as. The client can hand one READY over twice, which changes nothing
   /// here.
   async fn gateway_event(tag: u32, _payload: &Payload) {
      if tag == READY {
         mount_row();
      }
   }

   async fn account_switched(_user: u64) {
      mount_row();
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      choose(options.platform);
   }

   fn menu_action_visible(tag: u32, _target: MenuTarget, id: u64) -> bool {
      tag == MENU && current_user() == Some(id)
   }

   fn menu_children(tag: u32, _target: MenuTarget, _id: u64) -> Vec<Row> {
      if tag == MENU {
         rows(shown(), picked())
      } else {
         Vec::new()
      }
   }

   async fn menu_action(tag: u32, child: Option<u32>, _target: MenuTarget, id: u64) {
      if current_user() != Some(id) {
         return;
      }
      let picked = child
         .and_then(|at| usize::try_from(at).ok())
         .and_then(|at| Platform::ALL.get(at).copied());
      if let (MENU, Some(platform)) = (tag, picked) {
         save(platform);
         choose(platform);
      }
   }
}

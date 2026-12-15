//! The language Sunbird's mobile settings draw in: the picker's choice, or
//! the phone's own language while following Discord, which on mobile follows
//! the system unless Discord's in-app language overrides it.

use std::{
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicU32,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_runtime::language::{
   self,
   Language,
};
use phoenix_wire::{
   HostCall,
   Value,
};

use crate::host::{
   Field,
   Method,
};

/// How often following re-reads the phone's language, so a change in the
/// system settings applies without a restart.
const PROBE: Duration = Duration::from_secs(10);

/// The newest watcher; starting one retires the rest.
static WATCH: AtomicU32 = AtomicU32::new(0);

/// Discord's in-app language, as its `RnStrings.setLocale` call reported it.
/// It overrides the phone's language while following Discord.
static DISCORD: Mutex<Option<String>> = Mutex::new(None);

/// The phone's language as a locale, like `es_ES`, or `None` when the system
/// does not report one.
#[cfg(target_os = "android")]
fn locale() -> Option<String> {
   crate::discord_update::property(c"persist.sys.locale")
      .or_else(|| crate::discord_update::property(c"ro.product.locale"))
      .or_else(|| {
         let language = crate::discord_update::property(c"ro.product.locale.language")?;
         let region =
            crate::discord_update::property(c"ro.product.locale.region").unwrap_or_default();
         Some(if region.is_empty() {
            language
         } else {
            format!("{language}-{region}")
         })
      })
}

#[cfg(target_os = "ios")]
fn locale() -> Option<String> {
   crate::foundation::locale()
}

/// Discord's in-app language, if its `RnStrings.setLocale` call carried one.
fn discord() -> Option<String> {
   DISCORD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone()
}

/// The locale following draws in: Discord's own language once it has said it,
/// else the phone's.
fn followed() -> Option<String> {
   discord().or_else(locale)
}

/// Whether `head` targets `RnStrings.setLocale`, whose `locale` is the
/// language Discord's own UI draws in.
pub fn wants(head: &[u8]) -> bool {
   let Some((module, method)) = HostCall::target(head) else {
      return false;
   };
   crate::host::table()
      .and_then(|host| host.call(Method::RnStringsSetLocale))
      == Some((module, method))
}

/// Records the locale `RnStrings.setLocale` carried, and redraws the settings
/// when that changes the language while following Discord. Explicit picks
/// stay authoritative.
pub fn observe(frame: &[u8]) {
   let Ok(call) = HostCall::decode(frame) else {
      return;
   };
   let Some(locale) = crate::host::field(&call.args, Field::Locale)
      .and_then(Value::as_str)
      .map(str::to_owned)
   else {
      return;
   };
   let changed = {
      let mut saved = DISCORD.lock().unwrap_or_else(PoisonError::into_inner);
      if saved.as_deref() == Some(locale.as_str()) {
         false
      } else {
         log::info!("language: Discord is set to {locale}");
         *saved = Some(locale);
         true
      }
   };
   if changed
      && language::follows_discord()
      && let Some(locale) = followed()
      && language::set_detected(Language::from_locale(&locale))
   {
      crate::settings::refresh();
   }
}

/// Applies the phone's language now, for a pick that just started following
/// and for the first draw.
pub fn detect_now() {
   if !language::follows_discord() {
      return;
   }
   if let Some(locale) = followed() {
      language::set_detected(Language::from_locale(&locale));
   }
}

/// Keeps the UI in the phone's language while the user follows Discord, and
/// stops as soon as a language is picked.
pub fn watch() {
   let watch = WATCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
   std::thread::spawn(move || {
      loop {
         if WATCH.load(Ordering::Acquire) != watch || !language::follows_discord() {
            return;
         }
         if let Some(locale) = followed()
            && language::set_detected(Language::from_locale(&locale))
         {
            crate::settings::refresh();
         }
         // Sleep in slices so a pick stops the watcher promptly.
         for _ in 0..PROBE.as_millis() / 250 {
            if WATCH.load(Ordering::Acquire) != watch || !language::follows_discord() {
               return;
            }
            std::thread::sleep(Duration::from_millis(250));
         }
      }
   });
}

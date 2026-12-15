//! The language Sunbird's own UI draws in: the user's pick, or Discord's
//! locale while following it.

use std::sync::atomic::{
   AtomicU8,
   Ordering,
};

/// A language Sunbird's own UI ships in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
   English,
   Spanish,
}

impl Language {
   /// The language's own name, for the picker.
   #[must_use]
   pub const fn label(self) -> &'static str {
      match self {
         Self::English => "English",
         Self::Spanish => "Español",
      }
   }

   /// The code `plugins.json` stores for this language.
   const fn code(self) -> &'static str {
      match self {
         Self::English => "en",
         Self::Spanish => "es",
      }
   }

   /// How the choice and the detected locale hold this language.
   const fn signal(self) -> u8 {
      match self {
         Self::English => 1,
         Self::Spanish => 2,
      }
   }

   const fn from_signal(signal: u8) -> Self {
      if signal == Self::Spanish.signal() {
         Self::Spanish
      } else {
         Self::English
      }
   }

   /// The language a locale names, by its first subtag: `es-ES`, `es_419` and
   /// `es` are all Spanish.
   #[must_use]
   pub fn from_locale(locale: &str) -> Self {
      if locale
         .split(['-', '_'])
         .next()
         .is_some_and(|language| language.eq_ignore_ascii_case("es"))
      {
         Self::Spanish
      } else {
         Self::English
      }
   }
}

/// The user's pick: `0` follows Discord, then each [`Language`]'s signal.
static CHOICE: AtomicU8 = AtomicU8::new(0);
/// What Discord's locale named, American English until it is read.
static DETECTED: AtomicU8 = AtomicU8::new(Language::English.signal());

/// The language the UI draws in now.
#[must_use]
pub fn language() -> Language {
   match CHOICE.load(Ordering::Acquire) {
      0 => Language::from_signal(DETECTED.load(Ordering::Acquire)),
      signal => Language::from_signal(signal),
   }
}

/// The language the user picked, or `None` while following Discord.
#[must_use]
pub fn choice() -> Option<Language> {
   match CHOICE.load(Ordering::Acquire) {
      0 => None,
      signal => Some(Language::from_signal(signal)),
   }
}

/// Whether the UI follows Discord's language.
#[must_use]
pub fn follows_discord() -> bool {
   CHOICE.load(Ordering::Acquire) == 0
}

/// Picks the UI language, or follows Discord again, and remembers the choice
/// across restarts.
pub fn set_choice(choice: Option<Language>) {
   CHOICE.store(choice.map_or(0, Language::signal), Ordering::Release);
   if crate::safe_mode() {
      // Saving every choice now would make one plugin-free start permanent,
      // so only the language changes in the file.
      persist_language();
      return;
   }
   if let Some(engine) = crate::engine() {
      engine.save_choices();
   }
}

/// Rewrites only `language` in `plugins.json`, keeping every other key as the
/// JSON it already is.
fn persist_language() {
   use std::collections::BTreeMap;

   use serde_json::{
      Value,
      value::RawValue,
   };

   let Some(state) = crate::state() else {
      return;
   };
   let path = state.choices_path();
   let mut choices = match std::fs::read(&path) {
      Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, Box<RawValue>>>(&bytes) {
         Ok(choices) => choices,
         Err(err) => {
            log::error!("{}: keeping it as it is: {err}", path.display());
            return;
         },
      },
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
      Err(err) => {
         log::error!("{}: {err}", path.display());
         return;
      },
   };
   let value = saved().map_or_else(|| "null".to_owned(), |code| {
      Value::String(code.to_owned()).to_string()
   });
   let Ok(value) = RawValue::from_string(value) else {
      return;
   };
   choices.insert("language".to_owned(), value);
   let Ok(json) = serde_json::to_vec(&choices) else {
      return;
   };
   if let Err(err) = crate::atomic_file::write_if_changed(&path, &json) {
      log::error!("{}: {err}", path.display());
   }
}

/// Records the language Discord is set to, and whether that changed the UI
/// (only while following Discord).
pub fn set_detected(detected: Language) -> bool {
   let before = language();
   DETECTED.store(detected.signal(), Ordering::Release);
   language() != before
}

/// The code `plugins.json` should hold for the current pick.
#[must_use]
pub fn saved() -> Option<&'static str> {
   choice().map(Language::code)
}

/// Applies the pick `plugins.json` holds, before the first settings draw.
/// A code this build does not ship (an older or newer file) follows Discord.
pub(crate) fn load(saved: Option<&str>) {
   let choice = match saved {
      Some(code) if code == Language::English.code() => Language::English.signal(),
      Some(code) if code == Language::Spanish.code() => Language::Spanish.signal(),
      _ => 0,
   };
   CHOICE.store(choice, Ordering::Release);
}

#[cfg(test)]
mod tests {
   use super::Language;

   #[test]
   fn locales_pick_their_language_by_their_first_subtag() {
      assert_eq!(Language::from_locale("es-ES"), Language::Spanish);
      assert_eq!(Language::from_locale("es"), Language::Spanish);
      assert_eq!(Language::from_locale("ES_es"), Language::Spanish);
      assert_eq!(Language::from_locale("en-US"), Language::English);
      assert_eq!(Language::from_locale("fr"), Language::English);
      assert_eq!(Language::from_locale(""), Language::English);
   }
}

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
   Russian,
}

impl Language {
   const ALL: [Self; 3] = [Self::English, Self::Spanish, Self::Russian];

   /// The language's own name, for the picker.
   #[must_use]
   pub const fn label(self) -> &'static str {
      match self {
         Self::English => "English",
         Self::Spanish => "Español",
         Self::Russian => "Русский",
      }
   }

   /// The code `plugins.json` stores for this language.
   const fn code(self) -> &'static str {
      match self {
         Self::English => "en",
         Self::Spanish => "es",
         Self::Russian => "ru",
      }
   }

   /// How the choice and the detected locale hold this language.
   const fn signal(self) -> u8 {
      match self {
         Self::English => 1,
         Self::Spanish => 2,
         Self::Russian => 3,
      }
   }

   fn from_signal(signal: u8) -> Self {
      Self::ALL
         .into_iter()
         .find(|language| language.signal() == signal)
         .unwrap_or(Self::English)
   }

   /// The language a locale names, by its first subtag: `es-ES`, `es_419` and
   /// `es` are all Spanish.
   #[must_use]
   pub fn from_locale(locale: &str) -> Self {
      let code = locale.split(['-', '_']).next().unwrap_or_default();
      Self::ALL
         .into_iter()
         .find(|language| code.eq_ignore_ascii_case(language.code()))
         .unwrap_or(Self::English)
   }
}

/// The same picker order and native language names on desktop and mobile.
pub fn options() -> impl Iterator<Item = (Option<Language>, &'static str)> {
   std::iter::once((None, crate::i18n::t("Follow Discord"))).chain(
      Language::ALL
         .into_iter()
         .map(|language| (Some(language), language.label())),
   )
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
   CHOICE.store(saved_signal(saved), Ordering::Release);
}

fn saved_signal(saved: Option<&str>) -> u8 {
   Language::ALL
      .into_iter()
      .find(|language| Some(language.code()) == saved)
      .map_or(0, Language::signal)
}

#[cfg(test)]
mod tests {
   use super::Language;

   #[test]
   fn locales_pick_their_language_by_their_first_subtag() {
      assert_eq!(Language::from_locale("es-ES"), Language::Spanish);
      assert_eq!(Language::from_locale("es"), Language::Spanish);
      assert_eq!(Language::from_locale("ES_es"), Language::Spanish);
      assert_eq!(Language::from_locale("ru"), Language::Russian);
      assert_eq!(Language::from_locale("ru-RU"), Language::Russian);
      assert_eq!(Language::from_locale("RU_kz"), Language::Russian);
      assert_eq!(Language::from_locale("en-RU"), Language::English);
      assert_eq!(Language::from_locale("rus"), Language::English);
      assert_eq!(Language::from_locale("en-US"), Language::English);
      assert_eq!(Language::from_locale("fr"), Language::English);
      assert_eq!(Language::from_locale(""), Language::English);
   }

   #[test]
   fn picker_choices_round_trip_and_unknown_codes_follow_discord() {
      let options: Vec<_> = super::options().collect();
      assert_eq!(options[0].0, None);
      assert_eq!(options[3], (Some(Language::Russian), "Русский"));
      for language in Language::ALL {
         let signal = super::saved_signal(Some(language.code()));
         assert_ne!(signal, 0);
         assert_eq!(Language::from_signal(signal), language);
      }
      assert_eq!(super::saved_signal(None), 0);
      assert_eq!(super::saved_signal(Some("fr")), 0);
      assert_eq!(super::saved_signal(Some("ru-RU")), 0);
      assert_eq!(Language::from_signal(u8::MAX), Language::English);
   }
}

//! The document picker, toasts, the clipboard and links through Phoenix's own
//! host modules. The chosen file goes to [`crate::settings::picked`] or to a
//! plugin.

use std::time::Duration;

use phoenix_runtime::FilePick;
use phoenix_wire::Value;

use crate::host::{
   self,
   Event,
   Field,
   Method,
};

/// The user takes their time in the picker.
const PICK_TIMEOUT: Duration = Duration::from_mins(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The file the user chose, by name, or `None` when they backed out.
pub type Picked = Result<Option<(String, Vec<u8>)>, String>;

/// Shows `text` briefly at the bottom of the screen.
#[cfg(target_os = "android")]
pub fn toast(text: &str) -> Result<(), String> {
   host::send(
      Method::SystemOverlayToast,
      &[(Field::Text, Value::Str(text.to_owned()))],
      Vec::new(),
   )
   .map_err(|err| err.to_string())
}

/// Shows `text` briefly in a banner at the top of the screen, since iOS
/// Phoenix takes `SystemOverlay.toast` and shows nothing.
#[cfg(target_os = "ios")]
#[expect(
   clippy::unnecessary_wraps,
   reason = "the same signature as Android's, which can fail"
)]
pub fn toast(text: &str) -> Result<(), String> {
   crate::patches::banners::show_banner(
      text.to_owned(),
      None,
      None,
      None,
      TOAST_MS,
      crate::patches::banners::BannerAction::None,
   );
   Ok(())
}

/// About Android's `Toast.LENGTH_SHORT`, 2 s.
#[cfg(target_os = "ios")]
const TOAST_MS: u64 = 2500;

/// Copies `text` to the Android clipboard.
pub fn copy(text: &str) -> Result<(), String> {
   host::send(Method::ClipboardSetString, &[], text.as_bytes().to_vec())
      .map_err(|err| err.to_string())
}

/// Opens the document picker and hands the answer to `then` on its own
/// thread.
pub fn pick(then: fn(Picked)) {
   std::thread::spawn(move || then(pick_file()));
}

/// Waits for the user to pick a file and reads it.
pub fn pick_file() -> Picked {
   let failed = |err: PickError| err.to_string();
   let Some(file) = choose().map_err(failed)? else {
      return Ok(None);
   };
   let bytes = file.read(None, READ_TIMEOUT).map_err(failed)?;
   Ok(Some((file.name.clone(), bytes)))
}

/// The most a plugin gets of a file, which is whole in memory.
const PLUGIN_MOST: u64 = 64 << 20;

/// Waits for the user to pick a file for a plugin and reads it. `None` when
/// they back out.
pub fn pick_for_plugin() -> Result<Option<FilePick>, PickError> {
   let Some(file) = choose()? else {
      return Ok(None);
   };
   let too_large = || Some(FilePick::Unread("the file is over 64 MiB".to_owned()));
   if file.size.is_some_and(|size| size > PLUGIN_MOST) {
      return Ok(too_large());
   }
   let read = file.read(Some(PLUGIN_MOST), READ_TIMEOUT);
   Ok(match read {
      Ok(bytes) => {
         Some(FilePick::Bytes {
            name: file.name.clone(),
            bytes,
         })
      },
      // Not every provider tells a size ahead. The host's own words can hold
      // the file's path.
      Err(PickError::Host(_)) if file.size.is_none() => too_large(),
      Err(_) => Some(FilePick::Unread("the file can't be read".to_owned())),
   })
}

/// Why nothing came of a pick.
#[derive(Debug, flub::Error)]
pub enum PickError {
   #[error(transparent)]
   Call(host::CallError),
   /// In the host's words, which can hold the file's path.
   #[error("{0}")]
   Host(String),
}

impl PickError {
   /// For the log, which holds no path.
   pub const fn told(&self) -> &'static str {
      match self {
         Self::Call(_) => "the picker didn't answer",
         Self::Host(_) => "the picker refused",
      }
   }
}

/// A file the user chose, read only when asked for. The host lets go of it
/// once this drops.
pub struct Chosen {
   handle:   String,
   /// Empty when the provider names no file, so each caller picks its own.
   pub name: String,
   /// How many bytes the provider says it has.
   pub size: Option<u64>,
}

/// Waits for the user to choose a file, `None` when they back out.
pub fn choose() -> Result<Option<Chosen>, PickError> {
   // Without `extensions` the picker takes any type, since pickers often file
   // `.js` under an unexpected MIME type.
   let picked = host::ask(
      Method::MediaPickerPick,
      &[
         (Field::Kind, Value::Str("files".to_owned())),
         (Field::Max, Value::I32(1)),
      ],
      Event::Picked,
      PICK_TIMEOUT,
   )
   .map_err(PickError::Call)?;
   chosen(&picked.args)
}

/// The file a pick was answered with, `None` when the user backed out.
pub fn chosen(picked: &Value) -> Result<Option<Chosen>, PickError> {
   if let Some(error) = text(picked, Field::Error) {
      return Err(PickError::Host(error));
   }
   let Some(Value::Arr(files)) = host::field(picked, Field::Files) else {
      return Ok(None);
   };
   let Some(file) = files.first() else {
      return Ok(None);
   };
   let handle = text(file, Field::Handle)
      .ok_or_else(|| PickError::Host("the picked file has no handle".to_owned()))?;
   Ok(Some(Chosen {
      handle,
      name: text(file, Field::Name).unwrap_or_default(),
      size: host::field(file, Field::Size).and_then(|size| {
         match *size {
            Value::I32(size) => u64::try_from(size).ok(),
            Value::I64(size) => u64::try_from(size).ok(),
            _ => None,
         }
      }),
   }))
}

fn text(args: &Value, field: Field) -> Option<String> {
   host::field(args, field)
      .and_then(Value::as_str)
      .map(str::to_owned)
}

impl Chosen {
   /// Its bytes, waiting up to `wait` for them. The host gives up on a file of
   /// more than `most`.
   pub fn read(&self, most: Option<u64>, wait: Duration) -> Result<Vec<u8>, PickError> {
      let mut args = vec![(Field::Handle, Value::Str(self.handle.clone()))];
      if let Some(most) = most {
         let most = i64::try_from(most).unwrap_or(i64::MAX);
         args.push((Field::MaxBytes, Value::I64(most)));
      }
      let read =
         host::ask(Method::MediaPickerRead, &args, Event::Read, wait).map_err(PickError::Call)?;
      match text(&read.args, Field::Error) {
         Some(error) => Err(PickError::Host(error)),
         None => Ok(read.body),
      }
   }
}

impl Drop for Chosen {
   fn drop(&mut self) {
      let handle = std::mem::take(&mut self.handle);
      let _ = host::send(
         Method::MediaPickerRelease,
         &[(Field::Handles, Value::Arr(vec![Value::Str(handle)]))],
         Vec::new(),
      );
   }
}

/// Opens `url` in the browser over Phoenix's activity.
pub fn open(url: &str) -> Result<(), String> {
   host::send(
      Method::LinkingOpenUrl,
      &[(Field::Url, Value::Str(url.to_owned()))],
      Vec::new(),
   )
   .map_err(|err| err.to_string())
}

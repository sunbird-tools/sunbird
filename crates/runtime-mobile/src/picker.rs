//! The document picker, toasts, the clipboard and links through Phoenix's own
//! host modules. The chosen file goes to [`crate::settings::picked`].

use std::{
   sync::mpsc::RecvTimeoutError,
   time::Duration,
};

use phoenix_runtime::{
   FilePick,
   UiRefusal,
   arguments::Attachment,
   wasm::files::MOBILE_LIMIT,
};
use phoenix_wire::Value;

use crate::{
   host::{
      self,
      Event,
      Field,
      Method,
   },
   patches::menu,
};

/// The user takes their time in the picker.
const PICK_TIMEOUT: Duration = Duration::from_mins(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// The most of a file opened to be sent on, which is whole in memory here but
/// never in the plugin's.
const UPLOAD_LIMIT: usize = 64 << 20;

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
   read_document(None)
      .map(|file| file.map(|file| (file.filename, file.bytes)))
      .map_err(|err| err.to_string())
}

/// The host, not the plugin, names who will receive the document.
pub fn confirm(
   title: &str,
   text: String,
   action: &str,
   active: &dyn Fn() -> bool,
) -> Result<bool, UiRefusal> {
   if !active() {
      return Ok(false);
   }
   let body = menu::SheetBody {
      text,
      monospace: false,
      highlight: false,
   };
   let items = menu::options([(action, false), ("Cancel", false)].into_iter());
   let (answer, close) = menu::open(Some(title.to_owned()), Some(body), items)
      .ok_or(UiRefusal::NotFoundInThisBuild)?;
   match host::wait(&answer, PICK_TIMEOUT, Some(active)) {
      Ok(Some(index)) => Ok(index == 0 && active()),
      Err(RecvTimeoutError::Disconnected) => {
         log::warn!("file picker: could not show the confirmation sheet");
         Err(UiRefusal::NotFoundInThisBuild)
      },
      Ok(None) | Err(RecvTimeoutError::Timeout) => {
         close();
         Ok(false)
      },
   }
}

pub fn pick_for(plugin: &str, active: &dyn Fn() -> bool) -> Result<Option<Attachment>, UiRefusal> {
   document_for(plugin, active, MOBILE_LIMIT)?
      .transpose()
      .map_err(|_| UiRefusal::Failed)
}

/// Like [`pick_for`], but tells why a file can't be read.
pub fn open_for(plugin: &str, active: &dyn Fn() -> bool) -> Result<Option<FilePick>, UiRefusal> {
   Ok(document_for(plugin, active, UPLOAD_LIMIT)?.map(|file| {
      match file {
         Ok(file) => {
            FilePick::Bytes {
               name:  file.filename,
               bytes: file.bytes,
            }
         },
         // The host's own words can hold the file's path.
         Err(Unread::Host(_)) => FilePick::Unread("the file can't be read".to_owned()),
         Err(why @ Unread::Size(_)) => FilePick::Unread(why.to_string()),
      }
   }))
}

/// Why the chosen file was not read.
#[derive(Debug, flub::Error)]
enum Unread {
   #[error("the file is over {} MiB, or its size is unknown", .0 >> 20)]
   Size(usize),
   /// In the host's words.
   #[error("{0}")]
   Host(String),
}

type Document = Result<Attachment, Unread>;

fn document_for(
   plugin: &str,
   active: &dyn Fn() -> bool,
   limit: usize,
) -> Result<Option<Document>, UiRefusal> {
   let message = format!("{plugin} can read the entire file you choose, including its name.");
   if !confirm("Choose a file?", message, "Choose file", active)? {
      return Ok(None);
   }
   let picked = read_document(Some((active, limit)));
   if !active() {
      return Ok(None);
   }
   if picked.is_err() {
      log::warn!("file picker: could not open or read the document");
   }
   Ok(picked.transpose())
}

/// Whose document it is, and the most bytes it may have.
type Asker<'a> = Option<(&'a dyn Fn() -> bool, usize)>;

fn read_document(plugin: Asker<'_>) -> Result<Option<Attachment>, Unread> {
   // Without `extensions` the picker takes any type, since pickers often file
   // `.js` under an unexpected MIME type.
   let Some(picked) = host::ask(
      Method::MediaPickerPick,
      &[
         (Field::Kind, Value::Str("files".to_owned())),
         (Field::Max, Value::I32(1)),
      ],
      Event::Picked,
      PICK_TIMEOUT,
      0,
      plugin.map(|(active, _)| active),
   )
   .map_err(|err| Unread::Host(err.to_string()))? else {
      return Ok(None);
   };
   let result = read_selection(&picked.args, plugin);
   release(handles(&picked.args));
   result
}

fn files(args: &Value) -> &[Value] {
   match host::field(args, Field::Files) {
      Some(Value::Arr(files)) => files,
      _ => &[],
   }
}

pub fn handles(args: &Value) -> Vec<Value> {
   files(args)
      .iter()
      .filter_map(|file| host::field(file, Field::Handle))
      .filter(|handle| handle.as_str().is_some())
      .cloned()
      .collect()
}

pub fn release(handles: Vec<Value>) {
   if !handles.is_empty()
      && let Err(err) = host::send(
         Method::MediaPickerRelease,
         &[(Field::Handles, Value::Arr(handles))],
         Vec::new(),
      )
   {
      log::warn!("file picker: could not release the selection: {err}");
   }
}

fn read_selection(args: &Value, plugin: Asker<'_>) -> Result<Option<Attachment>, Unread> {
   if let Some(error) = host::field(args, Field::Error).and_then(Value::as_str) {
      return Err(Unread::Host(error.to_owned()));
   }
   let Some(file) = files(args).first() else {
      return Ok(None);
   };
   let Some(handle @ Value::Str(_)) = host::field(file, Field::Handle) else {
      return Err(Unread::Host("the picked file has no handle".to_owned()));
   };
   if let Some((_, limit)) = plugin
      && !fits(host::field(file, Field::Size), limit)
   {
      return Err(Unread::Size(limit));
   }
   let Some(read) = host::ask(
      Method::MediaPickerRead,
      &[(Field::Handle, handle.clone())],
      Event::Read,
      READ_TIMEOUT,
      plugin.map_or(usize::MAX, |(_, limit)| limit),
      plugin.map(|(active, _)| active),
   )
   .map_err(|err| Unread::Host(err.to_string()))? else {
      return Ok(None);
   };
   if let Some(error) = host::field(&read.args, Field::Error).and_then(Value::as_str) {
      return Err(Unread::Host(error.to_owned()));
   }
   // Empty when the provider names no file, so each caller picks its own.
   let text = |key| host::field(file, key).and_then(Value::as_str);
   Ok(Some(Attachment {
      filename: text(Field::Name).unwrap_or_default().to_owned(),
      content_type: text(Field::Type).filter(|mime| mime.contains('/'))
         .unwrap_or("application/octet-stream").to_owned(),
      bytes: read.body,
   }))
}

// Refuse oversized documents before the host reads their entire contents.
fn fits(size: Option<&Value>, limit: usize) -> bool {
   let bytes = match size {
      Some(Value::I32(n)) => usize::try_from(*n).ok(),
      Some(Value::I64(n)) => usize::try_from(*n).ok(),
      Some(Value::F64(n)) => {
         let limit = f64::from(u32::try_from(limit).unwrap_or_default());
         return n.fract() == 0.0 && (0.0..=limit).contains(n);
      },
      Some(Value::Str(s)) => s.parse().ok(),
      _ => None,
   };
   bytes.is_some_and(|n| n <= limit)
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

#[cfg(test)]
mod tests {
   use super::*;

   fn fits_plugin(size: Option<&Value>) -> bool {
      fits(size, MOBILE_LIMIT)
   }

   #[test]
   fn an_upload_may_be_larger_and_is_told_its_limit() {
      let size = Value::I64(64 << 20);
      assert!(fits(Some(&size), UPLOAD_LIMIT) && !fits_plugin(Some(&size)));
      assert!(!fits(Some(&Value::I64((64 << 20) + 1)), UPLOAD_LIMIT));
      assert_eq!(
         Unread::Size(UPLOAD_LIMIT).to_string(),
         "the file is over 64 MiB, or its size is unknown"
      );
   }

   #[test]
   fn checks_size_before_reading_a_document_for_a_plugin() {
      assert!(fits_plugin(Some(&Value::I32(0))));
      assert!(fits_plugin(Some(&Value::I64(16_777_216))));
      assert!(fits_plugin(Some(&Value::F64(123.0))));
      assert!(fits_plugin(Some(&Value::Str("123".to_owned()))));
      assert!(!fits_plugin(None));
      for bad in [
         Value::I32(-1),
         Value::I64(16_777_217),
         Value::F64(f64::NAN),
         Value::F64(0.5),
         Value::Str("unknown".to_owned()),
      ] {
         assert!(!fits_plugin(Some(&bad)));
      }
   }
}

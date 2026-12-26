//! Keep extended audio levels local. Read Phoenix's account cache on demand.

mod incoming;
use std::sync::atomic::{
   AtomicU8,
   Ordering,
};

pub use incoming::{
   observe_ready,
   ready,
   response,
   single_owner,
   update,
};

const OFF: u8 = 0;
const UPLOAD_ONLY: u8 = 1;
const HELD: u8 = 2;
const STARTING: u8 = 4;
const ACTIVE: u8 = UPLOAD_ONLY | HELD;
static MODE: AtomicU8 = AtomicU8::new(OFF);

fn set_mode(mode: &AtomicU8, held: bool) {
   if held {
      mode.fetch_or(ACTIVE, Ordering::AcqRel);
   } else {
      // A release before first use leaves sync off. Saved levels can outlive a
      // reload.
      mode.fetch_and(!HELD, Ordering::AcqRel);
   }
}

pub fn available() -> bool {
   crate::ready::available()
      && crate::discord::responses_available()
      && crate::clients::kept()
      && phoenix_runtime::gateway::event("USER_SETTINGS_PROTO_UPDATE").is_some()
}

pub fn prepare(home: &std::path::Path) {
   let _ = incoming::EARLY_FILES.set(home.parent().unwrap_or(home).to_owned());
   MODE.fetch_or(STARTING | UPLOAD_ONLY, Ordering::AcqRel);
}

pub fn started() {
   MODE.fetch_and(!STARTING, Ordering::AcqRel);
}

pub fn enable(held: bool) {
   set_mode(&MODE, held);
}

pub fn active() -> bool {
   merging(MODE.load(Ordering::Acquire))
}

const fn merging(mode: u8) -> bool {
   mode & (HELD | STARTING) != 0
}

pub fn guard_uploads() -> bool {
   MODE.load(Ordering::Acquire) != OFF
}

use phoenix_runtime::native_scale;
#[path = "../../sdk/src/voice_settings.rs"]
mod voice_settings;

use base64::{
   Engine as _,
   engine::general_purpose::{
      STANDARD,
      STANDARD_NO_PAD,
   },
};
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Envelope<'a> {
   #[serde(borrow)]
   settings: &'a RawValue,
}

const MAX: usize = 2 * 1024 * 1024;

fn decode(token: &RawValue) -> Option<(&'static base64::engine::GeneralPurpose, Vec<u8>)> {
   let encoded: String = serde_json::from_str(token.get()).ok()?;
   let codec = if encoded.ends_with('=') {
      &STANDARD
   } else {
      &STANDARD_NO_PAD
   };
   Some((codec, codec.decode(encoded).ok()?))
}

pub enum Upload {
   Keep,
   Replace(Vec<u8>),
}

// Outgoing edits only need the wire path, not unique participant IDs.
// Visit every occurrence, even when protobuf merges repeated submessages.
// The decoded copy is discarded on any error.
fn cap_levels(blob: &mut [u8], path: &[&[u64]]) -> Option<bool> {
   let Some((numbers, rest)) = path.split_first() else {
      let raw = f32::from_le_bytes((&*blob).try_into().ok()?);
      if !raw.is_finite() || raw < 0.0 {
         return None;
      }
      if raw <= native_scale::STOCK_RAW_CAP {
         return Some(false);
      }
      blob.copy_from_slice(&native_scale::STOCK_RAW_CAP.to_le_bytes());
      return Some(true);
   };
   let mut changed = false;
   let mut fields = 0..blob.len();
   while !fields.is_empty() {
      let field = voice_settings::next(blob, &mut fields)?;
      if numbers.contains(&field.number) {
         if field.kind != if rest.is_empty() { 5 } else { 2 } {
            return None;
         }
         changed |= cap_levels(blob.get_mut(field.data)?, rest)?;
      }
   }
   Some(changed)
}

/// None means the upload cannot be checked and must not go out.
pub fn bound(body: &[u8]) -> Option<Upload> {
   if body.len() > MAX {
      return None;
   }
   let envelope: Envelope<'_> = serde_json::from_slice(body).ok()?;
   let (encoding, mut blob) = decode(envelope.settings)?;
   // Audio settings, voice or stream map, entry value, volume.
   if !cap_levels(&mut blob, &[&[16], &[1, 2], &[2], &[2]])? {
      return Some(Upload::Keep);
   }
   replace_settings(body, envelope.settings, &encoding.encode(blob), true).map(Upload::Replace)
}

// Only the borrowed settings token changes. Uploads must retain Content-Length
// even when the original JSON used escapes inside the base64 string.
fn replace_settings(
   body: &[u8],
   token: &RawValue,
   encoded: &str,
   keep_len: bool,
) -> Option<Vec<u8>> {
   let text = token.get();
   let start = (text.as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
   let end = start.checked_add(text.len())?;
   let tail = body.get(end..)?;
   let mut output = Vec::with_capacity(body.len());
   output.extend_from_slice(body.get(..start)?);
   serde_json::to_writer(&mut output, encoded).ok()?;
   if keep_len {
      if output.len() > end {
         return None;
      }
      output.resize(end, b' ');
   }
   if output.len().checked_add(tail.len())? > MAX {
      return None;
   }
   output.extend_from_slice(tail);
   Some(output)
}

#[cfg(test)]
pub mod tests {
   use std::sync::atomic::{
      AtomicU8,
      Ordering,
   };

   use base64::{
      Engine as _,
      engine::general_purpose::{
         STANDARD,
         STANDARD_NO_PAD,
      },
   };
   use serde_json::value::RawValue;

   use super::{
      Envelope,
      OFF,
      STARTING,
      UPLOAD_ONLY,
      Upload,
      bound,
      decode,
      merging,
      set_mode,
   };

   pub(super) fn capped(body: &[u8]) -> Vec<u8> {
      let Some(Upload::Replace(copy)) = bound(body) else {
         panic!("expected a capped copy");
      };
      copy
   }

   pub(super) fn token(body: &[u8]) -> &RawValue {
      serde_json::from_slice::<Envelope<'_>>(body)
         .unwrap()
         .settings
   }

   #[test]
   fn startup_and_release_preserve_the_upload_cap() {
      let mode = AtomicU8::new(OFF);
      set_mode(&mode, false);
      assert_eq!(mode.load(Ordering::Acquire), OFF);
      mode.fetch_or(STARTING | UPLOAD_ONLY, Ordering::AcqRel);
      set_mode(&mode, false);
      assert!(merging(mode.load(Ordering::Acquire)));
      set_mode(&mode, true);
      mode.fetch_and(!STARTING, Ordering::AcqRel);
      assert!(merging(mode.load(Ordering::Acquire)));
      set_mode(&mode, false);
      assert_eq!(mode.load(Ordering::Acquire), UPLOAD_ONLY);
   }

   pub fn envelope(voice: f32, stream: f32) -> Vec<u8> {
      let mut blob = vec![0x82, 1, 36];
      for (tag, raw) in [(10, voice), (18, stream)] {
         blob.extend([tag, 16, 9]);
         blob.extend(1_u64.to_le_bytes());
         blob.extend([18, 5, 21]);
         blob.extend(raw.to_le_bytes());
      }
      format!(
         r#"{{ "other":1.2300, "settings":"{}" }}"#,
         STANDARD.encode(blob)
      )
      .into_bytes()
   }

   #[test]
   fn bound_each_map_independently_without_changing_the_source() {
      for (voice, stream) in [(399.052_46, 80.0), (50.0, 300.0), (399.052_46, 300.0)] {
         let input = envelope(voice, stream);
         let output = capped(&input);
         assert_eq!(output, envelope(voice.min(200.0), stream.min(200.0)));
         assert!(matches!(bound(&output), Some(Upload::Keep)));
         assert_eq!(input, envelope(voice, stream));
      }
   }

   #[test]
   fn mixed_uploads_are_bounded_or_refused_as_a_whole() {
      let body = |raw: f32, truncated: bool| {
         let mut blob = vec![0x08, 7, 0x82, 1, 18, 10, 16, 9];
         blob.extend(1_u64.to_le_bytes());
         blob.extend([18, 5, 21]);
         blob.extend(raw.to_le_bytes());
         blob.extend([0x1A, 2, 42, 43]);
         if truncated {
            blob.pop();
         }
         format!(
            r#"{{"settings":"{}","version":3}}"#,
            STANDARD_NO_PAD.encode(blob)
         )
         .into_bytes()
      };
      assert_eq!(capped(&body(350.0, false)), body(200.0, false));
      assert!(bound(&body(350.0, true)).is_none());
      assert!(matches!(bound(&body(80.0, false)), Some(Upload::Keep)));
   }

   #[test]
   fn repeated_maps_preserve_unrelated_edits_and_cap_every_occurrence() {
      let mixed = |voice, stream| {
         let mut blob = vec![8, 7];
         for pair in [(voice, 80.0), (50.0, stream)] {
            let (_, map) = decode(token(&envelope(pair.0, pair.1))).unwrap();
            blob.extend(map);
         }
         blob.extend([26, 2, 42, 43]);
         format!(r#"{{"settings":"{}","version":3}}"#, STANDARD.encode(blob)).into_bytes()
      };
      assert_eq!(capped(&mixed(350.0, 400.0)), mixed(200.0, 200.0));
      assert!(matches!(bound(&mixed(80.0, 90.0)), Some(Upload::Keep)));
      assert!(bound(&mixed(350.0, f32::NAN)).is_none());
   }

   #[test]
   fn escaped_upload_keeps_the_original_content_length() {
      let mut escaped = String::from_utf8(envelope(350.0, 100.0)).unwrap();
      let prefix = r#""settings":""#;
      let start = escaped.find(prefix).unwrap() + prefix.len();
      escaped.replace_range(
         start..=start,
         &format!("\\u{:04x}", escaped.as_bytes()[start]),
      );
      let copy = capped(escaped.as_bytes());
      assert_eq!(copy.len(), escaped.len());
      assert_eq!(token(&copy).get(), token(&envelope(200.0, 100.0)).get());
   }

   #[test]
   fn invalid_settings_are_refused() {
      assert!(bound(&envelope(f32::NAN, 1.0)).is_none());
      assert!(bound(&envelope(1.0, f32::NAN)).is_none());
      assert!(bound(br#"{"settings":"ggE="}"#).is_none());
      assert!(bound(br#"{"settings":"","settings":""}"#).is_none());
   }
}

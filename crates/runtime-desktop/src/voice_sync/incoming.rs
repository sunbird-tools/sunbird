use std::{
   collections::BTreeMap,
   sync::atomic::{
      AtomicU64,
      Ordering,
   },
};

use base64::Engine as _;
use phoenix_runtime::native_scale::VolumeLimit;
use serde::{
   Deserialize,
   Deserializer,
};
use serde_json::value::RawValue;

use super::{
   Envelope,
   MAX,
   voice_settings::visit,
};

const MULTIPLE: u64 = u64::MAX;
// Only identity survives an event. A second owner disables unscoped merges
// for the process, even if the foreground account switches back.
static OWNER: AtomicU64 = AtomicU64::new(0);

fn observe(owner: &AtomicU64, id: u64) {
   let _ = owner.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
      Some(if old == 0 || old == id { id } else { MULTIPLE })
   });
}

pub fn single_owner() -> Option<u64> {
   let id = OWNER.load(Ordering::Acquire);
   (id != 0 && id != MULTIPLE && crate::clients::single_client()).then_some(id)
}

#[derive(Deserialize)]
struct Ready<'a> {
   #[serde(borrow)]
   user:                User<'a>,
   #[serde(borrow)]
   user_settings_proto: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct User<'a> {
   id: &'a str,
}

/// Whether a settings update is a full snapshot that can drop omitted
/// participants. An absent `partial` field stays conservative (`Unknown`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum UpdateScope {
   Snapshot,
   Partial,
   #[default]
   Unknown,
}

impl UpdateScope {
   const fn restores_omitted(self) -> bool {
      matches!(self, Self::Snapshot)
   }
}

impl<'de> Deserialize<'de> for UpdateScope {
   fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
      Ok(match Option::<bool>::deserialize(deserializer)? {
         Some(false) => Self::Snapshot,
         Some(true) => Self::Partial,
         None => Self::Unknown,
      })
   }
}

#[derive(Deserialize)]
struct Update<'a> {
   #[serde(default, rename = "partial")]
   scope:    UpdateScope,
   #[serde(borrow)]
   settings: Settings<'a>,
}

#[derive(Deserialize)]
struct Settings<'a> {
   r#type: u32,
   #[serde(borrow)]
   proto:  &'a RawValue,
}

fn identify(slot: &AtomicU64, original: &str) -> Option<u64> {
   let source: Ready<'_> = serde_json::from_str(original).ok()?;
   let owner = source.user.id.parse::<u64>().ok()?;
   if owner == 0 || owner == MULTIPLE || owner.to_string() != source.user.id {
      return None;
   }
   observe(slot, owner);
   Some(owner)
}

pub fn observe_ready(original: &str) -> Option<u64> {
   identify(&OWNER, original)
}

pub fn ready(owner: u64, effective: &str) -> Option<String> {
   if effective.len() > MAX {
      return None;
   }
   let data: Ready<'_> = serde_json::from_str(effective).ok()?;
   if data.user.id != owner.to_string() {
      return None;
   }
   let merged = merge(
      effective.as_bytes(),
      data.user_settings_proto?,
      &cached(owner)?,
      UpdateScope::Snapshot,
   )?;
   String::from_utf8(merged).ok()
}

pub fn update(data: &str) -> Option<String> {
   if data.len() > MAX {
      return None;
   }
   let delta: Update<'_> = serde_json::from_str(data).ok()?;
   if delta.settings.r#type != 1 {
      return None;
   }
   let merged = merge_unscoped(
      single_owner()?,
      data.as_bytes(),
      delta.settings.proto,
      delta.scope,
   )?;
   String::from_utf8(merged).ok()
}

pub fn response(owner: u64, snapshot: bool, body: &[u8]) -> Option<Vec<u8>> {
   if body.len() > MAX || single_owner()? != owner {
      return None;
   }
   let data: Envelope<'_> = serde_json::from_slice(body).ok()?;
   let scope = if snapshot {
      UpdateScope::Snapshot
   } else {
      UpdateScope::Partial
   };
   merge_unscoped(owner, body, data.settings, scope)
}

// A second session can appear while reading SQLite or rebuilding the message.
fn merge_unscoped(
   owner: u64,
   body: &[u8],
   token: &RawValue,
   scope: UpdateScope,
) -> Option<Vec<u8>> {
   let merged = merge(body, token, &cached(owner)?, scope)?;
   (single_owner()? == owner).then_some(merged)
}

// READY may precede publication of the runtime State.
pub(super) static EARLY_FILES: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

fn cached(owner: u64) -> Option<Vec<u8>> {
   let files = phoenix_runtime::state()
      .map(phoenix_runtime::State::files_dir)
      .or_else(|| EARLY_FILES.get().cloned())?;
   phoenix_runtime::store::preloaded_for(&files, owner)
}

fn merge(body: &[u8], token: &RawValue, local: &[u8], scope: UpdateScope) -> Option<Vec<u8>> {
   let mut elevated = BTreeMap::new();
   visit(local, |entry| {
      if VolumeLimit::MAX.decode_extended(entry.raw).is_some() {
         elevated.insert(entry.key, entry.raw);
      }
   })?;
   if elevated.is_empty() {
      return None;
   }
   let (codec, mut wire) = super::decode(token)?;
   let mut changes = Vec::new();
   let mut insertions = Vec::new();
   let audio = visit(&wire, |entry| {
      if let Some(raw) = elevated.remove(&entry.key)
         && raw.to_bits() != entry.raw.to_bits()
      {
         if let Some(range) = entry.slot {
            changes.push((range, raw));
         } else {
            insertions.push((entry.map, entry.value, raw));
         }
      }
   })?;
   // Only snapshots can remove a participant by omission.
   if !scope.restores_omitted() {
      elevated.clear();
   }
   if changes.is_empty() && insertions.is_empty() && elevated.is_empty() {
      return None;
   }

   // Existing scalars fit in place. Proto3 omits zeros, so inserting one
   // requires rebuilding its enclosing messages with new length prefixes.
   for (range, raw) in changes {
      wire.get_mut(range)?.copy_from_slice(&raw.to_le_bytes());
   }
   let mut updated = Vec::new();
   let mut cursor = audio.payload.start;
   for (map, value, raw) in insertions {
      updated.extend_from_slice(wire.get(cursor..map.start)?);
      let mut setting = wire.get(value.data.clone())?.to_vec();
      setting.push(0x15);
      setting.extend(raw.to_le_bytes());
      let mut item = wire.get(map.data.start..value.start)?.to_vec();
      append_message(&mut item, 2, &setting)?;
      item.extend_from_slice(wire.get(value.data.end..map.data.end)?);
      append_message(&mut updated, map.number, &item)?;
      cursor = map.data.end;
   }
   if !updated.is_empty() || !elevated.is_empty() {
      updated.extend_from_slice(wire.get(cursor..audio.payload.end)?);
      for (key, raw) in elevated {
         updated.extend([(key.context as u8) << 3 | 2, 16, 0x09]);
         updated.extend(key.user.to_le_bytes());
         updated.extend([0x12, 5, 0x15]);
         updated.extend(raw.to_le_bytes());
      }
      let mut message = wire.get(..audio.tag)?.to_vec();
      append_message(&mut message, 16, &updated)?;
      message.extend_from_slice(wire.get(audio.payload.end..)?);
      wire = message;
   }
   super::replace_settings(body, token, &codec.encode(wire), false)
}

fn append_message(output: &mut Vec<u8>, number: u64, data: &[u8]) -> Option<()> {
   for mut n in [(number << 3) | 2, data.len() as u64] {
      while n >= 128 {
         output.push((n & 127) as u8 | 128);
         n >>= 7;
      }
      output.push(u8::try_from(n).ok()?);
   }
   output.extend_from_slice(data);
   Some(())
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::{
      AtomicU64,
      Ordering,
   };

   use base64::{
      Engine as _,
      engine::general_purpose::STANDARD,
   };
   use phoenix_runtime::native_scale::VolumeLimit;

   use super::{
      Envelope,
      MULTIPLE,
      Ready,
      Update,
      UpdateScope,
      append_message,
      identify,
      merge,
      observe,
      super::tests::{
         capped,
         token,
      },
   };

   fn envelope(data: &[u8]) -> String {
      format!(r#"{{"settings":"{}"}}"#, STANDARD.encode(data))
   }

   fn merge_body(body: &[u8], local: &[u8], scope: UpdateScope) -> Option<Vec<u8>> {
      merge(body, token(body), local, scope)
   }

   fn settings(first: Option<f32>, second: f32, muted: bool) -> Vec<u8> {
      levels(first, second, Some(88.0), muted)
   }

   fn levels(first: Option<f32>, second: f32, stream: Option<f32>, muted: bool) -> Vec<u8> {
      let mut blob = vec![0x82, 1, 0];
      for (tag, id, volume) in [(10, 1_u64, first), (10, 2, Some(second)), (18, 1, stream)] {
         let len = if volume.is_some() { 7 } else { 2 };
         blob.extend([tag, 11 + len, 9]);
         blob.extend(id.to_le_bytes());
         blob.extend([18, len, 8, u8::from(muted)]);
         if let Some(raw) = volume {
            blob.push(21);
            blob.extend(raw.to_le_bytes());
         }
      }
      blob[2] = u8::try_from(blob.len() - 3).unwrap();
      blob
   }

   #[test]
   fn stream_and_voice_with_the_same_id_preserve_only_their_own_boost() {
      for (voice, stream) in [(80.0, 320.0), (250.0, 320.0), (250.0, 90.0)] {
         let local = levels(Some(voice), 100.0, Some(stream), false);
         for remote in [None, Some(50.0)] {
            let incoming = levels(remote, 75.0, remote, true);
            let expected = levels(
               if voice > 200.0 { Some(voice) } else { remote },
               75.0,
               if stream > 200.0 { Some(stream) } else { remote },
               true,
            );
            let body = envelope(&incoming);
            for scope in [
               UpdateScope::Partial,
               UpdateScope::Unknown,
               UpdateScope::Snapshot,
            ] {
               assert_eq!(
                  merge_body(body.as_bytes(), &local, scope).unwrap(),
                  envelope(&expected).as_bytes()
               );
            }
         }
      }
   }

   #[test]
   fn mixed_edits_preserve_unknown_fields_across_length_boundaries() {
      let local = levels(Some(350.0), 300.0, Some(250.0), false);
      let build = |boosted: bool| {
         let mut audio = Vec::new();
         for (tag, id, raw) in [(1, 1_u64, 350.0_f32), (1, 2, 300.0), (2, 1, 250.0)] {
            let mut value = vec![8, 1, 26, 122];
            value.extend([42; 122]);
            if boosted || id == 2 {
               value.push(21);
               value.extend(if boosted { raw } else { 100.0 }.to_le_bytes());
            }
            let mut map = Vec::new();
            append_message(&mut map, 2, &value).unwrap();
            map.push(9);
            map.extend(id.to_le_bytes());
            append_message(&mut audio, tag, &map).unwrap();
         }
         let mut wire = vec![8, 1];
         append_message(&mut wire, 16, &audio).unwrap();
         wire.extend([24, 1]);
         envelope(&wire)
      };
      let input = build(false);
      assert_eq!(
         merge_body(input.as_bytes(), &local, UpdateScope::Partial).unwrap(),
         build(true).as_bytes()
      );
   }

   #[test]
   fn full_snapshot_restores_missing_stream_without_copying_voice_or_mute() {
      let local = levels(Some(80.0), 100.0, Some(320.0), true);
      let mut incoming = settings(Some(50.0), 75.0, false);
      incoming.truncate(43);
      incoming[2] = 40;
      let body = envelope(&incoming);
      assert!(merge_body(body.as_bytes(), &local, UpdateScope::Partial).is_none());
      assert!(merge_body(body.as_bytes(), &local, UpdateScope::Unknown).is_none());
      let merged = merge_body(body.as_bytes(), &local, UpdateScope::Snapshot).unwrap();
      incoming[2] += 18;
      incoming.extend([18, 16, 9]);
      incoming.extend(1_u64.to_le_bytes());
      incoming.extend([18, 5, 21]);
      incoming.extend(320.0_f32.to_le_bytes());
      assert_eq!(merged, envelope(&incoming).as_bytes());
   }

   #[test]
   fn late_enable_knows_the_owner_even_without_settings_at_login() {
      let slot = AtomicU64::new(0);
      assert_eq!(identify(&slot, r#"{"user":{"id":"11"}}"#), Some(11));
      assert_eq!(identify(&slot, r#"{"user":{"id":"012"}}"#), None);
      assert_eq!(slot.load(Ordering::Acquire), 11);
      assert_eq!(identify(&slot, r#"{"user":{"id":"12"}}"#), Some(12));
      observe(&slot, 11);
      assert_eq!(slot.load(Ordering::Acquire), MULTIPLE);
   }

   #[test]
   fn all_sources_preserve_only_elevated_voice_and_accept_remote_mute() {
      let raw = VolumeLimit::MAX.max_raw();
      let local = settings(Some(raw), 100.0, false);
      let expected = STANDARD.encode(settings(Some(raw), 75.0, true));
      for remote in [None, Some(0.0), Some(200.0)] {
         let encoded = STANDARD.encode(settings(remote, 75.0, true));
         let rest = format!(r#"{{ "settings":"{encoded}", "version":3 }}"#);
         let ready = format!(r#"{{"user":{{"id":"11"}},"user_settings_proto":"{encoded}"}}"#);
         let delta = format!(r#"{{"settings":{{"type":1,"proto":"{encoded}"}},"partial":true}}"#);
         let reply: Envelope<'_> = serde_json::from_str(&rest).unwrap();
         let startup: Ready<'_> = serde_json::from_str(&ready).unwrap();
         let change: Update<'_> = serde_json::from_str(&delta).unwrap();
         for (body, token) in [
            (&rest, reply.settings),
            (&ready, startup.user_settings_proto.unwrap()),
            (&delta, change.settings.proto),
         ] {
            let result = merge(body.as_bytes(), token, &local, UpdateScope::Partial).unwrap();
            assert_eq!(result, body.replace(&encoded, &expected).as_bytes());
            let stock = settings(Some(200.0), 0.0, false);
            assert!(merge(body.as_bytes(), token, &stock, UpdateScope::Snapshot).is_none());
            assert!(merge(body.as_bytes(), token, &local[..5], UpdateScope::Snapshot).is_none());
         }
      }
   }

   #[test]
   fn only_snapshots_restore_absent_users_and_only_their_volume() {
      let raw = 399.052_46_f32;
      let local = settings(Some(raw), 100.0, true);
      let mut stream_only = settings(Some(1.0), 2.0, false);
      stream_only.drain(3..43);
      stream_only[2] = 20;
      for input in [vec![8, 1], stream_only] {
         let body = envelope(&input);
         assert!(merge_body(body.as_bytes(), &local, UpdateScope::Partial).is_none());
         assert!(merge_body(body.as_bytes(), &local, UpdateScope::Unknown).is_none());
         let result = merge_body(body.as_bytes(), &local, UpdateScope::Snapshot).unwrap();
         assert!(merge_body(&result, &local, UpdateScope::Snapshot).is_none());
         let mut expected = input;
         if expected.len() == 2 {
            expected.extend([0x82, 1, 18]);
         } else {
            expected[2] += 18;
         }
         expected.extend([10, 16, 9]);
         expected.extend(1_u64.to_le_bytes());
         expected.extend([18, 5, 21]);
         expected.extend(raw.to_le_bytes());
         assert_eq!(result, envelope(&expected).as_bytes());
         let sent = capped(&result);
         assert_eq!(sent.len(), result.len());
         assert_eq!(merge_body(&sent, &local, UpdateScope::Partial), Some(result));
      }
   }

   #[test]
   fn update_scope_keeps_absent_partial_conservative() {
      let full: Update<'_> =
         serde_json::from_str(r#"{"settings":{"type":1,"proto":"AA=="},"partial":false}"#).unwrap();
      let partial: Update<'_> =
         serde_json::from_str(r#"{"settings":{"type":1,"proto":"AA=="},"partial":true}"#).unwrap();
      let absent: Update<'_> =
         serde_json::from_str(r#"{"settings":{"type":1,"proto":"AA=="}}"#).unwrap();
      let null: Update<'_> =
         serde_json::from_str(r#"{"settings":{"type":1,"proto":"AA=="},"partial":null}"#).unwrap();
      assert_eq!(full.scope, UpdateScope::Snapshot);
      assert!(full.scope.restores_omitted());
      assert_eq!(partial.scope, UpdateScope::Partial);
      assert!(!partial.scope.restores_omitted());
      assert_eq!(absent.scope, UpdateScope::Unknown);
      assert!(!absent.scope.restores_omitted());
      assert_eq!(null.scope, UpdateScope::Unknown);
      assert!(!null.scope.restores_omitted());
      assert!(
         serde_json::from_str::<Update<'_>>(
            r#"{"settings":{"type":1,"proto":"AA=="},"partial":1}"#
         )
         .is_err()
      );
   }
}

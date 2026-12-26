//! Audio entries of `PreloadedUserSettings`. Range offsets refer to the
//! original blob so the transport can edit a copy without reserializing it.

use std::{
   collections::HashSet,
   ops::Range,
};

/// Separate protobuf maps can contain the same user ID.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Context {
   Voice  = 1,
   Stream = 2,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct VolumeKey {
   pub context: Context,
   pub user:    u64,
}

pub struct Field {
   pub start:  usize,
   pub number: u64,
   pub kind:   u8,
   pub data:   Range<usize>,
}

pub struct VolumeSpan {
   #[allow(dead_code, reason = "only runtime-desktop rewrites the audio field")]
   pub tag:     usize,
   pub payload: Range<usize>,
}

pub struct VolumeEntry {
   pub key:   VolumeKey,
   pub raw:   f32,
   #[allow(dead_code, reason = "only runtime-desktop edits wire entries")]
   pub slot:  Option<Range<usize>>,
   #[allow(dead_code, reason = "only runtime-desktop edits wire entries")]
   pub map:   Field,
   #[allow(dead_code, reason = "only runtime-desktop edits wire entries")]
   pub value: Field,
}

struct MapEntry {
   user:  u64,
   value: Field,
}

fn varint(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
   let mut value = 0;
   for shift in (0..64).step_by(7) {
      let byte = *bytes.get(*cursor)?;
      *cursor += 1;
      if shift == 63 && byte > 1 {
         return None;
      }
      value |= u64::from(byte & 127) << shift;
      if byte < 128 {
         return Some(value);
      }
   }
   None
}

pub fn next(bytes: &[u8], remaining: &mut Range<usize>) -> Option<Field> {
   let slice = bytes.get(..remaining.end)?;
   let cursor = &mut remaining.start;
   let tag = *cursor;
   let key = varint(slice, cursor)?;
   let number = key >> 3;
   if !(1..=0x1FFF_FFFF).contains(&number) {
      return None;
   }
   let kind = (key & 7) as u8;
   let len = match kind {
      0 => {
         varint(slice, cursor)?;
         0
      },
      1 => 8,
      2 => usize::try_from(varint(slice, cursor)?).ok()?,
      5 => 4,
      _ => return None,
   };
   let start = *cursor;
   *cursor = start.checked_add(len)?;
   (*cursor <= slice.len()).then_some(Field {
      start: tag,
      number,
      kind,
      data: start..*cursor,
   })
}

fn entry(bytes: &[u8], mut fields: Range<usize>) -> Option<MapEntry> {
   let mut user = None;
   let mut value = None;
   while !fields.is_empty() {
      let field = next(bytes, &mut fields)?;
      match field.number {
         1 if field.kind == 1 && user.is_none() => {
            user = Some(u64::from_le_bytes(bytes.get(field.data)?.try_into().ok()?));
         },
         2 if field.kind == 2 && value.is_none() => value = Some(field),
         1 | 2 => return None,
         _ => {},
      }
   }
   Some(MapEntry {
      user:  user.filter(|&id| id != 0)?,
      value: value?,
   })
}

/// A missing scalar means zero. A missing participant never generates a visit.
/// Return the audio field's tag offset and payload, or an insertion point at
/// EOF. Callers must discard all edits if validation fails anywhere in the
/// message.
pub fn visit(bytes: &[u8], mut read: impl FnMut(VolumeEntry)) -> Option<VolumeSpan> {
   let mut root = 0..bytes.len();
   let mut audio = None;
   while !root.is_empty() {
      let field = next(bytes, &mut root)?;
      if field.number == 16
         && (field.kind != 2
            || audio
               .replace(VolumeSpan {
                  tag:     field.start,
                  payload: field.data,
               })
               .is_some())
      {
         return None;
      }
   }
   let mut users = HashSet::new();
   let end = bytes.len();
   let span = audio.unwrap_or(VolumeSpan {
      tag:     end,
      payload: end..end,
   });
   let mut audio_fields = span.payload.clone();
   while !audio_fields.is_empty() {
      let field = next(bytes, &mut audio_fields)?;
      let context = match field.number {
         1 => Context::Voice,
         2 => Context::Stream,
         _ => continue,
      };
      if field.kind != 2 {
         return None;
      }
      let map_entry = entry(bytes, field.data.clone())?;
      let mut setting = map_entry.value.data.clone();
      let key = VolumeKey {
         context,
         user: map_entry.user,
      };
      if !users.insert(key) {
         return None;
      }
      let mut slot = None;
      while !setting.is_empty() {
         let item = next(bytes, &mut setting)?;
         if item.number == 2 && (item.kind != 5 || slot.replace(item.data).is_some()) {
            return None;
         }
      }
      let raw = match &slot {
         Some(range) => f32::from_le_bytes(bytes.get(range.clone())?.try_into().ok()?),
         None => 0.0,
      };
      if !raw.is_finite() || raw < 0.0 {
         return None;
      }
      read(VolumeEntry {
         key,
         raw,
         slot,
         map: field,
         value: map_entry.value,
      });
   }
   Some(span)
}

//! MP4 and request formatting used by Discord clip uploaders.

/// Discord's clip `uuid` box: 24-byte big-endian size (`0x18`), `"uuid"`, and
/// `a1c85299-3346-4db8-88f0-83f57a75a5ef`. Discord's own uploader strips any
/// local metadata after the UUID and sends this 24-byte box at the end of the
/// MP4.
const MARKER: &[u8; 24] =
   b"\x00\x00\x00\x18uuid\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF";
/// The 16-byte clip UUID inside [`MARKER`].
const CLIP_UUID: &[u8; 16] = b"\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF";
/// What the upload is reserved as, which the PUT has to repeat.
pub const MP4: &str = "video/mp4";

/// Where the clip marker may sit among the MP4's top-level boxes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarkerPlacement {
   /// Keep an existing clip marker anywhere in the file.
   Anywhere,
   /// Ensure there's a clip marker at the end of the file.
   End,
}

/// Whether `bytes` start with the `ftyp` box of an MP4. `QuickTime` movies and
/// HEIC photos start with one too, naming other brands.
#[must_use]
pub fn is_mp4(bytes: &[u8]) -> bool {
   bytes
      .first_chunk()
      .and_then(|size| bytes.get(4..u32::from_be_bytes(*size) as usize))
      .and_then(|ftyp| ftyp.strip_prefix(b"ftyp"))
      .is_some_and(|brands| {
         // The second word is a version.
         brands
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(at, brand)| {
               at != 1
                  && (brand.starts_with(b"iso")
                     || brand.starts_with(b"mp4")
                     || brand == b"avc1"
                     || brand == b"M4V ")
            })
      })
}

/// `ms` since the Unix epoch as Discord's client writes a time, like
/// `2026-01-02T03:04:05.678Z`.
#[must_use]
pub fn timestamp(ms: u64) -> String {
   let seconds = ms / 1000;
   // Days to a civil date, after Howard Hinnant's `civil_from_days`.
   let days = seconds / 86_400 + 719_468;
   let (era, day_of_era) = (days / 146_097, days % 146_097);
   let year_of_era =
      (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
   let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
   let shifted = (5 * day_of_year + 2) / 153;
   let day_of_month = day_of_year - (153 * shifted + 2) / 5 + 1;
   let month = if shifted < 10 {
      shifted + 3
   } else {
      shifted - 9
   };
   let year = year_of_era + era * 400 + u64::from(month <= 2);
   format!(
      "{year:04}-{month:02}-{day_of_month:02}T{:02}:{:02}:{:02}.{:03}Z",
      seconds / 3600 % 24,
      seconds / 60 % 60,
      seconds % 60,
      ms % 1000
   )
}

/// `text` as one segment of a path.
#[must_use]
pub fn segment(text: &str) -> String {
   text
      .bytes()
      .map(|byte| {
         if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            char::from(byte).to_string()
         } else {
            format!("%{byte:02X}")
         }
      })
      .collect()
}

/// Ensures `bytes` contains Discord's top-level clip `uuid` box. Strips any
/// trailing metadata payload from an existing trailing clip box so it matches
/// Discord's own uploader.
pub fn stamp_mp4(bytes: &mut Vec<u8>, placement: MarkerPlacement) {
   let mut at = 0usize;
   while let Some(header) = bytes.get(at..at + 8) {
      let raw_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
      let kind = &header[4..8];
      let (box_len, header_len) = match raw_size {
         0 => {
            if kind == b"uuid" && bytes.get(at + 8..at + 24) == Some(CLIP_UUID.as_slice()) {
               bytes.truncate(at);
               break;
            }
            // A real top-level box extending to EOF would swallow an appended
            // marker unless its length is fixed first.
            if kind.iter().all(u8::is_ascii_graphic)
               && let Ok(len) = u32::try_from(bytes.len() - at)
            {
               bytes[at..at + 4].copy_from_slice(&len.to_be_bytes());
            }
            break;
         },
         1 => {
            let Some(ext) = bytes.get(at + 8..at + 16) else {
               break;
            };
            let ext_len = u64::from_be_bytes([
               ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            let Ok(len) = usize::try_from(ext_len) else {
               break;
            };
            (len, 16usize)
         },
         size => (size as usize, 8usize),
      };
      let Some(end) = at.checked_add(box_len) else {
         break;
      };
      if box_len < header_len || end > bytes.len() {
         break;
      }
      if kind == b"uuid" && bytes[at + header_len..end].starts_with(CLIP_UUID) {
         if end == bytes.len() && box_len == MARKER.len() && header_len == 8 {
            return;
         }
         if end == bytes.len() {
            bytes.truncate(at);
            break;
         }
         if placement == MarkerPlacement::Anywhere {
            return;
         }
      }
      at = end;
   }
   if !bytes.ends_with(MARKER) {
      // Growing the usual way doubles it, and a plugin's memory never shrinks.
      bytes.reserve_exact(MARKER.len());
      bytes.extend_from_slice(MARKER);
   }
}

#[cfg(test)]
mod tests {
   use super::{
      MARKER,
      MarkerPlacement,
      stamp_mp4,
   };

   #[test]
   fn handles_a_marker_before_the_last_box() {
      let original = [MARKER.as_slice(), b"\0\0\0\x08mdat"].concat();
      let mut bytes = original.clone();
      stamp_mp4(&mut bytes, MarkerPlacement::Anywhere);
      assert_eq!(bytes, original);

      stamp_mp4(&mut bytes, MarkerPlacement::End);
      assert_eq!(bytes, [original.as_slice(), MARKER].concat());
      let stamped = bytes.clone();
      stamp_mp4(&mut bytes, MarkerPlacement::End);
      assert_eq!(bytes, stamped);
   }
}

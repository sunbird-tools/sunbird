//! The protobuf reader for the settings messages Discord keeps in its cache
//! and serves from its API.

/// One field of a protobuf message, by its wire type.
pub enum Field<'a> {
   Varint(u64),
   Bytes(&'a [u8]),
   Fixed,
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
   let mut value = 0;
   for shift in (0..64).step_by(7) {
      let (&byte, rest) = bytes.split_first()?;
      *bytes = rest;
      value |= u64::from(byte & 0x7F) << shift;
      if byte & 0x80 == 0 {
         return Some(value);
      }
   }
   None
}

/// The fields of a protobuf message by number, or `None` when it is cut short
/// or uses a group, which no settings message does.
#[must_use]
pub fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
   let mut out = Vec::new();
   while !bytes.is_empty() {
      let key = varint(&mut bytes)?;
      let field = match key & 7 {
         0 => Field::Varint(varint(&mut bytes)?),
         1 => {
            bytes = bytes.get(8..)?;
            Field::Fixed
         },
         2 => {
            let len = usize::try_from(varint(&mut bytes)?).ok()?;
            let (value, rest) = bytes.split_at_checked(len)?;
            bytes = rest;
            Field::Bytes(value)
         },
         5 => {
            bytes = bytes.get(4..)?;
            Field::Fixed
         },
         _ => return None,
      };
      out.push((key >> 3, field));
   }
   Some(out)
}

/// The last length-delimited field `number` of `proto`, the one a reader
/// keeps.
#[must_use]
pub fn message(proto: &[u8], number: u64) -> Option<&[u8]> {
   fields(proto)?
      .into_iter()
      .rev()
      .find_map(|(found, field)| match field {
         Field::Bytes(bytes) if found == number => Some(bytes),
         _ => None,
      })
}

//! Chat reads standard emoji by name. The picker prefers sheets but falls
//! back to the same pictures when the asset table has no matching sheet.

use phoenix_hook::image::Image;

use crate::{
   Found,
   index::Index,
   locate::abi::{
      Abi,
      Arg,
   },
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EmojiArt {
   pub func:   usize,
   names:      usize,
   table:      usize,
   pub count:  usize,
   /// Length words of the sheet names in the asset URL table.
   pub sheets: [usize; 15],
}

// Start and end in the concatenated names, offset in a compressed block,
// block number and image length.
const ROW: usize = 20;

impl EmojiArt {
   pub fn names<'a>(&self, image: &'a Image<'_>) -> impl Iterator<Item = &'a str> {
      (0..self.count).map_while(move |index| {
         let row = self.table + index * ROW;
         let start = image.read_u32(row)? as usize;
         let end = image.read_u32(row + 4)? as usize;
         std::str::from_utf8(image.read(self.names + start, end.checked_sub(start)?)?).ok()
      })
   }
}

fn index(ix: &Index<'_>, names: usize) -> Found<usize> {
   // The index follows the names. The first two are five bytes each, with
   // the second image starting where the first ends in block zero.
   let bytes = ix
      .image
      .segments
      .iter()
      .find_map(|s| s.bytes.get(names.checked_sub(s.addr)?..))
      .ok_or("the emoji names are in no segment")?;
   let prefix = [0, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
   let tables = memchr::memmem::find_iter(&bytes[..bytes.len().min(512 << 10)], &prefix)
      .map(|offset| names + offset)
      .filter(|&at| {
         ix.image.read_u32(at + ROW) == Some(5)
            && ix.image.read_u32(at + ROW + 4) == Some(10)
            && ix.image.read_u32(at + ROW + 8) == ix.image.read_u32(at + 16)
      })
      .collect();
   crate::only(tables, "emoji index")
}

pub fn locate(ix: &Index<'_>) -> Found<EmojiArt> {
   let hits = ix.text(b"1f0041f0cf1f170");
   let &[names] = hits.as_slice() else {
      return Err(format!("{} emoji name lists", hits.len()));
   };
   let table = index(ix, names)?;
   let mut end = 0;
   let mut count = 0;
   while count < 16_384 {
      let row = table + count * ROW;
      let Some(next) = ix.image.read_u32(row + 4) else {
         break;
      };
      if ix.image.read_u32(row) != Some(end)
         || next <= end
         || next - end > 128
         || next as usize > table - names
      {
         break;
      }
      end = next;
      count += 1;
   }
   if count < 3000 || table - names - end as usize > 4096 {
      return Err(format!("unexpected emoji index ({count} names)"));
   }
   // The small binary search and the image reader immediately after it
   // both load this index. Only the latter builds the returned vector.
   let readers = ix.flat_loaders(table..table + ROW);
   let func = readers
      .iter()
      .filter(|f| {
         (480..=1536).contains(&f.size())
            && readers
               .iter()
               .any(|s| s.size() < 384 && s.start < f.start && f.start - s.start <= 384)
      })
      .map(|f| f.start)
      .collect::<Vec<_>>();
   let &[func] = func.as_slice() else {
      return Err(format!("{} emoji readers", func.len()));
   };
   Abi::sret(&[Arg::Ptr, Arg::Scalar]).check(ix, "the emoji reader", func)?;
   // It is only reached through its trait. A helper others share is called.
   let callers = ix.func(func)?.callers().len();
   if callers != 0 {
      return Err(format!("the emoji reader has {callers} direct callers"));
   }
   let mut sheets = ix
      .strs()
      .iter()
      .filter_map(|&slot| {
         if !(15..=21).contains(&slot.len) || !ix.str_of(slot).starts_with("spritesheet-") {
            return None;
         }
         let url = ix.image.read_usize(slot.slot + 16)?;
         (ix.image.read(url, 8)? == b"https://").then_some(slot.slot + 8)
      })
      .collect::<Vec<_>>();
   sheets.sort_unstable();
   if !sheets.windows(2).all(|pair| pair[1] - pair[0] == 32) {
      return Err("emoji sheets are not consecutive".to_owned());
   }
   Ok(EmojiArt {
      func,
      names,
      table,
      count,
      sheets: sheets
         .try_into()
         .map_err(|s: Vec<_>| format!("{} emoji sheets", s.len()))?,
   })
}

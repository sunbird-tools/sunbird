//! Mana's Lottie icons, for element rules' icon colors.
//!
//! A `LottieIcon` packs its color into an RGBA8 tint, captures it in the
//! closure its `Leaf` renders through, and that closure rasterizes the frame
//! with the tint and draws it as an image, so no paint function sees a color.
//! The closure is the one `lottie_icon.rs` function nothing calls directly:
//! slot 4 of its `dyn Fn` vtable, whose size slot gives its captures' size.
//! The tint is the first 4-byte field it reads from its captures.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
   },
};

const ICON: &str = "mana-gpui/src/components/lottie_icon.rs";
/// The most captures a hook copies.
pub const MOST_CAPTURES: usize = 0x200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LottieTint {
   /// `(ret, captures, window, cx)`, rendering one frame of the icon.
   pub paint:    usize,
   /// The captures' size.
   pub captures: usize,
   /// Where in them the tint sits, R in its low byte.
   pub tint:     usize,
}

pub fn lottie_tint(ix: &Index<'_>) -> Found<LottieTint> {
   // arm64 returns the closure's element through x8, which element rules'
   // hooks do not keep.
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("Lottie icons are recolored on x86-64 only".to_owned());
   }
   let found = ix
      .source(ICON)
      .filter(|func| func.callers().iter().next().is_none())
      .iter()
      .filter_map(|func| Some((func.start, captures(ix, func)?)))
      .collect::<Vec<_>>();
   let [(paint, captures)] = found[..] else {
      return Err(format!("{} uncalled {ICON} closures, expected one", found.len()));
   };
   let tint = tint(ix, &ix.func(paint)?)?;
   if tint % 4 != 0 || tint + 4 > captures {
      return Err(format!("tint +{tint:#x} does not fit captures of {captures:#x} bytes"));
   }
   Ok(LottieTint {
      paint,
      captures,
      tint,
   })
}

/// The captures' size, from the `dyn Fn` vtable holding `func` in slot 4.
fn captures(ix: &Index<'_>, func: &Func<'_>) -> Option<usize> {
   let width = ix.image.pointer_width;
   let sizes = ix
      .image
      .pointers_to(func.start)
      .into_iter()
      .filter_map(|slot| {
         let vtable = slot.checked_sub(4 * width)?;
         let size = ix.image.read_usize(vtable + width)?;
         let align = ix.image.read_usize(vtable + 2 * width)?;
         (align.is_power_of_two() && align <= 16 && size > 0 && size <= MOST_CAPTURES)
            .then_some(size)
      })
      .collect::<Vec<_>>();
   match sizes[..] {
      [size, ..] if sizes.iter().all(|&other| other == size) => Some(size),
      _ => None,
   }
}

/// The offset of the first 4-byte load from the captures, following moves
/// of their pointer.
fn tint(ix: &Index<'_>, func: &Func<'_>) -> Found<usize> {
   let first = ix.isa.arg(1).ok_or("no captures argument")?;
   let mut holding = 1u32 << first;
   for step in func.head(48) {
      match step.op {
         Op::Move { dst, src } if holding & (1 << src) != 0 => holding |= 1 << dst,
         Op::Load {
            base,
            offset,
            size: 4,
            ..
         } if holding & (1 << base) != 0 => {
            return usize::try_from(offset).map_err(|_| format!("tint at {offset}"));
         },
         _ => holding &= !step.writes,
      }
   }
   Err(format!("{:#x} reads no 4-byte field of its captures", func.start))
}

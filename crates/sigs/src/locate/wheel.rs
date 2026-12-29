//! The mouse wheel's distance per line in the message list and the DM list,
//! which `wheel-line-height` makes GPUI's own line height.
//!
//! GPUI's scrolling boxes, like Settings, turn a wheel's lines into pixels
//! with `Window::line_height()`, the root text style's line height in pixels,
//! so they follow Discord's zoom. The message list (`mana-gpui`'s
//! `virtual_list`) and the DM list (its `wheel_glide`) use a fixed 53/3 px per
//! line instead, Chromium's 53 px per
//! notch on Linux, where GPUI reports a notch as 3 lines. They glide when the
//! lines are whole notches (a multiple of 3). Otherwise the list scrolls a
//! fixed `step` px per line at once and the glide leaves the event to GPUI.
//!
//! Both handlers take `(self, &ScrollWheelEvent, phase, &mut Window, &mut
//! App)` and load the 53/3 from one `f64` constant no other code reads.

use phoenix_hook::{
   arm64::Insn,
   image::Format,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
   },
};

/// Why a build other than Linux reports no wheel handlers: other platforms
/// take another branch of the handlers, with other distances.
pub const LINUX_ONLY: &str = "Linux only";

/// What the handlers scroll per line of a whole notch.
pub const PER_LINE: f64 = 53.0 / 3.0;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Wheel {
   /// The message list's handler.
   pub list:        usize,
   /// `wheel_glide`'s handler, the DM list's, when this build has it.
   pub glide:       Option<usize>,
   /// The `f64` [`PER_LINE`] both handlers load.
   pub per_line:    usize,
   /// The list's px per line for lines that are not whole notches, which it
   /// scrolls at once (20 on build 459899112).
   pub step:        Option<f64>,
   /// `Window::line_height(&Window) -> f32`.
   pub line_height: usize,
}

pub fn wheel(ix: &Index<'_>) -> Found<Wheel> {
   if ix.image.format != Format::Elf {
      return Err(LINUX_ONLY.to_owned());
   }
   let f64_at = |at: usize| {
      ix.image
         .read(at, 8)
         .and_then(|bytes| bytes.try_into().ok())
         .map(f64::from_le_bytes)
   };
   let per_line_of = |func: &Func<'_>| {
      func
         .steps()
         .iter()
         .filter_map(|step| constant(step.op))
         .find(|&at| f64_at(at) == Some(PER_LINE))
   };
   let list = ix
      .source("virtual_list/scroll.rs")
      .filter(|func| per_line_of(func).is_some())
      .one("message list wheel handler")?;
   let per_line = per_line_of(&list).ok_or("no 53/3 px per wheel line")?;
   let glide = ix
      .source("components/wheel_glide.rs")
      .filter(|func| per_line_of(func) == Some(per_line))
      .one("wheel glide handler")
      .ok()
      .map(|func| func.start);
   let steps = list.steps();
   // The list multiplies other lines by `-step`, its one negative constant.
   let mut negative = steps
      .iter()
      .filter_map(|step| {
         fmov_f64(step)
            .or_else(|| constant(step.op).and_then(f64_at))
      })
      .filter(|&value| value < -1.0 && value > -100.0 && value.fract() == 0.0)
      .collect::<Vec<_>>();
   negative.dedup();
   let step = match negative.as_slice() {
      [value] => Some(-value),
      _ => None,
   };
   Ok(Wheel {
      list: list.start,
      glide,
      per_line,
      step,
      line_height: if ix.isa == Isa::Aarch64 {
         line_height_arm64(ix)?
      } else {
         line_height(ix, notch_round(ix, &steps)?)?
      },
   })
}

/// The address of the constant `op` loads.
const fn constant(op: Op) -> Option<usize> {
   match op {
      Op::Global {
         target,
         store: false,
      }
      | Op::VecGlobal { target, .. } => Some(target),
      _ => None,
   }
}

/// The value an arm64 `fmov d, #imm` holds.
fn fmov_f64(step: &Step) -> Option<f64> {
   let Native::Arm64(Insn::Other(word)) = step.native else {
      return None;
   };
   (word & 0xFFE0_1FE0 == 0x1E60_1000).then(|| {
      let imm = u64::from(word >> 13 & 0xFF);
      let exponent = if imm & 0x40 == 0 { 0x400 } else { 0x3FC } | (imm >> 4 & 3);
      f64::from_bits((imm >> 7) << 63 | exponent << 52 | (imm & 0xF) << 48)
   })
}

/// The x86-64 `round` the notch test calls once it divided the lines by 3.0.
fn notch_round(ix: &Index<'_>, steps: &[Step]) -> Found<usize> {
   let three = 3.0_f32.to_le_bytes();
   steps
      .iter()
      .skip_while(|step| {
         constant(step.op).and_then(|at| ix.image.read(at, 4)) != Some(three.as_slice())
      })
      .find_map(|step| {
         match step.op {
            Op::Call(callee) => Some(callee),
            _ => None,
         }
      })
      .ok_or_else(|| "the wheel handler's notch test did not decode".to_owned())
}

/// `Window::line_height`: it reads the rem size off a `SmallVec` of overrides
/// (`cmp len, 9` for its eight inline slots) and tail calls `round` on
/// `TextStyle::line_height_in_pixels`.
fn line_height(ix: &Index<'_>, round: usize) -> Found<usize> {
   let mut found = ix
      .call_sites(round)
      .into_iter()
      .filter_map(|site| ix.function(site))
      .filter(|func| {
         let steps = func.steps();
         steps.iter().any(|step| step.op == Op::Jump(round))
            && steps
               .iter()
               .any(|step| matches!(step.op, Op::Cmp { value: 9, .. }))
      })
      .map(|func| func.start)
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   crate::one("Window::line_height", &found)
}

/// [`line_height`] on arm64, which rounds in place with `frinta s`. The rem
/// size overrides are the `SmallVec` whose length sits 0x20 bytes past its
/// eight `f32` slots.
fn line_height_arm64(ix: &Index<'_>) -> Found<usize> {
   /// Past the 84 instructions of build 2498's.
   const BODY: usize = 120;
   let rounds = |step: &Step| {
      matches!(step.native, Native::Arm64(Insn::Other(word)) if word & 0xFFFF_FC00 == 0x1E26_4000)
   };
   ix.heads(BODY, |body| {
      let reads = |from: Reg, at: isize| {
         body.iter().any(|step| {
            matches!(step.op, Op::Load { base, offset, size: 8, .. }
               if (base, offset) == (from, at))
         })
      };
      body.iter().any(rounds)
         && body.iter().any(|step| step.op == Op::Ret)
         && body.iter().enumerate().any(|(index, step)| {
            matches!(step.op, Op::Load { reg: len, base, offset, size: 8 }
               if reads(base, offset - 0x20)
                  && reads(base, offset - 0x18)
                  && body[index..].iter().any(
                     |step| matches!(step.op, Op::Cmp { reg, value: 8, .. } if reg == len),
                  ))
         })
   })
   .one("Window::line_height")
   .map(|func| func.start)
}

#[cfg(test)]
mod tests {
   use super::fmov_f64;
   use crate::index::test_image;

   #[test]
   fn fmov_immediates_decode() {
      // fmov d9, #20.0; fmov d1, #-20.0; fmov d0, #0.5; fmov s0, #3.0
      let words = [0x1E66_9009, 0x1E76_9001, 0x1E6C_1000, 0x1E21_1000];
      let values = test_image::arm64(&words, |ix| {
         ix.function(test_image::BASE)
            .map(|func| func.steps().iter().map(fmov_f64).collect::<Vec<_>>())
      });
      assert_eq!(values, Some(vec![Some(20.0), Some(-20.0), Some(0.5), None]));
   }
}

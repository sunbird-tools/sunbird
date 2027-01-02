//! How Discord's rich-text editors break their text into lines.

use iced_x86::Mnemonic;
use phoenix_hook::arm64::Insn;

use super::{
   Expr,
   trace,
   unique,
   x86_insn,
};
use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Native,
      Op,
      Reg,
      Step,
      Value,
   },
   locate::{
      memory_operand,
      x86_memory,
   },
};

/// What a draft's lines come from. The functions take Rust's own calling
/// convention, which these arguments share with C's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct RichTextLines {
   /// `fn(&mut Cache, &Key, &mut Window) -> Rc<Layout>`, which lays out the
   /// text of `Key` unless `Cache` has the layout of an equal one.
   pub layout:     usize,
   /// The text in `Key`, its address and then its length.
   pub text:       usize,
   /// How wide `Key` lets a line get, an `f32` in pixels.
   pub width:      usize,
   /// How many lines `Layout` has, and three `f32`s in pixels: how high a line
   /// is, what is between two of them and what is added to all of them. Both
   /// from the `Rc`'s own address.
   pub count:      usize,
   pub heights:    usize,
   /// `fn(&Text, end, start) -> f32`, where the text up to the byte `end`
   /// ends, left of the spaces before it. While a line from the byte `start`
   /// is filled, `layout` asks it for each `end` the line could break at.
   pub end:        usize,
   /// The two calls of `fn(&mut Graphemes) -> Option<&str>`, the next
   /// character, with which a word longer than a line is taken apart: for the
   /// first one on the line and for each one after it.
   pub characters: [usize; 2],
}

pub fn locate(ix: &Index<'_>) -> Found<RichTextLines> {
   let graphemes = ix.source("/src/grapheme.rs");
   let found = ix
      .source("rich_text/layout.rs")
      .into_iter()
      .filter_map(|f| breaks_lines(ix, &f, &graphemes));
   unique(found, "rich-text line breaking")
}

fn breaks_lines(ix: &Index<'_>, f: &Func<'_>, graphemes: &Funcs<'_>) -> Option<RichTextLines> {
   let calls = f.calls_at();
   let next = calls
      .iter()
      .filter(|(_, callee)| graphemes.iter().any(|f| f.start == *callee))
      .collect::<Vec<_>>();
   // One detour stands in for both, so they have to reach the same function.
   let &[&(first, character), &(after, same)] = next.as_slice() else {
      return None;
   };
   if character != same {
      return None;
   }
   let mut ends = calls.iter().map(|&(_, callee)| callee).collect::<Vec<_>>();
   ends.sort_unstable();
   ends.dedup();
   ends.retain(|&callee| {
      ix.func(callee)
         .is_ok_and(|callee| only_from(&callee, f) && skips_spaces(&callee) && adds_f32(&callee))
   });
   let &[end] = ends.as_slice() else {
      return None;
   };
   let layout = f.callers().one("rich-text layout cache").ok()?;
   let measured = layout.callers().into_iter().filter_map(|caller| {
      let steps = caller.flat_steps();
      let width = width(ix, &steps, layout.start)?;
      let (count, heights) = heights(ix, &steps, layout.start)?;
      Some((width, count, heights))
   });
   let (width, count, heights) = unique(measured, "rich-text measuring").ok()?;
   Some(RichTextLines {
      layout: layout.start,
      text: text(ix, &layout, f.start).ok()?,
      width,
      count,
      heights,
      end,
      characters: [first, after],
   })
}

fn only_from(f: &Func<'_>, caller: &Func<'_>) -> bool {
   let callers = f.flat_callers();
   callers.len() == 1 && callers.iter().all(|f| f.start == caller.start)
}

/// Whether `f` tells spaces from other characters, U+1680 among them.
fn skips_spaces(f: &Func<'_>) -> bool {
   const OGHAM_SPACE: u64 = 0x1680;
   f.steps().iter().any(|step| {
      matches!(
         step.op,
         Op::Cmp {
            value: OGHAM_SPACE,
            ..
         } | Op::Imm {
            value: OGHAM_SPACE,
            ..
         }
      )
   })
}

/// Whether `f` adds up `f32`s, which measuring a text takes and telling one
/// character from another does not.
fn adds_f32(f: &Func<'_>) -> bool {
   f.steps().iter().any(|step| {
      match step.native {
         Native::X86(mnemonic) => mnemonic == Mnemonic::Addss,
         // fadd s, s, s
         Native::Arm64(Insn::Other(word)) => word & 0xFFE0_FC00 == 0x1E20_2800,
         _ => false,
      }
   })
}

/// Where the key, the second argument of `layout`, keeps the text it gives
/// `lines` as an address and a length after another argument, which is not
/// where `lines` returns to: arm64 has it in a register of its own. A masked
/// text comes from elsewhere.
fn text(ix: &Index<'_>, layout: &Func<'_>, lines: usize) -> Found<usize> {
   let key = ix.isa.arg(1).map_or(Expr::Unknown, Expr::Arg);
   let mut found = Vec::new();
   trace(ix, &layout.flat_steps(), |step, regs| {
      if step.op != Op::Call(lines) {
         return;
      }
      let given = |n| ix.isa.arg(n).map_or(Expr::Unknown, |reg| regs.get(reg));
      if let (Expr::Field(from, text, 8), Expr::Field(also, len, 8)) = (given(1), given(2))
         && *from == key
         && *also == key
         && len == text + 8
      {
         found.extend(usize::try_from(text));
      }
   });
   unique(found, "rich-text key's text")
}

/// The width a measuring closure writes into the key it holds before it calls
/// `layout` with it, which is the only `f32` it writes until then.
fn width(ix: &Index<'_>, closure: &[Step], layout: usize) -> Option<usize> {
   let this = ix.isa.arg(0).map_or(Expr::Unknown, Expr::Arg);
   let mut stored = Vec::new();
   let mut found = None;
   trace(ix, closure, |step, regs| {
      if let Some((base, offset)) = stores_f32(ix, step)
         && let Some(at) = within(regs.get(base).offset(offset), &this)
      {
         stored.push(at);
      }
      if step.op == Op::Call(layout)
         && let Some(key) = ix.isa.arg(1).and_then(|reg| within(regs.get(reg), &this))
      {
         found = Some((stored.clone(), key));
      }
   });
   let (mut stored, key) = found?;
   stored.dedup();
   let &[at] = stored.as_slice() else {
      return None;
   };
   usize::try_from(at - key).ok()
}

/// Where a measuring closure reads what makes the text's height from the
/// layout it asked for: `count * line + (count - 1) * between + added`.
fn heights(ix: &Index<'_>, closure: &[Step], layout: usize) -> Option<(usize, usize)> {
   let call = closure
      .iter()
      .position(|step| step.op == Op::Call(layout))?;
   let made = Expr::Arg(ix.isa.ret());
   let mut words = Vec::new();
   let mut floats = Vec::new();
   trace(ix, &closure[call + 1..], |step, regs| {
      if let Some((base, offset, size, many)) = reads(ix, step)
         && let Some(at) = within(regs.get(base).offset(offset), &made)
      {
         let each = (0..many).map(|n| at + n * isize::from(size));
         match size {
            8 => words.extend(each),
            4 => floats.extend(each),
            _ => {},
         }
      }
   });
   floats.sort_unstable();
   floats.dedup();
   let count = words.into_iter().max()?;
   let &[line, between, added] = floats.as_slice() else {
      return None;
   };
   (count < line && between == line + 4 && added == line + 8)
      .then(|| Some((usize::try_from(count).ok()?, usize::try_from(line).ok()?)))?
}

/// `(base, offset, size, many)` of what `step` reads.
fn reads(ix: &Index<'_>, step: &Step) -> Option<(Reg, isize, u8, isize)> {
   match step.op {
      Op::Load {
         base, offset, size, ..
      }
      | Op::VecLoad {
         base, offset, size, ..
      } => Some((base, offset, size, 1)),
      Op::LoadPair {
         base, offset, size, ..
      }
      | Op::VecLoadPair {
         base, offset, size, ..
      } => Some((base, offset, size, 2)),
      _ => {
         let (base, offset, size) = memory_operand(&x86_insn(ix, step)?)?;
         Some((base, offset, u8::try_from(size).ok()?, 1))
      },
   }
}

fn within(at: Expr, base: &Expr) -> Option<isize> {
   match at {
      Expr::Offset(of, by) if *of == *base => Some(by),
      _ => None,
   }
}

fn stores_f32(ix: &Index<'_>, step: &Step) -> Option<(Reg, isize)> {
   match step.op {
      Op::VecStore {
         base,
         offset,
         size: 4,
         ..
      }
      | Op::Store {
         base,
         offset,
         size: 4,
         value: Value::Reg(_),
      } => Some((base, offset)),
      _ if matches!(step.native, Native::X86(Mnemonic::Movss | Mnemonic::Movd)) => {
         x86_memory(ix, step).map(|(base, offset, _)| (base, offset))
      },
      _ => None,
   }
}

//! [`DivLayoutHook`], the function every `Div` runs before its base style is
//! read, and the layout of the `ElementId` it reads.
//!
//! `Div` reaches `Element::request_layout` through
//! `Drawable<Div>::request_layout` (`gpui-pre/src/element.rs`), which the
//! layout tree calls once per element per frame. `.id(..)` wraps the `Div` in
//! `Stateful`, a second element type with its own copy of that wrapper (one
//! function for both where the linker folds identical code). Only that one
//! sees an element id. It builds the element's `GlobalElementId` from
//! `Interactivity.element_id`, then requests the layout with the `Style`
//! `Interactivity::compute_style` builds from `base_style`. A detour on it
//! runs before that style is read, and the same `Div` object paints later from
//! the same `base_style`, so a write there covers layout and paint.
//!
//! Everything is read from the binary: the plain wrapper, which anchors the
//! stateful one, from the `request_layout` slot of the `Drawable` vtable
//! `Div::child::<Div>` builds, the `Div` offset
//! from that vtable's `inner_element`, the `Interactivity` field offsets from
//! the loads and compares the body makes, and the `ElementId` layout from its
//! clone and the function that prints its variant names.

use iced_x86::{
   Decoder,
   DecoderOptions,
   Instruction,
   Mnemonic,
   OpKind,
   Register,
};

use phoenix_hook::image::Format;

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
      flow,
   },
   locate::{
      arg_offset,
      gpui::Gpui,
      gpui_layout::{
         DivLayout,
         GpuiLayout,
         gpui_layouts,
      },
      regs_of,
      seeded_steps,
   },
};

/// The tag byte a `SharedString` carries when its bytes sit behind an `Arc`,
/// the case a locator has to distinguish when reading an element id.
const SHARED_STRING_ARC: u64 = 0x19;

/// A `SharedString`'s size: the tag byte, then the pointer and length words.
const SHARED_STRING_LEN: usize = 24;

/// `Drawable`'s `request_layout` in a `dyn ElementObject` vtable: after the
/// drop, size and alignment words and `inner_element`, in the trait's
/// declaration order.
const REQUEST_LAYOUT_SLOT: usize = 0x20;

/// How far past the element id load the compare against `None` sits.
const CLONE_REACH: usize = 8;

/// Every variant name `ElementId` has, in its declaration order.
const VARIANT_NAMES: &[&str] = &[
   "View",
   "Integer",
   "Name",
   "Uuid",
   "FocusHandle",
   "NamedInteger",
   "Path",
   "CodeLocation",
   "NamedChild",
   "OpaqueId",
];

/// `ElementId` as this build lays it out.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ElementIdLayout {
   /// The whole enum, tag and padding included.
   pub size:          usize,
   /// The tag a `None` carries, read off the compare before the clone.
   pub none:          u8,
   /// `ElementId::Name`.
   pub name:          u8,
   /// `ElementId::NamedInteger`.
   pub named_integer: u8,
   /// Where `Name`'s `SharedString` starts, from the start of the enum.
   pub name_string:   usize,
   /// Where `NamedInteger`'s `u64` sits.
   pub named_value:   usize,
   /// Where `NamedInteger`'s `SharedString` sits.
   pub named_string:  usize,
}

/// Where a `Div`'s base style and element id are, and how to hook it.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct DivLayoutHook {
   /// `Drawable<Stateful<Div>>::request_layout`, called once per frame for
   /// every `Div` that `.id(..)` wrapped, with the `Drawable` in the first
   /// argument. A plain `Div` has no id, so no rule can reach it.
   pub stateful:      usize,
   /// `Div`'s offset in the `Drawable` the hook receives.
   pub element:       usize,
   /// `Div.interactivity`, the `Box<Interactivity>` handle in the `Div`.
   pub interactivity: usize,
   /// `Interactivity.element_id`, the `Option<ElementId>`, from the start of
   /// the `Interactivity` box.
   pub element_id:    usize,
   /// `Interactivity.base_style`, the `Box<StyleRefinement>`.
   pub base_style:    usize,
   pub id:            ElementIdLayout,
}

/// The jump table of a `movsxd reg, [base + tag * 4]; add reg, base; jmp reg`
/// dispatch: the table's address and the arm each tag jumps to.
fn jump_table(ix: &Index<'_>, func: &Func<'_>, entries: usize) -> Option<(usize, Vec<usize>)> {
   let mut found = Vec::new();
   for step in func.steps() {
      let Op::Addr { target, .. } = step.op else {
         continue;
      };
      let Some(bytes) = ix.image.read(target, entries * 4) else {
         continue;
      };
      let arms = bytes
         .as_chunks::<4>()
         .0
         .iter()
         .map(|entry| {
            let rel = i32::from_le_bytes(*entry);
            let arm = target.wrapping_add_signed(isize::try_from(rel).ok()?);
            (func.start..func.end).contains(&arm).then_some(arm)
         })
         .collect::<Option<Vec<_>>>();
      if let Some(arms) = arms {
         found.push((target, arms));
      }
   }
   let [table] = found.as_slice() else {
      return None;
   };
   Some(table.clone())
}

/// The bounds of each arm, in tag order.
fn arm_bounds(func: &Func<'_>, arms: &[usize]) -> Vec<(usize, usize)> {
   arms
      .iter()
      .map(|&arm| {
         let end = arms
            .iter()
            .copied()
            .filter(|&next| next > arm)
            .min()
            .unwrap_or(func.end);
         (arm, end)
      })
      .collect()
}

/// The variant name a jump table arm prints, if it prints one.
fn arm_name(ix: &Index<'_>, func: &Func<'_>, arm: usize, end: usize) -> Option<&'static str> {
   for step in func.steps() {
      if step.at < arm || step.at >= end {
         continue;
      }
      let Op::Addr { target, .. } = step.op else {
         continue;
      };
      let mut best: Option<&'static str> = None;
      for name in VARIANT_NAMES {
         if ix.image.read(target, name.len()) == Some(name.as_bytes())
            && best.is_none_or(|best| name.len() > best.len())
         {
            best = Some(name);
         }
      }
      if best.is_some() {
         return best;
      }
   }
   None
}

/// Whether `found` names each `ElementId` variant exactly once, the only shape
/// in which a tag read off the dispatch table identifies a variant.
fn names_every_variant(found: &[(u8, &'static str)]) -> bool {
   found.len() == VARIANT_NAMES.len()
      && VARIANT_NAMES
         .iter()
         .all(|name| found.iter().filter(|(_, text)| *text == *name).count() == 1)
}

/// The tag each `ElementId` variant carries, from a function that prints the
/// variant names. The three copies this build has agree, so the only table
/// that names every variant exactly once wins.
fn element_id_names(ix: &Index<'_>) -> Found<Vec<(u8, &'static str)>> {
   let literal = ix
      .text(b"NamedChild")
      .into_iter()
      .flat_map(|hit| ix.loaders(hit..hit + 1))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let mut tables = literal
      .into_iter()
      .filter_map(|start| {
         let func = ix.func(start).ok()?;
         let (_, arms) = jump_table(ix, &func, VARIANT_NAMES.len())?;
         let mut found = Vec::new();
         for (tag, (arm, end)) in arm_bounds(&func, &arms).into_iter().enumerate() {
            found.push((u8::try_from(tag).ok()?, arm_name(ix, &func, arm, end)?));
         }
         names_every_variant(&found).then_some(found)
      })
      .collect::<Vec<_>>();
   tables.sort_unstable();
   tables.dedup();
   let [found] = tables.as_slice() else {
      return Err(format!("ElementId names matched {} tables", tables.len()));
   };
   Ok(found.clone())
}

/// The x86-64 general-purpose registers in [`Reg`] numbering.
const GPR64: [Register; 16] = [
   Register::RAX,
   Register::RCX,
   Register::RDX,
   Register::RBX,
   Register::RSP,
   Register::RBP,
   Register::RSI,
   Register::RDI,
   Register::R8,
   Register::R9,
   Register::R10,
   Register::R11,
   Register::R12,
   Register::R13,
   Register::R14,
   Register::R15,
];

/// `step` decoded again in full, for the operands [`Op`] does not keep.
fn decode(ix: &Index<'_>, step: &Step) -> Option<Instruction> {
   let bytes = ix.image.read(step.at, usize::from(step.len))?;
   let insn = Decoder::with_ip(64, bytes, step.at as u64, DecoderOptions::NONE).decode();
   (!insn.is_invalid()).then_some(insn)
}

/// Whether `register` is the 64-bit register `reg` names.
fn is_reg(register: Register, reg: Reg) -> bool {
   GPR64.get(usize::from(reg)) == Some(&register)
}

/// The registers that carry the clone's source argument where the tag
/// dispatch jumps into an arm.
///
/// The code before the first arm has to run straight into the dispatch, so
/// what reaches every arm is exactly what it left behind, and the dispatch has
/// to be the `ElementId` tag indexing `table`:
///
/// ```text
/// movzx tag, byte [source]
/// lea   base, [table]
/// movsxd rel, [base + tag * 4]
/// add   rel, base
/// jmp   rel
/// ```
///
/// Anything else means the table might not be indexed by the tag, or some arm
/// could be entered with a different value in those registers, so the arms
/// are not read at all.
fn dispatch_carriers(ix: &Index<'_>, steps: &[Step], table: usize, arms: &[usize]) -> Option<u32> {
   let source = ix.isa.arg(1)?;
   let first = arms.iter().copied().min()?;
   let prologue = &steps[..steps.iter().position(|step| step.at >= first)?];
   let (_, straight) = prologue.split_last()?;
   if straight
      .iter()
      .any(|step| flow::calls(step) || matches!(step.op, Op::Jump(_) | Op::Branch(_) | Op::Ret))
   {
      return None;
   }
   let [setup @ .., tag_load, table_load, entry_load, add, dispatch] = prologue else {
      return None;
   };
   let before = flow::follow_from(ix.isa, setup, 1 << source, |_, _| {});
   let Op::Load {
      reg: tag,
      base,
      offset: 0,
      size: 1,
   } = tag_load.op
   else {
      return None;
   };
   let Op::Addr {
      reg: table_reg,
      target,
   } = table_load.op
   else {
      return None;
   };
   let Op::LoadIndexed {
      reg: rel,
      base: indexed,
      index,
      scale: 4,
      offset: 0,
      size: 4,
   } = entry_load.op
   else {
      return None;
   };
   if before & 1 << base == 0
      || target != table
      || indexed != table_reg
      || index != tag
      || rel == table_reg
      || tag == table_reg
   {
      return None;
   }
   let add = decode(ix, add)?;
   let jump = decode(ix, dispatch)?;
   let adds_base = add.mnemonic() == Mnemonic::Add
      && add.op0_kind() == OpKind::Register
      && add.op1_kind() == OpKind::Register
      && is_reg(add.op0_register(), rel)
      && is_reg(add.op1_register(), table_reg);
   let jumps_there = jump.mnemonic() == Mnemonic::Jmp
      && jump.op0_kind() == OpKind::Register
      && is_reg(jump.op0_register(), rel);
   if !adds_base || !jumps_there {
      return None;
   }
   let carriers = flow::follow_from(ix.isa, straight, 1 << source, |_, _| {});
   (carriers != 0).then_some(carriers)
}

/// What still carries the source at each step, on every path from
/// `steps[entry]` where `carriers` hold it.
///
/// A must-analysis over the function's own jumps and branches: a register
/// carries the source at a step only if it does on every path that reaches
/// the step, so a restore on one path cannot vouch for another path that
/// replaced the register. `None` marks steps no path from `entry` reaches.
/// A `ret`, an indirect jump, or a jump out of the function ends a path. Only
/// registers are tracked, so a value parked on the stack is lost.
fn carried_on_every_path(
   ix: &Index<'_>,
   steps: &[Step],
   entry: usize,
   carriers: u32,
) -> Vec<Option<u32>> {
   let index_of = |at: usize| steps.binary_search_by_key(&at, |step| step.at).ok();
   let mut state = vec![None::<u32>; steps.len()];
   let Some(slot) = state.get_mut(entry) else {
      return state;
   };
   *slot = Some(carriers);
   let mut work = vec![entry];
   while let Some(index) = work.pop() {
      let Some(mask) = state[index] else {
         continue;
      };
      let step = &steps[index];
      let alias = match step.op {
         Op::Move { dst, src } if mask & 1 << src != 0 => Some(dst),
         _ => None,
      };
      let mut out = mask & !step.writes;
      if let Some((reg, _)) = step.writeback {
         out &= !(1 << reg);
      }
      if flow::calls(step) {
         out &= !ix.isa.caller_saved();
      }
      if let Some(dst) = alias {
         out |= 1 << dst;
      }
      let fall = (index + 1 < steps.len()).then_some(index + 1);
      let next: [Option<usize>; 2] = match step.op {
         Op::Ret => [None, None],
         Op::Jump(target) => [index_of(target), None],
         Op::Branch(target) => [index_of(target), fall],
         _ if matches!(step.native, Native::X86(Mnemonic::Jmp)) => [None, None],
         _ => [fall, None],
      };
      for next in next.into_iter().flatten() {
         let merged = state[next].map_or(out, |seen| seen & out);
         if state[next] != Some(merged) {
            state[next] = Some(merged);
            work.push(next);
         }
      }
   }
   state
}

/// Every distinct `SharedString` and integer offset one `ElementId` clone arm
/// reads through the source: the `SharedString` where the payload tag is
/// compared with 0x19, the integer where eight bytes are loaded.
///
/// Each read counts only if the source is in its base register on every path
/// from the arm's entry, where `carriers` hold it.
fn clone_arm(
   ix: &Index<'_>,
   steps: &[Step],
   carriers: u32,
   arm: usize,
) -> (Vec<usize>, Vec<usize>) {
   let (mut strings, mut values) = (Vec::new(), Vec::new());
   let Ok(entry) = steps.binary_search_by_key(&arm, |step| step.at) else {
      return (strings, values);
   };
   let state = carried_on_every_path(ix, steps, entry, carriers);
   for (step, mask) in steps.iter().zip(&state) {
      let Some(mask) = *mask else {
         continue;
      };
      let holds = |reg: Reg| mask & 1 << reg != 0;
      match step.op {
         Op::CmpMem {
            base,
            offset,
            size: 1,
            value: SHARED_STRING_ARC,
         } if holds(base) => strings.extend(usize::try_from(offset).ok()),
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if holds(base) => values.extend(usize::try_from(offset).ok()),
         _ => {},
      }
   }
   for found in [&mut strings, &mut values] {
      found.sort_unstable();
      found.dedup();
   }
   (strings, values)
}

/// The one offset an arm reads for `what`, or why there is not exactly one.
fn one_offset(found: &[usize], what: &str) -> Found<usize> {
   match found {
      [one] => Ok(*one),
      [] => Err(format!("{what} not found")),
      _ => Err(format!("{what} is read at {found:#x?}")),
   }
}

/// Whether `start` is `ElementId`'s clone: a tag dispatch over every variant
/// whose arms copy a `SharedString`.
fn is_element_id_clone(ix: &Index<'_>, start: usize) -> bool {
   ix.func(start).is_ok_and(|func| {
      jump_table(ix, &func, VARIANT_NAMES.len()).is_some()
         && func.steps().iter().any(|step| {
            matches!(step.op, Op::CmpMem {
               size: 1,
               value: SHARED_STRING_ARC,
               ..
            })
         })
   })
}

/// [`ElementIdLayout`] from the clone function, the variant names, and the
/// `None` tag the caller tested.
#[expect(
   clippy::similar_names,
   reason = "the fields are named after the ElementId variants they belong to"
)]
fn element_id_layout(
   ix: &Index<'_>,
   clone: usize,
   none: u8,
   names: &[(u8, &'static str)],
) -> Found<ElementIdLayout> {
   let tag = |wanted: &str| -> Found<u8> {
      let mut tags = names
         .iter()
         .filter(|(_, text)| *text == wanted)
         .map(|&(tag, _)| tag);
      let Some(tag) = tags.next() else {
         return Err(format!("ElementId has no {wanted}"));
      };
      if tags.next().is_some() {
         return Err(format!("ElementId names {wanted} twice"));
      }
      Ok(tag)
   };
   let name = tag("Name")?;
   let named = tag("NamedInteger")?;
   let func = ix.func(clone)?;
   let (table, arms) =
      jump_table(ix, &func, VARIANT_NAMES.len()).ok_or("ElementId clone has no table")?;
   let func_steps = func.steps();
   let carriers = dispatch_carriers(ix, &func_steps, table, &arms)
      .ok_or("ElementId clone does not dispatch on its tag through the table")?;
   // `None` is a niche past every variant tag; one that lands on a variant
   // would make the detour skip that variant's ids as if they were absent.
   if usize::from(none) < VARIANT_NAMES.len() {
      return Err(format!(
         "ElementId None tag {none:#x} collides with a variant"
      ));
   }
   let arm = |tag: u8| -> Found<usize> {
      arms
         .get(usize::from(tag))
         .copied()
         .ok_or_else(|| "ElementId tag out of the table".to_owned())
   };
   // `Name` only needs its string; its arm may read the string's own words as
   // integers, which say nothing about a field. `NamedInteger` needs both.
   let (name_strings, _) = clone_arm(ix, &func_steps, carriers, arm(name)?);
   let name_string = one_offset(&name_strings, "ElementId::Name's SharedString")?;
   let (named_strings, named_values) = clone_arm(ix, &func_steps, carriers, arm(named)?);
   let named_string = one_offset(&named_strings, "ElementId::NamedInteger's SharedString")?;
   let named_value = one_offset(&named_values, "ElementId::NamedInteger's integer")?;
   if named_value == named_string {
      return Err("ElementId::NamedInteger has no integer apart from its string".to_owned());
   }
   // Only stores through the return slot measure the enum; the cold unwind
   // blocks at the end of the function store to the stack. The clone copies
   // the slot into a callee-saved register before it dispatches on the tag.
   let arg0 = ix.isa.arg(0).ok_or("no first argument register")?;
   let dest = func_steps
      .iter()
      .find_map(|step| {
         match step.op {
            Op::Move { dst, src } if src == arg0 => Some(dst),
            _ => None,
         }
      })
      .unwrap_or(arg0);
   let mut size = 0;
   for step in &func_steps {
      let (base, offset, len, count) = match step.op {
         Op::Store {
            base, offset, size, ..
         } => (base, offset, size, 1),
         Op::StorePair {
            base, offset, size, ..
         } => (base, offset, size, 2),
         _ => continue,
      };
      if offset < 0 || (base != dest && base != arg0) {
         continue;
      }
      let end = usize::try_from(offset).unwrap_or(0) + count * usize::from(len);
      size = size.max(end);
   }
   let size = size.next_multiple_of(8);
   // The runtime reads a whole `SharedString` at either string offset and the
   // `u64` beside the named one, so each must end inside the enum; ending
   // exactly at `size` is fine.
   let fits = |at: usize, len: usize| at.checked_add(len).is_some_and(|end| end <= size);
   if !fits(name_string, SHARED_STRING_LEN)
      || !fits(named_string, SHARED_STRING_LEN)
      || !fits(named_value, 8)
   {
      return Err(format!(
         "ElementId is {size:#x} bytes, its fields reach further"
      ));
   }
   Ok(ElementIdLayout {
      size,
      none,
      name,
      named_integer: named,
      name_string,
      named_value,
      named_string,
   })
}

/// The `StyleRefinement` box `Div::style_mut` hands out, as an offset in
/// `Interactivity`.
///
/// The pair has to be what the function returns: the `Interactivity` pointer
/// loaded off the first argument, the field loaded through it into the return
/// register, and then only the epilogue up to the `ret` (a stack adjustment on
/// Windows), none of it writing the return register, so no later instruction
/// can replace the pointer the detour writes through.
fn base_style_offset(ix: &Index<'_>, gpui: &Gpui, layout: &GpuiLayout) -> Found<usize> {
   let arg0 = ix.isa.arg(0).ok_or("no first argument register")?;
   let ret = ix.isa.ret();
   let inter = isize::try_from(layout.div.interactivity).map_err(|err| err.to_string())?;
   let steps = ix.func(gpui.div_style_mut)?.steps();
   let returns = |rest: &[Step]| {
      rest
         .iter()
         .position(|step| matches!(step.op, Op::Ret))
         .is_some_and(|end| {
            rest[..end].iter().all(|step| {
               matches!(step.op, Op::Other)
                  && !flow::calls(step)
                  && step.writes & 1 << usize::from(ret) == 0
                  && !matches!(step.native, Native::X86(Mnemonic::Jmp))
            })
         })
   };
   let found = steps
      .windows(2)
      .enumerate()
      .filter_map(|(at, run)| {
         match (run[0].op, run[1].op) {
            (
               Op::Load {
                  reg,
                  base,
                  offset,
                  size: 8,
               },
               Op::Load {
                  reg: loaded,
                  base: held,
                  offset: field,
                  size: 8,
               },
            ) if base == arg0
               && offset == inter
               && reg == held
               && loaded == ret
               && field > 0
               && returns(&steps[at + 2..]) =>
            {
               usize::try_from(field).ok()
            },
            _ => None,
         }
      })
      .collect();
   // A second load pair at another offset would make the field the detour
   // treats as a `StyleRefinement` ambiguous, so only one may match.
   crate::only(found, "Div::style_mut base style loads")
}

/// The `ElementId` a request wrapper reads off the `Interactivity` pointer its
/// load put in `reg`: the offset and `None` tag of the compare, and the clone
/// of the field that compare tested.
///
/// The compare must still read the pointer the load put there, so any write to
/// `reg`, a call included, ends the chain, and the clone must be handed the
/// address of that same field.
fn element_id_read(
   ix: &Index<'_>,
   steps: &[Step],
   at: usize,
   reg: Reg,
) -> Option<(usize, u8, usize)> {
   /// How many steps past the compare the clone call sits.
   const CLONE: usize = 5;
   let source = ix.isa.arg(1)?;
   let mut compare = None::<(isize, u64, usize)>;
   let mut field = None::<Reg>;
   let mut found = None;
   let mut walked = 0_usize;
   flow::follow(ix.isa, steps.get(at + 1..)?, reg, |step, holds| {
      walked += 1;
      if found.is_some() {
         return;
      }
      if let Op::Call(clone) = step.op
         && field == Some(source)
         && let Some((offset, value, seen)) = compare
         && walked <= seen + CLONE
         && is_element_id_clone(ix, clone)
         && let (Ok(id), Ok(none)) = (usize::try_from(offset), u8::try_from(value))
      {
         found = Some((id, none, clone));
         return;
      }
      // A write to the register holding the field, a call included, ends it.
      let written = |held: Reg| step.writes & 1 << usize::from(held) != 0;
      let clobbered = field.is_some_and(|held| {
         written(held) || flow::calls(step) && ix.isa.caller_saved() & 1 << usize::from(held) != 0
      });
      if clobbered {
         field = None;
      }
      match step.op {
         Op::CmpMem {
            base,
            offset,
            size: 1,
            value,
         } if compare.is_none() && walked <= CLONE_REACH && holds(base) && offset >= 0 => {
            compare = Some((offset, value, walked));
         },
         Op::Offset {
            reg: dst,
            base,
            offset,
         } if compare.is_some_and(|(id, ..)| offset == id) && holds(base) => {
            field = Some(dst);
         },
         Op::Move { dst, src } if field == Some(src) => field = Some(dst),
         _ => {},
      }
   });
   found
}

/// The `Div` offset in the wrapper, its `Option<ElementId>` offset in
/// `Interactivity`, and the clone it calls.
fn request_shape(
   ix: &Index<'_>,
   func: &Func<'_>,
   div: &DivLayout,
) -> Option<(usize, usize, usize, u8)> {
   let arg0 = ix.isa.arg(0)?;
   let steps = seeded_steps(ix, func.steps(), &[(arg0, 0)]);
   let regs = regs_of(ix, &steps);
   let interactivity = isize::try_from(div.interactivity).ok()?;
   let mut found = None::<(usize, usize, usize, u8)>;
   for (at, step) in steps.iter().enumerate() {
      let Op::Load {
         reg,
         base,
         offset,
         size: 8,
      } = step.op
      else {
         continue;
      };
      let Some(from_self) = arg_offset(regs[at][usize::from(base)]) else {
         continue;
      };
      let element = from_self + offset - interactivity;
      if element <= 0 || element % 8 != 0 {
         continue;
      }
      let Some((id, none, clone)) = element_id_read(ix, &steps, at, reg) else {
         continue;
      };
      let shape = (usize::try_from(element).ok()?, id, clone, none);
      if found.is_some_and(|seen| seen != shape) {
         return None;
      }
      found = Some(shape);
   }
   found
}

/// Follow jump thunks to the function they hand over to.
fn resolve(ix: &Index<'_>, mut addr: usize) -> usize {
   for _ in 0..4 {
      match thunk_target(ix, addr) {
         Some(target) if target != addr => addr = target,
         _ => break,
      }
   }
   addr
}

/// Where the jump thunk at `addr` hands over: a lone `jmp`, direct or through
/// a pointer slot, or one inside the empty frame Mach-O builds keep (`push
/// rbp; mov rbp, rsp; pop rbp`). The bytes are decoded straight from `addr`,
/// since a PE thunk has no unwind entry to make it a function in the index.
fn thunk_target(ix: &Index<'_>, addr: usize) -> Option<usize> {
   /// The empty frame plus the longest `jmp`.
   const THUNK: usize = 16;
   let steps = crate::index::op::decode(ix.image, ix.isa, addr, addr.checked_add(THUNK)?);
   let is = |step: Option<&Step>, mnemonic: Mnemonic, first: Register, second: Register| {
      step.and_then(|step| decode(ix, step)).is_some_and(|insn| {
         insn.mnemonic() == mnemonic
            && insn.op0_register() == first
            && (second == Register::None || insn.op1_register() == second)
      })
   };
   let jump = if is(steps.first(), Mnemonic::Push, Register::RBP, Register::None) {
      if !is(steps.get(1), Mnemonic::Mov, Register::RBP, Register::RSP)
         || !is(steps.get(2), Mnemonic::Pop, Register::RBP, Register::None)
      {
         return None;
      }
      steps.get(3)?
   } else {
      steps.first()?
   };
   match jump.op {
      Op::Jump(target) => Some(target),
      _ => None,
   }
}

/// Where the element sits in a `Drawable`, from its `inner_element`, which
/// returns `self + element` (`lea rax, [rdi + element]; ret`).
///
/// Only straight-line code counts: the instructions up to the first `ret`,
/// with no jump, branch or call before it, and the address still in the
/// return register there, computed from the untouched first argument. The
/// body is decoded straight from the slot's target, since a leaf like this
/// has no unwind entry to make it a function in a PE index, and whatever
/// follows the `ret` (padding, the next function) is never reached.
fn drawable_element(ix: &Index<'_>, vtable: usize) -> Option<usize> {
   /// Longer than any `inner_element` body: a frame setup, the `lea`s, and
   /// the `ret`.
   const BODY: usize = 32;
   let arg0 = ix.isa.arg(0)?;
   let ret = ix.isa.ret();
   let inner = resolve(ix, ix.image.read_usize(vtable + 0x18)?);
   let steps = crate::index::op::decode(ix.image, ix.isa, inner, inner.checked_add(BODY)?);
   let end = steps.iter().position(|step| matches!(step.op, Op::Ret))?;
   let mut self_live = true;
   let mut held = None::<usize>;
   for step in &steps[..end] {
      if matches!(step.op, Op::Jump(_) | Op::Branch(_))
         || matches!(step.native, Native::X86(Mnemonic::Jmp))
         || flow::calls(step)
      {
         return None;
      }
      let computed = match step.op {
         Op::Offset { reg, base, offset } if reg == ret && base == arg0 && self_live => {
            usize::try_from(offset).ok().filter(|&offset| offset > 0)
         },
         _ => None,
      };
      if step.writes & 1 << ret != 0 {
         held = computed;
      }
      if step.writes & 1 << arg0 != 0 {
         self_live = false;
      }
   }
   held
}

/// Whether `vtable` is a `Drawable` vtable for a `Div`-sized element at
/// `element`: pointer-aligned, large enough to hold the `Div` there, and with
/// an `inner_element` that returns that very offset.
fn is_div_drawable(ix: &Index<'_>, vtable: usize, div: &DivLayout, element: usize) -> bool {
   let (Some(size), Some(align)) = (
      ix.image.read_usize(vtable + 8),
      ix.image.read_usize(vtable + 0x10),
   ) else {
      return false;
   };
   align == 8
      && element.checked_add(div.size).is_some_and(|end| end <= size)
      && drawable_element(ix, vtable) == Some(element)
}

/// The `Drawable` vtables the `callees` build for a `Div`, each with the
/// offset its `inner_element` returns.
fn div_drawables(ix: &Index<'_>, callees: &[usize], div: &DivLayout) -> Vec<(usize, usize)> {
   let mut found = Vec::new();
   for &callee in callees {
      let Ok(func) = ix.func(callee) else {
         continue;
      };
      for step in func.steps() {
         let Op::Addr { target, .. } = step.op else {
            continue;
         };
         if let Some(element) = drawable_element(ix, target)
            && is_div_drawable(ix, target, div, element)
         {
            found.push((target, element));
         }
      }
   }
   found.sort_unstable();
   found.dedup();
   found
}

/// The `Drawable` vtables for a `Div`-sized element at `element` whose
/// `request_layout` slot names `hook`, directly or through a jump thunk.
fn drawable_vtables(ix: &Index<'_>, hook: usize, div: &DivLayout, element: usize) -> Vec<usize> {
   let mut found = std::iter::once(hook)
      .chain(thunks(ix, hook).into_iter().map(|(_, start)| start))
      .flat_map(|entry| ix.image.pointers_to(entry))
      .filter_map(|slot| slot.checked_sub(REQUEST_LAYOUT_SLOT))
      .filter(|&vtable| is_div_drawable(ix, vtable, div, element))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   found
}

/// The jump thunks the linker put in front of `hook`, as `(jump, start)`.
///
/// The call index only holds jumps out of known functions, and a PE thunk has
/// no unwind entry to make it one, so on PE every rel32 field landing on
/// `hook` is tried as well and kept only when it decodes as such a thunk.
fn thunks(ix: &Index<'_>, hook: usize) -> Vec<(usize, usize)> {
   let unindexed = if ix.image.format == Format::Pe {
      ix.image.rip_refs(hook..hook + 1)
   } else {
      Vec::new()
   };
   let mut found = ix
      .call_sites(hook)
      .into_iter()
      .chain(
         unindexed
            .into_iter()
            .filter_map(|(field, _)| field.checked_sub(1)),
      )
      .filter_map(|site| jump_thunk(ix, site, hook).map(|start| (site, start)))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   found
}

/// Where the jump thunk holding the jump at `site` starts, when it is one
/// that hands over to `hook`: the jump itself, or the empty frame right before
/// it (see [`thunk_target`]).
fn jump_thunk(ix: &Index<'_>, site: usize, hook: usize) -> Option<usize> {
   /// `push rbp; mov rbp, rsp; pop rbp`.
   const FRAME: usize = 5;
   // The frame comes first: the bare jump inside a framed thunk decodes as a
   // thunk too, but the vtable names the frame.
   if let Some(framed) = site.checked_sub(FRAME)
      && ix.image.read(framed, 1) == Some(&[0x55][..])
      && thunk_target(ix, framed) == Some(hook)
   {
      return Some(framed);
   }
   (thunk_target(ix, site) == Some(hook)).then_some(site)
}

/// The one function that calls `hook` besides the jump thunk in front of it,
/// or none.
///
/// A `Drawable` wrapper is reached through its vtable slot, and at most through
/// the one `Element` method that forwards to it. A second caller means a
/// helper other elements share, which must never be hooked. Callers only
/// pass wrappers a validated `Drawable` vtable already names, directly or
/// through the thunk, so that evidence is not looked up again here.
fn lone_caller(ix: &Index<'_>, hook: usize) -> Found<Option<usize>> {
   // Code can reach the wrapper through the thunk too, so the thunk's own
   // callers count as the wrapper's.
   let thunks = thunks(ix, hook);
   let mut callers = ix
      .call_sites(hook)
      .into_iter()
      .filter(|site| !thunks.iter().any(|(jump, _)| jump == site))
      .chain(thunks.iter().flat_map(|&(_, start)| ix.call_sites(start)))
      .filter_map(|site| ix.function(site).map(|func| func.start))
      .collect::<Vec<_>>();
   callers.sort_unstable();
   callers.dedup();
   match callers.as_slice() {
      [] => Ok(None),
      [one] => Ok(Some(*one)),
      [first, second, ..] => {
         Err(format!(
            "{hook:#x} is called from {first:#x} and {second:#x}, not from one place"
         ))
      },
   }
}

/// [`DivLayoutHook`] from the live binary.
///
/// A build without the shape leaves the theme runtime off rather than
/// guessing. The plain wrapper is the `request_layout` slot of the one
/// `Drawable` vtable `Div::child::<Div>` builds, and it must still build the
/// element id, compare it with `None`, and clone it before it requests the
/// layout. That anchors the hook: the stateful wrapper is the one other
/// function making that same clone with the same shape that a `Drawable`
/// vtable of its own names in its `request_layout` slot, or the plain one when
/// the linker folded the two. Neither wrapper may have a second caller.
pub fn div_layout(ix: &Index<'_>) -> Found<DivLayoutHook> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("the div layout hook needs x86-64 code".to_owned());
   }
   let gpui = super::gpui::gpui(ix)?;
   let layout = gpui_layouts(ix, &gpui)?;
   let base_style = base_style_offset(ix, &gpui, &layout)?;

   let drawables = div_drawables(ix, &ix.func(gpui.div_child_div)?.calls(), &layout.div);
   let [(plain_table, element)] = drawables.as_slice() else {
      return Err(format!("Div::child::<Div> builds Drawable vtables {drawables:x?}"));
   };
   let (plain_table, element) = (*plain_table, *element);
   let plain = ix
      .image
      .read_usize(plain_table + REQUEST_LAYOUT_SLOT)
      .map(|slot| resolve(ix, slot))
      .ok_or("the Div Drawable vtable has no request_layout")?;
   let shape = request_shape(ix, &ix.func(plain)?, &layout.div);
   let Some((wrapped, element_id, clone, none)) = shape else {
      return Err(format!("Div request_layout {plain:#x} does not read the element id"));
   };
   if wrapped != element {
      return Err(format!(
         "Div request_layout reads the Div at {wrapped:#x}, its vtable at {element:#x}"
      ));
   }
   if element_id >= layout.div.interactivity_size || base_style + 8 > layout.div.interactivity_size
   {
      return Err(format!(
         "Interactivity is {:#x} bytes, the element id is at {element_id:#x} and the base style \
          at {base_style:#x}",
         layout.div.interactivity_size
      ));
   }

   let names = element_id_names(ix)?;
   let id = element_id_layout(ix, clone, none, &names)?;
   if element_id + id.size > layout.div.interactivity_size {
      return Err(format!(
         "ElementId at {element_id:#x} is {:#x} bytes, past Interactivity",
         id.size
      ));
   }

   // `.id(..)` wraps the `Div` in `Stateful`, a second element type with its
   // own copy of the wrapper. Agreeing on the body shape alone proves nothing
   // about the type, so a candidate also needs a `Drawable` vtable of its own,
   // not the plain one, naming it in the `request_layout` slot.
   let mut stateful = ix
      .call_sites(clone)
      .into_iter()
      .filter_map(|site| ix.function(site).map(|func| func.start))
      .filter(|&start| start != plain)
      .collect::<Vec<_>>();
   stateful.sort_unstable();
   stateful.dedup();
   stateful.retain(|&start| {
      ix.func(start)
         .is_ok_and(|func| request_shape(ix, &func, &layout.div) == shape)
         && {
            let tables = drawable_vtables(ix, start, &layout.div, element);
            !tables.is_empty() && !tables.contains(&plain_table)
         }
   });
   let stateful = match stateful.as_slice() {
      // A linker that folds identical functions (MSVC's ICF) leaves one
      // wrapper for both types: another `Div` `Drawable` vtable then names
      // the plain one, which serves the stateful type too.
      [] if drawable_vtables(ix, plain, &layout.div, element)
         .iter()
         .any(|&table| table != plain_table) =>
      {
         plain
      },
      [] => return Err("no Drawable<Stateful<Div>> wrapper, ids cannot be styled".to_owned()),
      [one] => *one,
      more => return Err(format!("stateful Div request_layout candidates: {more:x?}")),
   };
   // A wrapper reached from more than one place is a helper other elements
   // share, never the one `Drawable` slot this hook wraps, and the two
   // types' wrappers must not share their caller either.
   let stateful_caller = lone_caller(ix, stateful)?;
   if stateful != plain
      && let Some(shared) = lone_caller(ix, plain)?.filter(|&caller| stateful_caller == Some(caller))
   {
      return Err(format!("both Div wrappers are called from {shared:#x}"));
   }
   Ok(DivLayoutHook {
      stateful,
      element,
      interactivity: layout.div.interactivity,
      element_id,
      base_style,
      id,
   })
}

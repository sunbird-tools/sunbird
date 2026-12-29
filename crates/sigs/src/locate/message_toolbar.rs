//! Locates the buttons of the toolbar over a hovered message, which
//! `add-message-button` adds to.
//!
//! The toolbar's builder adds the quick reactions, a divider, then a step for
//! each button. A step builds its button with one shared function and adds it
//! with the headers' `child_node`. That function's body attaches the command a
//! click sends and then one recording the button's bounds, which popouts open
//! at. Clicks in the message list all reach one function, which checks that
//! they are `MessagesMsg` and passes them on.

use phoenix_hook::arm64::Insn;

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
      Value,
      flow,
      op::LogicOp,
   },
   locate::{
      rows::hookable,
      selectable::holders,
   },
   only,
};

/// The quick reactions' element ids, which only the toolbar draws.
const QUICK_REACTION: &[u8] = b"bar-quick-name-";
/// The fewest buttons the toolbar's builder has had a step for.
const FEWEST: usize = 4;
/// How many steps after the message's id is loaded the command takes it.
const STORE_REACH: usize = 8;
/// How many steps after a flag is loaded it is tested.
const TEST_REACH: usize = 16;
/// What the message list's clicks are, which the panic for any other names.
const CLICK: &[u8] = b"discord_desktop_app_api::ui::message_row::MessagesMsg";
/// Where commands hold the message they are about, past their two tags.
pub const COMMAND_MESSAGE: usize = 0x10;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageToolbar {
   /// The call of `toolbar(&props, cx, u32) -> node`, its one caller's.
   pub toolbar: usize,
   /// The message's id in `props`.
   pub id:      usize,
   /// The bytes in `props` that show the quick reactions and each button, and
   /// the value that hides them.
   pub shown:   Vec<(usize, u8)>,
   /// The toolbar's call of `react(node, shown, &&cx) -> node`, its first
   /// button after the quick reactions.
   pub react:   usize,
   /// `button(&&cx, id ptr, id len, icon: u16, &label, kind: u8) -> node`.
   pub button:  usize,
   /// Where `cx` holds the address of the message's id.
   pub message: usize,
   /// The button's call of `attach(out, &button, &command) -> out`.
   pub attach:  usize,
   /// The button's call of `record(node, message, kind) -> node`, which tells
   /// Discord where the button is.
   pub record:  usize,
   /// The dispatchers of the type-checked clicks in the
   /// message list.
   pub receive: Vec<usize>,
   /// The compact builder takes the context directly and two extra flags.
   pub inlined: bool,
}

/// The Windows x64 builder of the two hover bar layouts.
///
/// The first argument is the result slot, then the row, Shift, Copy ID, and
/// one stack argument for bookmarks. The expanded branch collects eight
/// (kind, visible) pairs. The result has six flags after the button Vec.
pub fn expanded_layout(ix: &Index<'_>) -> Found<usize> {
   // mov word ptr [rdx+18], 0x101: the always-visible second entry.
   let candidates = ix
      .image
      .find_bytes(&[0x66, 0xC7, 0x42, 0x12, 1, 1])
      .into_iter()
      .filter_map(|at| ix.function(at))
      .filter(|func| is_layout(&func.steps()) && super::stack_arity(ix, func) == Some(5))
      .map(|func| func.start)
      .collect();
   only(candidates, "expanded message toolbar")
}

fn is_layout(steps: &[Step]) -> bool {
   let Some(test) = steps.windows(2).take(24).position(|pair| {
      matches!(pair[0].op, Op::Test {
         lhs:  8,
         rhs:  Value::Reg(8),
         size: 1,
      }) && matches!(pair[1].native, crate::index::Native::X86(iced_x86::Mnemonic::Je))
   }) else {
      return false;
   };
   let Op::Branch(skip) = steps[test + 1].op else {
      return false;
   };
   let Some(out) = steps[..test].iter().find_map(|step| {
      match step.op {
         Op::Move { dst, src: 1 } => Some(dst),
         _ => None,
      }
   }) else {
      return false;
   };
   let mut kinds = 0_u8;
   let mut flags = 0_u8;
   for step in &steps[test + 2..] {
      match step.op {
         Op::Store {
            base: 2,
            offset: 17,
            value: Value::Reg(9),
            size: 1,
         } if step.at < skip => {
            kinds |= 1;
         },
         Op::Store {
            base: 2,
            offset: 18,
            value: Value::Imm(257),
            size: 2,
         } if step.at < skip => {
            kinds |= 2;
         },
         Op::Store {
            base: 2,
            offset,
            value: Value::Imm(kind @ 2..=7),
            size: 1,
         } if step.at < skip && u64::try_from(offset) == Ok(16 + 2 * kind) => {
            kinds |= 1 << kind;
         },
         Op::Store {
            base,
            offset: at @ 24..=29,
            size: 1,
            ..
         } if base == out && step.at >= skip => {
            flags |= 1 << (at - 24);
         },
         _ => {},
      }
   }
   kinds == u8::MAX && flags == 0b11_1111
}

pub fn message_toolbar(ix: &Index<'_>, child_node: usize) -> Found<MessageToolbar> {
   let quick = ix.literal(QUICK_REACTION).one("quick reaction")?;
   let toolbar = quick.callers().one("message toolbar")?;
   let drawn = toolbar.flat_steps();
   let buttons = drawn
      .iter()
      .enumerate()
      .skip_while(|(_, step)| step.op != Op::Call(quick.start))
      .filter_map(|(at, step)| {
         match step.op {
            Op::Call(callee) => Some((at, step, built_button(ix, callee, child_node)?)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let (_, react, button) = *buttons
      .iter()
      .find(|(.., button)| buttons.iter().filter(|(.., other)| other == button).count() >= FEWEST)
      .ok_or("the message toolbar's steps share no button builder")?;
   let last = buttons.last().map_or(0, |(at, ..)| *at);
   // A call in an outlined stub is other functions' too.
   let own = |func: &Func<'_>, step: &Step| {
      (func.start..func.end).contains(&step.at) && hookable(ix, step)
   };
   if !own(&toolbar, react) {
      return Err(format!(
         "the react button's call at {:#x} can't be hooked",
         react.at
      ));
   }

   // The builder either forwards to the body or inlines it.
   let mut builder = ix.func(button)?;
   let mut steps = builder.flat_steps();
   let direct = message_slot(ix, &steps);
   let inlined = direct.is_ok();
   let (message, sent) = direct.or_else(|_| {
      builder = builder.call(0)?;
      steps = builder.flat_steps();
      message_slot(ix, &steps)
   })?;
   let attach = sent
      + steps[sent..]
         .iter()
         .position(|step| matches!(step.op, Op::Call(_)))
         .filter(|at| own(&builder, &steps[sent + at]))
         .ok_or("the message button attaches no command")?;
   // The inlined builder also calls the rest of the rendering pipeline.
   // Find the call where the message is passed in the second register.
   let record = if inlined {
      let arg = ix.isa.arg(1).ok_or("missing message register")?;
      steps[attach + 1..].windows(6).find_map(|window| {
         if !matches!(window[0].op, Op::Load {reg, offset: 0, size: 8, ..} if reg == arg) {
            return None;
         }
         window
            .iter()
            .skip(1)
            .take_while(|step| matches!(step.op, Op::Call(_)) || step.writes & (1 << arg) == 0)
            .find(|step| matches!(step.op, Op::Call(_)))
      })
   } else {
      steps[attach + 1..]
         .iter()
         .take_while(|step| !matches!(step.op, Op::Jump(_)))
         .filter(|step| matches!(step.op, Op::Call(_)))
         .last()
   }
   .filter(|step| own(&builder, step))
   .ok_or("the message button records no bounds")?;
   let site = only(ix.call_sites(toolbar.start), "message toolbar's call")?;
   let caller = ix
      .function(site)
      .ok_or("the message toolbar's call is in no function")?;
   if !caller
      .steps()
      .iter()
      .any(|step| step.at == site && hookable(ix, step))
   {
      return Err(format!(
         "the message toolbar's call at {site:#x} can't be hooked"
      ));
   }
   let (id, shown) = props(ix, &without_exit(&toolbar, &drawn[..last]), message)?;
   let receive = receivers(ix, inlined)?;
   Ok(MessageToolbar {
      toolbar: site,
      id,
      shown,
      react: react.at,
      button,
      message,
      attach: steps[attach].at,
      record: record.at,
      receive,
      inlined,
   })
}

/// The newer dispatchers take the window and app before the handler and
/// click. Follow that fourth argument to the type check. Inner adapters
/// take the checked value or unpack a task frame instead.
fn receivers(ix: &Index<'_>, inlined: bool) -> Found<Vec<usize>> {
   let check = ix.literal(CLICK).one("message list click check")?;
   let receive = if inlined {
      let first = ix.isa.arg(0).ok_or("no argument registers")?;
      let click = ix.isa.arg(3).ok_or("no click register")?;
      let receivers = check
         .callers()
         .iter()
         .filter_map(|func| {
            let steps = func.steps();
            let held = holders(ix.isa, &steps, click);
            let at = steps.iter().position(|s| s.op == Op::Call(check.start))?;
            (held[at] & (1 << first) != 0)
               .then_some(func.start)
         })
         .collect::<Vec<_>>();
      if receivers.len() != 2 {
         return Err(format!(
            "expected both message click receivers, got {receivers:x?}"
         ));
      }
      receivers
   } else {
      vec![check.callers().one("message list click")?.start]
   };
   Ok(receive)
}

/// `steps` without the early exit to the toolbar of a message that failed to
/// send, whose epilogue would pass for the end of every saved register.
fn without_exit(func: &Func<'_>, steps: &[Step]) -> Vec<Step> {
   let leaves =
      |step: &Step| matches!(step.op, Op::Jump(to) if !(func.start..func.end).contains(&to));
   let mut kept = steps.to_vec();
   // By position, since an outlined stub's steps keep the stub's addresses.
   if let Some(exit) = steps.iter().position(leaves)
      && let Some((from, to)) = (0..exit).rev().find_map(|from| {
         let Op::Branch(to) = steps[from].op else {
            return None;
         };
         let past = steps[exit..].iter().position(|step| step.at == to)?;
         Some((from, exit + past))
      })
   {
      kept.drain(from + 1..to);
   }
   kept
}

/// The message id's offset in the toolbar's props, and the flags `steps` test
/// or pass on as a button's `shown`, where the context holds the address of a
/// copy of the id at `message`.
fn props(ix: &Index<'_>, steps: &[Step], message: usize) -> Found<(usize, Vec<(usize, u8)>)> {
   let props = ix.isa.arg(0).ok_or("no argument registers")?;
   let held = holders(ix.isa, steps, props);
   let mut shown = Vec::new();
   let mut ids = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let Op::Load {
         reg,
         base,
         offset,
         size,
      } = step.op
      else {
         continue;
      };
      if held[at] & 1 << base == 0 {
         continue;
      }
      let offset = usize::try_from(offset).map_err(|err| err.to_string())?;
      match size {
         1 if ix.isa.arg(1) == Some(reg)
            || steps[at + 1..].iter().take(3).any(|next| {
               matches!(next.op, Op::Store {
                  value: Value::Reg(value), offset: 0, size: 1, ..
               } if value == reg)
            })
            || steps[at + 1..]
               .iter()
               .take(TEST_REACH)
               .any(|step| matches!(step.op, Op::Test { lhs, .. } if lhs == reg))
            || kept_and_tested(ix.isa, &steps[at + 1..], reg) =>
         {
            shown.push((offset, 0));
         },
         1 if ix.isa.arg(2) == Some(reg) => {
            let hides = none_of(ix, &steps[at + 1..], reg)
               .ok_or_else(|| format!("no value hides the button of flag +{offset:#x}"))?;
            shown.push((offset, hides));
         },
         8 if copied_to(&steps[at + 1..], reg)
            .is_some_and(|slot| addressed(ix.isa, steps, slot, message)) =>
         {
            ids.push(offset);
         },
         _ => {},
      }
   }
   shown.sort_unstable();
   shown.dedup();
   if shown.len() < FEWEST {
      return Err(format!(
         "the message toolbar reads only the flags {shown:x?}"
      ));
   }
   Ok((only(ids, "message toolbar's message")?, shown))
}

/// Whether an arm64 `tbz` tests `reg` after it was stored. The flag of a
/// message that failed to send is tested without being stored.
fn kept_and_tested(isa: Isa, steps: &[Step], reg: Reg) -> bool {
   let mut stored = false;
   steps
      .iter()
      .take(TEST_REACH)
      .take_while(|step| !rewrites(isa, step, reg))
      .any(|step| {
         stored |= matches!(step.op, Op::Store { value: Value::Reg(value), size: 1, .. }
            if value == reg);
         stored && matches!(step.native, Native::Arm64(Insn::Tbz { rt, .. }) if rt == reg)
      })
}

/// Whether `reg` may hold something else after `step`.
const fn rewrites(isa: Isa, step: &Step, reg: Reg) -> bool {
   step.writes & 1 << reg != 0
      || flow::calls(step) && isa.caller_saved() & 1 << reg != 0
}

/// The value of `flag` the step called next compares it with first, like the
/// `None` of Publish's `Option<bool>`.
fn none_of(ix: &Index<'_>, steps: &[Step], flag: Reg) -> Option<u8> {
   let step = steps.iter().find_map(|step| {
      match step.op {
         Op::Call(callee) => ix.func(callee).ok(),
         _ => None,
      }
   })?;
   let steps = step.flat_steps();
   let held = holders(ix.isa, &steps, flag);
   // arm64 compares a zero-extended copy, `and w8, w2, #0xff`.
   let mut extended = None;
   steps.iter().zip(held).find_map(|(step, held)| {
      if let Op::Cmp { reg, value } = step.op
         && (held & 1 << reg != 0 || extended == Some(reg))
      {
         return u8::try_from(value).ok();
      }
      extended = match step.op {
         Op::Logic {
            op: LogicOp::And,
            dst,
            lhs,
            src: Value::Imm(0xFF),
            ..
         } if held & 1 << lhs != 0 => Some(dst),
         _ => extended.filter(|&reg| !rewrites(ix.isa, step, reg)),
      };
      None
   })
}

/// The slot `step` stores `reg`'s word to, as its base and offset.
fn stored_at(step: &Step, reg: Reg) -> Option<(Reg, isize)> {
   match step.op {
      Op::Store {
         value: Value::Reg(value),
         base,
         offset,
         size: 8,
      } if value == reg => Some((base, offset)),
      Op::StorePair {
         values: [first, second],
         base,
         offset,
         size: 8,
      } => {
         if first == reg {
            Some((base, offset))
         } else {
            (second == reg).then_some((base, offset + 8))
         }
      },
      _ => None,
   }
}

/// The slot `reg`'s value is stored to next.
fn copied_to(steps: &[Step], reg: Reg) -> Option<(Reg, isize)> {
   steps
      .iter()
      .take(STORE_REACH)
      .find_map(|step| stored_at(step, reg))
}

/// Whether the address of `slot` is stored at `offset` of something, which on
/// arm64 is a struct on the stack whose address the steps take too.
fn addressed(isa: Isa, steps: &[Step], slot: (Reg, isize), offset: usize) -> bool {
   let into = |(frame, to): (Reg, isize)| {
      if isa != Isa::Aarch64 {
         return usize::try_from(to) == Ok(offset);
      }
      let start = to - offset.cast_signed();
      steps.iter().any(|step| {
         matches!(step.op, Op::Offset { base, offset, .. } if (base, offset) == (frame, start))
      })
   };
   steps.iter().enumerate().any(|(at, step)| {
      matches!(step.op, Op::Offset { base, offset, .. } if (base, offset) == slot)
         && matches!(step.op, Op::Offset { reg, .. }
            if copied_to(&steps[at + 1..], reg).is_some_and(into))
   })
}

/// The button builder the toolbar step `start` calls right before it adds the
/// button, itself or in the one function it wraps.
fn built_button(ix: &Index<'_>, start: usize, child_node: usize) -> Option<usize> {
   // arm64 shares the tail jump to `child_node` in an outlined stub.
   let calls = |func: usize| {
      let func = ix.func(func).ok()?;
      let calls = func.calls().into_iter();
      Some(calls.filter_map(|callee| func.through_outlined(callee)).collect::<Vec<_>>())
   };
   let mut calls_made = calls(start)?;
   if let [inner] = calls_made[..] {
      calls_made = calls(inner)?;
   }
   // What unwinding drops comes after it on Linux.
   let added = calls_made.iter().position(|&callee| callee == child_node)?;
   calls_made.get(added.checked_sub(1)?).copied()
}

/// Where the context the button's body takes holds the address of the
/// message's id, and the step that puts the id in the command.
fn message_slot(ix: &Index<'_>, steps: &[Step]) -> Found<(usize, usize)> {
   let context = ix.isa.arg(0).ok_or("no argument registers")?;
   let held = holders(ix.isa, steps, context);
   let mut slots = Vec::new();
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
      if held[at] & 1 << base != 0
         && let Some(sent) = commanded(ix, &steps[at + 1..], reg)
      {
         slots.push((offset, at + 1 + sent));
      }
   }
   let (slot, sent) = only(slots, "message button's message")?;
   Ok((usize::try_from(slot).map_err(|err| err.to_string())?, sent))
}

/// The step that puts what `address` points to in a command.
fn commanded(ix: &Index<'_>, steps: &[Step], address: Reg) -> Option<usize> {
   let in_command = |at: usize, (base, offset): (Reg, isize)| {
      if ix.isa != Isa::Aarch64 {
         return usize::try_from(offset) == Ok(COMMAND_MESSAGE);
      }
      // The command is on the stack, and the call after it takes its address.
      let command = offset - COMMAND_MESSAGE.cast_signed();
      steps[at..]
         .iter()
         .take_while(|step| !matches!(step.op, Op::Call(_)))
         .any(|step| {
            matches!(step.op, Op::Offset { reg, base: from, offset }
               if Some(reg) == ix.isa.arg(1) && (from, offset) == (base, command))
         })
   };
   steps.iter().enumerate().find_map(|(at, step)| {
      let Op::Load {
         reg,
         base,
         offset: 0,
         size: 8,
      } = step.op
      else {
         return None;
      };
      if base != address {
         return None;
      }
      (at + 1..steps.len())
         .take(STORE_REACH)
         .find(|&next| stored_at(&steps[next], reg).is_some_and(|slot| in_command(next, slot)))
   })
}

#[cfg(test)]
mod tests {
   use super::{
      Isa,
      kept_and_tested,
      none_of,
   };
   use crate::index::{
      Index,
      test_image,
   };

   const RET: u32 = 0xD65F_03C0;

   #[test]
   fn only_the_flag_itself_counts_as_tested() {
      const STRB: u32 = 0x3900_43E8; // strb w8, [sp, #16]
      const MOV: u32 = 0x5280_0028; // mov w8, #1
      const BL: u32 = 0x9400_0002; // bl #8
      const TBZ: u32 = 0x3600_0048; // tbz w8, #0, #8
      let tested = |words: &[u32]| {
         test_image::arm64(words, |ix| {
            let steps = ix.func(test_image::BASE).unwrap().steps();
            kept_and_tested(Isa::Aarch64, &steps, 8)
         })
      };
      assert!(tested(&[STRB, TBZ, RET, RET]));
      assert!(!tested(&[STRB, MOV, TBZ, RET, RET]));
      assert!(!tested(&[STRB, BL, TBZ, RET, RET]));
   }

   #[test]
   fn a_flag_copy_is_compared_only_until_its_register_changes() {
      const AND: u32 = 0x1200_1C48; // and w8, w2, #0xff
      const MOV: u32 = 0x5280_00E8; // mov w8, #7
      const CMP_COPY: u32 = 0x7100_1D1F; // cmp w8, #7
      const CMP_FLAG: u32 = 0x7100_085F; // cmp w2, #2
      let none = |callee: &[u32]| {
         // bl #8
         let words = [&[0x9400_0002, RET], callee].concat();
         let code = words.iter().flat_map(|word| word.to_le_bytes()).collect();
         let image = test_image::macho(code, &[1, 8]);
         let ix = Index::new(&image, Isa::Aarch64);
         let steps = ix.func(test_image::BASE).unwrap().steps();
         none_of(&ix, &steps, 2)
      };
      assert_eq!(none(&[AND, CMP_COPY, RET]), Some(7));
      assert_eq!(none(&[AND, MOV, CMP_COPY, CMP_FLAG, RET]), Some(2));
   }
}

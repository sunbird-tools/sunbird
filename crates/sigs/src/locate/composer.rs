//! The chat bar's button row, where `phoenix.ui.addComposerButton` draws.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Regs,
         Val,
         walk,
      },
   },
   locate::{
      CodePatch,
      clears,
   },
   one,
};

/// The chat bar's button row render, the one function loading the gift
/// button wrapper's `gift-button.wrap` element id.
///
/// It takes five arguments and returns its `AnyElement` through the return
/// slot on every desktop.
pub fn composer_buttons(ix: &Index<'_>) -> Found<usize> {
   ix.literal(b"gift-button.wrap")
      .one("composer buttons")
      .map(|func| func.start)
}

/// The type name `update_entity_dyn` takes for the composer's editor.
const RICH_TEXT_STATE: &[u8] = b"mana_gpui::components::rich_text::state::RichTextState";
/// Where a boxed closure's vtable keeps `call_mut`.
const CALL_MUT_SLOT: usize = 0x20;
/// Bounds that tell `RichTextState::insert_text` from the closure's other
/// calls: a short wrapper around one call, which many places use.
const INSERT_TEXT_MAX: usize = 0x80;
const INSERT_TEXT_CALLERS: usize = 10;

/// What Discord's "mention the author" action types into the message box
/// with.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ComposerEditor {
   /// Where a `ChatPaneView` keeps its editor, an `Entity<RichTextState>`.
   pub editor:      isize,
   /// `RichTextState::insert_text(&mut self, ptr, len, &mut Context<_>)`,
   /// which replaces the selection, so it types at the caret.
   pub insert_text: usize,
}

/// Where the message box's editor sits and how Discord types into it.
///
/// Read from the one function in `chat/author_mention.rs`, which updates the
/// pane's editor through `update_entity_dyn` with a closure whose `call_mut`
/// types the mention through `insert_text`. Only read on Windows builds so
/// far.
pub fn composer_editor(ix: &Index<'_>, update_entity_dyn: usize) -> Found<ComposerEditor> {
   if ix.isa != (Isa::X86_64 { win64: true }) {
      return Err("the composer editor is only read on Windows builds".to_owned());
   }
   let (Some(pane), Some(entity), Some(name), Some(fourth)) =
      (ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2), ix.isa.arg(3))
   else {
      return Err("no argument registers".to_owned());
   };
   let mention = ix.source("chat/author_mention.rs").one("author mention")?;
   let steps = mention.steps();
   let call = steps
      .iter()
      .position(|step| step.op == Op::Call(update_entity_dyn))
      .ok_or_else(|| format!("{mention:?} doesn't update an entity"))?;
   let from = steps[..call]
      .iter()
      .rposition(flow::calls)
      .map_or(0, |before| before + 1);
   let window = &steps[from..call];

   let names_editor = window.iter().any(|step| {
      matches!(step.op, Op::Addr { reg, target } if reg == name
         && ix.image.read(target, RICH_TEXT_STATE.len()) == Some(RICH_TEXT_STATE))
   }) && window.iter().any(|step| {
      matches!(step.op, Op::Imm { reg, value } if reg == fourth
         && usize::try_from(value) == Ok(RICH_TEXT_STATE.len()))
   });
   if !names_editor {
      return Err(format!("{mention:?} doesn't update a RichTextState"));
   }

   let mut offsets = window.iter().enumerate().filter_map(|(at, step)| {
      match step.op {
         Op::Offset { reg, base, offset } if reg == entity => Some((from + at, base, offset)),
         _ => None,
      }
   });
   let (Some((at, base, editor)), None) = (offsets.next(), offsets.next()) else {
      return Err(format!("{mention:?} passes no single field as the entity"));
   };
   if !holds_arg(ix.isa, &steps[..at], base, pane) || written(ix.isa, &steps[at + 1..call], entity)
   {
      return Err(format!(
         "{mention:?} passes a field of something else than its pane"
      ));
   }

   let call_mut = closure_call_mut(ix, window)
      .ok_or_else(|| format!("{mention:?} passes no closure whose call_mut is code"))?;
   let closure = ix.func(call_mut)?.steps();
   let mut inserts = closure
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Call(callee) = step.op else {
            return None;
         };
         // The `Context` it builds goes by address, as the fourth argument.
         let from = closure[..at]
            .iter()
            .rposition(flow::calls)
            .map_or(0, |before| before + 1);
         let by_address = closure[from..at]
            .iter()
            .any(|step| matches!(step.op, Op::Offset { reg, .. } if reg == fourth));
         let wrapper = ix.function(callee).is_some_and(|func| {
            func.start == callee
               && func.size() <= INSERT_TEXT_MAX
               && func.calls().len() == 1
               && func.callers().len() >= INSERT_TEXT_CALLERS
         });
         (by_address && wrapper).then_some(callee)
      })
      .collect::<Vec<usize>>();
   inserts.dedup();
   let [insert_text] = inserts[..] else {
      return Err(format!(
         "the mention closure {call_mut:#x} has {} insert_text candidates",
         inserts.len()
      ));
   };
   Ok(ComposerEditor {
      editor,
      insert_text,
   })
}

/// Whether `reg` still holds argument register `arg` at the end of `steps`:
/// it is that register, untouched, or a copy of it neither changed since.
fn holds_arg(isa: Isa, steps: &[Step], reg: Reg, arg: Reg) -> bool {
   let untouched = |steps: &[Step], reg: Reg| !written(isa, steps, reg);
   if reg == arg {
      return untouched(steps, arg);
   }
   steps.iter().enumerate().any(|(at, step)| {
      step.op == (Op::Move { dst: reg, src: arg })
         && untouched(&steps[..at], arg)
         && untouched(&steps[at + 1..], reg)
   })
}

/// Whether a step of `steps` writes `reg`, calls included when it is caller
/// saved.
fn written(isa: Isa, steps: &[Step], reg: Reg) -> bool {
   steps.iter().any(|step| {
      let clobbered = if flow::calls(step) {
         isa.caller_saved() | step.writes
      } else {
         step.writes
      };
      clobbered & 1 << reg != 0
   })
}

/// The `call_mut` of the one vtable `window` loads whose slot holds the start
/// of a function.
fn closure_call_mut(ix: &Index<'_>, window: &[Step]) -> Option<usize> {
   let mut found = window.iter().filter_map(|step| {
      let Op::Addr { target, .. } = step.op else {
         return None;
      };
      let call_mut = ix.image.read_usize(target + CALL_MUT_SLOT)?;
      ix.function(call_mut)
         .filter(|func| func.start == call_mut)
         .map(|_| call_mut)
   });
   match (found.next(), found.next()) {
      (Some(call_mut), None) => Some(call_mut),
      _ => None,
   }
}

/// The branch that leaves the composer's Nitro gift button out, and the
/// patch jumping there unconditionally.
///
/// After the `gift-button.wrap` id, the button's block stores `Some` (`1`) in
/// an `Option` and jumps past the `None` store, a zero stored to the stack
/// (build 2383 reloads a register between the store and the jump). The first
/// branch to just before that store skips the button. On x86 it is a `jne
/// rel32`, patched to `nop; jmp` with the same displacement, its two opcode
/// bytes in one word so the rewrite is one atomic store.
pub fn composer_gift(ix: &Index<'_>) -> Found<CodePatch> {
   /// How many steps after the id the `Some` store comes.
   const BLOCK: usize = 128;
   /// How far before the `None` store the skipped button may end.
   const SKIP: usize = 0x20;
   /// How many steps after the `Some` store its jump may come.
   const GAP: usize = 3;
   // Windows build gb71ec80 pools the id without a NUL, so `literal` misses it.
   let ids = ix
      .text(b"gift-button.wrap")
      .into_iter()
      .flat_map(|text| ix.loads_of(text..text + 1))
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   let id = one("gift button id", &ids)?;
   let func = ix
      .function(id)
      .ok_or("gift button has no function bounds")?;
   let steps = func.steps();
   let mut regs = Vec::<Regs>::with_capacity(steps.len());
   walk(ix.isa, &steps, |_, _, before| regs.push(*before));
   let at = steps
      .iter()
      .position(|step| step.at == id)
      .ok_or("gift button id not decoded")?;
   let stores_one = |index: usize| {
      match steps[index].op {
         Op::Store {
            value: Value::Imm(1),
            size: 8,
            ..
         } => true,
         Op::Store {
            value: Value::Reg(reg),
            size: 8,
            ..
         } => regs[index][usize::from(reg)] == Val::Imm(1),
         _ => false,
      }
   };
   let after = (at..steps.len().min(at + BLOCK).saturating_sub(1))
      .find_map(|index| {
         let next = steps[index + 1..]
            .iter()
            .take(GAP)
            .find(|step| matches!(step.op, Op::Jump(_) | Op::Call(_) | Op::Branch(_)))?;
         match next.op {
            Op::Jump(after) if stores_one(index) => Some(after),
            _ => None,
         }
      })
      .ok_or("gift button stores no Some")?;
   let none = steps
      .iter()
      .position(|step| step.at + usize::from(step.len) == after)
      .filter(|&index| {
         let (base, size) = match steps[index].op {
            Op::Store {
               value, base, size, ..
            } if value == Value::Imm(0) || Some(value) == ix.isa.zero().map(Value::Reg) => {
               (base, size)
            },
            _ => {
               let Some((base, _, size)) = clears(ix, &steps[index]) else {
                  return false;
               };
               (base, size)
            },
         };
         size == 8 && matches!(regs[index][usize::from(base)], Val::Stack(_))
      })
      .map(|index| steps[index].at)
      .ok_or_else(|| format!("gift button jumps to {after:#x}, after no None store"))?;
   let (site, target) = steps
      .iter()
      .take_while(|step| step.at < none)
      .find_map(|step| {
         match step.op {
            Op::Branch(target) if (none.saturating_sub(SKIP)..=none).contains(&target) => {
               Some((step.at, target))
            },
            _ => None,
         }
      })
      .ok_or_else(|| format!("no branch skips the gift button before {none:#x}"))?;
   if let Isa::X86_64 { .. } = ix.isa {
      if ix.image.read(site, 2) != Some(&[0x0F, 0x85][..]) || site % 8 == 7 {
         return Err(format!(
            "the gift button branch at {site:#x} is no patchable jne"
         ));
      }
      return CodePatch::at(ix, site, &[0x90, 0xE9]);
   }
   let delta = target.cast_signed() - site.cast_signed();
   if delta % 4 != 0 || !(-(1 << 27)..(1 << 27)).contains(&delta) {
      return Err(format!("gift button branch at {site:#x} out of B range"));
   }
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_sign_loss,
      reason = "checked 26-bit signed word offset"
   )]
   let jump = 0x1400_0000 | (((delta >> 2) as u32) & 0x03FF_FFFF);
   CodePatch::at(ix, site, &jump.to_le_bytes())
}

//! The scroll that brings a message into view: where the chat pane keeps its
//! list and rows, and the list's own scroll to one of them.
//!
//! The pane holds the id of an entity with a list and the rows it draws, in
//! order. Its code that jumps to a message reads both:
//!
//! ```text
//! rows:   model = entities.get(pane.model); (ptr, len) = rows_of(model);
//!         loop { if ptr[i].id == message { .. } }
//! list:   if let Some(list) = model.list { list.count += 1; .. }
//! ```

use crate::{
   Found,
   index::{
      Func,
      Index,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
      op::x86_reg,
   },
   locate::{
      fields::text_fields,
      message::MessageRow,
      rail::borrows,
      rows::decode,
   },
   only,
};

/// The chat pane's source, which holds the jump to a message.
const PANE_SOURCE: &str = "chat/history_pane.rs";
/// The chat pane's source for edits.
const EDIT_SOURCE: &str = "chat/pane_edit.rs";
/// The list state's source.
const LIST_SOURCE: &str = "virtual_list/state.rs";
/// The list's number for an alignment that scrolls no further than it takes,
/// and not at all for a row in view.
const NEAREST: u64 = 3;
/// What a list that never follows its end holds in place of whether it does.
const NEVER: u64 = 2;
/// The most steps up to the store of the setter for following the end.
const SETTER: usize = 12;
/// `pin + PIN_TOP` holds how far below the top of the chat the message was,
/// the first of four `f32`s.
pub const PIN_TOP: usize = 0x8;
/// `pin + PIN_KIND` holds a bool, or [`NO_PIN`] while nothing is pinned.
pub const PIN_KIND: usize = 0x18;
pub const NO_PIN: u8 = 2;
/// The most steps from the entity lookup to the call for its rows, with a type
/// check between them.
const TYPE_CHECK: usize = 26;
/// The most steps an accessor of one field takes.
const ACCESSOR: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageReveal {
   /// `fn(list: &VirtualListState, row: usize) -> bool`, which has the next
   /// draw scroll `row` into view, and does nothing for one in view or while
   /// another scroll waits.
   pub reveal:         usize,
   /// `EntityMap::get(&map, generation: u32, index: u32) -> (*data, *vtable)`.
   pub entity_map_get: usize,
   pub app_entities:   usize,
   /// `pane + model` holds the id of the entity below, whose first half is 0
   /// while there is none.
   pub model:          usize,
   /// `entity + rows` holds a pointer to the rows, one `Rc` each, and how many.
   pub rows:           usize,
   /// `entity + list` holds the list, null while there is none.
   pub list:           usize,
   /// `row + id` holds a row's message id, `row` its `Rc` allocation.
   pub id:             usize,
   /// `*list + follows` holds 1 while the list stays at its end as rows grow.
   pub follows:        usize,
   /// `fn(list: &VirtualListState, follow: bool)`, which sets that, and with
   /// `true` drops a scroll that waits.
   pub follow:         usize,
   /// `pane + pin` holds the id of the message being edited, which the pane
   /// keeps where it was in view as the edit box opens. See [`PIN_KIND`].
   pub pin:            usize,
}

pub fn message_reveal(ix: &Index<'_>, row: &MessageRow) -> Found<MessageReveal> {
   let fields = text_fields(ix)?;
   let get = fields.entity_map_get;
   // A row's `Rc` counts two words ahead of it, as its message's does.
   let id = row.value + row.id;
   let mut models = Vec::new();
   let mut accessors = Vec::new();
   let mut lists = Vec::new();
   for func in ix.source(PANE_SOURCE).iter() {
      let steps = func.flat_steps();
      for (model, accessor) in rows_read(ix, &steps, get, id) {
         models.push(model);
         accessors.push(accessor);
      }
      lists.extend(
         func
            .calls()
            .into_iter()
            .filter_map(|callee| list_field(ix, &ix.func(callee).ok()?, get)),
      );
   }
   let (reveal, follows) = reveal(ix)?;
   Ok(MessageReveal {
      reveal,
      entity_map_get: get,
      app_entities: fields.layout.app_entities,
      model: only(models, "the chat pane's rows")?,
      rows: only(accessors, "the rows' field")?,
      list: only(lists, "the rows' list")?,
      id,
      follows,
      follow: follow(ix, follows)?,
      pin: pin(ix)?,
   })
}

/// Where `steps` read the model's id from the pane and the rows from the
/// model, for each loop over them that looks for a message.
fn rows_read(ix: &Index<'_>, steps: &[Step], get: usize, id: usize) -> Vec<(usize, usize)> {
   let mut found = Vec::new();
   flow::walk(ix.isa, steps, |at, step, regs| {
      let Op::Call(lookup) = step.op else {
         return;
      };
      let before = &steps[at.saturating_sub(8)..at];
      let Some(model) = model_read(ix, before, regs, lookup, get) else {
         return;
      };
      let checks = &steps[at + 1..steps.len().min(at + 1 + TYPE_CHECK)];
      found.extend(checks.iter().enumerate().find_map(|(next, step)| {
         let Op::Call(accessor) = step.op else {
            return None;
         };
         let rows = slice_field(ix, accessor)?;
         steps[at + 2 + next..]
            .iter()
            .any(|step| tests_field(ix, step, id))
            .then_some((model, rows))
      }));
   });
   found
}

/// The pane's field a call of `lookup` finds the entity of, from the steps
/// before it: `get` is handed both halves of the id, and a wrapper around it
/// the id's address.
fn model_read(
   ix: &Index<'_>,
   before: &[Step],
   regs: &flow::Regs,
   lookup: usize,
   get: usize,
) -> Option<usize> {
   // A frame register keeps its value across the few steps looked at.
   let on_stack = |base: Reg| matches!(regs[usize::from(base)], Val::Stack(_));
   let field = if lookup == get {
      before.iter().find_map(|step| {
         let Op::Load {
            base,
            offset,
            size: 4,
            ..
         } = step.op
         else {
            return None;
         };
         if on_stack(base) {
            return None;
         }
         before
            .iter()
            .any(|step| {
               matches!(step.op, Op::Load { base: other, offset: half, size: 4, .. }
                  if other == base && half == offset + 4)
            })
            .then_some(offset)
      })
   } else {
      let wrapper = ix.func(lookup).ok()?;
      if !wrapper.calls().contains(&get) {
         return None;
      }
      let first = ix.isa.arg(0)?;
      before.iter().rev().find_map(|step| match step.op {
         Op::Offset { reg, base, offset } if reg == first && !on_stack(base) => Some(offset),
         _ => None,
      })
   }?;
   usize::try_from(field).ok().filter(|&field| field != 0)
}

/// The field a short function returns as a slice, a pointer then a length.
fn slice_field(ix: &Index<'_>, func: usize) -> Option<usize> {
   let steps = ix.func(func).ok()?.head(ACCESSOR);
   if !steps.iter().any(|step| step.op == Op::Ret) {
      return None;
   }
   let first = ix.isa.arg(0)?;
   let loads = steps
      .iter()
      .filter_map(|step| match step.op {
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if base == first => usize::try_from(offset).ok(),
         _ => None,
      })
      .collect::<Vec<_>>();
   match loads[..] {
      [ptr, len] if len == ptr + 8 => Some(ptr),
      _ => None,
   }
}

/// Whether `step` compares a register with the field at `id`.
fn tests_field(ix: &Index<'_>, step: &Step, id: usize) -> bool {
   use iced_x86::{
      Mnemonic,
      OpKind,
      Register,
   };

   matches!(step.native, Native::X86(Mnemonic::Cmp))
      && decode(ix, step).is_some_and(|insn| {
         insn.memory_displacement64() == id as u64
            && insn.memory_index() == Register::None
            && (insn.op0_kind() == OpKind::Memory) != (insn.op1_kind() == OpKind::Memory)
      })
}

/// The model's field `func` hands out the list from, when it is one that does:
/// it finds the model with `get`, or is handed it, and counts one more owner
/// of the list or leaves that to the clone it ends in.
fn list_field(ix: &Index<'_>, func: &Func<'_>, get: usize) -> Option<usize> {
   let steps = func.head(64);
   let first = ix.isa.arg(0)?;
   if steps.len() <= ACCESSOR {
      return steps.array_windows().find_map(|[load, address, test, ..]: &[Step; 3]| {
         match (load.op, address.op, test.native) {
            (
               Op::Load {
                  base,
                  offset,
                  size: 8,
                  ..
               },
               Op::Offset {
                  reg,
                  base: from,
                  offset: same,
               },
               Native::X86(iced_x86::Mnemonic::Test),
            ) if base == first && reg == first && from == first && offset == same => {
               usize::try_from(offset).ok()
            },
            _ => None,
         }
      });
   }
   let at = steps.iter().position(|step| step.op == Op::Call(get))?;
   steps[at + 1..].iter().enumerate().find_map(|(next, step)| {
      let Op::Load {
         reg: list,
         offset,
         size: 8,
         ..
      } = step.op
      else {
         return None;
      };
      let after = &steps[at + 2 + next..];
      after[..after.len().min(4)]
         .iter()
         .any(|step| counts_owner(ix, step, list))
         .then(|| usize::try_from(offset).ok())?
   })
}

/// Whether `step` is `inc qword ptr [list]`.
fn counts_owner(ix: &Index<'_>, step: &Step, list: Reg) -> bool {
   matches!(step.native, Native::X86(iced_x86::Mnemonic::Inc))
      && decode(ix, step).is_some_and(|insn| {
         insn.memory_displacement64() == 0
            && x86_reg(insn.memory_base()) == Some(list)
      })
}

/// `VirtualListState`'s scroll to a row, which stores a request for the next
/// draw: a kind, the row, a zero offset and an alignment. It then has the list
/// no longer follow its end, unless it never does.
fn reveal(ix: &Index<'_>) -> Found<(usize, usize)> {
   let found = ix
      .source(LIST_SOURCE)
      .iter()
      .filter_map(|func| {
         let (_, true, state) = borrows(ix, func.start)? else {
            return None;
         };
         let steps = func.steps();
         let stores = |wanted: &dyn Fn(Value) -> bool, at, width| {
            steps.iter().any(|step| {
               matches!(step.op, Op::Store { value, base, offset, size }
                  if base == state && offset == at && size == width && wanted(value))
            })
         };
         let requests = steps.iter().any(|step| {
            matches!(step.op, Op::Store { value: Value::Imm(1), base, offset, size: 8 }
               if base == state
                  && stores(&|value| matches!(value, Value::Reg(_)), offset + 8, 8)
                  && stores(&|value| value == Value::Imm(0), offset + 16, 8)
                  && stores(&|value| value == Value::Imm(NEAREST), offset + 24, 1))
         });
         let follows = steps.iter().find_map(|step| match step.op {
            Op::CmpMem {
               base,
               offset,
               size: 1,
               value: NEVER,
            } if base == state && stores(&|value| value == Value::Imm(0), offset, 1) => {
               usize::try_from(offset).ok()
            },
            _ => None,
         })?;
         requests.then_some((func.start, follows))
      })
      .collect();
   only(found, "the list's scroll to a row")
}

/// `VirtualListState`'s setter of the field at `follows`.
fn follow(ix: &Index<'_>, follows: usize) -> Found<usize> {
   let given = ix.isa.arg(1).ok_or("no second argument")?;
   let found = ix
      .source(LIST_SOURCE)
      .iter()
      .filter(|func| {
         borrows(ix, func.start).is_some_and(|(_, mutable, state)| {
            mutable
               && func.head(SETTER).iter().any(|step| {
                  matches!(step.op, Op::Store { value: Value::Reg(value), base, offset, size: 1 }
                     if value == given
                        && base == state
                        && usize::try_from(offset) == Ok(follows))
               })
         })
      })
      .map(|func| func.start)
      .collect();
   only(found, "the list's follow setter")
}

/// The pane's field with the message kept in place: the start of an edit
/// stores four `f32`s and a bool, and the pane stores [`NO_PIN`] over that bool
/// when the user scrolls.
fn pin(ix: &Index<'_>) -> Found<usize> {
   let edits = ix.source(EDIT_SOURCE);
   let clears = |kind: isize| {
      edits.iter().any(|func| {
         func.steps().iter().any(|step| {
            matches!(step.op, Op::Store { value: Value::Imm(value), offset, size: 1, .. }
               if value == u64::from(NO_PIN) && offset == kind)
         })
      })
   };
   let mut found = Vec::new();
   for func in edits.iter() {
      let steps = func.steps();
      let floats = steps
         .iter()
         .filter_map(|step| float_store(ix, step))
         .collect::<Vec<_>>();
      found.extend(steps.iter().filter_map(|step| {
         let Op::Store {
            value: Value::Reg(_),
            base,
            offset: kind,
            size: 1,
         } = step.op
         else {
            return None;
         };
         let pin = usize::try_from(kind).ok()?.checked_sub(PIN_KIND)?;
         // The first is stored a few bytes at a time.
         (PIN_TOP + 4..PIN_KIND)
            .step_by(4)
            .all(|at| floats.contains(&(base, pin + at)))
            .then(|| clears(kind).then_some(pin))?
      }));
   }
   only(found, "the message an edit keeps in place")
}

/// The field `step` stores an `f32` in.
fn float_store(ix: &Index<'_>, step: &Step) -> Option<(Reg, usize)> {
   if !matches!(step.native, Native::X86(iced_x86::Mnemonic::Movss | iced_x86::Mnemonic::Movd)) {
      return None;
   }
   let insn = decode(ix, step)?;
   (insn.op0_kind() == iced_x86::OpKind::Memory && insn.memory_index() == iced_x86::Register::None)
      .then_some(())?;
   Some((
      x86_reg(insn.memory_base())?,
      usize::try_from(insn.memory_displacement64()).ok()?,
   ))
}

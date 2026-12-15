//! What draws the server list's entries.

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
   locate::x86_frame,
   one,
};

/// Home's element id, the server list's first entry.
pub const HOME: &[u8] = b"rail-home";
/// A server folder's element id.
pub const FOLDER: &[u8] = b"rail-folder";
/// The list's element id, which the server list's render names it with.
pub const LIST: &[u8] = b"rail-list";
/// The list state's source, whose `RefCell` borrow panics `remeasure` names.
const LIST_SOURCE: &str = "virtual_list/state.rs";
/// The places that draw an entry, all in the server list's own code with its
/// `Rail`: the list's closure and two others that look an entry up first,
/// which macOS builds fold into one. Build 101557 draws through five closures,
/// one per kind of entry.
const ENTRY_CALLERS: std::ops::RangeInclusive<usize> = 2..=5;
/// What a hashbrown table's control bytes span past its bucket mask: one, and
/// a group, 16 bytes with SSE2 on x86-64 and 8 on arm64.
const fn ctrl_tail(isa: Isa) -> isize {
   if matches!(isa, Isa::Aarch64) { 9 } else { 17 }
}

/// The server list's `ListState`, and the method that forgets the heights it
/// measured for its entries.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct List {
   /// `fn(out: &mut Div, &Rail, window, cx) -> out`, the server list's render.
   pub render:    usize,
   /// Where `Rail` keeps its `ListState`, a pointer to the box of an
   /// `Rc<RefCell<_>>`.
   pub field:     isize,
   /// Where that box keeps the `RefCell`'s borrow count.
   pub borrow:    isize,
   /// `ListState::remeasure(&self)`, which lays every entry out anew.
   pub remeasure: usize,
}

/// `fn(out: &mut AnyElement, &Rail, index: usize, u32, bool, window, cx) ->
/// out`, which draws the server list's entry `index`: Home first, then the
/// notifications, the servers and the folders.
///
/// It is the one function that loads both Home's and a folder's element ids,
/// with `ENTRY_CALLERS` callers.
pub fn item(ix: &Index<'_>) -> Found<usize> {
   let home = loader(ix, HOME)?;
   let folder = loader(ix, FOLDER)?;
   // Build 2383 draws folders in a callee of the entry's own.
   let outlined = || {
      ix.func(folder)
         .is_ok_and(|folder| folder.callers().iter().all(|caller| caller.start == home))
   };
   if home != folder && !outlined() {
      return Err(format!(
         "Home is drawn by {home:#x} and folders by {folder:#x}"
      ));
   }
   let callers = ix.func(home)?.callers().len();
   if !ENTRY_CALLERS.contains(&callers) {
      return Err(format!(
         "the server list entries have {callers} callers, not {ENTRY_CALLERS:?}"
      ));
   }
   crate::locate::entry_hookable(ix, home)?;
   Ok(home)
}

/// The server list's render, the field its `ListState` sits in and the
/// method that forgets the heights it measured.
///
/// The render calls a few of the list's methods with the field's address.
/// Each opens with the `RefCell`'s borrow check. Among the functions in
/// `LIST_SOURCE`, `remeasure` is the one that borrows the state mutably and
/// fills a table's control bytes with `0xFF`, emptying the heights it keeps.
pub fn list(ix: &Index<'_>) -> Found<List> {
   let render = loader(ix, LIST)?;
   ix.func(render)?
      .callers()
      .one("the server list render's caller")?;
   let this = ix.isa.slot_arg(0).ok_or("no register for self")?;
   let first = ix.isa.arg(0).ok_or("no register for the first argument")?;
   // `first = &self.field`, then a call with it.
   let mut field_arg = None;
   let mut methods = Vec::new();
   flow::follow(
      ix.isa,
      &ix.func(render)?.flat_steps(),
      this,
      |step, holds| {
         match step.op {
            Op::Offset { reg, base, offset } if reg == first && holds(base) => {
               field_arg = Some(offset);
            },
            Op::Call(called) => {
               let target = through_thunk(ix, called);
               if let Some(field) = field_arg.take()
                  && let Some((borrow, ..)) = borrows(ix, target)
               {
                  methods.push((field, borrow, target));
               }
            },
            _ if flow::calls(step) || step.writes & 1 << first != 0 => field_arg = None,
            _ => {},
         }
      },
   );
   let mut fields = methods.iter().map(|m| (m.0, m.1)).collect::<Vec<_>>();
   fields.sort_unstable();
   fields.dedup();
   let (field, borrow) = one("the server list's list field", &fields)?;
   let found = ix
      .source(LIST_SOURCE)
      .iter()
      .filter(|func| {
         borrows(ix, func.start).is_some_and(|(offset, mutable, state)| {
            mutable && offset == borrow && clears(ix, &func.steps(), state)
         })
      })
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   let remeasure = one("the server list's remeasure", &found)?;
   crate::locate::entry_hookable(ix, render)?;
   Ok(List {
      render,
      field,
      borrow,
      remeasure,
   })
}

/// Where a method of a `ListState` keeps its `RefCell`'s borrow count,
/// whether it borrows mutably, and the register holding the state: `s =
/// [self]`, then `[s+b]` checked against 0 and set to -1, or loaded and
/// checked against `isize::MAX`. Both checks read through `s`, so they stop at
/// its first write or call.
fn borrows(ix: &Index<'_>, func: usize) -> Option<(isize, bool, Reg)> {
   let first = ix.isa.arg(0)?;
   let head = ix.func(func).ok()?.head(24);
   let at = head.iter().position(
      |step| matches!(step.op, Op::Load { base, offset: 0, size: 8, .. } if base == first),
   )?;
   let Op::Load { reg: state, .. } = head[at].op else {
      return None;
   };
   let rest = until_written(&head[at + 1..head.len().min(at + 6)], state);
   if let Op::CmpMem {
      base,
      offset,
      size: 8,
      value: 0,
   } = rest.first()?.op
      && base == state
      && rest.iter().any(|step| {
         step.op
            == Op::Store {
               value: Value::Imm(u64::MAX),
               base: state,
               offset,
               size: 8,
            }
      })
   {
      return Some((offset, true, state));
   }
   // arm64 may load the `isize::MAX` it compares with before the count.
   let count_at = rest
      .iter()
      .position(|step| matches!(step.op, Op::Load { base, size: 8, .. } if base == state))?;
   let Op::Load {
      reg: count, offset, ..
   } = rest[count_at].op
   else {
      return None;
   };
   if compared_to_max(ix, rest, count_at, count) {
      Some((offset, false, state))
   } else if taken_if_zero(&rest[count_at + 1..], count, state, offset) {
      Some((offset, true, state))
   } else {
      None
   }
}

/// Whether arm64 code takes the borrow count `[state + offset]` it loaded into
/// `count`: `cbnz count` away, then -1 stored back through a register.
fn taken_if_zero(steps: &[Step], count: Reg, state: Reg, offset: isize) -> bool {
   let Some((first, rest)) = steps.split_first() else {
      return false;
   };
   matches!(first.native, Native::Arm64(Insn::Cbz { rt, nonzero: true, .. }) if rt == count)
      && rest.windows(2).any(|pair| {
         matches!(pair[0].op, Op::Imm { reg, value: u64::MAX }
            if pair[1].op == Op::Store { value: Value::Reg(reg), base: state, offset, size: 8 })
      })
}

/// Whether `count`, loaded at `steps[count_at]`, is compared with
/// `isize::MAX` set in another register, before either changes.
fn compared_to_max(ix: &Index<'_>, steps: &[Step], count_at: usize, count: Reg) -> bool {
   let after = until_written(&steps[count_at + 1..], count);
   after.iter().enumerate().any(|(at, cmp)| {
      let before = &steps[..count_at + 1 + at];
      before.iter().enumerate().any(|(set, step)| {
         matches!(step.op, Op::Imm { reg: max, value } if value == isize::MAX as u64
            && before[set + 1..].iter().all(|step| step.writes & 1 << max == 0)
            && compares(ix, cmp, count, max))
      })
   })
}

/// Whether `step` is a `cmp` of registers `a` and `b`, either way round.
fn compares(ix: &Index<'_>, step: &Step, a: Reg, b: Reg) -> bool {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      Register,
   };
   let operands = match step.native {
      Native::Arm64(Insn::CmpReg { rn, rm, wide: true }) => (Some(rn), Some(rm)),
      Native::X86(Mnemonic::Cmp) => {
         let Some(code) = ix.image.read(step.at, usize::from(step.len)) else {
            return false;
         };
         let insn = Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode();
         let gpr = |register: Register| {
            let full = register.full_register();
            Some(full)
               .filter(|full| full.is_gpr64())
               .and_then(|full| Reg::try_from(full.number()).ok())
         };
         (gpr(insn.op0_register()), gpr(insn.op1_register()))
      },
      _ => return false,
   };
   operands == (Some(a), Some(b)) || operands == (Some(b), Some(a))
}

/// Whether `steps` empty a hashbrown table kept in the state, as
/// `RawTable::clear` does: `memset(ctrl, 0xFF, bucket_mask + ctrl_tail)` with
/// `ctrl = [s + c]` and `bucket_mask = [s + c + 8]`, `s` the borrowed state.
/// `s` holds the state from the borrow to the call, with no call before it, and
/// each argument keeps its value until the call.
fn clears(ix: &Index<'_>, steps: &[Step], state: Reg) -> bool {
   let (Some(first), Some(table), Some(fill), Some(len)) =
      (ix.isa.arg(0), ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2))
   else {
      return false;
   };
   let Some(borrow) = steps.iter().position(|step| {
      matches!(step.op, Op::Load { reg, base, offset: 0, size: 8 } if reg == state && base == first)
   }) else {
      return false;
   };
   let kept = |from: usize, to: usize, reg: Reg| {
      steps[from + 1..to]
         .iter()
         .all(|step| step.writes & 1 << reg == 0)
   };
   steps.iter().enumerate().skip(borrow + 1).any(|(at, step)| {
      if !matches!(step.op, Op::Imm { reg, value: 0xFF } if reg == fill) {
         return false;
      }
      let Some(call) = steps[at + 1..steps.len().min(at + 5)]
         .iter()
         .position(flow::calls)
         .map(|after| at + 1 + after)
      else {
         return false;
      };
      if steps[borrow + 1..call].iter().any(flow::calls) || !kept(borrow, call, state) {
         return false;
      }
      let from = at.saturating_sub(8).max(borrow + 1);
      let find = |want: &dyn Fn(Op) -> bool| (from..call).rev().find(|&i| want(steps[i].op));
      let Some(ctrl_at) = find(
         &|op| matches!(op, Op::Load { reg, base, size: 8, .. } if reg == table && base == state),
      ) else {
         return false;
      };
      let Op::Load { offset: ctrl, .. } = steps[ctrl_at].op else {
         return false;
      };
      let Some(len_at) = find(
         &|op| matches!(op, Op::Offset { reg, offset, .. } if reg == len && offset == ctrl_tail(ix.isa)),
      ) else {
         return false;
      };
      let Op::Offset { base: mask, .. } = steps[len_at].op else {
         return false;
      };
      let Some(mask_at) = (from..len_at).rev().find(|&i| {
         steps[i].op
            == Op::Load {
               reg:    mask,
               base:   state,
               offset: ctrl + 8,
               size:   8,
            }
      }) else {
         return false;
      };
      kept(ctrl_at, call, table)
         && kept(len_at, call, len)
         && kept(at, call, fill)
         && kept(mask_at, len_at, mask)
   })
}

/// Where the `jmp [slot]` thunk at `target` leads, or `target` itself.
fn through_thunk(ix: &Index<'_>, target: usize) -> usize {
   let Ok(func) = ix.func(target) else {
      return target;
   };
   // macOS thunks open `push rbp; mov rbp, rsp; pop rbp` before the jump.
   let head = func.head(4);
   let jump = match x86_frame(ix, &head) {
      0 => head.first(),
      frame => {
         head
            .get(frame + 1)
            .filter(|_| ix.image.read(head[frame].at, 1) == Some(&[0x5D][..]))
      },
   };
   match jump.map(|step| step.op) {
      Some(Op::Jump(tail)) if !(func.start..func.end).contains(&tail) => tail,
      _ => target,
   }
}

/// `steps` up to the first call or write to `reg`.
fn until_written(steps: &[Step], reg: Reg) -> &[Step] {
   let end = steps
      .iter()
      .position(|step| flow::calls(step) || step.writes & 1 << reg != 0)
      .unwrap_or(steps.len());
   &steps[..end]
}

/// The one function loading `key`. Ids sit back to back without a NUL, so
/// this counts loads of the id's first byte, as `counts` does.
pub(crate) fn loader(ix: &Index<'_>, key: &[u8]) -> Found<usize> {
   let name = String::from_utf8_lossy(key);
   let mut funcs = ix
      .text(key)
      .into_iter()
      .flat_map(|at| ix.loads_of(at..at + 1))
      .map(|(site, _)| {
         ix.function(site)
            .map(|func| func.start)
            .ok_or_else(|| format!("the {name} load at {site:#x} is in no function"))
      })
      .collect::<Found<Vec<_>>>()?;
   funcs.sort_unstable();
   funcs.dedup();
   one(&format!("{name} loader"), &funcs)
}

/// Where the server list keeps its entries, its folders and which folders are
/// open, as its render reads them to list an open folder's servers.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Folders {
   /// `Rail`'s `Vec` of entries: pointer, then length, and an entry's size.
   /// An entry opens with its `u32` kind, and one of `tile_kind` indexes the
   /// tiles by its second word.
   pub items:      isize,
   pub entry_size: usize,
   pub tile_kind:  u32,
   /// `Rail`'s `Vec` of tiles: pointer, then length, and a tile's size. A
   /// tile whose first word is `u64::MAX` is a server, any other a folder.
   pub tiles:      isize,
   pub tile_size:  usize,
   /// Where a folder tile keeps its `u64` id.
   pub folder_id:  isize,
   /// Where a folder tile keeps its `Vec<u64>` of server ids' pointer, the
   /// length after it.
   pub servers:    isize,
   /// `Rail`'s `HashSet<u64>` of the open folders' ids, its raw table first:
   /// control bytes, bucket mask, growth left, items.
   pub open:       isize,
}

/// Where the server list keeps its folders, from its render. x86-64 only.
///
/// The render lists the open folders' servers in a loop over the entries: an
/// entry of the tile kind, its tile, the tile's id looked up in the open set,
/// then the tile's servers as pointer and length. The entry renderer checks
/// its index against the same entry `Vec`.
pub fn folders(ix: &Index<'_>, list: &List, item: usize) -> Found<Folders> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("x86-64 only".to_owned());
   }
   let steps = ix.func(list.render)?.steps();
   let found = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let (rail, mut found) = folder_loop(ix, &steps, at, step)?;
         found.items = entries(ix, &steps[..=at], rail)?;
         Some(found)
      })
      .collect::<Vec<_>>();
   let mut found = one("the server list's folder loop", &dedup(found))?;
   found.entry_size = entry_size(ix, item, found.items)?;
   Ok(found)
}

/// The entry size the entry renderer scales its index by (`shl index, n`),
/// once it checked the index against the entries' length.
fn entry_size(ix: &Index<'_>, item: usize, items: isize) -> Found<usize> {
   use iced_x86::{
      Mnemonic::{
         Cmp,
         Shl,
      },
      OpKind,
   };
   let rail = ix.isa.slot_arg(0).ok_or("no register for self")?;
   let index = ix.isa.slot_arg(1).ok_or("no register for the index")?;
   let head = ix.func(item)?.head(32);
   let checked = head
      .iter()
      .position(|step| x86_mem(ix, step, Cmp) == Some((index, rail, items + 8)))
      .ok_or_else(|| format!("the entry renderer reads no entries at self+{items:#x}"))?;
   let shifts = head[checked..]
      .iter()
      .filter_map(|step| x86_insn(ix, step, Shl))
      .filter(|insn| insn.op1_kind() == OpKind::Immediate8)
      .map(|insn| insn.immediate8())
      .collect::<Vec<_>>();
   let shift = one("the entry renderer's index scale", &dedup(shifts))?;
   // The kind and the tile index fit in an entry.
   1usize
      .checked_shl(u32::from(shift))
      .filter(|&size| (16..=256).contains(&size))
      .ok_or_else(|| format!("the server list's entries are {shift} shifts wide"))
}

/// The loop's body from the kind test at `steps[at]`, with `items` left 0,
/// and where the test reads the kind from the loop's pointer, which may point
/// into the entry.
fn folder_loop(ix: &Index<'_>, steps: &[Step], at: usize, step: &Step) -> Option<(Reg, Folders)> {
   use iced_x86::Mnemonic::{
      Add,
      Cmp,
   };
   let Op::CmpMem {
      base: entry,
      offset: kind_at,
      size: 4,
      value,
   } = step.op
   else {
      return None;
   };
   let tile_kind = u32::try_from(value).ok()?;
   let rest = steps.get(at + 1..steps.len().min(at + 48))?;
   let mut rest = rest.iter();
   let index = rest.find_map(|step| {
      match step.op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } if base == entry && offset == kind_at + 8 => Some(reg),
         _ => None,
      }
   })?;
   let (_, rail, tiles_len) =
      rest.find_map(|step| x86_mem(ix, step, Cmp).filter(|&(reg, ..)| reg == index))?;
   let (tile, size) = rest.find_map(|step| x86_imul(ix, step, index))?;
   let (_, base, tiles) =
      rest.find_map(|step| x86_mem(ix, step, Add).filter(|&(reg, ..)| reg == tile))?;
   if base != rail || tiles_len != tiles + 8 {
      return None;
   }
   rest.find(|step| {
      step.op
         == Op::CmpMem {
            base:   tile,
            offset: 0,
            size:   8,
            value:  u64::MAX,
         }
   })?;
   let arg0 = ix.isa.arg(0)?;
   let arg1 = ix.isa.arg(1)?;
   let (mut folder_id, mut open) = (None, None);
   for step in rest.by_ref() {
      match step.op {
         Op::Offset { reg, base, offset } if reg == arg1 && base == tile => {
            folder_id = Some(offset);
         },
         Op::Offset { reg, base, offset } if reg == arg0 && base == rail => open = Some(offset),
         Op::Call(_) if folder_id.is_some() && open.is_some() => break,
         _ if flow::calls(step) => (folder_id, open) = (None, None),
         _ => {
            if step.writes & 1 << arg0 != 0 {
               open = None;
            }
            if step.writes & 1 << arg1 != 0 {
               folder_id = None;
            }
         },
      }
   }
   let (folder_id, open) = (folder_id?, open?);
   let loads = rest
      .take(8)
      .filter_map(|step| {
         match step.op {
            Op::Load {
               base,
               offset,
               size: 8,
               ..
            } if base == tile => Some(offset),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let servers = *loads.first()?;
   let size = usize::try_from(size).ok()?;
   let fits =
      |offset: isize, len: usize| usize::try_from(offset).is_ok_and(|offset| offset + len <= size);
   (loads.get(1) == Some(&(servers + 8)) && fits(servers, 16) && fits(folder_id, 8)).then_some((
      rail,
      Folders {
         items: 0,
         entry_size: 0,
         tile_kind,
         tiles,
         tile_size: size,
         folder_id,
         servers,
         open,
      },
   ))
}

/// Where the loop's entries come from: the last load from the `Rail` in
/// `rail` before the loop's kind test, which `steps` ends at, that the test
/// reads through, with the entries' length read beside it.
fn entries(ix: &Index<'_>, steps: &[Step], rail: Reg) -> Option<isize> {
   let (test, before) = steps.split_last()?;
   let Op::CmpMem {
      base: entry,
      offset: kind_at,
      ..
   } = test.op
   else {
      return None;
   };
   let before = &before[before.len().saturating_sub(24)..];
   let (at, reg, items) = before.iter().enumerate().rev().find_map(|(at, step)| {
      match step.op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } if base == rail => Some((at, reg, offset)),
         _ => None,
      }
   })?;
   let len = before.iter().any(|step| {
      matches!(step.op, Op::Load { base, offset, size: 8, .. } if base == rail && offset == items + 8)
   });
   // The test reads the kind where `tile_at` does, at the entry's start.
   let start = derived(ix, &before[at + 1..], reg)[usize::from(entry)]
      .is_some_and(|bias| bias + kind_at == 0);
   (len && start).then_some(items)
}

/// How far past `reg`'s pointer each register points after `steps`, for
/// those that point into what it points at: copies, `lea`s off it and sums
/// with it. A sum with another register counts as whole entries, as the loop
/// scales its index.
fn derived(ix: &Index<'_>, steps: &[Step], reg: Reg) -> [Option<isize>; 16] {
   use iced_x86::{
      Mnemonic::{
         Add,
         Lea,
         Sub,
      },
      OpKind,
   };
   let mut bias = [None; 16];
   bias[usize::from(reg)] = Some(0);
   for step in steps {
      let of = |reg: iced_x86::Register| gpr64(reg).and_then(|reg| bias[usize::from(reg)]);
      let imm = |insn: &iced_x86::Instruction| {
         matches!(
            insn.op1_kind(),
            OpKind::Immediate8to64 | OpKind::Immediate32to64
         )
         .then(|| isize::try_from(insn.immediate(1).cast_signed()).ok())
         .flatten()
      };
      let into = match step.op {
         Op::Move { dst, src } => bias[usize::from(src)].map(|by| (dst, by)),
         Op::Offset { reg, base, offset } => bias[usize::from(base)].map(|by| (reg, by + offset)),
         _ => {
            let lea = x86_insn(ix, step, Lea).and_then(|insn| {
               let disp = isize::try_from(insn.memory_displacement64().cast_signed()).ok()?;
               match (of(insn.memory_base()), of(insn.memory_index())) {
                  (Some(by), None) | (None, Some(by)) => Some((insn, by + disp)),
                  _ => None,
               }
            });
            let add = || {
               x86_insn(ix, step, Add).and_then(|insn| {
                  match (of(insn.op0_register()), insn.op1_kind()) {
                     (Some(by), OpKind::Register) => Some((insn, by)),
                     (Some(by), _) => Some((insn, by + imm(&insn)?)),
                     (None, OpKind::Register) => Some((insn, of(insn.op1_register())?)),
                     (None, _) => None,
                  }
               })
            };
            let sub = || {
               x86_insn(ix, step, Sub).and_then(|insn| {
                  let by = of(insn.op0_register())?;
                  match insn.op1_kind() {
                     OpKind::Register => Some((insn, by)),
                     _ => Some((insn, by - imm(&insn)?)),
                  }
               })
            };
            lea.or_else(add)
               .or_else(sub)
               .filter(|(insn, _)| insn.op0_kind() == OpKind::Register)
               .and_then(|(insn, by)| Some((gpr64(insn.op0_register())?, by)))
         },
      };
      for (at, slot) in bias.iter_mut().enumerate() {
         if step.writes & 1 << at != 0 {
            *slot = None;
         }
      }
      if let Some((reg, by)) = into {
         bias[usize::from(reg)] = Some(by);
      }
   }
   bias
}

/// Which argument of the next call in `steps` carries `reg`'s value, in a
/// register or in a stack slot the call reads it from.
fn argument(ix: &Index<'_>, steps: &[Step], reg: Reg) -> Option<usize> {
   const RSP: Reg = 4;
   let mut held = 1_u32 << reg;
   // Offsets from `rsp` of the slots that still hold the value.
   let mut slots = Vec::<isize>::new();
   for step in steps {
      if flow::calls(step) {
         return (0..16)
            .find(|&n| ix.isa.arg(n).is_some_and(|reg| held & 1 << reg != 0))
            .or_else(|| {
               slots
                  .iter()
                  .find_map(|&at| crate::locate::stack_arg(ix, at + 8))
            });
      }
      match step.op {
         // Moves `rsp` by more than `writeback` says, so the slots are lost.
         Op::Move { dst: RSP, .. } | Op::Offset { reg: RSP, .. } => return None,
         _ => {},
      }
      // A `push`, `pop` or `sub rsp` moves the slots, and a `push` writes the
      // new top.
      if let Some((RSP, by)) = step.writeback {
         let push = x86_insn(ix, step, iced_x86::Mnemonic::Push);
         for slot in &mut slots {
            *slot -= by;
         }
         slots.retain(|&slot| slot >= if push.is_some() { 8 } else { 0 });
         if push.is_some_and(|insn| {
            insn.op0_kind() == iced_x86::OpKind::Register
               && gpr64(insn.op0_register()).is_some_and(|reg| held & 1 << reg != 0)
         }) {
            slots.push(0);
         }
      }
      let written = match step.op {
         Op::Store {
            base: RSP,
            offset,
            size,
            ..
         }
         | Op::VecStore {
            base: RSP,
            offset,
            size,
            ..
         } => Some((offset, isize::from(size))),
         Op::StorePair {
            base: RSP,
            offset,
            size,
            ..
         }
         | Op::VecStorePair {
            base: RSP,
            offset,
            size,
            ..
         } => Some((offset, 2 * isize::from(size))),
         _ => None,
      };
      if let Some((offset, len)) = written {
         slots.retain(|&slot| slot + 8 <= offset || offset + len <= slot);
      }
      let into = match step.op {
         Op::Store {
            value: Value::Reg(value),
            base: RSP,
            offset,
            size: 8,
         } if held & 1 << value != 0 => {
            slots.push(offset);
            None
         },
         Op::Move { dst, src } if held & 1 << src != 0 => Some(dst),
         _ => None,
      };
      held &= !step.writes;
      if let Some(reg) = into {
         held |= 1 << reg;
      }
   }
   None
}

/// `<AnyView as Element>::request_layout` and the `AnyView` fields it reads.
/// A cached view, as the server list's is, lays out as one node of its cached
/// style, and its render lays out inside that node.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct CachedView {
   /// `fn(out, &mut AnyView, id, inspector id, window, cx) -> out`.
   pub request_layout: usize,
   /// The view's `Option<StyleRefinement>`, whose `u32` tag is `uncached`
   /// for `None`.
   pub style:          isize,
   pub uncached:       u32,
   /// The view's type name, a `&'static str`.
   pub type_name:      isize,
}

/// The user panel's calls that set its left inset and its width, each with
/// the `StyleRefinement` field it writes. x86-64 only.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Panel {
   pub left:        usize,
   pub left_field:  isize,
   pub width:       usize,
   pub width_field: isize,
}

/// The user panel's left inset and width setters.
///
/// The panel is absolute in a parent that starts where the server list ends
/// less the list's width getter (`call; addss xmm0, xmm0; addss xmm0, [c];
/// ret`), and spans `(server list + channel list + gap - 2 * margin) * scale`.
/// After it names `user-panels`, the first setter past that getter's call is
/// the width's, and the left inset's is the setter before it whose field sits
/// just before the width's.
pub fn panel(ix: &Index<'_>) -> Found<Panel> {
   use iced_x86::Mnemonic::Addss;
   const RSP: Reg = 4;
   const RBP: Reg = 5;
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("x86-64 only".to_owned());
   }
   let is_width = |func: usize| {
      ix.func(func).is_ok_and(|func| {
         let steps = func.steps();
         let adds = steps
            .iter()
            .filter(|step| matches!(step.native, Native::X86(Addss)))
            .count();
         func.end - func.start <= 32
            && adds == 2
            && steps
               .iter()
               .filter(|step| matches!(step.op, Op::Call(_)))
               .count()
               == 1
      })
   };
   // The field a setter's head stores an 8-byte length into, off the style it
   // gets back rather than the stack.
   let field = |func: usize| {
      ix.func(func).ok()?.head(16).iter().find_map(|step| {
         match step.op {
            Op::Store {
               value: Value::Reg(_),
               base,
               offset,
               size: 8,
            } if offset > 0 && !matches!(base, RSP | RBP) => Some(offset),
            _ => None,
         }
      })
   };
   let mut found = ix
      .text(b"user-panels")
      .into_iter()
      .flat_map(|at| ix.loads_of(at..at + 1))
      .filter_map(|(site, _)| {
         let steps = ix.function(site)?.steps();
         let start = steps.iter().position(|step| step.at > site)?;
         let calls = steps[start..]
            .iter()
            .filter_map(|step| {
               match step.op {
                  Op::Call(target) => Some((step.at, target)),
                  _ => None,
               }
            })
            .take(48)
            .collect::<Vec<_>>();
         let rails = (0..calls.len())
            .filter(|&at| is_width(calls[at].1))
            .collect::<Vec<_>>();
         let &[rail] = rails.as_slice() else {
            return None;
         };
         // The width is set from the sum the getter starts, by the first
         // setter after it.
         let (width, width_field) = calls[rail..]
            .iter()
            .find_map(|&(at, target)| Some((at, field(target)?)))?;
         let lefts = calls[..rail]
            .iter()
            .filter_map(|&(at, target)| {
               Some((at, field(target)?)).filter(|f| f.1 == width_field - 8)
            })
            .collect::<Vec<_>>();
         let &[(left, left_field)] = lefts.as_slice() else {
            return None;
         };
         Some(Panel {
            left,
            left_field,
            width,
            width_field,
         })
      })
      .collect::<Vec<_>>();
   found = dedup(found);
   one("the user panel's left and width", &found)
}

/// The cached view layout, which names `gpui::view::AnyView`.
///
/// It passes its cached style on as `Some(&style)` (`cmp [view+style], tag`,
/// then a `cmovne` of `view + style`), with the type name it reads as pointer
/// and length beside and passes on as two arguments of one call.
pub fn cached_view(ix: &Index<'_>) -> Found<CachedView> {
   let mut found = ix
      .text(b"gpui::view::AnyView")
      .into_iter()
      .flat_map(|at| ix.loads_of(at..at + 1))
      .filter_map(|(site, _)| ix.function(site).map(|func| func.start))
      .collect::<Vec<_>>();
   found = dedup(found);
   let found = found
      .into_iter()
      .filter_map(|func| {
         let steps = ix.func(func).ok()?.steps();
         let views = steps.iter().enumerate().filter_map(|(at, step)| {
            let Op::CmpMem {
               base: view,
               offset: style,
               size: 4,
               value,
            } = step.op
            else {
               return None;
            };
            let offset = |reg| {
               steps[at.saturating_sub(4)..at].iter().any(|step| {
                  matches!(step.op, Op::Offset { reg: r, base, offset }
                     if r == reg && base == view && offset == style)
               })
            };
            steps
               .get(at + 1..steps.len().min(at + 4))?
               .iter()
               .find(|step| matches!(step.op, Op::Select { if_true, .. } if offset(if_true)))?;
            Some((view, style, u32::try_from(value).ok()?))
         });
         let views = dedup(views.collect());
         let &(view, style, uncached) = views.first().filter(|_| views.len() == 1)?;
         // The name goes on as the pointer and length arguments of a call.
         let names = steps.windows(2).enumerate().filter_map(|(at, pair)| {
            match (pair[0].op, pair[1].op) {
               (
                  Op::Load {
                     reg: ptr,
                     base: a,
                     offset: name,
                     size: 8,
                  },
                  Op::Load {
                     reg: len_reg,
                     base: b,
                     offset: len,
                     size: 8,
                  },
               ) if a == view && b == view && len == name + 8 && ptr != len_reg => {
                  let first = argument(ix, &steps[at + 1..], ptr)?;
                  (argument(ix, &steps[at + 2..], len_reg)? == first + 1).then_some(name)
               },
               _ => None,
            }
         });
         let names = dedup(names.collect());
         let &type_name = names.first().filter(|_| names.len() == 1)?;
         Some(CachedView {
            request_layout: func,
            style,
            uncached,
            type_name,
         })
      })
      .collect::<Vec<_>>();
   let found = one("AnyView::request_layout", &found)?;
   crate::locate::hookable(ix, found.request_layout)?;
   Ok(found)
}

/// `mnemonic reg, [base + offset]` with 64-bit registers, as
/// `(reg, base, offset)`.
fn x86_mem(ix: &Index<'_>, step: &Step, mnemonic: iced_x86::Mnemonic) -> Option<(Reg, Reg, isize)> {
   use iced_x86::OpKind;
   let insn = x86_insn(ix, step, mnemonic)?;
   if insn.op_count() != 2
      || insn.op1_kind() != OpKind::Memory
      || insn.memory_index() != iced_x86::Register::None
   {
      return None;
   }
   Some((
      gpr64(insn.op0_register())?,
      gpr64(insn.memory_base())?,
      isize::try_from(insn.memory_displacement64().cast_signed()).ok()?,
   ))
}

/// `imul reg, index, size`, as `(reg, size)`.
fn x86_imul(ix: &Index<'_>, step: &Step, index: Reg) -> Option<(Reg, u64)> {
   use iced_x86::OpKind;
   let insn = x86_insn(ix, step, iced_x86::Mnemonic::Imul)?;
   (insn.op_count() == 3
      && insn.op1_kind() == OpKind::Register
      && gpr64(insn.op1_register()) == Some(index))
   .then(|| Some((gpr64(insn.op0_register())?, insn.immediate(2))))
   .flatten()
}

fn x86_insn(
   ix: &Index<'_>,
   step: &Step,
   mnemonic: iced_x86::Mnemonic,
) -> Option<iced_x86::Instruction> {
   use iced_x86::{
      Decoder,
      DecoderOptions,
   };
   if !matches!(step.native, Native::X86(found) if found == mnemonic) {
      return None;
   }
   let code = ix.image.read(step.at, usize::from(step.len))?;
   Some(Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode())
}

/// A 64-bit general register's number.
fn gpr64(register: iced_x86::Register) -> Option<Reg> {
   register
      .is_gpr64()
      .then(|| Reg::try_from(register.number()).ok())
      .flatten()
}

fn dedup<T: Ord>(mut found: Vec<T>) -> Vec<T> {
   found.sort_unstable();
   found.dedup();
   found
}

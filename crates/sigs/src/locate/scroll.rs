//! GPUI's `ScrollHandle` and an `Interactivity`'s mouse-move listeners, for a
//! scrolling box that follows a drag past its edge.
//!
//! The handle's layout comes from `Interactivity::clamp_scroll_position` and
//! `ScrollHandle::set_offset` in `elements/div.rs`. The listeners come from
//! `on_drag_move`'s wrapper, the one listener GPUI pushes that copies its
//! hitbox's bounds. Read on x86-64 and Linux arm64, which tests its borrows
//! with a load and a branch and moves several fields in SIMD registers.

use std::collections::{BTreeSet, HashMap, VecDeque};

use phoenix_hook::{
   arm64::Insn,
   image::Format,
};

use super::selectable::{
   accesses,
   allocations,
   holders,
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
      Value,
      flow::{
         self,
         Val,
      },
   },
   locate::x86_frame,
};

const SOURCE: &str = "elements/div.rs";

/// Setters and pushes run this short.
const SHORT: usize = 0x100;

/// Where `Interactivity` keeps its listener `Vec`s.
const LISTENERS: std::ops::Range<isize> = 0x40..0x4000;

/// A `RefCell` borrow taken this many steps after the load of its `Rc`.
const BORROW_REACH: usize = 8;
/// The same on arm64, which loads the flag, branches on it, and stores `-1`
/// from a register it set.
const ARM64_BORROW_REACH: usize = 12;

/// `gpui::ScrollHandle`, an `Rc<RefCell<ScrollHandleState>>`, and where a
/// `Div` keeps one. Offsets into the handle count from its `Rc` allocation.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ScrollHandle {
   /// `fn() -> ScrollHandle`, the `Rc` pointer in the return register.
   pub new:           usize,
   /// `fn(&ScrollHandle, x: Pixels, y: Pixels)`, the point as two floats.
   pub set_offset:    usize,
   /// The `RefCell` borrow flag in each `Rc` allocation.
   pub borrow:        usize,
   /// `offset: Rc<RefCell<Point<Pixels>>>`, shared with the element's state.
   pub offset:        usize,
   /// The point in the `offset` allocation, `x` then `y`. GPUI keeps it in
   /// `-max_offset..=0`.
   pub point:         usize,
   /// `Bounds<Pixels>` of the box, `origin` then `size`, as last laid out.
   pub bounds:        usize,
   /// `Size<Pixels>` the box scrolls through.
   pub max_offset:    usize,
   /// `Interactivity::tracked_scroll_handle: Option<ScrollHandle>`.
   pub tracked:       usize,
   /// `Interactivity::scroll_offset: Option<Rc<RefCell<Point<Pixels>>>>`.
   pub scroll_offset: usize,
}

/// The mouse-move listeners a `Div` paints, and what they are called with:
/// `Fn(&self, &MouseMoveEvent, DispatchPhase, &Hitbox, &mut Window, &mut App)`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MouseMove {
   /// `Interactivity` offset of the listener `Vec<Box<dyn Fn(..)>>`.
   pub listeners:      usize,
   /// The listener `Vec`'s `push(vec, data, vtable)`. Windows folds every
   /// boxed-listener `Vec`'s into one.
   pub push:           usize,
   /// `MouseMoveEvent::position`, `x` then `y`.
   pub position:       usize,
   /// `MouseMoveEvent::pressed_button: Option<MouseButton>`, one byte.
   pub pressed_button: usize,
   /// `Some(MouseButton::Left)`, as Discord's own move listeners compare it.
   /// `None` where none compare it in place: ELF builds keep a `push` per
   /// codegen unit, so their listeners are not all reachable from this one.
   pub left:           Option<u8>,
   /// `Hitbox::bounds`, `origin` then `size`.
   pub hitbox_bounds:  usize,
}

fn arg(ix: &Index<'_>, index: usize) -> Found<Reg> {
   ix.isa
      .arg(index)
      .ok_or_else(|| format!("no argument register {index}"))
}

fn x86(ix: &Index<'_>) -> Found<()> {
   if matches!(ix.isa, Isa::X86_64 { .. }) {
      Ok(())
   } else {
      Err("scrolling reads x86-64 copies only".to_owned())
   }
}

/// Whether this build's scrolling and move listeners are read.
///
/// x86-64, and on arm64 only Linux, whose shapes the arm64 paths were taken
/// from. `sigscan check` asks this, and the runtime installs on the same
/// targets.
pub fn supported(ix: &Index<'_>) -> Found<()> {
   match ix.isa {
      Isa::Aarch64 if ix.image.format == Format::Elf => Ok(()),
      Isa::Aarch64 => Err("scrolling reads Linux arm64 builds only".to_owned()),
      _ => x86(ix),
   }
}

pub fn scroll_handle(ix: &Index<'_>) -> Found<ScrollHandle> {
   supported(ix)?;
   let source = ix.source(SOURCE);
   let clamps = source
      .iter()
      .filter_map(|func| clamp_layout(ix, func))
      .collect::<Vec<Clamp>>();
   let [clamp] = clamps[..] else {
      return Err(format!(
         "clamp_scroll_position matched {} times",
         clamps.len()
      ));
   };
   let setters = source
      .iter()
      .filter(|func| func.size() <= SHORT)
      .filter_map(|func| setter_layout(ix, func, clamp.borrow).map(|found| (func.start, found)))
      .collect::<Vec<(usize, (usize, usize))>>();
   let [(set_offset, (offset, point))] = setters[..] else {
      return Err(format!(
         "ScrollHandle::set_offset matched {} times",
         setters.len()
      ));
   };
   let new = handle_new(ix, offset, point, clamp.max_offset)?;
   Ok(ScrollHandle {
      new,
      set_offset,
      borrow: clamp.borrow,
      offset,
      point,
      bounds: clamp.bounds,
      max_offset: clamp.max_offset,
      tracked: clamp.tracked,
      scroll_offset: clamp.scroll_offset,
   })
}

#[derive(Clone, Copy)]
struct Clamp {
   tracked:       usize,
   scroll_offset: usize,
   borrow:        usize,
   bounds:        usize,
   max_offset:    usize,
}

/// `Interactivity::clamp_scroll_position(&self, bounds, style, window, cx)`:
/// it loads `self.scroll_offset`, then borrows `self.tracked_scroll_handle`
/// mutably, and writes the box's bounds (16 bytes) and the scroll range (8
/// bytes) into the handle.
fn clamp_layout(ix: &Index<'_>, func: &Func<'_>) -> Option<Clamp> {
   let this = ix.isa.arg(0)?;
   let steps = func.flat_steps();
   let reach = if matches!(ix.isa, Isa::Aarch64) {
      ARM64_BORROW_REACH
   } else {
      BORROW_REACH
   };
   let masks = holders(ix.isa, &steps, this);
   let loads = steps
      .iter()
      .zip(&masks)
      .enumerate()
      .filter_map(|(at, (step, mask))| {
         match step.op {
            Op::Load {
               reg,
               base,
               offset,
               size: 8,
            } if mask & 1 << base != 0 && LISTENERS.contains(&offset) => Some((at, reg, offset)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let (handle_at, handle, tracked, borrow) = loads.iter().find_map(|&(at, reg, offset)| {
      borrows_mut(ix, &steps[at + 1..steps.len().min(at + 1 + reach)], reg)
         .map(|flag| (at, reg, offset, flag))
   })?;
   let scroll_offset = loads
      .iter()
      .find(|&&(at, _, offset)| at < handle_at && offset != tracked)?
      .2;
   let writes = biased_writes(ix, &steps[handle_at..], handle);
   let sized = |size: usize| {
      let found = writes
         .iter()
         .filter(|&&(at, len)| len == size && at != borrow)
         .map(|&(at, _)| at)
         .collect::<Vec<isize>>();
      match found[..] {
         [only] => usize::try_from(only).ok(),
         _ => None,
      }
   };
   Some(Clamp {
      tracked:       usize::try_from(tracked).ok()?,
      scroll_offset: usize::try_from(scroll_offset).ok()?,
      borrow:        usize::try_from(borrow).ok()?,
      bounds:        sized(16)?,
      max_offset:    sized(8)?,
   })
}

/// The borrow flag of `RefCell::borrow_mut` on what `reg` points at: `cmp
/// qword [reg + flag], 0`, then `-1` stored there. arm64 loads the flag to
/// test it and stores the `-1` from a register.
fn borrows_mut(ix: &Index<'_>, steps: &[Step], reg: Reg) -> Option<isize> {
   // The walk forgets what a call may clobber, so a `-1` set before one is not
   // taken for the value stored after it.
   let mut arm64 = None;
   flow::walk(ix.isa, steps, |_, step, regs| {
      if arm64.is_none()
         && let Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } = step.op
         && base == reg
         && regs[usize::from(value)] == Val::Imm(u64::MAX)
      {
         arm64 = Some(offset);
      }
   });
   if arm64.is_some() {
      return arm64;
   }
   steps.iter().enumerate().find_map(|(at, step)| {
      let Op::CmpMem {
         base,
         offset,
         size: 8,
         value: 0,
      } = step.op
      else {
         return None;
      };
      (base == reg
         && steps[at + 1..].iter().any(|next| {
            next.op
               == Op::Store {
                  value: Value::Imm(u64::MAX),
                  base: reg,
                  offset,
                  size: 8,
               }
         }))
      .then_some(offset)
   })
}

/// `(offset, size)` of each write through `base` or a register set from it
/// plus a constant, as offsets from `base`.
///
/// A register or stack slot keeps such a value until another one replaces
/// it: a branch that clears it to null can come before the writes in address
/// order. ELF builds spill the field's address and reload it.
fn biased_writes(ix: &Index<'_>, steps: &[Step], base: Reg) -> Vec<(isize, usize)> {
   let mut writes = located_writes(ix, steps, base)
      .into_iter()
      .map(|(at, size, _)| (at, size))
      .collect::<Vec<(isize, usize)>>();
   writes.sort_unstable();
   writes.dedup();
   writes
}

/// [`biased_writes`] in instruction order, each with the index in `steps` of
/// the instruction that made it.
///
/// `steps` opens on the step that defines `base`, and the walk follows the
/// function's branches from there. A write counts where the register it goes
/// through holds the field's address on any path into it, so a sibling path
/// that leaves that register null or clobbered neither adds one nor takes one
/// away.
fn located_writes(ix: &Index<'_>, steps: &[Step], base: Reg) -> Vec<(isize, usize, usize)> {
   let (ranges, edges) = blocks(steps);
   let mut found = BTreeSet::<(isize, usize, usize)>::new();
   let mut entry = vec![State::default(); ranges.len()];
   entry[0]
      .bias
      .insert(base, BTreeSet::from([0_isize]));
   let mut queue = VecDeque::from([0_usize]);
   // A loop whose body adds to an address reaches a new offset every turn, so
   // the walk is capped as well as the offsets a register may read as.
   let mut budget = ranges.len() * MOST_BIASES + 32;
   while let Some(block) = queue.pop_front() {
      let Some(left) = budget.checked_sub(1) else { break };
      budget = left;
      let mut state = entry[block].clone();
      let mut half: Option<(isize, usize)> = None;
      for index in ranges[block].clone() {
         let step = &steps[index];
         let here = accesses(ix, step)
            .into_iter()
            .filter(|access| access.write)
            .flat_map(|access| {
               state
                  .bias
                  .get(&access.base)
                  .into_iter()
                  .flatten()
                  .map(|at| (at + access.offset, access.size, index))
                  .collect::<Vec<(isize, usize, usize)>>()
            })
            .collect::<Vec<(isize, usize, usize)>>();
         // macOS copies 16 bytes as two 8-byte stores in a row, and arm64 as
         // one `stp d0, d1`.
         match (half, &here[..]) {
            (_, &[(low, 8, from), (high, 8, _)]) if high == low + 8 => {
               found.insert((low, 16, from));
               half = None;
            },
            (Some((low, from)), &[(high, 8, here)]) if high == low + 8 => {
               found.remove(&(low, 8, from));
               found.insert((low, 16, here));
               half = None;
            },
            (_, &[(at, 8, from)]) => {
               found.insert((at, 8, from));
               half = Some((at, from));
            },
            _ => {
               found.extend(here);
               half = None;
            },
         }
         state.carry(ix, step, index == 0);
      }
      for &next in &edges[block] {
         if entry[next].merge(&state) {
            queue.push_back(next);
         }
      }
   }
   let mut writes = found.into_iter().collect::<Vec<(isize, usize, usize)>>();
   writes.sort_unstable_by_key(|&(_, _, index)| index);
   writes
}

/// How many offsets one register may read as at once: a loop that adds to an
/// address collects one more on every visit, so the walk gives it up instead.
const MOST_BIASES: usize = 8;

/// What a block was entered holding: the offsets from `base` that each
/// register and each spilled stack slot may carry there.
#[derive(Clone, Default)]
struct State {
   bias:   HashMap<Reg, BTreeSet<isize>>,
   spills: HashMap<(Reg, isize), BTreeSet<isize>>,
}

impl State {
   /// Takes `other` as one more way into this block, and whether that added
   /// anything this block was not entered with before.
   fn merge(&mut self, other: &Self) -> bool {
      let mut grew = false;
      for (reg, ats) in &other.bias {
         let seen = self.bias.entry(*reg).or_default();
         for &at in ats {
            grew |= seen.insert(at);
         }
         if seen.len() > MOST_BIASES {
            self.bias.remove(reg);
         }
      }
      for (slot, ats) in &other.spills {
         let seen = self.spills.entry(*slot).or_default();
         for &at in ats {
            grew |= seen.insert(at);
         }
         if seen.len() > MOST_BIASES {
            self.spills.remove(slot);
         }
      }
      self.bias.retain(|_, ats| !ats.is_empty());
      self.spills.retain(|_, ats| !ats.is_empty());
      grew
   }

   /// Reads `step` as the ISA does: what it carries on, what it spills, and
   /// what it leaves holding something this walk cannot source.
   fn carry(&mut self, ix: &Index<'_>, step: &Step, defines_base: bool) {
      // Read before the write below clears the destination, so a step that
      // carries a value on still sets it, an address built on itself
      // (`add x9, x9, #16`) included.
      let carried = match step.op {
         Op::Offset {
            reg,
            base: from,
            offset,
         } => {
            self.bias
               .get(&from)
               .map(|ats| (reg, ats.iter().map(|at| at + offset).collect()))
         },
         Op::Move { dst, src } => self.bias.get(&src).map(|ats| (dst, ats.clone())),
         Op::Load {
            reg,
            base: slot,
            offset,
            size: 8,
         } => {
            self.spills
               .get(&(slot, offset))
               .map(|ats| (reg, ats.clone()))
         },
         _ => None,
      };
      if let Op::Store {
         value: Value::Reg(value),
         base: slot,
         offset,
         size: 8,
      } = step.op
         && (slot == ix.isa.sp() || slot == frame_base(ix.isa))
         && let Some(ats) = self.bias.get(&value).cloned()
      {
         self.spills.insert((slot, offset), ats);
      }
      // arm64 pre- and post-index loads move their base.
      let indexed = step
         .writeback
         .or_else(|| indexed(ix, step))
         .and_then(|(reg, by)| {
            self.bias
               .get(&reg)
               .map(|ats| (reg, ats.iter().map(|at| at + by).collect::<BTreeSet<isize>>()))
         });
      // Every register a step writes loses what it held unless the step says
      // where the value came from, or a store through it would read as a
      // write to a field it no longer points at. The step that defines `base`
      // is the exception, since the walk is seeded with what it writes.
      let written = if defines_base {
         0
      } else {
         step.writes
            | if matches!(step.op, Op::Call(_)) {
               !callee_saved(ix.isa)
            } else {
               0
            }
      };
      self.bias.retain(|reg, _| written & 1 << *reg == 0);
      self.bias.extend(carried);
      self.bias.extend(indexed);
      self.bias.retain(|_, ats| !ats.is_empty() && ats.len() <= MOST_BIASES);
   }
}

/// The steps split into basic blocks, each a range of `steps`, and for each
/// block the blocks it reaches. A target this function does not hold, a tail
/// call or a stub's own jump, reaches nothing.
fn blocks(steps: &[Step]) -> (Vec<std::ops::Range<usize>>, Vec<Vec<usize>>) {
   // A stub spliced in twice shares its addresses, so a branch into it
   // reaches the later copy. Both hold the same few straight instructions.
   let index_of = steps
      .iter()
      .enumerate()
      .map(|(at, step)| (step.at, at))
      .collect::<HashMap<usize, usize>>();
   let mut leaders = BTreeSet::from([0_usize]);
   for (at, step) in steps.iter().enumerate() {
      match step.op {
         Op::Branch(target) | Op::Jump(target) => {
            if let Some(&into) = index_of.get(&target) {
               leaders.insert(into);
            }
            leaders.insert(at + 1);
         },
         Op::Ret => {
            leaders.insert(at + 1);
         },
         _ => {},
      }
   }
   let starts = leaders
      .into_iter()
      .filter(|&at| at < steps.len())
      .collect::<Vec<usize>>();
   let block_of = |at: usize| starts.partition_point(|&start| start <= at) - 1;
   let ranges = starts
      .iter()
      .enumerate()
      .map(|(block, &start)| start..starts.get(block + 1).copied().unwrap_or(steps.len()))
      .collect::<Vec<std::ops::Range<usize>>>();
   let edges = ranges
      .iter()
      .map(|range| {
         let next = (range.end < steps.len()).then(|| block_of(range.end));
         match steps[range.end - 1].op {
            Op::Ret => Vec::new(),
            Op::Jump(target) => {
               index_of.get(&target).map_or_else(Vec::new, |&into| vec![block_of(into)])
            },
            Op::Branch(target) => {
               index_of
                  .get(&target)
                  .map(|&into| block_of(into))
                  .into_iter()
                  .chain(next)
                  .collect()
            },
            _ => next.into_iter().collect(),
         }
      })
      .collect::<Vec<Vec<usize>>>();
   (ranges, edges)
}

/// The register a frame holds its locals through, where a spill is as good as
/// one through `sp`.
const fn frame_base(isa: Isa) -> Reg {
   match isa {
      #[cfg(desktop_locators)]
      Isa::X86_64 { .. } => 5,
      Isa::Aarch64 => 29,
      Isa::Thumb2 => 7,
   }
}

/// The registers a call leaves as it found them, as each ABI has it.
const fn callee_saved(isa: Isa) -> u32 {
   match isa {
      // rbx, rsp, rbp and r12 to r15, with rsi and rdi on Windows.
      #[cfg(desktop_locators)]
      Isa::X86_64 { win64 } => {
         let saved = 1 << 3 | 1 << 4 | 1 << 5 | 1 << 12 | 1 << 13 | 1 << 14 | 1 << 15;
         if win64 { saved | 1 << 6 | 1 << 7 } else { saved }
      },
      // x19 to x28, the frame pointer and sp.
      Isa::Aarch64 => 0x3FF8_0000 | 1 << 29 | 1 << 31,
      // r4 to r11 and sp.
      Isa::Thumb2 => 0xFF0 | 1 << 13,
   }
}

/// The base and step of an arm64 pre- or post-indexed `ldr` or `str` of one
/// register (`ldr x9, [x20, #16]!`), which [`Op`] leaves as `Other` without a
/// writeback.
fn indexed(ix: &Index<'_>, step: &Step) -> Option<(Reg, isize)> {
   let word = arm64_word(ix, step)?;
   if word & 0x3B20_0400 != 0x3800_0400 {
      return None;
   }
   let base = Reg::try_from((word >> 5) & 0x1F).ok()?;
   // `imm9`, sign-extended from bit 20.
   let imm = (((word >> 12) & 0x1FF) << 23).cast_signed() >> 23;
   Some((base, isize::try_from(imm).ok()?))
}

/// `ScrollHandle::set_offset(&self, point)`: loads the handle's `Rc`, then
/// its `offset` `Rc`, checks that one is not borrowed and writes the two
/// floats.
/// `(offset, point)`.
fn setter_layout(ix: &Index<'_>, func: &Func<'_>, borrow: usize) -> Option<(usize, usize)> {
   let this = ix.isa.arg(0)?;
   let borrow = isize::try_from(borrow).ok()?;
   let (steps, origins) = func.flat_steps_traced();
   let raw = func.steps();
   let masks = holders(ix.isa, &steps, this);
   let handle = steps.iter().zip(&masks).find_map(|(step, mask)| {
      match step.op {
         Op::Load {
            reg,
            base,
            offset: 0,
            size: 8,
         } if mask & 1 << base != 0 => Some(reg),
         _ => None,
      }
   })?;
   let (at, cell, field) = steps.iter().enumerate().find_map(|(at, step)| {
      match step.op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } if base == handle && offset > borrow => Some((at, reg, offset)),
         _ => None,
      }
   })?;
   let tail = &steps[at + 1..];
   // The write needs no other borrow, so the flag is only tested.
   let unborrowed = Op::CmpMem {
      base:   cell,
      offset: borrow,
      size:   8,
      value:  0,
   };
   let near = &tail[..tail.len().min(BORROW_REACH)];
   // The addresses that run only while the flag reads zero. arm64 loads the
   // flag and branches on it before anything replaces it: `cbnz` jumps away
   // past the stores, `cbz` jumps to them.
   let guarded = |at: usize, step: &Step| {
      let Op::Load {
         reg,
         base,
         offset,
         size: 8,
      } = step.op
      else {
         return (step.op == unborrowed).then_some(0..usize::MAX);
      };
      if base != cell || offset != borrow {
         return None;
      }
      near[at + 1..].iter().find_map(|next| {
         match next.native {
            Native::Arm64(Insn::Cbz {
               rt,
               nonzero,
               target,
            }) if rt == reg => {
               Some(match (nonzero, target > next.at) {
                  (true, true) => Some(next.at + 4..target),
                  (false, true) => Some(target..func.end),
                  (_, false) => None,
               })
            },
            _ if next.writes & 1 << reg != 0 => Some(None),
            _ => None,
         }
      })?
   };
   let guarded = near
      .iter()
      .enumerate()
      .find_map(|(at, step)| guarded(at, step))?;
   let stores = located_writes(ix, tail, cell)
      .into_iter()
      .filter(|&(at, size, _)| size == 4 && at != borrow)
      .collect::<Vec<(isize, usize, usize)>>();
   // Both floats are written on the unborrowed path alone. A store in an
   // outlined stub counts at the call into it, since the stub's own address
   // lies outside this function.
   let source = |from: usize| Some(raw.get(*origins.get(at + 1 + from)?)?.at);
   if !stores
      .iter()
      .all(|&(_, _, from)| source(from).is_some_and(|from| guarded.contains(&from)))
   {
      return None;
   }
   let mut floats = stores.iter().map(|&(at, _, _)| at).collect::<Vec<isize>>();
   floats.sort_unstable();
   floats.dedup();
   let [x, y] = floats[..] else {
      return None;
   };
   (y == x + 4).then_some((usize::try_from(field).ok()?, usize::try_from(x).ok()?))
}

/// `ScrollHandle::new`: a short function of no arguments that opens with an
/// allocation of alignment 8, makes three, stores one into another at the
/// `offset` field, and writes a strong count of 1.
fn handle_new(ix: &Index<'_>, offset: usize, point: usize, max_offset: usize) -> Found<usize> {
   const HEAD: usize = 12;
   let offset = isize::try_from(offset).map_err(|err| err.to_string())?;
   let align = arg(ix, 1)?;
   let found = ix
      .heads(HEAD, |head| {
         head
            .iter()
            .any(|step| matches!(step.op, Op::Imm { reg, value: 8 } if reg == align))
      })
      .filter(|func| func.size() <= SHORT * 4 && allocations(ix, func) >= 3)
      .filter(|func| {
         let steps = func.steps();
         if reads_args(ix, &steps) {
            return false;
         }
         let (mut field, mut strong) = (false, false);
         // Vector registers holding a 1 in each lane.
         let mut ones = 0u32;
         flow::walk(ix.isa, &steps, |_, step, regs| {
            let one = |value: Value| flow::imm_of(value, regs) == Some(1);
            if let Some(word) = arm64_word(ix, step) {
               let (rd, rn) = (word & 0x1F, (word >> 5) & 0x1F);
               // `dup vD.2d, xN`, then `str qD, [xM]`: the strong and weak
               // counts set together.
               if word & 0xFFFF_FC00 == 0x4E08_0C00 {
                  ones &= !(1 << rd);
                  if Reg::try_from(rn).is_ok_and(|rn| one(Value::Reg(rn))) {
                     ones |= 1 << rd;
                  }
               } else if word & 0xFFFF_FC00 == 0x3D80_0000 {
                  strong |= ones & 1 << rd != 0;
               } else if writes_vector(word) {
                  ones = 0;
               }
            }
            if let Op::Call(_) = step.op {
               ones = 0;
            }
            // A plain `str q` or vector load is decoded by the index, so the
            // words above are never handed one. The counts sit at the front of
            // the allocation, the way the scalar and paired stores read them,
            // so a store further in is payload rather than a count.
            match step.op {
               Op::VecStore {
                  value,
                  offset: 0,
                  size: 16,
                  ..
               } => strong |= ones & 1 << value != 0,
               Op::VecLoad { reg, .. } => ones &= !(1 << reg),
               Op::VecLoadPair { regs, .. } => ones &= !(1 << regs[0] | 1 << regs[1]),
               _ => {},
            }
            match step.op {
               Op::Store {
                  value: Value::Reg(_),
                  offset: at,
                  size: 8,
                  ..
               } if at == offset => field = true,
               Op::Store {
                  value,
                  offset: 0,
                  size: 8,
                  ..
               } if one(value) => strong = true,
               // arm64 sets the strong and weak counts as one pair.
               Op::StorePair {
                  values: [first, _],
                  offset: at,
                  size: 8,
                  ..
               } => {
                  field |= at == offset || at + 8 == offset;
                  strong |= at == 0 && one(Value::Reg(first));
               },
               _ => {},
            }
         });
         field && strong
      })
      .iter()
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   if found.len() > 1 {
      // Linux arm64 sets an `Rc`'s counts the same way in every constructor:
      // keep the one allocating the `offset` cell and a handle big enough for
      // the fields `clamp_scroll_position` writes.
      let fits = |&&start: &&usize| {
         let sizes = ix.func(start).map_or_else(|_| Vec::new(), |func| allocation_sizes(ix, &func));
         sizes.contains(&(point + 8)) && sizes.iter().any(|&size| size >= max_offset + 8)
      };
      let fitting = found.iter().filter(fits).copied().collect::<Vec<usize>>();
      return crate::one("ScrollHandle::new", &fitting);
   }
   crate::one("ScrollHandle::new", &found)
}

/// The immediate sizes `func` allocates with alignment 8.
fn allocation_sizes(ix: &Index<'_>, func: &Func<'_>) -> Vec<usize> {
   let (Some(size), Some(align)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return Vec::new();
   };
   let mut sizes = Vec::new();
   flow::walk(ix.isa, &func.steps(), |_, step, regs| {
      if let Op::Call(_) = step.op
         && let Val::Imm(bytes) = regs[usize::from(size)]
         && regs[usize::from(align)] == Val::Imm(8)
         && let Ok(bytes) = usize::try_from(bytes)
      {
         sizes.push(bytes);
      }
   });
   sizes
}

/// Whether an arm64 instruction may write a vector register: a SIMD load (`V`
/// set, `L` at bit 22) or any SIMD and floating-point data processing.
const fn writes_vector(word: u32) -> bool {
   let load_store = word & 0x0A00_0000 == 0x0800_0000;
   let simd = word & 1 << 26 != 0;
   (load_store && simd && word & 1 << 22 != 0) || (word >> 25) & 7 == 7
}

/// The encoding of an arm64 step [`Op`] has no shape for.
fn arm64_word(ix: &Index<'_>, step: &Step) -> Option<u32> {
   if !matches!(step.native, Native::Arm64(_)) || step.op != Op::Other {
      return None;
   }
   Some(u32::from_le_bytes(ix.image.read(step.at, 4)?.try_into().ok()?))
}

/// Whether `steps` read an argument register before their first call.
fn reads_args(ix: &Index<'_>, steps: &[Step]) -> bool {
   let args = (0..4)
      .filter_map(|index| ix.isa.arg(index))
      .collect::<Vec<Reg>>();
   steps
      .iter()
      .take_while(|step| !matches!(step.op, Op::Call(_)))
      .any(|step| {
         match step.op {
            Op::Move { src, .. } => args.contains(&src),
            Op::Load { base, .. } | Op::Offset { base, .. } => args.contains(&base),
            Op::Store { value, base, .. } => {
               args.contains(&base) || matches!(value, Value::Reg(reg) if args.contains(&reg))
            },
            _ => false,
         }
      })
}

/// One push of a listener into an `Interactivity` `Vec`: `vec = this +
/// listeners; push(vec, data, vtable)`, in a function of its own when the
/// listener captures nothing.
#[derive(Clone, Copy)]
struct Pushed {
   push:      usize,
   listeners: isize,
   wrapper:   usize,
}

pub fn mouse_move(ix: &Index<'_>) -> Found<MouseMove> {
   supported(ix)?;
   let pushes = if matches!(ix.isa, Isa::Aarch64) {
      arm64_pushes(ix)?
   } else {
      x86_pushes(ix)?
   };
   let mut drags = pushes
      .iter()
      .filter_map(|found| {
         let wrapper = ix.func(found.wrapper).ok()?;
         drag_wrapper(ix, &wrapper).map(|layout| (found.listeners, layout))
      })
      .collect::<Vec<(isize, (usize, usize, usize))>>();
   drags.sort_unstable();
   drags.dedup();
   let [(listeners, (hitbox_bounds, position, pressed_button))] = drags[..] else {
      return Err(format!("on_drag_move wrappers disagree: {drags:x?}"));
   };
   // ELF builds keep a `push` per `Vec` element type, and Windows a few
   // identical copies, so take the move listeners' most common.
   let mut counts = HashMap::<usize, usize>::new();
   for found in pushes.iter().filter(|found| found.listeners == listeners) {
      *counts.entry(found.push).or_default() += 1;
   }
   let push = counts
      .into_iter()
      .max_by_key(|&(push, count)| (count, std::cmp::Reverse(push)))
      .map(|(push, _)| push)
      .ok_or("no mouse-move listener push")?;
   let mut wrappers = pushed_wrappers(ix, push, listeners);
   wrappers.extend(
      pushes
         .iter()
         .filter(|found| found.listeners == listeners)
         .map(|found| found.wrapper),
   );
   wrappers.sort_unstable();
   wrappers.dedup();
   let mut left = left_button(ix, &wrappers, pressed_button)?;
   if left.is_none() {
      // Intel macOS keeps a `push` copy per crate, and the drag wrappers
      // pushed through this one never compare the button themselves.
      let mut copied = push_copies(ix, push)
         .into_iter()
         .flat_map(|copy| pushed_wrappers(ix, copy, listeners))
         .collect::<Vec<usize>>();
      copied.sort_unstable();
      copied.dedup();
      left = left_button(ix, &copied, pressed_button)?;
   }
   Ok(MouseMove {
      listeners: usize::try_from(listeners).map_err(|err| err.to_string())?,
      push,
      position,
      pressed_button,
      left,
      hitbox_bounds,
   })
}

/// The listener pushes x86 builds keep in functions of their own, the vector
/// opened in the first two steps after the frame.
fn x86_pushes(ix: &Index<'_>) -> Found<Vec<Pushed>> {
   // `add`, `lea`, `push 1; pop` and the jump on ELF builds, after macOS's
   // `push rbp; mov rbp, rsp`.
   const HEAD: usize = 8;
   const CALL_SLOT: usize = 5;
   x86(ix)?;
   let (vec, vtable) = (arg(ix, 0)?, arg(ix, 2)?);
   let width = ix.image.pointer_width;
   let opens = |step: &Step| {
      matches!(step.op, Op::Offset { reg, base, offset }
         if reg == vec && base == vec && LISTENERS.contains(&offset))
   };
   let pushes = ix
      .heads(HEAD, |head| {
         head[x86_frame(ix, head)..].iter().take(2).any(opens)
      })
      .into_iter()
      .filter_map(|func| {
         let head = func.head(HEAD);
         let listeners = head.iter().find_map(|step| {
            match step.op {
               Op::Offset { reg, base, offset } if reg == vec && base == vec => Some(offset),
               _ => None,
            }
         })?;
         let table = head.iter().find_map(|step| {
            match step.op {
               Op::Addr { reg, target } if reg == vtable => Some(target),
               _ => None,
            }
         })?;
         let push = head.iter().find_map(|step| {
            match step.op {
               Op::Jump(target) | Op::Call(target) => Some(target),
               _ => None,
            }
         })?;
         let wrapper = ix
            .image
            .read_usize(table + CALL_SLOT * width)
            .filter(|&wrapper| ix.image.is_code(wrapper))?;
         Some(Pushed {
            push,
            listeners,
            wrapper,
         })
      })
      .collect::<Vec<Pushed>>();
   Ok(pushes)
}

/// The listener pushes on Linux arm64, which inlines each into the function
/// building the listener: `x0 = this + listeners`, `x2 = vtable`, then a call
/// or tail jump to that `Vec`'s `push`. A `push` is found by its body, a short
/// function storing the element's two words at the slot and the length plus
/// one after the pointer, since every listener type has a copy of its own.
fn arm64_pushes(ix: &Index<'_>) -> Found<Vec<Pushed>> {
   /// Longer than a `push` with its outlined frame.
   const PUSH: usize = 0x80;
   const HEAD: usize = PUSH / 4;
   const CALL_SLOT: usize = 5;
   /// How far before the call the vector's address is set.
   const REACH: usize = 16;
   let (vec, vtable) = (arg(ix, 0)?, arg(ix, 2)?);
   let width = ix.image.pointer_width;
   let candidates = ix.heads(HEAD, |head| {
      let has = |want: fn(&Op) -> bool| head.iter().any(|step| want(&step.op));
      has(|op| matches!(op, Op::StorePair { size: 8, offset: 0, .. }))
         && has(|op| matches!(op, Op::Store { size: 8, offset: 16, .. }))
         && has(|op| matches!(op, Op::Load { size: 8, offset: 8, .. }))
   });
   let mut pushes = Vec::new();
   for push in candidates.iter().filter(|func| func.size() <= PUSH) {
      for parent in push.flat_callers().iter() {
         let steps = parent.flat_steps();
         flow::walk(ix.isa, &steps, |at, step, regs| {
            if !matches!(step.op, Op::Call(callee) | Op::Jump(callee) if callee == push.start) {
               return;
            }
            let Val::Addr(table) = regs[usize::from(vtable)] else {
               return;
            };
            let Some(wrapper) = ix
               .image
               .read_usize(table + CALL_SLOT * width)
               .filter(|&wrapper| ix.image.is_code(wrapper))
            else {
               return;
            };
            // The vector's address can reach `x0` through a copy, as in
            // `pushed_wrappers`, kept across a call only in a callee-saved
            // register.
            let mut held = vec;
            let field = steps[at.saturating_sub(REACH)..at]
               .iter()
               .rev()
               .find_map(|prev| {
                  match prev.op {
                     Op::Offset { reg, offset, .. } if reg == held => Some(offset),
                     Op::Move { dst, src } if dst == held => {
                        held = src;
                        None
                     },
                     _ if prev.writes & 1 << held != 0 => Some(isize::MIN),
                     _ if flow::calls(prev) && ix.isa.caller_saved() & 1 << held != 0 => {
                        Some(isize::MIN)
                     },
                     _ => None,
                  }
               });
            if let Some(listeners) = field.filter(|field| LISTENERS.contains(field)) {
               pushes.push(Pushed {
                  push: push.start,
                  listeners,
                  wrapper,
               });
            }
         });
      }
   }
   Ok(pushes)
}

/// `on_drag_move`'s wrapper builds a `DragMoveEvent` from a copy of the event
/// and `hitbox.bounds`: `(hitbox_bounds, position, pressed_button)`.
///
/// The event's one-byte read is the button, and the position its lowest field
/// read as floats, here or in a short callee given the event.
fn drag_wrapper(ix: &Index<'_>, wrapper: &Func<'_>) -> Option<(usize, usize, usize)> {
   const GETTER: usize = 0x20;
   let (event, hitbox, first) = (ix.isa.arg(1)?, ix.isa.arg(3)?, ix.isa.arg(0)?);
   // arm64 moves the arguments and reads the fields in outlined stubs.
   let steps = wrapper.flat_steps();
   let hitboxes = holders(ix.isa, &steps, hitbox);
   let events = holders(ix.isa, &steps, event);
   let mut bounds = Vec::new();
   let mut bytes = Vec::new();
   let mut floats = Vec::new();
   // macOS reads the 16 bytes as two 8-byte loads in a row.
   let mut half = None;
   for ((step, hitboxes), events) in steps.iter().zip(hitboxes).zip(events) {
      // An arm64 `ldp d0, d1` reads both halves in one step.
      let mut low = half.take();
      for access in accesses(ix, step)
         .into_iter()
         .filter(|access| !access.write)
      {
         let Ok(at) = usize::try_from(access.offset) else {
            continue;
         };
         let hitbox = hitboxes & 1 << access.base != 0;
         if hitbox && access.size == 16 {
            bounds.push(at);
         } else if hitbox && access.size == 8 {
            match low {
               Some(first) if first + 8 == at => {
                  bounds.push(first);
                  low = None;
                  half = None;
               },
               _ => {
                  half = Some(at);
                  low = Some(at);
               },
            }
         } else if events & 1 << access.base != 0 {
            match access.size {
               1 => bytes.push(at),
               4 | 8 => floats.push(at),
               _ => {},
            }
         }
      }
      if let Op::Call(callee) = step.op
         && events & 1 << first != 0
         && let Ok(getter) = ix.func(callee)
         && getter.size() <= GETTER
      {
         floats.extend(getter.steps().iter().flat_map(|inner| {
            accesses(ix, inner)
               .into_iter()
               .filter(|access| !access.write && access.base == first && access.size == 4)
               .filter_map(|access| usize::try_from(access.offset).ok())
         }));
      }
   }
   bounds.sort_unstable();
   bounds.dedup();
   let (&[hitbox_bounds], Some(&pressed_button)) = (bounds.as_slice(), bytes.first()) else {
      return None;
   };
   let position = floats.into_iter().filter(|&at| at < pressed_button).min()?;
   Some((hitbox_bounds, position, pressed_button))
}

/// The listeners pushed into `this + listeners` at each call of `push`: the
/// vector's address is set last before the call and the vtable is a constant.
fn pushed_wrappers(ix: &Index<'_>, push: usize, listeners: isize) -> Vec<usize> {
   const CALL_SLOT: usize = 5;
   const REACH: usize = 12;
   let (Some(vec), Some(vtable)) = (ix.isa.arg(0), ix.isa.arg(2)) else {
      return Vec::new();
   };
   let width = ix.image.pointer_width;
   let Ok(target) = ix.func(push) else {
      return Vec::new();
   };
   let mut found = Vec::new();
   for parent in target.callers().iter() {
      let steps = parent.steps();
      flow::walk(ix.isa, &steps, |at, step, regs| {
         if !matches!(step.op, Op::Call(callee) | Op::Jump(callee) if callee == push) {
            return;
         }
         let Val::Addr(table) = regs[usize::from(vtable)] else {
            return;
         };
         // A zero-sized listener's box allocation can sit between the
         // vector's address and the call, leaving `vec` a copy of it.
         let mut held = vec;
         let field = steps[at.saturating_sub(REACH)..at]
            .iter()
            .rev()
            .find_map(|prev| {
               match prev.op {
                  Op::Offset { reg, offset, .. } if reg == held => Some(offset),
                  Op::Move { dst, src } if dst == held => {
                     held = src;
                     None
                  },
                  _ if prev.writes & 1 << held != 0 => Some(isize::MIN),
                  _ => None,
               }
            });
         if field == Some(listeners)
            && let Some(wrapper) = ix
               .image
               .read_usize(table + CALL_SLOT * width)
               .filter(|&wrapper| ix.image.is_code(wrapper))
         {
            found.push(wrapper);
         }
      });
   }
   found
}

/// Functions as long as `push` making the same calls, its identical copies,
/// found through the growth routine it calls first.
fn push_copies(ix: &Index<'_>, push: usize) -> Vec<usize> {
   let Ok(func) = ix.func(push) else {
      return Vec::new();
   };
   let calls = func.calls();
   let Some(grow) = calls.first().and_then(|&grow| ix.func(grow).ok()) else {
      return Vec::new();
   };
   grow
      .callers()
      .iter()
      .filter(|copy| copy.size() == func.size() && copy.calls() == calls)
      .map(|copy| copy.start)
      .collect()
}

/// The value move listeners compare `pressed_button` with most: Discord's drag
/// handlers only follow the left button.
fn left_button(ix: &Index<'_>, wrappers: &[usize], pressed_button: usize) -> Found<Option<u8>> {
   let event = arg(ix, 1)?;
   let button = isize::try_from(pressed_button).map_err(|err| err.to_string())?;
   let mut counts = HashMap::<u64, usize>::new();
   for &wrapper in wrappers {
      let Ok(wrapper) = ix.func(wrapper) else {
         continue;
      };
      let steps = wrapper.steps();
      let events = holders(ix.isa, &steps, event);
      for (step, events) in steps.iter().zip(events) {
         // 0xFF is `None`: a listener that only checks some button is down
         // compares with it before matching the button another way.
         if let Op::CmpMem {
            base,
            offset,
            size: 1,
            value,
         } = step.op
            && offset == button
            && value != 0xFF
            && events & 1 << base != 0
         {
            *counts.entry(value).or_default() += 1;
         }
      }
   }
   let mut ranked = counts
      .into_iter()
      .map(|(value, count)| (count, value))
      .collect::<Vec<(usize, u64)>>();
   ranked.sort_unstable_by(|a, b| b.cmp(a));
   let value = match ranked[..] {
      [] => return Ok(None),
      [(_, value)] => value,
      [(top, value), (next, _), ..] if top > next => value,
      _ => return Err(format!("pressed_button comparisons: {ranked:x?}")),
   };
   u8::try_from(value).map(Some).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
   use super::*;

   /// A caller-saved register kept by mistake is invisible in a build's check
   /// wherever no address happens to live in it across a call, so the two
   /// x86-64 ABIs are pinned here instead: they differ in rsi and rdi alone.
   #[cfg(desktop_locators)]
   #[test]
   fn x86_callee_saved() {
      let sysv = callee_saved(Isa::X86_64 { win64: false });
      let win64 = callee_saved(Isa::X86_64 { win64: true });
      for reg in [3, 4, 5, 12, 13, 14, 15] {
         assert!(sysv & 1 << reg != 0, "System V keeps r{reg}");
      }
      for reg in [0, 1, 2, 6, 7, 8, 9, 10, 11] {
         assert!(sysv & 1 << reg == 0, "System V hands r{reg} to the callee");
      }
      assert_eq!(win64 & !sysv, 1 << 6 | 1 << 7, "Win64 keeps rsi and rdi too");
   }

   #[test]
   fn arm64_callee_saved() {
      let saved = callee_saved(Isa::Aarch64);
      for reg in 19..=28 {
         assert!(saved & 1 << reg != 0, "x{reg} is the callee's to keep");
      }
      for reg in (0..=18).chain([30]) {
         assert!(saved & 1 << reg == 0, "x{reg} is the caller's to lose");
      }
      assert!(saved & 1 << 29 != 0 && saved & 1 << 31 != 0, "the frame and sp stay");
   }
}

//! `Vec<T>::push`, which builders call up to 2.0.101321 and inline from
//! 2.0.101557 as a call of `RawVec::grow_one` when full and a copy.

#[cfg(desktop_locators)]
use crate::{
   index::{
      Func,
      Index,
      Op,
      Step,
      flow::{
         self,
         Regs,
         Val,
      },
   },
   locate::{
      ARG,
      copies,
      regs_of,
      seeded_steps,
   },
};

/// How a builder appends one `size`-byte item to a `Vec<T>`, laid out `[cap,
/// ptr, len]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum VecPush {
   /// `fn(&mut Vec<T>, &mut T)`, moving the item in.
   Function { push: usize, size: usize },
   /// `fn(&mut Vec<T>)`, growing a full `Vec` by one. The builder then copies
   /// the item to `ptr + len * size` and steps `len` itself.
   Inline { grow: usize, size: usize },
}

impl VecPush {
   #[must_use]
   pub const fn size(self) -> usize {
      match self {
         Self::Function { size, .. } | Self::Inline { size, .. } => size,
      }
   }

   /// The function a builder calls for each item.
   #[must_use]
   pub const fn callee(self) -> usize {
      match self {
         Self::Function { push, .. } => push,
         Self::Inline { grow, .. } => grow,
      }
   }

   /// What `callee`, the function a builder calls next to each item, appends
   /// with: `grow_one` itself when it decodes as one, else a push whose size is
   /// its copy's or that of the `grow_one` it calls first.
   #[cfg(desktop_locators)]
   pub fn decode(ix: &Index<'_>, callee: usize) -> crate::Found<Self> {
      if let Some(size) = grow_one(ix, callee) {
         return Ok(Self::Inline { grow: callee, size });
      }
      let push = ix.func(callee)?;
      let steps = push.flat_steps();
      let size = copies(ix, &steps, &regs_of(ix, &steps))
         .first()
         .map(|copy| copy.len)
         .or_else(|| push.calls().first().and_then(|&grow| grow_one(ix, grow)))
         .ok_or_else(|| format!("Vec push {callee:#x} copies no fixed size"))?;
      Ok(Self::Function { push: callee, size })
   }
}

/// What a small `RawVec` helper hands the generic grow, `(raw, cap or len,
/// additional, align, size)`, with the alignment already checked.
#[cfg(desktop_locators)]
struct GrowArgs {
   raw:        Val,
   current:    Val,
   additional: Val,
   align:      usize,
   item_size:  usize,
}

/// The first call or tail jump a small `RawVec` helper makes, read as the
/// generic grow's arguments. A jump through a register or memory before it
/// fails closed, since a path through it may never reach that hand-off.
/// `seeds` point registers at [`ARG`] offsets.
#[cfg(desktop_locators)]
fn grow_call(
   ix: &Index<'_>,
   func: usize,
   seeds: &[(crate::index::Reg, isize)],
) -> Option<GrowArgs> {
   const SMALL: usize = 0x80;
   let grow = ix.func(func).ok().filter(|grow| grow.size() <= SMALL)?;
   let steps = seeded_steps(ix, grow.flat_steps(), seeds);
   let regs = regs_of(ix, &steps);
   // SysV builds tail jump to the generic grow as often as they call it.
   let call = steps
      .iter()
      .position(|step| super::menu::hands_off_or_leaves(&steps, step))
      .filter(|&call| super::menu::hands_off(&steps, &steps[call]))?;
   // The generic grow goes on to allocate or report the failure, so a target
   // that only returns grows nothing.
   let (Op::Call(target) | Op::Jump(target)) = steps[call].op else {
      return None;
   };
   let body = ix.func(target).ok()?.flat_steps();
   if !body.iter().any(|step| super::menu::hands_off(&body, step)) {
      return None;
   }
   let arg = |index: usize| ix.isa.arg(index).map(|reg| regs[call][usize::from(reg)]);
   let align = match arg(3)? {
      Val::Imm(align @ (1 | 2 | 4 | 8 | 16)) => usize::try_from(align).ok()?,
      _ => return None,
   };
   // A tail jump pushes no return address, so the callee finds a Win64
   // fifth argument a word further up than after a call.
   let fifth = if flow::calls(&steps[call]) {
      0x20
   } else {
      0x28
   };
   let sp = regs[call][usize::from(ix.isa.sp())];
   let size = match ix.isa.arg(4) {
      Some(reg) => regs[call][usize::from(reg)],
      None => win64_fifth(&steps[..call], &regs, sp, fifth)?,
   };
   let Val::Imm(size) = size else {
      return None;
   };
   // Every Rust type's size is a multiple of its alignment.
   let item_size = usize::try_from(size)
      .ok()
      .filter(|&size| size > 0 && size % align == 0)?;
   Some(GrowArgs {
      raw: arg(0)?,
      current: arg(1)?,
      additional: arg(2)?,
      align,
      item_size,
   })
}

/// The item size of `RawVec::grow_one(&mut RawVec)`, which loads `cap` from
/// the struct's first word and calls the generic grow with `(raw, cap, 1,
/// align, size)`, that same `raw` first, the size on the stack on Win64.
#[cfg(desktop_locators)]
fn grow_one(ix: &Index<'_>, func: usize) -> Option<usize> {
   grow_one_layout(ix, func).map(|layout| layout.size)
}

/// The items a [`grow_one`] grows its `Vec` by.
#[cfg(desktop_locators)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrowLayout {
   pub size:  usize,
   pub align: usize,
}

/// The item layout a [`grow_one`] grows its `Vec` by.
#[cfg(desktop_locators)]
pub fn grow_one_layout(ix: &Index<'_>, func: usize) -> Option<GrowLayout> {
   let raw = ix.isa.arg(0)?;
   let grow = grow_call(ix, func, &[(raw, 0)])?;
   let cap = Val::Spilled { slot: ARG, bias: 0 };
   (grow.raw == Val::Stack(ARG) && grow.current == cap && grow.additional == Val::Imm(1)).then_some(
      GrowLayout {
         size:  grow.item_size,
         align: grow.align,
      },
   )
}

/// The item layout of `Vec::reserve(&mut Vec, additional)`.
///
/// It loads `len` from the `Vec`'s third word and, when `cap - len` falls
/// short, calls the generic grow with `(vec, len, additional, align, size)`.
/// It writes nothing into the `Vec` itself.
#[cfg(desktop_locators)]
pub fn reserve(ix: &Index<'_>, func: usize) -> Option<GrowLayout> {
   const ADDITIONAL: isize = 1 << 20;
   let vec = ix.isa.arg(0)?;
   let grow = grow_call(ix, func, &[(vec, 0), (ix.isa.arg(1)?, ADDITIONAL)])?;
   let len = Val::Spilled {
      slot: ARG + 16,
      bias: 0,
   };
   let writes_vec = {
      let steps = seeded_steps(ix, ix.func(func).ok()?.flat_steps(), &[(vec, 0)]);
      let regs = regs_of(ix, &steps);
      let first_call = steps
         .iter()
         .position(|step| super::menu::hands_off_or_leaves(&steps, step));
      let on_stack = super::menu::stack_handed(ix, &steps, &regs, |val| {
         crate::locate::arg_offset(val).is_some()
      });
      steps
         .iter()
         .zip(&regs)
         .enumerate()
         .any(|(index, (step, regs))| {
            let in_vec = |reg: crate::index::Reg| {
               matches!(regs[usize::from(reg)], Val::Stack(at) if at >= ARG / 2).then_some(0)
            };
            match step.op {
               // Only the grow call it makes first may get the Vec.
               _ if super::menu::hands_off_or_leaves(&steps, step) => {
                  Some(index) != first_call
                     && (on_stack[index]
                        || super::menu::call_regs(ix).any(|reg| in_vec(reg).is_some()))
               },
               Op::Store { base, .. }
               | Op::StorePair { base, .. }
               | Op::VecStore { base, .. }
               | Op::VecStorePair { base, .. }
               | Op::Atomic { base, .. } => in_vec(base).is_some(),
               Op::Other => super::menu::written(ix, step, &in_vec).is_some(),
               _ => false,
            }
         })
   };
   (grow.raw == Val::Stack(ARG)
      && grow.current == len
      && grow.additional == Val::Stack(ARG + ADDITIONAL)
      && !writes_vec)
      .then_some(GrowLayout {
         size:  grow.item_size,
         align: grow.align,
      })
}

/// The fifth Win64 argument, the last word stored to `[sp + slot]` before
/// the hand-off: `0x20` for a call, `0x28` for a tail jump. Unknown when the
/// last store that reaches it is anything but a whole word.
#[cfg(desktop_locators)]
fn win64_fifth(steps: &[Step], regs: &[Regs], sp: Val, slot: isize) -> Option<Val> {
   let Val::Stack(sp) = sp else {
      return None;
   };
   let word = sp + slot;
   steps.iter().zip(regs).rev().find_map(|(step, regs)| {
      let (base, offset, bytes) = match step.op {
         Op::Store {
            base, offset, size, ..
         }
         | Op::VecStore {
            base, offset, size, ..
         } => (base, offset, isize::from(size)),
         Op::StorePair {
            base, offset, size, ..
         }
         | Op::VecStorePair {
            base, offset, size, ..
         } => (base, offset, 2 * isize::from(size)),
         _ => return None,
      };
      let Val::Stack(at) = regs[usize::from(base)] else {
         return None;
      };
      let start = at + offset;
      if start >= word + 8 || start + bytes <= word {
         return None;
      }
      Some(match step.op {
         Op::Store { value, size: 8, .. } if start == word => {
            flow::imm_of(value, regs).map_or(Val::Unknown, Val::Imm)
         },
         _ => Val::Unknown,
      })
   })
}

/// One inlined push in a builder: the step indices in its flat steps of the
/// `len` load and the `grow_one` call, and the `Vec`'s stack slot.
#[cfg(desktop_locators)]
#[derive(Clone, Copy, Debug)]
pub struct InlineSite {
   pub load: usize,
   pub step: usize,
   pub vec:  isize,
}

/// Each inlined push of `grow` in `func` whose `Vec` sits in the frame.
///
/// The call takes the `Vec`'s slot, and `len` is loaded from it right before
/// and stored back one higher right after. `len` read from memory again after
/// any call is what lets a hook append there.
#[cfg(desktop_locators)]
pub fn inline_sites(ix: &Index<'_>, func: &Func<'_>, grow: usize) -> Vec<InlineSite> {
   const BEFORE: usize = 8;
   const AFTER: usize = 32;
   let Some(raw) = ix.isa.arg(0) else {
      return Vec::new();
   };
   let steps = seeded_steps(ix, func.flat_steps(), &[]);
   let regs = regs_of(ix, &steps);
   let slot = |at: usize, base| {
      match regs[at][usize::from(base)] {
         Val::Stack(stack) => Some(stack),
         _ => None,
      }
   };
   let loads = |at: usize, field: isize| {
      matches!(steps[at].op, Op::Load { base, offset, size: 8, .. }
         if slot(at, base).is_some_and(|stack| stack + offset == field))
   };
   steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Call(target) = step.op else {
            return None;
         };
         if func.through_outlined(target) != Some(grow) {
            return None;
         }
         let Val::Stack(vec) = regs[at][usize::from(raw)] else {
            return None;
         };
         let len = vec + 16;
         let load = (at.saturating_sub(BEFORE)..at).rfind(|&before| loads(before, len))?;
         let end = (at + AFTER).min(steps.len());
         (at + 1..end).find(|&after| {
            matches!(steps[after].op, Op::Store {
               value: crate::index::Value::Reg(value),
               base,
               offset,
               size: 8,
            } if slot(after, base).is_some_and(|stack| stack + offset == len)
               && regs[after][usize::from(value)] == Val::Spilled { slot: len, bias: 1 })
         })?;
         Some(InlineSite {
            load,
            step: at,
            vec,
         })
      })
      .collect()
}

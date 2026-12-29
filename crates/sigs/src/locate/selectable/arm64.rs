//! What arm64 builds need read their own way: their load and store pairs, and
//! the scope constructor, which copies the scope out of its frame in SIMD
//! registers.

use super::{
   Access,
   Handle,
   ScopeLayout,
   clones_from,
   holders,
   located_here,
   slot,
};
use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Reg,
      Value,
      flow::{
         self,
         Val,
      },
   },
   layout,
   locate::selectable::arg,
};

/// `ne` in an arm64 condition field.
pub(super) const NOT_EQUAL: u8 = 1;

/// The memory `op` reads or writes.
pub(super) const fn access(op: Op) -> Option<Access> {
   let (base, offset, size, write) = match op {
      Op::Load {
         base, offset, size, ..
      }
      | Op::VecLoad {
         base, offset, size, ..
      } => (base, offset, size as usize, false),
      Op::LoadPair {
         base, offset, size, ..
      }
      | Op::VecLoadPair {
         base, offset, size, ..
      } => (base, offset, 2 * size as usize, false),
      Op::Store {
         base, offset, size, ..
      }
      | Op::VecStore {
         base, offset, size, ..
      } => (base, offset, size as usize, true),
      Op::StorePair {
         base, offset, size, ..
      }
      | Op::VecStorePair {
         base, offset, size, ..
      } => (base, offset, 2 * size as usize, true),
      _ => return None,
   };
   Some(Access {
      base,
      offset,
      size,
      write,
   })
}

/// How many bytes `func` passes `memcpy` with what `entry` points at as its
/// source.
pub(super) fn copied(ix: &Index<'_>, func: &Func<'_>, entry: Reg) -> usize {
   const SOURCE: usize = 1;
   const COUNT: usize = 2;
   let steps = func.flat_steps();
   let masks = holders(ix.isa, &steps, entry);
   let mut count = 0;
   flow::walk(ix.isa, &steps, |index, step, regs| {
      if flow::calls(step)
         && masks[index] & 1 << SOURCE != 0
         && let Val::Imm(bytes) = regs[COUNT]
      {
         count = usize::try_from(bytes).unwrap_or(0);
      }
   });
   count
}

/// What the scope constructor puts in its frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
   Key,
   /// This word of the handle, as the call cloning it returned it.
   Handle(usize),
   Zero,
   Other,
}

/// The fields of the scope the constructor builds in its frame and copies out
/// whole: the key it takes, the pair a call clones and returns, and the child
/// another call converts, naming a `Location` in `selectable.rs`.
#[expect(clippy::too_many_lines, reason = "one pass over each instruction kind")]
pub(super) fn scope_layout(
   ix: &Index<'_>,
   scope_new: &Func<'_>,
   shape: Handle,
) -> Found<ScopeLayout> {
   if shape != Handle::Pair {
      return Err("selection scope holds a handle other than a pair".to_owned());
   }
   let out = slot(ix)?;
   let steps = scope_new.flat_steps();
   let outs = holders(ix.isa, &steps, out);
   let handles = holders(ix.isa, &steps, arg(ix, 0)?);
   let keys = holders(ix.isa, &steps, arg(ix, 1)?);
   // The frame slot each SIMD register was last loaded from.
   let mut loaded = [None::<isize>; 32];
   // The handle's words in `x0` and `x1` since the call that cloned them.
   let mut words = 0_u32;
   let (mut frame, mut child) = (Vec::new(), None);
   // `(at in the scope, its place in the frame, size)`.
   let mut copies = Vec::new();
   flow::walk(ix.isa, &steps, |index, step, regs| {
      let at = |base: Reg, offset: isize| {
         match regs[usize::from(base)] {
            Val::Stack(at) => Some(at + offset),
            _ => None,
         }
      };
      let into_scope = |base: Reg| outs[index] & 1 << base != 0;
      let field = |value: Reg| {
         if words & 1 << value != 0 {
            Field::Handle(usize::from(value))
         } else if keys[index] & 1 << value != 0 {
            Field::Key
         } else if ix.isa.is_zero(Value::Reg(value)) {
            Field::Zero
         } else {
            Field::Other
         }
      };
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            ..
         } => frame.extend(at(base, offset).map(|at| (at, field(value)))),
         Op::StorePair {
            values,
            base,
            offset,
            size,
         } => {
            for (value, by) in values.into_iter().zip([0, isize::from(size)]) {
               frame.extend(at(base, offset + by).map(|at| (at, field(value))));
            }
         },
         Op::VecLoad { reg, base, offset, .. } => loaded[usize::from(reg)] = at(base, offset),
         Op::VecLoadPair {
            regs,
            base,
            offset,
            size,
         } => {
            for (reg, by) in regs.into_iter().zip([0, isize::from(size)]) {
               loaded[usize::from(reg)] = at(base, offset + by);
            }
         },
         Op::VecStorePair {
            values,
            base,
            offset,
            size,
         } if into_scope(base) => {
            for (value, by) in values.into_iter().zip([0, isize::from(size)]) {
               copies.push((offset + by, loaded[usize::from(value)], size));
            }
         },
         Op::VecStore {
            value,
            base,
            offset,
            size,
         } if into_scope(base) => copies.push((offset, loaded[usize::from(value)], size)),
         _ => {},
      }
      words &= !step.writes;
      if let Op::Call(target) = step.op {
         words = 0;
         if handles[index] & 1 != 0
            && ix.func(target).is_ok_and(|clone| {
               let steps = clone.flat_steps();
               clones_from(ix, &steps, &holders(ix.isa, &steps, 0))
            })
         {
            words = 0b11;
         }
         if located_here(ix, regs[1]) {
            child = at(out, 0);
         }
      }
   });
   let fail = || "selection scope is not copied whole out of its frame".to_owned();
   copies.sort_unstable_by_key(|&(at, ..)| at);
   let start = copies.first().and_then(|&(_, from, _)| from).ok_or_else(fail)?;
   let mut size = 0;
   for (at, from, bytes) in copies {
      if at != size || from != Some(start + at) {
         return Err(fail());
      }
      size += isize::from(bytes);
   }
   let inside = |at: isize| (start..start + size).contains(&at).then(|| (at - start).cast_unsigned());
   let of = |wanted: Field| {
      let mut found = frame.iter().filter(|&&(_, field)| field == wanted);
      match (found.next(), found.next()) {
         (Some(&(at, _)), None) => inside(at),
         _ => None,
      }
   };
   let layout = (|| {
      Some(ScopeLayout {
         size:   size.cast_unsigned(),
         child:  child.and_then(inside)?,
         handle: of(Field::Handle(0))?,
         key:    of(Field::Key)?,
         tag:    None,
      })
   })()
   .ok_or("selection scope's child, handle or key was not found")?;
   // Every word past the fields must be one the runtime's zeros stand for.
   let known = layout.child + layout::ANY_ELEMENT <= layout.size
      && of(Field::Handle(1)) == Some(layout.handle + 8)
      && !frame
         .iter()
         .any(|&(at, field)| field == Field::Other && inside(at).is_some());
   known
      .then_some(layout)
      .ok_or_else(|| format!("selection scope has other fields than {layout:x?}"))
}

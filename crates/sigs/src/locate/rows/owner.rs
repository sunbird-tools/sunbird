//! The member list's existing owner tooltip and crown. The row hands its
//! localized optional label to a separate child builder after the name.

use iced_x86::{
   Mnemonic,
   OpKind,
   Register,
};

use super::{
   Frame,
   callee,
   decode,
   hookable,
   load,
   loaded,
   loaders,
   store,
   x86_frame,
};
use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Step,
      Value,
   },
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct OwnerRows {
   pub label: usize,
   pub frame: Frame,
   pub rows:  Vec<OwnerRow>,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct OwnerRow {
   pub site:  usize,
   pub child: usize,
   pub user:  usize,
   pub guild: usize,
}

/// Only the member list has both a member-row id and this choice between
/// the server and group owner labels. Never target the shared icon builder.
pub fn owner_rows(ix: &Index<'_>) -> Found<OwnerRows> {
   if !matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return Err("native owner rows require Win64".to_owned());
   }
   let labels = loaders(ix, &ix.text(b"Server OwnerGUILD_OWNER"));
   let groups = ix.text(b"Group OwnerGROUP_OWNER");
   let mut labels = labels.iter().filter(|func| {
      func
         .flat_steps()
         .iter()
         .filter_map(loaded)
         .any(|at| groups.contains(&at))
   });
   let label = labels
      .next()
      .filter(|_| labels.next().is_none())
      .ok_or("no unique server and group owner label")?;
   let anchors = ix.text(b"member-row-");
   let mut rows = Vec::new();
   for caller in label.flat_callers().iter() {
      let steps = caller.flat_steps();
      let Some(anchor) = steps
         .iter()
         .position(|s| loaded(s).is_some_and(|at| anchors.contains(&at.saturating_add(1))))
      else {
         continue;
      };
      let row = owner_row(ix, &steps, anchor, label.start)
         .ok_or_else(|| format!("unrecognized member owner slot at {:#x}", caller.start))?;
      rows.push(row);
   }
   if rows.is_empty() {
      return Err("no member rows with owner labels".to_owned());
   }
   rows.sort_unstable_by_key(|row| row.site);
   Ok(OwnerRows {
      label: label.start,
      frame: x86_frame(true).1,
      rows,
   })
}

fn owner_row(ix: &Index<'_>, steps: &[Step], anchor: usize, label: usize) -> Option<OwnerRow> {
   let (bp, _) = x86_frame(true);
   let first = ix.isa.arg(0)?;
   let second = ix.isa.arg(1)?;
   let user = member_slot(steps, anchor)?;
   let at = steps.iter().position(|s| callee(s) == Some(label))?;
   let args = &steps[at.saturating_sub(3)..at];
   let slot = args.iter().find_map(|step| {
      match step.op {
         Op::Offset { reg, base, offset } if reg == first && base == bp => Some(offset),
         _ => None,
      }
   })?;
   let guild = args
      .iter()
      .filter_map(load)
      .find(|&(reg, base, _)| reg == second && base == bp)?
      .2;
   // Both arms initialize the same Option<SmolStr>. The hidden arm writes None.
   if !steps.get(at + 1..at + 5)?.iter().any(|s| {
      matches!(s.op, Op::Store { base, offset, size: 1, value: Value::Imm(255) }
         if base == bp && offset == slot)
   }) {
      return None;
   }
   let after = &steps[at + 1..];
   if guild == user || guild < 0 || user < 0 || slot < 0 {
      return None;
   }
   let name = after
      .iter()
      .position(|s| load(s) == Some((first, bp, user)))?;
   // The row copies the label's last word, then the first 16 bytes and
   // the context pointer into the two-argument child builder's input.
   let mut candidates = after[name..]
      .windows(6)
      .enumerate()
      .filter_map(|(i, copy)| {
         let (word, base, offset) = load(&copy[0])?;
         if base != bp
            || offset != slot + 16
            || !matches!(copy[1].op, Op::Offset { reg, base, .. } if reg == second && base == bp)
            || store(&copy[2]) != Some((word, second, 16))
            || !matches!(store(&copy[5]), Some((_, r, 24)) if r == second)
         {
            return None;
         }
         let src = decode(ix, &copy[3])?;
         let dst = decode(ix, &copy[4])?;
         if !matches!(src.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            || !matches!(dst.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps)
            || src.op1_kind() != OpKind::Memory
            || src.memory_base() != Register::RBP
            || src.memory_index() != Register::None
            || src.memory_displacement64() != u64::try_from(slot).ok()?
            || dst.op0_kind() != OpKind::Memory
            || dst.memory_base() != Register::RDX
            || dst.memory_index() != Register::None
            || dst.memory_displacement64() != 0
            || src.op0_register() != dst.op1_register()
         {
            return None;
         }
         let call = after[name + i + 6..]
            .iter()
            .take(16)
            .find(|s| callee(s).is_some())?;
         let child = callee(call)?;
         if after.iter().take_while(|s| s.at < call.at).any(|s| {
            matches!(s.op, Op::Store { base, offset, .. } if base == bp && (offset == user || offset == guild))
         }) {
            return None;
         }
         let body = ix.func(child).ok()?.head(0x60);
         let checks_none = body.iter().filter_map(|s| decode(ix, s)).any(|insn| {
            insn.mnemonic() == Mnemonic::Cmp
               && insn.memory_base() == Register::RDX
               && insn.memory_displacement64() == 0
               && insn.op1_kind() == OpKind::Immediate8
               && insn.immediate8() == u8::MAX
         });
         if !hookable(ix, call)
            || !checks_none
            || !body
               .iter()
               .filter_map(load)
               .any(|(_, r, off)| r == second && off == 24)
         {
            return None;
         }
         Some(OwnerRow {
            site: call.at,
            child,
            user: usize::try_from(user).ok()?,
            guild: usize::try_from(guild).ok()?,
         })
      });
   candidates.next().filter(|_| candidates.next().is_none())
}

fn member_slot(steps: &[Step], anchor: usize) -> Option<isize> {
   let (bp, _) = x86_frame(true);
   // The first formatting argument of member-row-{user}-{index} is copied
   // from the same slot passed by value to the name builder.
   steps[anchor.saturating_sub(24)..anchor]
      .windows(2)
      .rev()
      .find_map(|pair| {
         let (from, base, offset) = load(&pair[0])?;
         let (stored, to, _) = store(&pair[1])?;
         (base == bp && to == bp && stored == from).then_some(offset)
      })
}

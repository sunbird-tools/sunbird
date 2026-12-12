//! What opens an avatar in the media viewer, for
//! `phoenix.ui.unlockAvatarViewer`.
//!
//! libdiscord's `avatar_viewer` op, in `ops/media_viewer.rs`, builds a
//! `ViewerStart` holding one `ViewerItem` named `avatar`, with
//! `can_copy_image` and `can_save` off and `hide_media_options` on, where an
//! attachment has them the other way. The runtime hooks the function building
//! it and turns them around once it returns. Where the three flags and the
//! items sit is read from the two types' `Serialize`, which pass each field's
//! address along with its name.
//!
//! Build 2.0.101321 serializes neither type, so nothing names the fields.
//! There the item's two flags are the bytes the viewer's toolbar tests before
//! it builds its copy and save buttons, and `hide_media_options` is the one
//! flag the builder turns on.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
   },
};

/// The libdiscord file the `avatar_viewer` op panics in.
const OPS: &str = "ops/media_viewer.rs";
/// The avatar item's file name. Windows writes it as a 4-byte and a 2-byte
/// immediate, Linux and macOS copy it from a string literal.
const AVATAR: &[u8] = b"avatar";
const AVAT: u64 = 0x7461_7661;
const AR: u64 = 0x7261;
/// A field only `ViewerItem` names, and one only `ViewerStart` does.
const ITEM_FIELD: &[u8] = b"can_copy_image";
const START_FIELD: &[u8] = b"has_gallery";
/// The viewer toolbar's copy and save buttons, which `can_copy_image` and
/// `can_save` gate.
const COPY_BUTTON: &[u8] = b"media-viewer-copy-image";
const SAVE_BUTTON: &[u8] = b"media-viewer-save";
/// The frame pointer Windows builds address a function's locals from.
const RBP: Reg = 5;
/// How many steps before its branch a gate reads the flag it tests.
const GATE: usize = 4;
/// How many steps lie between the item's allocation and its copy there.
const COPY: usize = 4;

/// The function building the avatar's `ViewerStart` and where its flags sit.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct AvatarViewer {
   /// `fn(out: &mut ViewerStart, url, len, animated, options) -> out`.
   pub build:        usize,
   /// Where `ViewerStart` keeps the pointer to its items.
   pub items:        isize,
   /// `ViewerStart::hide_media_options`.
   pub hide_options: isize,
   /// `ViewerItem::can_copy_image`.
   pub copy:         isize,
   /// `ViewerItem::can_save`.
   pub save:         isize,
}

pub fn avatar_viewer(ix: &Index<'_>) -> Found<AvatarViewer> {
   if ix.text(ITEM_FIELD).is_empty() {
      return unnamed(ix);
   }
   let [copy, save] = fields(ix, ITEM_FIELD, [ITEM_FIELD, b"can_save"])?;
   let [hide_options] = fields(ix, START_FIELD, [b"hide_media_options"])?;
   if save != copy + 1 {
      return Err(format!(
         "ViewerItem keeps can_copy_image at +{copy:#x} and can_save at +{save:#x}"
      ));
   }
   let build = build(ix)?;
   let items = items(ix, &build.flat_steps(), hide_options)?;
   crate::locate::entry_hookable(ix, build.start)?;
   Ok(AvatarViewer {
      build: build.start,
      items,
      hide_options,
      copy,
      save,
   })
}

/// The same on a build that names no field. The toolbar's two gates give the
/// item's flags, which must be neighbors the builder turns off, and the
/// builder gives `hide_media_options` as the one flag it turns on.
fn unnamed(ix: &Index<'_>) -> Found<AvatarViewer> {
   let build = build(ix)?;
   let steps = build.flat_steps();
   let avatar = built(ix.isa, &steps)?;
   let (clone, copy) = gate(ix, COPY_BUTTON, avatar.size)?;
   let (save_clone, save) = gate(ix, SAVE_BUTTON, avatar.size)?;
   if save_clone != clone {
      return Err(format!(
         "the copy and save buttons clone their item through {clone:#x} and {save_clone:#x}"
      ));
   }
   if save != copy + 1 {
      return Err(format!(
         "the toolbar tests +{copy:#x} for its copy button and +{save:#x} for its save button"
      ));
   }
   for flag in [copy, save] {
      if avatar.byte(&steps, flag) != Some(0) {
         return Err(format!("{build:?} doesn't turn the item's +{flag:#x} off"));
      }
   }
   let hide_options = turned_on(ix.isa, &steps)?;
   let items = items(ix, &steps, hide_options)?;
   crate::locate::entry_hookable(ix, build.start)?;
   Ok(AvatarViewer {
      build: build.start,
      items,
      hide_options,
      copy,
      save,
   })
}

/// Whether `base` addresses a function's locals.
fn frame(isa: Isa, base: Reg) -> bool {
   base == isa.sp() || isa == (Isa::X86_64 { win64: true }) && base == RBP
}

/// The steps setting up the call at `at`: those after the call before it.
fn setup(steps: &[Step], at: usize) -> &[Step] {
   let from = steps[..at]
      .iter()
      .rposition(|step| matches!(step.op, Op::Call(_)))
      .map_or(0, |call| call + 1);
   &steps[from..at]
}

/// The local whose address the steps in `setup` leave in `reg`.
fn local(isa: Isa, setup: &[Step], reg: Reg) -> Option<isize> {
   let step = setup.iter().rfind(|step| step.writes & 1 << reg != 0)?;
   match step.op {
      Op::Offset { base, offset, .. } if frame(isa, base) => Some(offset),
      _ => None,
   }
}

/// The flag of the `len`-byte item the toolbar tests before it builds the
/// button named `id`, with the function cloning the item for that button.
///
/// The viewer keeps a clone of the shown item on its frame. A button's gate
/// reads one byte of it and branches, and the next call clones the item again
/// for the button's handler, through the function that filled the local. That
/// is the last such clone before the button's name is loaded.
fn gate(ix: &Index<'_>, id: &[u8], len: isize) -> Found<(usize, isize)> {
   let what = String::from_utf8_lossy(id);
   let mut sites = Vec::new();
   for hit in ix.text(id) {
      sites.extend(ix.loads_of(hit..hit + 1).into_iter().map(|(site, _)| site));
   }
   let [site] = sites[..] else {
      return Err(format!("{} sites load {what}, not 1", sites.len()));
   };
   let func = ix
      .function(site)
      .ok_or_else(|| format!("{what} is loaded outside a function"))?;
   let (Some(into), Some(from)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return Err("no argument registers".to_owned());
   };
   let steps = func.steps();
   let named = steps
      .iter()
      .position(|step| step.at == site)
      .ok_or_else(|| format!("{func:?} has no step at {site:#x}"))?;
   // The clones of a local that an earlier call to the same function filled.
   let cloned = |at: usize| {
      let Op::Call(clone) = steps[at].op else {
         return None;
      };
      let item = local(ix.isa, setup(&steps, at), from)?;
      let filled = (0..at).any(|earlier| {
         steps[earlier].op == Op::Call(clone)
            && local(ix.isa, setup(&steps, earlier), into) == Some(item)
      });
      filled.then_some((clone, item))
   };
   let Some((at, (clone, item))) = (0..named)
      .rev()
      .find_map(|at| cloned(at).map(|found| (at, found)))
   else {
      return Err(format!("{func:?} clones no item before {what}"));
   };
   let before = setup(&steps, at);
   let Some(branch) = before
      .iter()
      .rposition(|step| matches!(step.op, Op::Branch(_)))
   else {
      return Err(format!("{func:?} clones the item for {what} behind no branch"));
   };
   let from = at - before.len();
   let reads = steps[(from + branch).saturating_sub(GATE)..from + branch]
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::CmpMem {
               base,
               offset,
               size: 1,
               ..
            }
            | Op::Load {
               base,
               offset,
               size: 1,
               ..
            } if frame(ix.isa, base) => Some(offset - item),
            _ => None,
         }
      })
      .filter(|flag| (0..len).contains(flag))
      .collect::<Vec<_>>();
   match reads[..] {
      [flag] => Ok((clone, flag)),
      _ => {
         Err(format!(
            "{func:?} reads {} bytes of its item before the branch to {what}, not 1",
            reads.len()
         ))
      },
   }
}

/// The avatar item as the builder fills it on its frame, before it copies it
/// into the allocation the `ViewerStart` holds.
#[derive(Clone, Copy, Debug)]
struct Built {
   /// The register addressing the local, and the local.
   frame: Reg,
   local: isize,
   size:  isize,
   /// The step that takes the local's address for the copy.
   taken: usize,
}

impl Built {
   /// What the builder leaves in the item's byte `at`, when the last store
   /// covering it is of an immediate, or of a register set to one with no
   /// call since.
   fn byte(&self, steps: &[Step], at: isize) -> Option<u8> {
      let addr = self.local + at;
      let (stored, value, offset) =
         steps[..self.taken]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(stored, step)| {
               match step.op {
                  Op::Store {
                     value,
                     base,
                     offset,
                     size,
                  } if base == self.frame
                     && (offset..offset + isize::from(size)).contains(&addr) =>
                  {
                     Some((stored, value, offset))
                  },
                  _ => None,
               }
            })?;
      let value = match value {
         Value::Imm(value) => value,
         Value::Reg(reg) => {
            let set = steps[..stored]
               .iter()
               .rposition(|step| step.writes & 1 << reg != 0)?;
            let called = steps[set..stored]
               .iter()
               .any(|step| matches!(step.op, Op::Call(_)));
            match steps[set].op {
               Op::Imm { value, .. } if !called => value,
               _ => return None,
            }
         },
      };
      Some(value.to_le_bytes()[usize::try_from(addr - offset).ok()?])
   }
}

/// Where the builder fills the item: the local whose address it takes along
/// with the item's size, right after a call that was handed the same size,
/// the allocation it copies the item into.
fn built(isa: Isa, steps: &[Step]) -> Found<Built> {
   let mut found = steps.windows(2).enumerate().filter_map(|(taken, pair)| {
      let (Op::Offset { base, offset, .. }, Op::Imm { value: size, .. }) = (pair[0].op, pair[1].op)
      else {
         return None;
      };
      let call = steps[taken.saturating_sub(COPY)..taken]
         .iter()
         .rposition(|step| matches!(step.op, Op::Call(_)))?;
      let call = taken.saturating_sub(COPY) + call;
      let sized = setup(steps, call)
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value == size));
      (frame(isa, base) && sized).then_some(Built {
         frame: base,
         local: offset,
         size: isize::try_from(size).ok()?,
         taken,
      })
   });
   match (found.next(), found.next()) {
      (Some(built), None) => Ok(built),
      (None, _) => Err("the builder copies no item off its frame".to_owned()),
      (Some(_), Some(_)) => Err("the builder copies two items off its frame".to_owned()),
   }
}

/// The one flag the builder turns on in the `ViewerStart` it returns, among
/// the one and two byte immediates it stores through the register it keeps
/// the return slot in.
fn turned_on(isa: Isa, steps: &[Step]) -> Found<isize> {
   let slot = isa.slot().ok_or("no return slot register")?;
   let kept = steps
      .iter()
      .take_while(|step| !matches!(step.op, Op::Call(_)))
      .find_map(|step| {
         match step.op {
            Op::Move { dst, src } if src == slot => Some(dst),
            _ => None,
         }
      })
      .ok_or("the builder keeps its return slot in no register")?;
   let mut on = Vec::new();
   for step in steps {
      let Op::Store {
         value: Value::Imm(value),
         base,
         offset,
         size: size @ 1..=2,
      } = step.op
      else {
         continue;
      };
      if base != kept {
         continue;
      }
      for (at, byte) in (offset..).zip(&value.to_le_bytes()[..usize::from(size)]) {
         match byte {
            0 => {},
            1 => on.push(at),
            _ => return Err(format!("the ViewerStart's +{at:#x} is no flag")),
         }
      }
   }
   match on[..] {
      [flag] => Ok(flag),
      _ => Err(format!("the builder turns {} ViewerStart flags on, not 1", on.len())),
   }
}

/// The one function the `avatar_viewer` op calls that names its item
/// `avatar`, which only that op calls.
fn build<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   let ops = ix.source(OPS);
   let mut found = Vec::<Func<'ix>>::new();
   for op in ops.iter() {
      for callee in op.calls() {
         if found.iter().any(|func| func.start == callee) {
            continue;
         }
         if let Some(func) = ix.function(callee)
            && names_avatar(ix, &func.steps())
         {
            found.push(func);
         }
      }
   }
   let build = match found[..] {
      [one] => one,
      [] => return Err(format!("nothing {OPS} calls names an item \"avatar\"")),
      _ => {
         return Err(format!(
            "{} functions {OPS} calls name an item \"avatar\"",
            found.len()
         ));
      },
   };
   // Another caller would get its items unlocked too.
   let callers = build.callers();
   if callers.len() != 1
      || !callers
         .iter()
         .all(|caller| ops.iter().any(|op| op.start == caller.start))
   {
      return Err(format!(
         "{build:?} has {} callers, not just the avatar_viewer op",
         callers.len()
      ));
   }
   Ok(build)
}

/// Whether `steps` write `avatar` as `avat` and then `ar` right after it, or
/// load the literal to copy it.
fn names_avatar(ix: &Index<'_>, steps: &[Step]) -> bool {
   let copied = steps.iter().any(|step| {
      matches!(step.op, Op::Addr { target, .. }
         if ix.image.read(target, AVATAR.len()) == Some(AVATAR))
   });
   copied
      || steps.windows(2).any(|pair| {
         matches!(
            (pair[0].op, pair[1].op),
            (
               Op::Store { value: Value::Imm(AVAT), base, offset, size: 4 },
               Op::Store { value: Value::Imm(AR), base: next, offset: after, size: 2 },
            ) if next == base && after == offset + 4
         )
      })
}

/// Where the built `ViewerStart` keeps its items: the field the allocation
/// holding them is stored in, on the register that also gets the flags around
/// `hide_media_options` as an immediate and keeps its value between the two
/// stores.
fn items(ix: &Index<'_>, steps: &[Step], hide_options: isize) -> Found<isize> {
   let covers =
      |offset: isize, size: u8| (offset..offset + isize::from(size)).contains(&hide_options);
   let mut starts = steps.iter().enumerate().filter_map(|(at, step)| {
      let Op::Store {
         value,
         base,
         offset,
         size,
      } = step.op
      else {
         return None;
      };
      let immediate = match value {
         Value::Imm(_) => true,
         // arm64 has no store of an immediate, so it goes through a register.
         Value::Reg(reg) => {
            steps[..at]
               .iter()
               .rfind(|step| step.writes & 1 << reg != 0)
               .is_some_and(|step| matches!(step.op, Op::Imm { .. }))
         },
      };
      (immediate && size <= 2 && covers(offset, size)).then_some((at, base))
   });
   let (flags, start) = match (starts.next(), starts.next()) {
      (Some(start), None) => start,
      (None, _) => return Err("nothing writes the ViewerStart's flags".to_owned()),
      (Some(_), Some(_)) => return Err("the ViewerStart's flags are written twice".to_owned()),
   };
   let ret = ix.isa.ret();
   let mut stored = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let (base, slots) = match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } => (base, [Some((value, offset)), None]),
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } => (base, [Some((first, offset)), Some((second, offset + 8))]),
         _ => continue,
      };
      let (first, last) = (at.min(flags), at.max(flags));
      let kept = steps[first + 1..last]
         .iter()
         .all(|step| step.writes & 1 << start == 0);
      if base != start || !kept {
         continue;
      }
      for (value, offset) in slots.into_iter().flatten() {
         if returned(&steps[..at], value, ret) {
            stored.push(offset);
         }
      }
   }
   match stored[..] {
      [items] => Ok(items),
      _ => {
         Err(format!(
            "the ViewerStart gets {} allocations stored, not one",
            stored.len()
         ))
      },
   }
}

/// Whether `reg` holds what a call in `before` returned in `ret`, directly or
/// through moves. A register other than `ret` that a call leaves alone is one
/// the callee saves.
fn returned(before: &[Step], mut reg: Reg, ret: Reg) -> bool {
   for step in before.iter().rev() {
      if matches!(step.op, Op::Call(_)) && reg == ret {
         return true;
      }
      if step.writes & 1 << reg == 0 {
         continue;
      }
      let Op::Move { dst, src } = step.op else {
         return false;
      };
      if dst != reg {
         return false;
      }
      reg = src;
   }
   false
}

/// The offsets the `Serialize` loading `anchor` passes with each of `names`:
/// the field's address is set up as the fourth argument between the calls
/// around the load of its name as the second, and kept until the call.
fn fields<const N: usize>(ix: &Index<'_>, anchor: &[u8], names: [&[u8]; N]) -> Found<[isize; N]> {
   let what = String::from_utf8_lossy(anchor);
   let mut sites = Vec::new();
   for hit in ix.text(anchor) {
      sites.extend(ix.loads_of(hit..hit + 1).into_iter().map(|(site, _)| site));
   }
   let mut funcs = sites.iter().filter_map(|&site| ix.function(site));
   let serialize = match (funcs.next(), funcs.next()) {
      (Some(func), None) => func,
      (None, _) => return Err(format!("nothing loads {what}")),
      (Some(_), Some(_)) => return Err(format!("{} sites load {what}", sites.len())),
   };
   let (Some(name_reg), Some(field_reg)) = (ix.isa.arg(1), ix.isa.arg(3)) else {
      return Err("no argument registers".to_owned());
   };
   let steps = serialize.steps();
   let mut offsets = [0; N];
   for (slot, name) in offsets.iter_mut().zip(names) {
      let shown = String::from_utf8_lossy(name);
      let loaded = steps.iter().position(|step| {
         matches!(step.op, Op::Addr { reg, target } if reg == name_reg
            && ix.image.read(target, name.len()) == Some(name))
      });
      let Some(loaded) = loaded else {
         return Err(format!("{serialize:?} doesn't name {shown}"));
      };
      let is_call = |step: &Step| matches!(step.op, Op::Call(_));
      let from = steps[..loaded]
         .iter()
         .rposition(is_call)
         .map_or(0, |call| call + 1);
      let to = steps[loaded..]
         .iter()
         .position(is_call)
         .map_or(steps.len(), |call| loaded + call);
      let mut found = (from..to).filter_map(|at| {
         match steps[at].op {
            Op::Offset { reg, offset, .. } if reg == field_reg => Some((at, offset)),
            _ => None,
         }
      });
      let (Some((set, offset)), None) = (found.next(), found.next()) else {
         return Err(format!(
            "{serialize:?} passes no single address with {shown}"
         ));
      };
      if steps[set + 1..to]
         .iter()
         .any(|step| step.writes & 1 << field_reg != 0)
      {
         return Err(format!(
            "{serialize:?} changes the address it passes with {shown}"
         ));
      }
      *slot = offset;
   }
   Ok(offsets)
}

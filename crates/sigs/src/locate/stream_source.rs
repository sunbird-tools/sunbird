//! The Go Live start that a plugin's choice of source goes through.
//!
//! `ops-voice/src/voice.rs` starts every share: the Go Live modal, Change
//! Stream, the camera tab and the `start_stream` command all call it. It takes
//! the source's id as an owned `String` (`screen-handle:65641`,
//! `window:<hwnd>`, `camera:<device path>`) and its kind as a byte, 0 for a
//! screen, 1 for a window and 2 for a camera, and builds the share from them.
//! Its seventh integer argument, counting the return slot, is a byte that
//! turns the share's sound on or off.

use crate::{
   Found,
   index::{
      Func,
      Index,
      op::{
         Op,
         Value,
      },
   },
};

/// How far into the start it takes its arguments. Build 100825's Windows
/// start saves both within its first dozen instructions.
const HEAD: usize = 48;

/// The start, which takes the source's `String` and its kind as its second
/// and third arguments past the return slot.
pub fn start(ix: &Index<'_>) -> Found<usize> {
   let start = ix
      .literal(b"go live: no preset picked")
      .and(&ix.literal(b"join a voice channel first"))
      .and(&ix.source("ops-voice/src/voice.rs"))
      .one("go live start")?;
   // The thunk the op table calls, and the debug strobe source.
   let callers = start.callers().len();
   if callers > 2 {
      return Err(format!("{start:?} has {callers} callers, a shared helper"));
   }
   takes_source(ix, &start)?;
   takes_sound(ix, &start)?;
   Ok(start.start)
}

/// Checks that `start` saves its source pointer and reads its kind before it
/// writes either register or calls anything.
fn takes_source(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   let (Some(source), Some(kind)) = (ix.isa.slot_arg(1), ix.isa.slot_arg(2)) else {
      return Err("no argument registers for the source and kind".into());
   };
   let (mut saved, mut read) = (false, false);
   for step in start.head(HEAD) {
      match step.op {
         Op::Call(_) | Op::Jump(_) | Op::Ret => break,
         Op::Store {
            value: Value::Reg(reg),
            size: 8,
            ..
         } if reg == source => saved = true,
         Op::Move { src, .. } if src == source => saved = true,
         Op::Move { src, .. } if src == kind => read = true,
         _ => {},
      }
      let written = |reg: u8| step.writes & (1 << reg) != 0;
      if (written(source) && !saved) || (written(kind) && !read) {
         return Err(format!(
            "{start:?} writes an argument register at {:#x}",
            step.at
         ));
      }
      if saved && read {
         return Ok(());
      }
   }
   Err(format!(
      "{start:?} takes no source and kind in its first {HEAD} instructions"
   ))
}

/// The sound flag's argument, counting the return slot.
const SOUND: usize = 6;

/// Checks that where the sound flag is passed on the stack, `start` takes
/// eight arguments and reads the flag as one byte, so the slot a shim writes
/// is the flag.
fn takes_sound(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   // arm64 passes it in a register.
   if ix.isa.arg(SOUND).is_some() {
      return Ok(());
   }
   let arity = crate::locate::stack_arity(ix, start);
   if arity != Some(8) {
      return Err(format!("{start:?} takes {arity:?} arguments, not 8"));
   }
   let mut sizes = Vec::new();
   crate::index::flow::walk(
      ix.isa,
      &crate::locate::framed_steps(start),
      |_, step, vals| {
         if let Op::Load {
            base, offset, size, ..
         } = step.op
            && let crate::index::flow::Val::Stack(at) = vals[usize::from(base)]
            && crate::locate::stack_arg(ix, at + offset) == Some(SOUND)
         {
            sizes.push(size);
         }
      },
   );
   if sizes.is_empty() || sizes.iter().any(|&size| size != 1) {
      return Err(format!("{start:?} reads its sound flag as {sizes:?} bytes"));
   }
   Ok(())
}

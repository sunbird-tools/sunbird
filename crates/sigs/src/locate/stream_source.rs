//! Go Live through Discord's own functions, for `discord-write.share-screen`.
//!
//! The voice panel's button opens the Go Live window through
//! `go_live::open(window, cx)`, its source tiles call `go_live::start(source:
//! String, window, cx)`, and the stream tile's stop calls
//! `watch_and_leave::stop_stream_tile(key: String, cx)`. The start and stop
//! spawn their ops a few single-caller steps above the op's task, whose type
//! name finds them; the opener checks whether the media engine captures in
//! the app before falling back to the browser's picker.
//!
//! `ops-voice/src/voice.rs` then starts every share, from any path. It takes
//! the source's id as an owned `String` (`screen-handle:65641`,
//! `window:<hwnd>`, `camera:<device path>`) and its kind as a byte, 0 for a
//! screen, 1 for a window and 2 for a camera. Its seventh integer argument,
//! counting the return slot, is a byte that turns the share's sound on or off.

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
   locate::abi::{
      Abi,
      Arg::Ptr,
   },
};

const START_AS_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::go_live::start_as::";
const STOP_TILE_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::watch_and_leave::op_offering_feedback<discord_desktop_voice::voice::watch_and_leave::stream_op_with_feedback<discord_desktop_voice::voice::watch_and_leave::stop_stream_tile::";
/// The largest source tile wrapper, 25 bytes on Windows 101321.
const WRAPPER: usize = 32;
/// The largest wrapper that opens the window on its default tab, 62 bytes on
/// Windows 101321.
const OPENER: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamControls {
   /// `go_live::open(window: &mut Window, cx: &mut App)`, which fills the
   /// state the start reads.
   pub open:  usize,
   /// `go_live::start(source: String, window: &mut Window, cx: &mut App)`.
   pub start: usize,
   /// `stop_stream_tile(key: String, cx: &mut App)`.
   pub stop:  usize,
}

pub fn controls(ix: &Index<'_>) -> Found<StreamControls> {
   let found = StreamControls {
      open:  open_entry(ix)?,
      start: start_entry(ix)?,
      stop:  walk(ix, STOP_TILE_OP)?.start,
   };
   Abi::plain(&[Ptr, Ptr]).check(ix, "go live open", found.open)?;
   Abi::plain(&[Ptr, Ptr, Ptr]).check(ix, "go live start", found.start)?;
   Abi::plain(&[Ptr, Ptr]).check(ix, "stop stream tile", found.stop)?;
   Ok(found)
}

/// The source tiles' start: a small wrapper, called directly, around the one
/// caller of `start_as` that tiles reach. `start_as`'s other caller is behind
/// a wrapper only a table holds.
fn start_entry(ix: &Index<'_>) -> Found<usize> {
   let start_as = walk(ix, START_AS_OP)?;
   let wrappers = start_as.callers().callers().filter(|func| {
      func.size() <= WRAPPER && func.calls().len() == 1 && !func.callers().is_empty()
   });
   Ok(wrappers.one("the Go Live tiles' start")?.start)
}

/// The default tab's opener: a small wrapper, called directly, around the
/// open that picks the in-app or the browser's picker. Its other wrappers sit
/// in tables or pass a tab.
fn open_entry(ix: &Index<'_>) -> Found<usize> {
   let open = ix
      .literal(b"MediaEngineStore.supportsInApp")
      .and(&ix.literal(b"browser picker"))
      .one("the Go Live window's open")?;
   let wrappers = open.callers().filter(|func| {
      func.size() <= OPENER && func.calls().len() == 1 && !func.callers().is_empty()
   });
   Ok(wrappers.one("the Go Live window's default open")?.start)
}

/// Walks up from the op's task while each function has exactly one caller.
fn walk<'ix>(ix: &'ix Index<'ix>, op: &[u8]) -> Found<Func<'ix>> {
   let mut func = ix.literal(op).one("a Go Live op")?;
   for _ in 0..8 {
      match func.callers().one("") {
         Ok(caller) => func = caller,
         Err(_) => return Ok(func),
      }
   }
   Err(format!(
      "no Go Live entry above the op at {:#x}",
      func.start
   ))
}

/// How far into the start it takes its arguments. Build 100825's Windows
/// start saves both within its first dozen instructions.
const HEAD: usize = 48;

/// The op every share starts through, which takes the source's `String` and
/// its kind as its second and third arguments past the return slot.
pub fn op(ix: &Index<'_>) -> Found<usize> {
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
         // 101321 stores the kind's byte, 100825 copies its register.
         Op::Move { src, .. }
         | Op::Store {
            value: Value::Reg(src),
            ..
         } if src == kind => read = true,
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

/// Checks that where the sound flag is passed on the stack, `start` takes it
/// (8 arguments on 100825, 10 on 101321) and reads it as one byte, so the
/// slot a shim writes is the flag.
fn takes_sound(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   // arm64 passes it in a register.
   if ix.isa.arg(SOUND).is_some() {
      return Ok(());
   }
   let arity = crate::locate::stack_arity(ix, start);
   if arity.is_none_or(|arity| arity <= SOUND) {
      return Err(format!(
         "{start:?} takes {arity:?} arguments, no sound flag"
      ));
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

//! The in-app sound player `phoenix.ui.setSoundVolume` turns down.
//!
//! `discord-desktop-platform/src/sounds.rs` plays notification, call and UI
//! sounds through its own rodio stream. Every play goes through one function
//! that takes the sound's volume as an `f32` and puts it in the command it
//! sends to the audio thread, so scaling that argument on entry scales every
//! sound it plays. The function that logs `notification sound: playing` calls
//! it through a thunk that passes the volume on untouched. One other function
//! calls the player directly, so it has exactly two callers.
//!
//! Only Windows is read so far: Win64 passes that volume as the fourth
//! argument in `xmm3`, and a System V or arm64 build passes it elsewhere.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
   },
};

/// Why a build other than Windows reports nothing.
pub const WINDOWS_ONLY: &str = "Windows only";

/// The play function, which takes the sound's volume in `xmm3`.
pub fn play(ix: &Index<'_>) -> Found<usize> {
   if !matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return Err(WINDOWS_ONLY.to_owned());
   }
   let notify = ix
      .literal(b"notification sound: playing")
      .one("notification sound")?;
   let mut found = Vec::new();
   for callee in notify.calls() {
      let Ok(thunk) = ix.func(callee) else {
         continue;
      };
      if let Some(inner) = through_thunk(ix, &thunk)
         && !found.contains(&inner)
      {
         found.push(inner);
      }
   }
   match found[..] {
      [inner] => Ok(inner),
      [] => Err(format!("{notify:?} passes no volume to a sound player")),
      _ => Err(format!("{notify:?} passes a volume to {} sound players", found.len())),
   }
}

/// What a function's opening instructions do with `xmm3`, the fourth
/// argument register on Win64.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Xmm3 {
   /// No opening instruction names it.
   Untouched,
   /// The first that names it copies it somewhere with a plain move.
   Saved,
   /// The first that names it writes or computes with it, or the code does not
   /// decode.
   Clobbered,
}

/// The one function `thunk` calls, when `thunk` is short, leaves `xmm3`
/// alone, and the callee saves `xmm3` and is called only by `thunk` and one
/// other function (so a shared helper is never taken).
fn through_thunk(ix: &Index<'_>, thunk: &Func<'_>) -> Option<usize> {
   const MOST: usize = 0x80;
   if thunk.size() > MOST || x86::xmm3(ix, thunk) != Xmm3::Untouched {
      return None;
   }
   let [inner] = thunk.calls()[..] else {
      return None;
   };
   let player = ix.func(inner).ok()?;
   if x86::xmm3(ix, &player) != Xmm3::Saved {
      return None;
   }
   let callers = player.callers();
   let callers = callers.iter().collect::<Vec<_>>();
   let [first, second] = callers[..] else {
      return None;
   };
   (first.start == thunk.start || second.start == thunk.start).then_some(inner)
}

mod x86 {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      OpKind,
      Register,
   };

   use super::Xmm3;
   use crate::index::{
      Func,
      Index,
   };

   /// How far into a function its arguments are saved.
   const HEAD: usize = 24;

   /// What the first of `func`'s opening instructions that names `xmm3` does
   /// with it.
   pub(super) fn xmm3(ix: &Index<'_>, func: &Func<'_>) -> Xmm3 {
      let Some(code) = ix.image.read(func.start, func.size()) else {
         return Xmm3::Clobbered;
      };
      let mut decoder = Decoder::with_ip(64, code, func.start as u64, DecoderOptions::NONE);
      for _ in 0..HEAD {
         if !decoder.can_decode() {
            break;
         }
         let insn = decoder.decode();
         if insn.is_invalid() {
            return Xmm3::Clobbered;
         }
         let names = |op: u32| {
            insn.op_kind(op) == OpKind::Register && insn.op_register(op) == Register::XMM3
         };
         if !(0..insn.op_count()).any(names) {
            continue;
         }
         let moves = matches!(
            insn.mnemonic(),
            Mnemonic::Movaps | Mnemonic::Movups | Mnemonic::Movss
         );
         return if moves && !names(0) { Xmm3::Saved } else { Xmm3::Clobbered };
      }
      Xmm3::Untouched
   }
}

//! The in-app sound player the `sound-volume-<n>` tweak turns down.
//!
//! `discord-desktop-platform/src/sounds.rs` plays notification, call and UI
//! sounds through its own rodio stream. Every play goes through one function
//! that takes the sound's volume as an `f32` and puts it in the command it
//! sends to the audio thread, so scaling that argument on entry scales every
//! sound it plays. The function that logs `notification sound: playing` calls
//! it through a thunk that passes the volume on untouched, and one other
//! function, the delayed play, calls it directly.

use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Isa,
      op::{
         Native,
         Op,
      },
   },
   locate::CodePatch,
};

/// The play function, which takes the sound's volume as an `f32` argument.
pub fn play(ix: &Index<'_>) -> Found<usize> {
   let notify = ix
      .literal(b"notification sound: playing")
      .one("notification sound")?;
   // arm64 ELF builds load the message in an outlined stub.
   let notify = if ix.outlined(notify.start, 12).is_some() {
      notify.callers().one("notification sound's caller")?
   } else {
      notify
   };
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
   // 2.0.101321's arm64 thunk is an outlined stub that sets two arguments and
   // jumps to the player. Other functions reach the player through it too.
   for step in notify.steps() {
      let Op::Call(target) = step.op else {
         continue;
      };
      let Some(Op::Jump(inner)) = ix.outlined(target, 12).and_then(|stub| Some(stub.last()?.op))
      else {
         continue;
      };
      if !found.contains(&inner) && plays(ix, inner, target, Func::callers) {
         found.push(inner);
      }
   }
   match found[..] {
      [inner] => Ok(inner),
      [] => Err(format!("{notify:?} passes no volume to a sound player")),
      _ => {
         Err(format!(
            "{notify:?} passes a volume to {} sound players",
            found.len()
         ))
      },
   }
}

/// The floating-point register the volume arrives in: the fourth argument's
/// `xmm3` on Win64, the first float argument's `xmm0` or `s0` elsewhere.
const fn volume_register(isa: Isa) -> u8 {
   match isa {
      Isa::X86_64 { win64: true } => 3,
      _ => 0,
   }
}

/// What a function's opening instructions do with the volume register.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Volume {
   /// No opening instruction names it.
   Untouched,
   /// The first that names it copies it somewhere with a plain move.
   Saved,
   /// The first that names it writes or computes with it, or the code does not
   /// decode.
   Clobbered,
}

/// The one function `thunk` calls, when `thunk` is short, leaves the volume
/// alone, and the callee saves the volume and is called only by `thunk` and
/// one other function (so a shared helper is never taken).
fn through_thunk(ix: &Index<'_>, thunk: &Func<'_>) -> Option<usize> {
   const MOST: usize = 0x80;
   if thunk.size() > MOST || volume(ix, thunk) != Volume::Untouched {
      return None;
   }
   // arm64 thunks return through an outlined epilogue, which is no call.
   let calls = thunk
      .flat_steps()
      .into_iter()
      .filter_map(|step| {
         if let Op::Call(callee) = step.op {
            Some(callee)
         } else {
            None
         }
      })
      .collect::<Vec<_>>();
   let [inner] = calls[..] else {
      return None;
   };
   plays(ix, inner, thunk.start, Func::flat_callers).then_some(inner)
}

/// Whether `player` saves the volume and `callers` finds only `caller` and one
/// other function.
fn plays<'ix>(
   ix: &'ix Index<'ix>,
   player: usize,
   caller: usize,
   callers: impl Fn(&Func<'ix>) -> Funcs<'ix>,
) -> bool {
   let Ok(player) = ix.func(player) else {
      return false;
   };
   if volume(ix, &player) != Volume::Saved {
      return false;
   }
   let callers = callers(&player);
   let callers = callers.iter().collect::<Vec<_>>();
   let [first, second] = callers[..] else {
      return false;
   };
   first.start == caller || second.start == caller
}

/// How far into a function the player saves the volume. Build 2498's Windows
/// player takes an early return first, about 30 instructions in.
const HEAD: usize = 64;

fn volume(ix: &Index<'_>, func: &Func<'_>) -> Volume {
   match ix.isa {
      Isa::X86_64 { .. } => x86::volume(ix, func),
      Isa::Aarch64 => arm64::volume(func),
      Isa::Thumb2 => Volume::Clobbered,
   }
}

mod x86 {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      OpKind,
      Register,
   };

   use super::{
      HEAD,
      Volume,
      volume_register,
   };
   use crate::index::{
      Func,
      Index,
   };

   pub(super) fn volume(ix: &Index<'_>, func: &Func<'_>) -> Volume {
      let Some(code) = ix.image.read(func.start, func.size()) else {
         return Volume::Clobbered;
      };
      let register = Register::XMM0 + u32::from(volume_register(ix.isa));
      let mut decoder = Decoder::with_ip(64, code, func.start as u64, DecoderOptions::NONE);
      for _ in 0..HEAD {
         if !decoder.can_decode() {
            break;
         }
         let insn = decoder.decode();
         // A thunk's size runs past its `ret` into padding cut off mid-instruction.
         if insn.mnemonic() == Mnemonic::Ret {
            break;
         }
         if insn.is_invalid() {
            return Volume::Clobbered;
         }
         let names =
            |op: u32| insn.op_kind(op) == OpKind::Register && insn.op_register(op) == register;
         if !(0..insn.op_count()).any(names) {
            continue;
         }
         let moves = matches!(
            insn.mnemonic(),
            Mnemonic::Movaps | Mnemonic::Movups | Mnemonic::Movss
         );
         return if moves && !names(0) {
            Volume::Saved
         } else {
            Volume::Clobbered
         };
      }
      Volume::Untouched
   }
}

mod arm64 {
   use phoenix_hook::arm64::Insn;

   use super::{
      HEAD,
      Native,
      Volume,
   };
   use crate::index::Func;

   /// `s0`'s fate in `func`'s opening, outlined stubs read in place.
   pub(super) fn volume(func: &Func<'_>) -> Volume {
      for step in func.flat_steps().into_iter().take(HEAD) {
         let Native::Arm64(Insn::Other(word)) = step.native else {
            continue;
         };
         if let Some(fate) = fate(word) {
            return fate;
         }
      }
      Volume::Untouched
   }

   /// What `word` does with `v0`, when it is a SIMD and floating-point
   /// instruction naming register 0 in any field.
   fn fate(word: u32) -> Option<Volume> {
      let field = |at: u32| (word >> at) & 0x1F;
      let load_store = word & 0x0A00_0000 == 0x0800_0000 && word & 0x0400_0000 != 0;
      let data = word & 0x0E00_0000 == 0x0E00_0000;
      if !load_store && !data {
         return None;
      }
      let named = if load_store {
         field(0) == 0 || (word & 0x3800_0000 == 0x2800_0000 && field(10) == 0)
      } else {
         field(0) == 0 || field(5) == 0 || field(16) == 0 || field(10) == 0
      };
      if !named {
         return None;
      }
      let saved = (word & 0xFFFF_FC00 == 0x1E20_4000 && field(5) == 0 && field(0) != 0)
         || (word & 0xBFE0_FC00 == 0x0EA0_1C00 && field(5) == 0 && field(16) == 0 && field(0) != 0)
         || word & 0xFFC0_0000 == 0xBD00_0000
         || word & 0xFFE0_0C00 == 0xBC00_0000
         || (word & 0xFC40_0000 == 0x2C00_0000 && (word >> 23) & 3 != 0);
      Some(if saved {
         Volume::Saved
      } else {
         Volume::Clobbered
      })
   }
}

/// The 1-in-1000 secret ringtone roll (`rng % 1000 == 499`) and its 50/50
/// `call_ringing_beat` vs. `call_ringing_snow_halation` coin flip in
/// `sounds.rs`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct SecretRingtone {
   /// Skips the `rng % 1000 != 499` exit so normal calls always play a secret
   /// ringtone (Halloween and Winter event ringtones branch earlier and stay).
   pub always:    CodePatch,
   /// Forces bit 32 of the roll to 1 so the coin flip picks Snow Halation (and
   /// its 26-byte slice length).
   pub only_snow: Option<CodePatch>,
}

const RINGTONE_ROLL: u64 = 499;
const ARM64_NOP: u32 = 0xD503_201F;

pub fn secret_ringtone(ix: &Index<'_>) -> Found<SecretRingtone> {
   use phoenix_hook::arm64::Insn;

   let mut candidates = Vec::new();
   for hit in ix.literal(b"call_ringing_snow_halation").iter() {
      let func = if ix.outlined(hit.start, 12).is_some() {
         let Ok(caller) = hit.callers().one("secret ringtone's caller") else {
            continue;
         };
         caller
      } else {
         *hit
      };
      if !candidates.iter().any(|seen: &Func<'_>| seen.start == func.start) {
         candidates.push(func);
      }
   }
   let mut found = Vec::new();
   for ring in candidates {
      let steps = ring.steps();
      let mut rolls = Vec::new();
      for (at, pair) in steps.windows(2).enumerate() {
         if matches!(pair[0].op, Op::Cmp { value: RINGTONE_ROLL, .. })
            && matches!(pair[1].op, Op::Branch(_))
         {
            rolls.push(at + 1);
         }
      }
      if let [branch_idx] = rolls[..] {
         found.push((steps, branch_idx));
      }
   }
   let (steps, branch_idx) = match found.len() {
      1 => found.swap_remove(0),
      0 => return Err("no secret ringtone roll found".into()),
      n => return Err(format!("secret ringtone roll matched {n} times")),
   };
   let branch = steps[branch_idx];
   let always = match ix.isa {
      #[cfg(desktop_locators)]
      Isa::X86_64 { .. } => {
         // `edx` is `rng % 1000` (0..999), so `cmp edx, 499` clears OF and `jo`
         // never jumps.
         match ix.image.read(branch.at, 2) {
            Some(&[0x75, _]) => CodePatch::at(ix, branch.at, &[0x70])?,
            Some(&[0x0F, 0x85]) => CodePatch::at(ix, branch.at + 1, &[0x80])?,
            _ => return Err(format!("ringtone roll branch at {:#x} is no jne", branch.at)),
         }
      },
      Isa::Aarch64 => {
         match branch.native {
            Native::Arm64(Insn::BCond { cond: 1, .. }) => {
               CodePatch::at(ix, branch.at, &ARM64_NOP.to_le_bytes())?
            },
            _ => return Err(format!("ringtone roll branch at {:#x} is no b.ne", branch.at)),
         }
      },
      Isa::Thumb2 => return Err("Desktop Phoenix has no Thumb-2 build".into()),
   };
   let tail = &steps[branch_idx + 1..steps.len().min(branch_idx + 14)];
   let only_snow = match ix.isa {
      #[cfg(desktop_locators)]
      Isa::X86_64 { .. } => x86_snow_patch(ix, tail),
      Isa::Aarch64 | Isa::Thumb2 => None,
   };
   Ok(SecretRingtone { always, only_snow })
}

/// Forces the x86-64 coin flip between the two secret ringtones to Snow
/// Halation.
///
/// The coin flip masks the roll with `1 << 32` via `REX.W AND r64, r64`, then
/// shifts right by 32 for the length and tests it for `cmove`. Rewriting
/// `0x21` (`AND`) to `0x89` (`MOV`) sets the register to `1 << 32`, giving
/// length 26 and keeping `call_ringing_snow_halation`.
#[cfg(desktop_locators)]
fn x86_snow_patch(ix: &Index<'_>, tail: &[crate::index::Step]) -> Option<CodePatch> {
   let mut masks = Vec::new();
   for step in tail {
      if step.len == 3
         && let Some(&[rex, 0x21, modrm]) = ix.image.read(step.at, 3)
         && rex & 0xF8 == 0x48
         && modrm >= 0xC0
      {
         masks.push(step.at + 1);
      }
   }
   let [opcode_at] = masks[..] else {
      return None;
   };
   CodePatch::at(ix, opcode_at, &[0x89]).ok()
}

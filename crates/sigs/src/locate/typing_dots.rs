//! The check that animates the typing indicator's dots, which
//! `no-animation-typing-dots` answers no to.
//!
//! `leyline::typing_dots_native::TypingDots` pulses its three dots between
//! full and 0.32 opacity only when the dots ask to animate and the check that
//! precedes the pulse agrees. The check's answer reaches the gate in `al`, is
//! masked with the dots' own `animate` flag (`and al, [rdi]`) and compared
//! with 1 (`cmp al, 1`, `jne still`): `al == 1` after the mask pulses, anything
//! else draws the dots still at full opacity. Hooking the one call that feeds
//! that `al` leaves every other caller of the check as it is.
//!
//! Two encodings reach the gate, and they need opposite answers for still
//! dots, so the locator reads which one this build uses and reports it:
//!
//! - Direct: the `call` sits right before the gate and its own `al` is the
//!   check's answer. Still dots need `al != 1`, so the detour answers `0`.
//! - Inverted: the call returns an `int` in `eax` (and a `float` in `xmm0`),
//!   both stored to the stack, then `test eax, eax`, `sete al` sets `al = (eax
//!   == 0)` right before the gate. Still dots then need `eax != 0`, so the
//!   detour answers `1`. Both 2.0.101686 and 2.0.101991 for Windows use this
//!   form, with the call at `gate - 0x19`.
//!
//! Found by a byte pattern from Windows builds. The gate must match once and be
//! reached by one of the two encodings above, so a build that moved or reshaped
//! it reports the miss instead of hooking something else. Linux builds use the
//! inverted form with the call through a slot, matched whole by one pattern
//! that is the same on 2.0.101652, 2.0.102043 and 2.0.102113.

use phoenix_hook::{
   image::Format,
   pattern::Pattern,
};

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// Why a macOS build reports no call: no pattern was taken from its code.
pub const NOT_ON_MAC: &str = "Windows and Linux only";
/// Why an arm64 build reports none.
pub const X86_ONLY: &str = "arm64 not supported yet";

/// `and al, [rdi]`, the still opacity's load, `cmp al, 1`, `jne still` and
/// the pulse opacity's load.
const GATE: Pattern = Pattern::new("22 07 F3 0F 10 35 ?? ?? ?? ?? 3C 01 75 25 F3 0F 10 7F 04");
/// The inverted form on Linux, from the call to the `jne still`: `call
/// [slot]`, `mov [rsp+0x10], eax`, `movss [rsp+0x14], xmm0`, `test eax, eax`,
/// `sete al`, `and al, [r15]`, the still opacity's load, `cmp al, 1`, `jne`.
const CALL_TO_GATE_LINUX: Pattern = Pattern::new(
   "FF 15 ?? ?? ?? ?? 89 44 24 10 F3 0F 11 44 24 14 85 C0 0F 94 C0 41 22 07 F3 0F 10 0D ?? ?? ?? \
    ?? 3C 01 75 37",
);
/// `call rel32`.
const CALL: u8 = 0xE8;
const CALL_LEN: usize = 5;
/// `test eax, eax`, `sete al`: the inverted form's answer, `al = (eax == 0)`.
const SETE: [u8; 5] = [0x85, 0xC0, 0x0F, 0x94, 0xC0];
/// `mov [rbp + disp32], eax` opcode and `ModRM`; a 4-byte displacement follows.
const STORE_EAX: [u8; 2] = [0x89, 0x85];
const STORE_EAX_LEN: usize = 2 + 4;
/// `movss [rbp + disp32], xmm0` opcode and `ModRM`; a 4-byte displacement
/// follows.
const STORE_XMM0: [u8; 4] = [0xF3, 0x0F, 0x11, 0x85];
const STORE_XMM0_LEN: usize = 4 + 4;
/// `nop`, between the call and the store on the builds seen.
const NOP: u8 = 0x90;
/// How many `nop`s the walk back to the call steps over.
const MAX_NOPS: usize = 8;

/// The animate check's call site and the answer that keeps the dots still.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TypingDots {
   /// The call whose answer the detour replaces, `call rel32` or through a
   /// slot.
   pub call:  usize,
   /// What the detour returns so the dots stay still on this build: `0` when
   /// the gate reads the call's `al` directly, `1` when a `test eax, eax`,
   /// `sete al` inverts it first so still dots need a non-zero `eax`.
   pub still: u32,
}

/// The call whose answer lets the dots pulse, and the still answer for it.
pub fn typing_dots(ix: &Index<'_>) -> Found<TypingDots> {
   if ix.image.format == Format::MachO {
      return Err(NOT_ON_MAC.to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return Err(X86_ONLY.to_owned());
   }
   if ix.image.format == Format::Elf {
      let call = crate::only(ix.image.scan(CALL_TO_GATE_LINUX), "typing dots animate gate")?;
      return Ok(TypingDots { call, still: 1 });
   }
   let gate = crate::only(ix.image.scan(GATE), "typing dots animate gate")?;

   // Direct form: the call's own `al` feeds the gate, so it ends at the gate.
   let before = gate
      .checked_sub(CALL_LEN)
      .ok_or_else(|| "typing dots: gate at the image's start".to_owned())?;
   if reads(ix, before, CALL_LEN)?.first() == Some(&CALL) {
      let target = call_target(ix, before)?;
      if !ix.image.is_code(target) {
         return Err(format!(
            "typing dots: the call at {before:#x} goes to {target:#x}, not code"
         ));
      }
      return Ok(TypingDots {
         call:  before,
         still: 0,
      });
   }

   // Inverted form: `mov [rbp], eax`, `movss [rbp], xmm0`, `test eax, eax`,
   // `sete al` reach the gate, so walk that shape back to the call.
   let sete = gate
      .checked_sub(SETE.len())
      .ok_or_else(|| "typing dots: gate too near the image's start".to_owned())?;
   if reads(ix, sete, SETE.len())? != SETE {
      return Err(format!(
         "typing dots: neither a call nor test eax, eax; sete al precedes the gate at {gate:#x}"
      ));
   }
   let xmm0 = sete
      .checked_sub(STORE_XMM0_LEN)
      .ok_or_else(|| "typing dots: sete too near the image's start".to_owned())?;
   if reads(ix, xmm0, STORE_XMM0.len())? != STORE_XMM0 {
      return Err(format!(
         "typing dots: no movss [rbp], xmm0 store before the sete at {sete:#x}"
      ));
   }
   let eax = xmm0
      .checked_sub(STORE_EAX_LEN)
      .ok_or_else(|| "typing dots: store too near the image's start".to_owned())?;
   if reads(ix, eax, STORE_EAX.len())? != STORE_EAX {
      return Err(format!(
         "typing dots: no mov [rbp], eax store before the movss at {xmm0:#x}"
      ));
   }
   // Step back over the nops between the stores and the call.
   let mut end = eax;
   let mut nops = 0;
   while nops < MAX_NOPS
      && end
         .checked_sub(1)
         .and_then(|back| reads(ix, back, 1).ok())
         .is_some_and(|byte| byte == [NOP])
   {
      end -= 1;
      nops += 1;
   }
   let call = end
      .checked_sub(CALL_LEN)
      .ok_or_else(|| "typing dots: call too near the image's start".to_owned())?;
   if reads(ix, call, 1)?.first() != Some(&CALL) {
      return Err(format!(
         "typing dots: no call into the store sequence before the gate at {gate:#x}"
      ));
   }
   let target = call_target(ix, call)?;
   if !ix.image.is_code(target) {
      return Err(format!(
         "typing dots: the call at {call:#x} goes to {target:#x}, not code"
      ));
   }
   Ok(TypingDots { call, still: 1 })
}

/// The `CALL_LEN` bytes at `at`, or a miss naming the unmapped address.
fn reads(ix: &Index<'_>, at: usize, len: usize) -> Found<Vec<u8>> {
   ix.image
      .read(at, len)
      .map(<[u8]>::to_vec)
      .ok_or_else(|| format!("typing dots: {at:#x} is unmapped"))
}

/// Where the `call rel32` at `site` goes.
fn call_target(ix: &Index<'_>, site: usize) -> Found<usize> {
   let call = ix
      .image
      .read(site, CALL_LEN)
      .ok_or_else(|| format!("typing dots: {site:#x} is unmapped"))?;
   let rel = i32::from_le_bytes(
      call[1..]
         .try_into()
         .map_err(|_| "typing dots: short call".to_owned())?,
   );
   gate_add(site + CALL_LEN, rel)
}

/// `base + rel` with signed, checked arithmetic.
fn gate_add(base: usize, rel: i32) -> Found<usize> {
   base
      .checked_add_signed(isize::try_from(rel).map_err(|err| err.to_string())?)
      .ok_or_else(|| "typing dots: call target out of range".to_owned())
}

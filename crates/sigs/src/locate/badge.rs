//! The taskbar badge apply, which keeps the unread count even with "Enable
//! Unread Message Badge" off.
//!
//! `discord-desktop-platform`'s badge apply builds the badge state from the
//! unread count and then folds the setting in as
//!
//! ```text
//! state = None;
//! if setting { state = badge; }
//! if badge != Dot { state = badge; }
//! ```
//!
//! so the setting only drops the unread dot, and a count still lands on the
//! app icon. The second test overrides the first for every state but the dot:
//! x86-64 has `cmp state, 1; cmovne state, badge` after the `cmovne` the
//! setting chose. Turning that `cmovne` into one that never moves restores the
//! setting for counts too, both when the apply draws the badge and when it
//! clears it.
//!
//! The apply is the function that logs `app badge` for the trace target.

use iced_x86::{
   Decoder,
   DecoderOptions,
   Mnemonic,
   OpKind,
};

use crate::{
   Found,
   index::{
      Index,
      Native,
      Step,
   },
   locate::CodePatch,
};

/// The condition byte of the `cmovne` that re-applies the count after the
/// setting dropped it.
pub fn unread_badge(ix: &Index<'_>) -> Found<CodePatch> {
   let apply = ix
      .literal(b"app badge\0")
      .one("the badge apply that logs app badge")?;
   let mut found = Vec::new();
   for window in apply.steps().windows(3) {
      if let Some(at) = override_cmov(ix, window) {
         found.push(at);
      }
   }
   let at = crate::one("the badge apply's count override", &found)?;
   // The override becomes a `cmovo`, which after `cmp state, 1` needs the most
   // negative state and no badge state is that, so the state stays as the
   // setting's own `cmovne` left it. An x86 [`CodePatch`] is one byte, and the
   // condition is one.
   CodePatch::at(ix, at + 2, &[0x40])
}

/// Where `window` holds `cmovne A, B; cmp B, 1; cmovne A, B`, the second
/// `cmovne` that overrides the state the setting chose.
fn override_cmov(ix: &Index<'_>, window: &[Step]) -> Option<usize> {
   let [first, compare, second] = window else {
      return None;
   };
   // The patch is the condition byte, the third of the second `cmovne`'s four
   // (a prefix, `0F 45`, ModRM). In an encoding of another length it sits
   // elsewhere, so that is refused like a window that is not the pair.
   if !matches!(first.native, Native::X86(Mnemonic::Cmovne))
      || !matches!(second.native, Native::X86(Mnemonic::Cmovne))
      || second.len != 4
   {
      return None;
   }
   let decode = |step: &Step| {
      let code = ix.image.read(step.at, usize::from(step.len))?;
      Some(Decoder::new(64, code, DecoderOptions::NONE).decode())
   };
   let (first, compare, second) = (decode(first)?, decode(compare)?, decode(second)?);
   (first.op0_kind() == OpKind::Register
      && first.op1_kind() == OpKind::Register
      && second.op0_register() == first.op0_register()
      && second.op1_register() == first.op1_register()
      && compare.mnemonic() == Mnemonic::Cmp
      && compare.op0_kind() == OpKind::Register
      && compare.op0_register() == second.op1_register()
      && compare.op1_kind() == OpKind::Immediate8to32
      && compare.immediate(1) == 1)
      .then_some(window[2].at)
}

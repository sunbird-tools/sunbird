//! The native three-dot indicator asks Mana's looping motion for a pulse.
//! Locate just that call, leaving the other users of looping motion alone.

use iced_x86::{
   Mnemonic,
   OpKind,
   Register,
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

/// The Win64 call taking an element id, motion, window and app, and
/// returning an optional phase in EAX and XMM0.
pub fn pulse(ix: &Index<'_>) -> Found<usize> {
   if !matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return Err("typing dots require Windows x86-64".to_owned());
   }
   let render = ix
      .source("typing_dots_native.rs")
      .filter(|func| {
         func
            .loads()
            .iter()
            .any(|&at| ix.image.read(at, 5) == Some(b"pulse"))
      })
      .one("native typing dots pulse render")?;
   let pulses = ix.source("motion/looping.rs");
   let steps = render.steps();
   let mut found = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let Op::Call(target) = step.op else { continue };
      if !super::rows::hookable(ix, step)
         || !pulses.iter().any(|func| func.start == target)
         || !phase_result(ix, &steps[at + 1..])
      {
         continue;
      }
      super::passes_on_limit(ix, &ix.func(target)?, 4)?;
      found.push(step.at);
   }
   crate::only(found, "typing dots looping motion call")
}

/// The renderer saves both halves to consecutive fields and tests the
/// discriminant before choosing the still pose. Reject a changed return ABI.
fn phase_result(ix: &Index<'_>, after: &[Step]) -> bool {
   let after = if after
      .first()
      .is_some_and(|s| ix.image.read(s.at, 1) == Some(&[0x90]))
   {
      &after[1..]
   } else {
      after
   };
   let [tag, phase, test, ..] = after else {
      return false;
   };
   let Op::Store {
      value: Value::Reg(0),
      base: 5,
      offset,
      size: 4,
   } = tag.op
   else {
      return false;
   };
   let Some(store) = super::rows::decode(ix, phase) else {
      return false;
   };
   store.mnemonic() == Mnemonic::Movss
      && store.op0_kind() == OpKind::Memory
      && store.memory_base() == Register::RBP
      && store.memory_index() == Register::None
      && isize::try_from(store.memory_displacement64().cast_signed()).ok() == offset.checked_add(4)
      && store.op1_register() == Register::XMM0
      && matches!(test.op, Op::Test {
         lhs:  0,
         rhs:  Value::Reg(0),
         size: 4,
      })
}

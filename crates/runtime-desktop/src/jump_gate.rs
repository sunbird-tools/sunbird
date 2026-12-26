//! Jump straight to a blocked or ignored person's message for the
//! `no-unblock-to-jump` tweak ([`phoenix_sigs::locate::jump_gate`]).
//!
//! While a plugin holds the tweak, the function that decides whether a jump
//! needs a prompt is patched to take nobody as blocked or ignored. Nothing else
//! reads its answer, so their messages stay hidden in chat as before.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
};

use phoenix_sigs::locate::{
   CodePatch,
   apply_all,
   jump_gate,
};

static PATCHES: OnceLock<Vec<CodePatch>> = OnceLock::new();
/// Whether the patches are in.
static ON: Mutex<bool> = Mutex::new(false);

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("jump_gate::prompts", || jump_gate::prompts(ix)) {
      Ok(patches) => {
         let _ = PATCHES.set(patches);
      },
      Err(err) => log::warn!("jump gate: {err}, blocked and ignored people keep the prompt"),
   }
}

pub fn ready() -> bool {
   PATCHES.get().is_some()
}

/// Lets jumps skip the unblock and unignore prompts while `on`.
pub fn enable(on: bool) {
   let Some(patches) = PATCHES.get() else {
      return;
   };
   let mut held = ON.lock().unwrap_or_else(PoisonError::into_inner);
   if *held == on {
      return;
   }
   let Some(state) = phoenix_runtime::state() else {
      return;
   };
   // SAFETY: each patch is the opcode of one x86 branch within an aligned word,
   // so a thread reaching it runs the old or the new branch whole, and the two
   // are independent.
   match unsafe { apply_all(&state.image, patches, on) } {
      Ok(()) => *held = on,
      Err(err) => log::error!("jump gate: {err}"),
   }
}

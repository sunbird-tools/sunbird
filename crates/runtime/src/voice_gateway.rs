//! Voice Gateway WebSocket send hooks (`phoenix.voiceGateway.onSend`).

use std::sync::{
   LazyLock, Mutex, PoisonError,
   atomic::{AtomicU64, AtomicUsize, Ordering},
};

use crate::{
   STATE,
   gateway::{SendAction, run_js},
};

/// Voice Gateway OP 0 (Identify) and OP 7 (Resume) carry session tokens.
pub const BLOCKED_SEND_OPS: [u32; 2] = [0, 7];

struct VoiceHook {
   id:     u64,
   plugin: String,
   op:     u32,
}

static HOOKS: LazyLock<Mutex<Vec<VoiceHook>>> = LazyLock::new(Mutex::default);
static HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);
static NEXT_HOOK_ID: AtomicU64 = AtomicU64::new(1);

#[must_use]
pub fn register_hook(plugin: &str, op: u32) -> u64 {
   let id = NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed);
   let mut list = HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   list.push(VoiceHook {
      id,
      plugin: plugin.to_owned(),
      op,
   });
   HOOK_COUNT.store(list.len(), Ordering::Release);
   id
}

pub fn unregister_hook(id: u64) {
   let mut list = HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   list.retain(|hook| hook.id != id);
   HOOK_COUNT.store(list.len(), Ordering::Release);
}

pub fn forget_hooks(plugin: &str) {
   let mut list = HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   list.retain(|hook| hook.plugin != plugin);
   HOOK_COUNT.store(list.len(), Ordering::Release);
}

#[must_use]
pub(crate) fn matching_hooks(op: u32) -> Vec<u64> {
   if HOOK_COUNT.load(Ordering::Acquire) == 0 || BLOCKED_SEND_OPS.contains(&op) {
      return Vec::new();
   }
   HOOKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .filter(|hook| hook.op == op)
      .map(|hook| hook.id)
      .collect()
}

#[derive(serde::Deserialize)]
struct FrameOp {
   op: u32,
}

#[must_use]
pub fn observe_send(frame_json: &str) -> SendAction {
   if HOOK_COUNT.load(Ordering::Acquire) == 0 {
      return SendAction::Pass;
   }
   let Ok(FrameOp { op }) = serde_json::from_str::<FrameOp>(frame_json) else {
      return SendAction::Pass;
   };
   let matched = matching_hooks(op);
   if matched.is_empty() {
      return SendAction::Pass;
   }
   let Some(state) = STATE.get() else {
      return SendAction::Pass;
   };
   run_js(state, |engine| {
      Ok(engine.intercept_voice_gateway(&matched, op, frame_json))
   })
   .unwrap_or(SendAction::Pass)
}

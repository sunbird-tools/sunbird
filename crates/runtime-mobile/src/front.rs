//! The account in front.
//!
//! A phone shows one account at a time, but keeps the one before connected
//! for a while and goes on sending requests with every saved account's
//! token, so neither the latest request nor the store's last write tells
//! which one is shown. Three things do: the Identify the client sends as it
//! brings an account's session up, the account sheet, which checks the
//! account in front in its list, and a press on another account there.

use std::sync::atomic::{
   AtomicU64,
   Ordering,
};

use phoenix_runtime::account::{
   self,
   FrontAccount,
};

/// The user id of the account in front, 0 before anything named one.
static FRONT: AtomicU64 = AtomicU64::new(0);

/// Notes that `user` is the account in front, and has plugins told when that
/// is another one than before.
pub fn is(user: u64) {
   if user != 0 && FRONT.swap(user, Ordering::Relaxed) != user {
      account::nudge_now();
   }
}

/// The account in front. Until something names it, that is the store's
/// signed-in user, which is where plugins start from, so the account named
/// later counts as a switch when it is another one.
pub fn account() -> FrontAccount {
   let named = match FRONT.load(Ordering::Relaxed) {
      0 => {
         phoenix_runtime::state()
            .and_then(|state| phoenix_runtime::store::current_user(&state.files_dir()))
      },
      user => Some(user),
   };
   named.map_or(FrontAccount::Untracked, FrontAccount::User)
}

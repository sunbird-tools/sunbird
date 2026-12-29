//! The live message each chat row renders, as JSON from Discord's own
//! serializer ([`crate::message::json`]), for the decorations and plugins that
//! need a message before Phoenix writes it to its store a few seconds later.
//! Both `MessageRow::render` detours (x86 and arm64) report here.

use std::sync::{
   Arc,
   LazyLock,
   PoisonError,
   RwLock,
};

use crate::cache::BoundedCache;

/// Messages kept, about a few screens of chat.
const MAX_MESSAGES: usize = 512;

/// The `Message` a row's JSON was serialized from, by address and
/// [`crate::message::held`], and the JSON, `None` where Discord's serializer
/// gave nothing usable.
type Seen = ((usize, u64), Option<Arc<str>>);

/// Message id to what its row last rendered.
static LIVE: LazyLock<RwLock<BoundedCache<Seen>>> =
   LazyLock::new(|| RwLock::new(BoundedCache::new(MAX_MESSAGES)));

// TapTap needs the author even when no plugin decorates messages.
fn needs_message() -> bool {
   #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
   if crate::role_colors::reads_rows() {
      return true;
   }
   crate::context_menu::active(phoenix_runtime::MenuTarget::MessageToolbar) != 0
      || crate::double_click::active()
      || crate::accessories::active()
      || crate::members::HEADERS.active()
      || phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::MessageReactions)
}

/// Notes the message a row is about to render, serialized again only once it
/// changed. An edit replaces a `Message` some row shares, for a new address,
/// and changes one in place that no row does. Wasm plugins that draw beside a
/// message are asked again when it did, since what they draw goes by what it
/// holds.
///
/// # Safety
///
/// `message` points to the live `Message` the row renders, for the call.
pub unsafe fn rendering(message: *const u8, id: u64) {
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   // SAFETY: the caller's guarantee.
   if let Some(channel) = unsafe { crate::context_menu::channel_of(message) } {
      crate::double_click::pane::note_channel(id, channel);
   }
   if !needs_message() {
      return;
   }
   // SAFETY: the caller's guarantee.
   let at = (message.addr(), unsafe { crate::message::held(message) });
   if LIVE
      .read()
      .is_ok_and(|live| live.get(id).is_some_and(|(seen, _)| *seen == at))
   {
      return;
   }
   // SAFETY: the caller's guarantee.
   let json: Option<Arc<str>> = unsafe { crate::message::json(message, id) }.map(Into::into);
   let before = note(id, at, json.clone());
   crate::headers::rendered(id, json.as_deref());
   if before.is_some_and(|(_, before)| before != json) {
      crate::accessories::message_changed(id);
   }
}

/// Keeps the `json` that message `id`'s row shows, serialized from `at`, in
/// place of what a menu opened on it before held, and gives what was kept.
pub fn note(id: u64, at: (usize, u64), json: Option<Arc<str>>) -> Option<Seen> {
   let known = json.is_some();
   let before = LIVE
      .write()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(id, (at, json));
   if known {
      crate::context_menu::forget_message(id);
   }
   before
}

/// The channel of message `id`, whose row renders or did.
#[cfg(x86_desktop)]
pub fn channel(id: u64) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Placed {
      channel_id: String,
   }
   serde_json::from_str::<Placed>(&json(id)?)
      .ok()?
      .channel_id
      .parse()
      .ok()
}

/// The JSON of message `id` as its row last rendered it.
pub fn json(id: u64) -> Option<Arc<str>> {
   LIVE.read().ok()?.get(id)?.1.clone()
}

#[cfg(test)]
mod tests {
   #[test]
   fn double_taps_alone_need_the_message() {
      assert!(!super::needs_message());
      crate::double_click::set_wasm_active(true);
      let needed = super::needs_message();
      crate::double_click::set_wasm_active(false);
      assert!(needed);
   }
}

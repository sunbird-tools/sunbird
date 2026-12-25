//! Place the two existing full-profile dates on one line. Discord owns the
//! strings, icons, tooltips and the decision to show each section.
use std::{
   collections::BTreeSet,
   hash::{
      DefaultHasher,
      Hash,
      Hasher,
   },
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_runtime::js::granted;
use rquickjs::{
   Ctx,
   Function,
   Object,
};

use super::{
   layout::base_style,
   path::Stack,
};
use crate::gpui;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static OWNERS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

fn configure(owner: &str, enable: bool) {
   let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
   if enable {
      owners.insert(owner.to_owned());
   } else {
      owners.remove(owner);
   }
   let active = !owners.is_empty();
   if ACTIVE.swap(active, Ordering::AcqRel) == active {
      return;
   }
   drop(owners);
   crate::mana_theme::request_apply();
   #[cfg(x86_desktop)]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Profiles]);
}

pub fn unload(owner: &str) {
   configure(owner, false);
}

pub fn install_api<'js>(ctx: &Ctx<'js>, ui: &Object<'js>, plugin: &str) -> rquickjs::Result<()> {
   if !cfg!(all(windows, x86_desktop))
      || !super::supported()
      || crate::discord_version::installed().as_deref() != Some("2.0.101989")
   {
      return Ok(());
   }
   let owner = plugin.to_owned();
   ui.set(
      "setProfileCardLayout",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, options: Object<'js>| {
         let enable = options
            .get::<_, Option<bool>>("inlineDates")?
            .unwrap_or(false);
         if granted(&ctx, &owner).is_none() {
            return Ok(false);
         }
         configure(&owner, enable);
         Ok::<_, rquickjs::Error>(true)
      })?,
   )
}

// The accessibility names fp-member-since and fp-friends-since are not
// GPUI names. These fingerprints identify the three static NamedInteger
// ("el", key) controls on Windows 2.0.101989. A different layout or a
// different hash implementation leaves the dates stacked.
const BODY: u64 = 0x0324_D4BA_4A1B_89D9;
const MEMBER: u64 = 0xED44_6ECB_686C_85ED;
const FRIENDS: u64 = 0x22B0_37FF_769B_2CC0;

fn key(stack: Stack<'_>, index: usize) -> Option<u64> {
   if stack.name(index)? != b"el" {
      return None;
   }
   let mut h = DefaultHasher::new();
   stack.named_integer(index)?.hash(&mut h);
   Some(h.finish())
}

thread_local! {
   static MEMBER_SEEN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

pub(super) struct Scope(Option<bool>);
impl Drop for Scope {
   fn drop(&mut self) {
      MEMBER_SEEN.set(self.0);
   }
}

fn alongside(previous: Option<bool>, current: u64, count: usize) -> bool {
   previous == Some(true) && current == FRIENDS && count == 2
}

/// # Safety
/// The layout hook owns this live Div and its Interactivity before child
/// layout.
pub(super) unsafe fn enter(
   div: *mut u8,
   interaction: *mut u8,
   name: &[u8],
   stack: Stack<'_>,
) -> Option<Scope> {
   if name != b"el" {
      return None;
   }
   let i = stack.len().checked_sub(1)?;
   let current = key(stack, i)?;
   if current == BODY && stack.names(0).any(|n| n == b"profile-modal") {
      return Some(Scope(MEMBER_SEEN.replace(Some(false))));
   }
   let previous = MEMBER_SEEN.get();
   if previous.is_none() || key(stack, i.checked_sub(1)?) != Some(BODY) {
      return None;
   }
   // SAFETY: the caller lends the live Div, no child is changed here.
   let count = unsafe { crate::views::children(div) }.map_or(0, <[gpui::RawAnyElement]>::len);
   MEMBER_SEEN.set(Some(current == MEMBER && count == 2));
   if alongside(previous, current, count)
      // SAFETY: the Interactivity belongs to this live Div.
      && let Some(style) = unsafe { base_style(interaction) }
   {
      // The first section is 42px tall with a 24px gap. Both columns
      // scale with the profile's width and the client's zoom.
      style.length(style.at.margin[0], gpui::zoomed(-66.0));
      style.length(style.at.margin[3], gpui::fraction(0.52));
      style.length(style.at.size[0], gpui::fraction(0.48));
   }
   None
}

#[cfg(test)]
mod tests {
   use super::*;
   #[test]
   fn needs_both_intact_sections() {
      assert!(alongside(Some(true), FRIENDS, 2));
      assert!(!alongside(None, FRIENDS, 2));
      assert!(!alongside(Some(false), FRIENDS, 2));
      assert!(!alongside(Some(true), MEMBER, 2));
      assert!(!alongside(Some(true), FRIENDS, 3));
   }
   #[test]
   fn scoped_to_one_profile() {
      MEMBER_SEEN.set(None);
      {
         let _scope = Scope(MEMBER_SEEN.replace(Some(true)));
         {
            let _inner = Scope(MEMBER_SEEN.replace(Some(false)));
         }
         assert_eq!(MEMBER_SEEN.get(), Some(true));
      }
      assert_eq!(MEMBER_SEEN.get(), None);
   }
}

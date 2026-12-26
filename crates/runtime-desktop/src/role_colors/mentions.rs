//! User mentions in messages. Discord draws a role's mention in its color and
//! a user's in none, so a user's mention style is handed over as a role's,
//! and Discord works the text and pill out itself, keeping to the user's own
//! role color setting.

use std::sync::OnceLock;

use phoenix_hook::image::Image;
use phoenix_runtime::RoleColorPlace;
use phoenix_sigs::locate::role_colors::{
   self,
   MentionPainter,
   MentionStyle,
};

/// The tags of a style's mention.
const ROLE: u32 = 0;
const PLAIN: u32 = 2;

type StyleAt = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;

/// Win64 passes every argument past the fourth, floats included, in a slot.
/// The locator checks that the painter takes no more than these eight.
type Paint =
   unsafe extern "C" fn(*mut u8, *const u8, usize, usize, usize, usize, usize, usize) -> *mut u8;

static HOOK: OnceLock<(MentionStyle, StyleAt)> = OnceLock::new();
static PAINTER: OnceLock<(MentionPainter, Paint)> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("role_colors::mention_style", || {
      role_colors::mention_style(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("role colors: {err}, mentions keep their color");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the target's ABI.
   let orig = unsafe {
      crate::hook::<StyleAt>(
         image,
         found.style_at,
         style_at_detour as *const () as usize,
         "role colors: mentions",
      )
   };
   if let Some(orig) = orig {
      let _ = HOOK.set((found, orig));
      log::info!("role colors: hooked mention styles @ {:#x}", found.style_at);
      install_painter(image, ix, found.style_at);
   }
}

/// Hooks the chat's painter where it does not ask `style_at`.
fn install_painter(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>, style_at: usize) {
   let painter = match crate::located::get("role_colors::mention_painter", || {
      role_colors::mention_painter(ix, style_at)
   }) {
      Ok(None) => return,
      Ok(Some(painter)) => painter,
      Err(err) => {
         log::warn!("role colors: {err}, mentions in chat keep their color");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the target's ABI.
   let orig = unsafe {
      crate::hook::<Paint>(
         image,
         painter.paint,
         paint_detour as *const () as usize,
         "role colors: chat mentions",
      )
   };
   if let Some(orig) = orig {
      let _ = PAINTER.set((painter, orig));
      log::info!(
         "role colors: hooked the chat painter @ {:#x}",
         painter.paint
      );
   }
}

pub fn ready() -> bool {
   HOOK.get().is_some()
}

/// Colors the styles of `markup` for the length of its paint.
unsafe extern "C" fn paint_detour(
   out: *mut u8,
   markup: *const u8,
   a2: usize,
   a3: usize,
   s0: usize,
   s1: usize,
   s2: usize,
   s3: usize,
) -> *mut u8 {
   let (painter, orig) = PAINTER.wait();
   // SAFETY: the caller's own arguments.
   let plain = unsafe { color_runs(painter, markup) };
   // SAFETY: the caller's own arguments.
   let element = unsafe { orig(out, markup, a2, a3, s0, s1, s2, s3) };
   for (tag, color, rgb) in plain {
      // SAFETY: the painter borrows the markup, so its runs stay where they
      // are until it returns, and only this thread paints it.
      unsafe {
         tag.cast::<u32>().write_unaligned(PLAIN);
         color.cast::<u32>().write_unaligned(rgb);
      }
   }
   element
}

/// Turns the runs of user mentions in `markup` into a role's, and returns the
/// tag, color and old color of each to put back.
///
/// # Safety
///
/// `markup` is the live markup the chat paints on this thread.
unsafe fn color_runs(painter: &MentionPainter, markup: *const u8) -> Vec<(*mut u8, *mut u8, u32)> {
   let mut plain = Vec::new();
   let message = crate::accessories::current_rendering_message_id();
   let Some((found, _)) = HOOK.get() else {
      return plain;
   };
   if message == 0 || !super::shows(RoleColorPlace::Mentions) {
      return plain;
   }
   // SAFETY: the runs are a live `Vec` of `stride`-sized records, each the
   // length of its text and its style, as the locators decoded them.
   unsafe {
      let [runs, count] = markup
         .offset(painter.runs)
         .cast::<[usize; 2]>()
         .read_unaligned();
      if runs == 0 || !runs.is_multiple_of(align_of::<usize>()) || count > 16_384 {
         return plain;
      }
      let runs = std::ptr::with_exposed_provenance_mut::<u8>(runs);
      let mut at = 0_usize;
      for run in (0..count).map(|i| runs.add(i * painter.stride)) {
         let start = at;
         at = at.saturating_add(run.cast::<usize>().read_unaligned());
         let tag = run.offset(painter.style + found.tag);
         if tag.cast::<u32>().read_unaligned() == PLAIN
            && let Some(user) = user_at(found, markup, start)
            && let Some(role) = super::Label::Mention(message, user).color()
         {
            let color = run.offset(painter.style + found.color);
            plain.push((tag, color, color.cast::<u32>().read_unaligned()));
            tag.cast::<u32>().write_unaligned(ROLE);
            color
               .cast::<u32>()
               .write_unaligned(super::mention(role, message));
         }
      }
   }
   plain
}

unsafe extern "C" fn style_at_detour(out: *mut u8, markup: *const u8, at: usize) -> *mut u8 {
   let (found, orig) = HOOK.wait();
   // SAFETY: the caller's own arguments.
   let style = unsafe { orig(out, markup, at) };
   if !super::shows(RoleColorPlace::Mentions) {
      return style;
   }
   // SAFETY: the original just filled `out`, and the locator decoded these
   // fields from Discord's own reads and writes of them.
   unsafe {
      if out.offset(found.tag).cast::<u32>().read_unaligned() == PLAIN
         && let Some(user) = user_at(found, markup, at)
         && let message = crate::accessories::current_rendering_message_id()
         && message != 0
         && let Some(color) = super::Label::Mention(message, user).color()
      {
         out.offset(found.tag).cast::<u32>().write_unaligned(ROLE);
         out.offset(found.color)
            .cast::<u32>()
            .write_unaligned(super::mention(color, message));
      }
   }
   style
}

/// The user whose mention covers byte `at` of `markup`.
///
/// # Safety
///
/// `markup` is the live markup the style was asked of.
unsafe fn user_at(found: &MentionStyle, markup: *const u8, at: usize) -> Option<u64> {
   // SAFETY: the links are a live `Vec` of `stride`-sized records, each a
   // range, a kind and what the kind carries.
   unsafe {
      let [links, count] = markup
         .offset(found.links)
         .cast::<[usize; 2]>()
         .read_unaligned();
      if links == 0 || count > 16_384 {
         return None;
      }
      let links = std::ptr::with_exposed_provenance::<u8>(links);
      (0..count)
         .map(|i| links.add(i * found.stride))
         .find(|link| {
            let [start, end] = link.cast::<[usize; 2]>().read_unaligned();
            (start..end).contains(&at)
         })
         .and_then(|link| {
            let [kind, id] = link.offset(found.kind).cast::<[u64; 2]>().read_unaligned();
            (kind == found.user).then_some(id)
         })
   }
}

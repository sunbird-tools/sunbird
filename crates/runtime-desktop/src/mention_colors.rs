//! Colors user mentions in message bodies with the colors message accessories
//! give them (`mentionColors`), through Discord's markup run style copy
//! ([`phoenix_sigs::locate::mention_color`]).
//!
//! Discord draws a mention of a colored role in that role's color and every
//! other mention in the theme's mention colors. After the style copy, a user
//! mention run whose link names a user a plugin colored becomes a colored role
//! run, so Discord draws its pill in that color, and still falls back to the
//! theme colors when the user turned role colors off.
//!
//! The message box draws its mentions apart from message markup
//! ([`mention_color::composer_mention`]). There, where no message accessory
//! draws, `addMentionColor` renders color user mentions instead, asked once
//! per channel and user on a worker thread and kept until a plugin changes. A
//! colored user mention pill gets the colors Discord gives a colored role's
//! pill, hovered too.
//!
//! Discord hovers every mention but a role's with a dot in a fixed blue, so
//! the layout's hover for a run recolored here is swapped for the shade of its
//! color that a role mention with a dot hovers in.

use std::{
   cell::Cell,
   collections::HashMap,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::mention_color::{
   self,
   ComposerMention,
   MentionHover,
   MentionStyle,
};

/// `fn(out: &mut Style, tree: &Tree, offset: usize) -> &mut Style`.
type StyleAtFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;

/// `fn(element, built, hover: &Hover) -> element`, applying a run's hover.
type ApplyHoverFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
/// `fn(out: &mut Option<Hsla>, cx, 1, 0xRRGGBB) -> out`.
type RoleColorFn = unsafe extern "C" fn(*mut u8, *const u8, u32, u32) -> *mut u8;
/// `fn(out: &mut Hsla, color: &Hsla, true) -> out`.
type ShadeFn = unsafe extern "C" fn(*mut u8, *const u8, bool) -> *mut u8;
/// `fn(out: &mut Colors, cx) -> out`, a message box mention pill's colors.
type PillColorsFn = unsafe extern "C" fn(*mut u8, *const u8) -> *mut u8;
/// `fn(out: &mut Colors, role: &Option<Hsla>, hovered, cx) -> out`.
type PillFn = unsafe extern "C" fn(*mut u8, *const u8, bool, *const u8) -> *mut u8;
/// `fn(out: &mut Option<Hsla>, 1, 0xRRGGBB, cx) -> out`.
type BoxRoleColorFn = unsafe extern "C" fn(*mut u8, u32, u32, *const u8) -> *mut u8;

static STYLE_AT: OnceLock<StyleAtFn> = OnceLock::new();
static FOUND: OnceLock<MentionStyle> = OnceLock::new();
static APPLY_HOVER: OnceLock<(ApplyHoverFn, MentionHover)> = OnceLock::new();
static COMPOSER: OnceLock<ComposerMention> = OnceLock::new();
/// The message box's own pill color calls, theme then hovered.
static PILL_COLORS: OnceLock<PillColorsFn> = OnceLock::new();
static HOVERED_PILL_COLORS: OnceLock<PillColorsFn> = OnceLock::new();

std::thread_local! {
   /// The style copy the layout on this thread last recolored, until the next
   /// copy into the same place, which the run's hover reads after it.
   static RECOLORED: Cell<usize> = const { Cell::new(0) };
}

/// Discord's `Hsla`, four `f32`s it reads aligned.
#[repr(C, align(16))]
struct Hsla([u8; 16]);

/// Discord's `Option<Hsla>`, a `u32` tag then the color, kept aligned as
/// Discord keeps it.
#[repr(C, align(16))]
struct RoleOption([u8; 20]);

/// Links one body is searched through, so a broken tree cannot stall a frame.
const MAX_LINKS: usize = 4096;
/// Channel and user pairs kept from `addMentionColor` before starting over.
const MAX_ASKED: usize = 4096;
/// Below every snowflake from 2015 on and above every user-space pointer, so
/// a word that is no user's id is never asked about.
const SNOWFLAKE_MIN: u64 = 1 << 52;

/// Colors by channel and user.
type Asked = HashMap<(u64, u64), Option<u32>>;

/// `addMentionColor` registrations.
static ASKERS: AtomicUsize = AtomicUsize::new(0);
/// What `addMentionColor` renders gave each channel and user, `None` while
/// asked or when none colors them.
static ASKED: LazyLock<Mutex<Asked>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Bumped whenever [`ASKED`] starts over, under its lock, so an answer to an
/// ask from before is dropped.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Asks waiting for the worker, past which a pair is left to ask when drawn
/// again.
const QUEUE_MOST: usize = 256;

/// An ask for a user's color in a channel, in the generation it was made.
type Ask = (u64, u64, u64);

static WORKER: OnceLock<Option<mpsc::SyncSender<Ask>>> = OnceLock::new();

/// Notes how many `addMentionColor` renders there are.
pub fn set_askers(count: usize) {
   ASKERS.store(count, Ordering::Release);
}

/// Forgets every color `addMentionColor` renders gave, so they are asked
/// again, and redraws.
pub fn forget_asked() {
   start_over(&mut ASKED.lock().unwrap_or_else(PoisonError::into_inner));
   crate::accessories::invalidate_discord_windows();
}

fn start_over(asked: &mut Asked) {
   GENERATION.fetch_add(1, Ordering::AcqRel);
   asked.clear();
}

/// Keeps the color an `addMentionColor` render gave `user` in `channel`, for
/// an ask made in `generation`, and redraws when it colors them.
pub fn answered(generation: u64, channel: u64, user: u64, color: Option<u32>) {
   let Some(color) = color.filter(|color| color & 0x00FF_FFFF != 0) else {
      return;
   };
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   if GENERATION.load(Ordering::Acquire) != generation {
      return;
   }
   let Some(kept) = asked.get_mut(&(channel, user)) else {
      return;
   };
   *kept = Some(color);
   drop(asked);
   crate::accessories::invalidate_discord_windows();
}

/// Whether an ask made in `generation` still counts.
pub fn current(generation: u64) -> bool {
   GENERATION.load(Ordering::Acquire) == generation
}

/// The color `addMentionColor` renders gave `user` in the message box's
/// channel, asking about it when not asked yet.
fn asked_color(user: u64) -> Option<u32> {
   if ASKERS.load(Ordering::Acquire) == 0 || !(SNOWFLAKE_MIN..1 << 63).contains(&user) {
      return None;
   }
   let channel = crate::composer::input::drawn_channel()?;
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(color) = asked.get(&(channel, user)) {
      return *color;
   }
   if asked.len() >= MAX_ASKED {
      start_over(&mut asked);
   }
   let generation = GENERATION.load(Ordering::Acquire);
   asked.insert((channel, user), None);
   // Without a worker or room in its queue the pair is asked again when drawn.
   let queued = worker().is_some_and(|tx| tx.try_send((generation, channel, user)).is_ok());
   if !queued {
      asked.remove(&(channel, user));
   }
   None
}

/// Asks `addMentionColor` renders off the UI thread, which must not wait on
/// the plugin engine. `None` when the thread could not start.
fn worker() -> Option<&'static mpsc::SyncSender<Ask>> {
   WORKER
      .get_or_init(|| {
         let (tx, rx) = mpsc::sync_channel::<Ask>(QUEUE_MOST);
         let spawned = std::thread::Builder::new()
            .name("sunbird-mention-colors".to_owned())
            .spawn(move || {
               while let Ok((generation, channel, user)) = rx.recv() {
                  // Asked again when drawn, if the colors started over since.
                  if !current(generation) {
                     continue;
                  }
                  if let Some(engine) = phoenix_runtime::engine() {
                     crate::js::ui::ask_mention_color(&engine, generation, channel, user);
                  }
               }
            });
         match spawned {
            Ok(_) => Some(tx),
            Err(err) => {
               log::warn!("mention colors: no worker for message box colors: {err}");
               None
            },
         }
      })
      .as_ref()
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("mention_color::mention_style", || {
      mention_color::mention_style(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("mention colors: {err}");
         return;
      },
   };
   let hover = match crate::located::get("mention_color::mention_hover", || {
      mention_color::mention_hover(ix, &found)
   }) {
      Ok(hover) => hover,
      Err(err) => {
         log::warn!("mention colors: {err}");
         return;
      },
   };
   // A recolored run without its hover would hover in Discord's blue, so both
   // calls are hooked or neither. Only the markup layout's calls are, since
   // other surfaces share the style copy.
   let calls = [
      (found.site, style_at_detour as *const () as usize),
      (hover.site, apply_hover_detour as *const () as usize),
   ];
   // SAFETY: runs before Discord's threads; each detour takes its call's
   // arguments.
   let Some([style_at, apply_hover]) =
      (unsafe { crate::hook_calls(image, calls, &[], "mention colors") })
   else {
      return;
   };
   // SAFETY: the calls' own targets, with the ABIs the locator matched at
   // them.
   let (style_at, apply_hover) = unsafe {
      (
         std::mem::transmute::<usize, StyleAtFn>(style_at),
         std::mem::transmute::<usize, ApplyHoverFn>(apply_hover),
      )
   };
   let _ = STYLE_AT.set(style_at);
   let _ = APPLY_HOVER.set((apply_hover, hover));
   let _ = FOUND.set(found);
   log::info!(
      "mention colors: hooked style copy @ {:#x}, hover @ {:#x}",
      found.site,
      hover.site
   );
   install_composer(image, ix, &hover);
}

fn install_composer(
   image: &Image<'static>,
   ix: &crate::located::LazyIndex<'_>,
   hover: &MentionHover,
) {
   let found = match crate::located::get("mention_color::composer_mention", || {
      mention_color::composer_mention(ix, hover)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("mention colors: {err}, message box mentions keep their colors");
         return;
      },
   };
   // Both or neither, so a colored pill never hovers in Discord's blue.
   let calls = [
      (found.default_site, pill_colors_detour as *const () as usize),
      (
         found.hovered_site,
         hovered_pill_colors_detour as *const () as usize,
      ),
   ];
   // The island hands each detour where the user id is as a third argument,
   // which the two-argument color calls do not read.
   let island = found
      .user_in
      .island(phoenix_hook::x86::Abi::of(image).arg(2));
   // SAFETY: runs before Discord's threads; each detour takes its call's
   // arguments and what the island adds.
   let Some([colors, hovered]) =
      (unsafe { crate::hook_calls(image, calls, &island, "message box mention colors") })
   else {
      return;
   };
   // SAFETY: both calls' own targets, which the locator matched as pill color
   // functions.
   let (colors, hovered) = unsafe {
      (
         std::mem::transmute::<usize, PillColorsFn>(colors),
         std::mem::transmute::<usize, PillColorsFn>(hovered),
      )
   };
   let _ = PILL_COLORS.set(colors);
   let _ = HOVERED_PILL_COLORS.set(hovered);
   // Last, since the detours recolor only once it is set.
   let _ = COMPOSER.set(found);
   log::info!(
      "mention colors: hooked message box @ {:#x}",
      found.default_site
   );
}

unsafe extern "C" fn pill_colors_detour(out: *mut u8, cx: *const u8, user_in: usize) -> *mut u8 {
   // SAFETY: forwards the call's own arguments and what its island added.
   unsafe { box_pill(PILL_COLORS.wait(), out, cx, user_in, false) }
}

unsafe extern "C" fn hovered_pill_colors_detour(
   out: *mut u8,
   cx: *const u8,
   user_in: usize,
) -> *mut u8 {
   // SAFETY: as above.
   unsafe { box_pill(HOVERED_PILL_COLORS.wait(), out, cx, user_in, true) }
}

/// Builds a message box user mention pill's colors with `orig`, then, when an
/// `addMentionColor` render colors the user, with the colors of a role
/// mention pill in that color.
///
/// # Safety
///
/// `out` and `cx` are the call's own, and `user_in` what the island handed
/// over at a call of the message box's user mention case: the case's frame or
/// the user id, as the locator found.
unsafe fn box_pill(
   orig: &PillColorsFn,
   out: *mut u8,
   cx: *const u8,
   user_in: usize,
   hovered: bool,
) -> *mut u8 {
   // SAFETY: forwarded from the caller.
   let ret = unsafe { orig(out, cx) };
   let Some(found) = COMPOSER.get() else {
      return ret;
   };
   let user = found.user_at.map_or(user_in as u64, |at| {
      // SAFETY: the user case holds the mentioned user's id there in its
      // frame.
      unsafe {
         std::ptr::with_exposed_provenance::<u8>(user_in)
            .wrapping_offset(at)
            .cast::<u64>()
            .read_unaligned()
      }
   });
   let Some(color) = asked_color(user) else {
      return ret;
   };
   // SAFETY: the locator matched both functions at the message box's own
   // calls with these arguments.
   let (role_color, pill) = unsafe {
      (
         std::mem::transmute::<usize, BoxRoleColorFn>(found.role_color),
         std::mem::transmute::<usize, PillFn>(found.pill),
      )
   };
   let mut role = RoleOption([0; 20]);
   // SAFETY: `role` has room for the option, `cx` is the message box's own.
   unsafe { role_color(role.0.as_mut_ptr(), 1, color & 0x00FF_FFFF, cx) };
   if role.0[..4] == 1u32.to_ne_bytes() {
      // SAFETY: `out` is where the caller wants the pill's colors.
      unsafe { pill(out, role.0.as_ptr(), hovered, cx) };
   }
   ret
}

unsafe extern "C" fn apply_hover_detour(
   element: *mut u8,
   built: *mut u8,
   hover: *mut u8,
) -> *mut u8 {
   let (orig, found) = APPLY_HOVER.wait();
   if !hover.is_null() {
      // SAFETY: `hover` is the run's hover in the layout's frame, which holds
      // the run's style and `cx` at the offsets the locator read.
      unsafe { shade_hover(found, hover) };
   }
   // SAFETY: forwards the call's own arguments.
   unsafe { orig(element, built, hover) }
}

/// Swaps Discord's blue hover of a run recolored here for the shade of its
/// color, as Discord shades a role mention with a dot.
///
/// # Safety
///
/// `hover` is the run's hover in the layout's frame, laid out as in `found`.
unsafe fn shade_hover(found: &MentionHover, hover: *mut u8) {
   let Some(style) = FOUND.get() else {
      return;
   };
   let run = hover.wrapping_offset(found.style_from);
   let recolored = RECOLORED.with(Cell::get);
   if recolored == 0 || run.addr() != recolored {
      return;
   }
   // SAFETY: the hover's tag, the run's style and `cx` are in the frame.
   let (tag, rgb, cx) = unsafe {
      (
         hover.cast::<u32>().read_unaligned(),
         run.add(style.color).cast::<u32>().read_unaligned(),
         hover
            .wrapping_offset(found.cx_from)
            .cast::<*const u8>()
            .read_unaligned(),
      )
   };
   if tag != found.tag_blue || rgb == 0 || cx.is_null() {
      return;
   }
   // SAFETY: the locator matched both functions' signatures at Discord's own
   // calls; `color` holds an `Option<Hsla>` (a `u32` tag, then the color).
   let role_color = unsafe { std::mem::transmute::<usize, RoleColorFn>(found.role_color) };
   // SAFETY: as above.
   let shade = unsafe { std::mem::transmute::<usize, ShadeFn>(found.shade) };
   let mut color = [0u8; 20];
   // SAFETY: `color` has room for the option, `cx` is the layout's own.
   unsafe { role_color(color.as_mut_ptr(), cx, 1, rgb) };
   if color[..4] != 1u32.to_ne_bytes() {
      return;
   }
   let mut hsla = Hsla([0; 16]);
   hsla.0.copy_from_slice(&color[4..]);
   // SAFETY: the shade goes where Discord's role path writes it, and the tag
   // and flag are set as that path sets them.
   unsafe {
      shade(hover.add(found.shade_at), hsla.0.as_ptr(), true);
      hover.cast::<u32>().write_unaligned(found.tag_role);
      hover.add(found.flag_at).write(0);
   }
}

unsafe extern "C" fn style_at_detour(out: *mut u8, tree: *const u8, offset: usize) -> *mut u8 {
   // SAFETY: forwards to Discord's style copy with its own arguments.
   let ret = unsafe { STYLE_AT.wait()(out, tree, offset) };
   // SAFETY: `out` now holds the copied style and `tree` is the body tree
   // Discord passed, both laid out as the locator found.
   let recolored = FOUND
      .get()
      .is_some_and(|found| unsafe { recolor(found, out, tree, offset) });
   RECOLORED.with(|last| {
      if recolored {
         last.set(out.addr());
      } else if last.get() == out.addr() {
         last.set(0);
      }
   });
   ret
}

/// Turns the plain mention run at `offset` into a colored role run when its
/// link names a user that a message accessory colors, returning whether it
/// did.
///
/// # Safety
///
/// `out` is the style the copy just wrote and `tree` the tree it read, with the
/// fields at the offsets in `found`.
unsafe fn recolor(found: &MentionStyle, out: *mut u8, tree: *const u8, offset: usize) -> bool {
   let message = crate::accessories::current_rendering_message_id();
   if message == 0 || !crate::accessories::active() {
      return false;
   }
   // SAFETY: the kind is a u32 inside the copied style.
   let kind = unsafe { out.add(found.kind).cast::<u32>().read_unaligned() };
   if kind != found.plain {
      return false;
   }
   // SAFETY: the links Vec's pointer and length sit in the tree.
   let (links, count) = unsafe {
      (
         tree.add(found.links).cast::<*const u8>().read_unaligned(),
         tree.add(found.links + 8).cast::<usize>().read_unaligned(),
      )
   };
   if links.is_null() || found.link_size < 8 {
      return false;
   }
   let Some(link) = (0..count.min(MAX_LINKS))
      .map(|i| {
         // SAFETY: `i` is below the Vec's length.
         unsafe { links.add(i * found.link_size) }
      })
      .find(|&link| {
         // SAFETY: each link starts with its byte range.
         let (start, end) = unsafe {
            (
               link.add(found.link_start).cast::<usize>().read_unaligned(),
               link.add(found.link_end).cast::<usize>().read_unaligned(),
            )
         };
         (start..end).contains(&offset)
      })
   else {
      return false;
   };
   // The link's action holds the mentioned user's id in one of its words; the
   // range words are offsets, never ids a plugin names.
   let words = (0..found.link_size / 8)
      .map(|i| i * 8)
      .filter(|&at| at != found.link_start && at != found.link_end)
      // SAFETY: every word lies inside the link.
      .map(|at| unsafe { link.add(at).cast::<u64>().read_unaligned() })
      .collect::<Vec<_>>();
   let Some(color) = crate::accessories::mention_color(message, |user| words.contains(&user))
   else {
      return false;
   };
   let rgb = color & 0x00FF_FFFF;
   // Discord treats a role color of 0 as none, so black keeps its own colors.
   if rgb == 0 {
      return false;
   }
   // SAFETY: both fields are u32s inside the copied style.
   unsafe {
      out.add(found.kind)
         .cast::<u32>()
         .write_unaligned(found.colored);
      out.add(found.color).cast::<u32>().write_unaligned(rgb);
   }
   true
}

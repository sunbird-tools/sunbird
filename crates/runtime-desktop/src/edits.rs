//! Earlier versions of a message above its body, for `message-edits`. The
//! body builder's first new node is the column its content goes into, so the
//! versions go into that node as it is made, ahead of the content. A message
//! with a header of its own has that in the same column, as the next child
//! after the author's name is built, and then they go behind it instead.
//!
//! The bar of a message only this device has goes into the same column, last,
//! and its link into the row with Discord's "Dismiss message", which the
//! builder adds last.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashSet,
   ffi::c_void,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::Decoration;

use crate::{
   gpui::{
      NodeStyleFn,
      RcFnVtbl,
   },
   headers::SmolStr,
};

type NodeNewFn = unsafe extern "C" fn() -> *mut c_void;
type ChildNodeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
type TextColorFn = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;
type PushTextFn = unsafe extern "C" fn(*mut c_void, *const SmolStr) -> *mut c_void;

/// GPUI's `Display::Flex`.
const FLEX: u8 = 1;

struct Fns {
   new:        NodeNewFn,
   child_node: ChildNodeFn,
   color:      TextColorFn,
   push:       PushTextFn,
   style:      NodeStyleFn,
}

static FNS: OnceLock<Fns> = OnceLock::new();
/// Discord's own `node_new`, apart from [`FNS`] since its hook stays in when
/// the other one fails.
static NODE_NEW: OnceLock<NodeNewFn> = OnceLock::new();

/// Whether a plugin asked for clicks on Discord's own "(edited)" mark, which
/// the element layout hook then finds by its `edited-<message>` ID.
static CLICKS: AtomicBool = AtomicBool::new(false);

pub fn clicking() -> bool {
   CLICKS.load(Ordering::Acquire)
}

#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub fn set_clicks(on: bool) -> Result<(), phoenix_runtime::UiRefusal> {
   if on && !crate::elements::supported() {
      return Err(phoenix_runtime::UiRefusal::NotFoundInThisBuild);
   }
   CLICKS.store(on, Ordering::Release);
   crate::mana_theme::request_apply();
   Ok(())
}

/// The message whose "(edited)" mark has the element ID `id`.
pub fn marked(id: &[u8]) -> Option<u64> {
   std::str::from_utf8(id.strip_prefix(b"edited-")?)
      .ok()?
      .parse()
      .ok()
}

/// A press on an "(edited)" mark, which carries its message's ID.
pub static PRESS: RcFnVtbl = RcFnVtbl::zst(press as *const c_void);

unsafe fn press(
   data: *const u8,
   event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == crate::modal::PHASE_BUBBLE
         && crate::double_click::primary_press(event)
         && crate::modal::hovered(hitbox, window)
      {
         phoenix_runtime::wasm_edited_click(data as u64);
      }
   });
}
static INSTALLED: AtomicBool = AtomicBool::new(false);

thread_local! {
   /// The message whose body is being built and its text color, until the
   /// body's column is made.
   static PENDING: Cell<Option<(u64, u32)>> = const { Cell::new(None) };
   /// Where the versions of that message went, until its header is added.
   static PLACED: Cell<Option<Placed>> = const { Cell::new(None) };
   /// The first node made since this was cleared, which in the body builder is
   /// the body's column.
   static FIRST: Cell<Option<*mut c_void>> = const { Cell::new(None) };
   /// Who got which child since the first node, in order, while the body of a
   /// message with a link is built.
   static CHILDREN: RefCell<Option<Vec<[*mut c_void; 2]>>> = const { RefCell::new(None) };
   /// The message whose body last got its bar and its link.
   static EXTENDED: Cell<u64> = const { Cell::new(0) };
}

/// Whether the body just built for `message` has its bar and link in it.
pub fn extended(message: u64) -> bool {
   EXTENDED.replace(0) == message
}

#[derive(Clone, Copy)]
struct Placed {
   message:  u64,
   color:    u32,
   column:   *mut c_void,
   versions: *mut c_void,
   /// The author's name was built, so the column's next child is the header.
   named:    bool,
}

/// Notes that the header of the message being built has its author's name.
pub fn named() {
   PLACED.set(PLACED.get().map(|placed| {
      Placed {
         named: true,
         ..placed
      }
   }));
}

/// Node text borrows its bytes for good, so versions are kept, each up to
/// [`MAX_VERSION`] bytes and this many in all, past which they show as "…".
const MAX_KEPT_BYTES: usize = 1 << 20;
const MAX_VERSION: usize = 4096;
static KEPT: LazyLock<Mutex<(HashSet<&'static str>, usize)>> = LazyLock::new(Mutex::default);

/// Whether versions can be drawn on this build.
pub fn installed() -> bool {
   INSTALLED.load(Ordering::Acquire)
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !crate::X86_CODE {
      return;
   }
   let (header, text, style) = match (
      crate::located::HEADER.get(ix),
      crate::located::HEADER_TEXT.get(ix),
      crate::located::NODE_STYLE.get(ix),
   ) {
      (Ok(header), Ok(text), Ok(style)) => (header, text, style),
      (Err(err), ..) | (_, Err(err), _) | (.., Err(err)) => {
         log::warn!("desktop edits: {err}, earlier versions stay off");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads; `node_new` takes
   // nothing and returns a handle, which the detour returns.
   let Some(orig) = (unsafe {
      crate::hook::<NodeNewFn>(
         image,
         text.new,
         node_new_detour as *const () as usize,
         "desktop edits: node_new hook failed",
      )
   }) else {
      return;
   };
   let _ = NODE_NEW.set(orig);
   // SAFETY: as above; `child_node` takes two handles and returns one, as the
   // detour does.
   let Some(child_node) = (unsafe {
      crate::hook::<ChildNodeFn>(
         image,
         header.child_node,
         child_node_detour as *const () as usize,
         "desktop edits: child_node hook failed",
      )
   }) else {
      return;
   };
   // SAFETY: decoded from Discord's own calls: two handles; a handle and a
   // packed color; a handle and the text's address; the handle's address.
   let fns = unsafe {
      Fns {
         new: orig,
         child_node,
         color: std::mem::transmute::<usize, TextColorFn>(text.color),
         push: std::mem::transmute::<usize, PushTextFn>(text.push),
         style: std::mem::transmute::<usize, NodeStyleFn>(style),
      }
   };
   if FNS.set(fns).is_ok() {
      INSTALLED.store(true, Ordering::Release);
      log::info!("desktop edits: hooked node_new @ {:#x}", text.new);
   }
}

/// Runs the body builder `build` for `message_id`, with its earlier versions
/// its bar and its link going into the body's column.
///
/// # Safety
///
/// `config` is the body builder's live config, and `build` calls the builder.
pub unsafe fn building(
   message_id: u64,
   config: *mut c_void,
   build: impl FnOnce() -> *mut c_void,
) -> *mut c_void {
   if message_id == 0 || config.is_null() || !installed() {
      return build();
   }
   let done = phoenix_runtime::local::progress(message_id);
   let action = phoenix_runtime::local::action(message_id);
   if done.is_none() && action.is_none() {
      // SAFETY: forwarded from the caller.
      return unsafe { with_versions(message_id, config, build) };
   }
   FIRST.set(None);
   CHILDREN.set(action.is_some().then(Vec::new));
   // SAFETY: forwarded from the caller.
   let body = unsafe { with_versions(message_id, config, build) };
   let children = CHILDREN.take().unwrap_or_default();
   // Only a builder that hands back the column takes another child.
   let (Some(fns), Some(column)) = (FNS.get(), FIRST.take().filter(|first| *first == body)) else {
      return body;
   };
   EXTENDED.set(message_id);
   if let (Some(label), Some(row)) = (action, last_row(fns, &children, column))
      && let Some(link) = link(fns, message_id, &label)
   {
      // SAFETY: two live handles, the second with no parent yet. The column
      // holds the row, which is changed in place.
      let _ = unsafe { (fns.child_node)(row, link) };
   }
   let Some(bar) = done.and_then(|done| bar(fns, done)) else {
      return column;
   };
   // SAFETY: two live handles, the second with no parent yet.
   unsafe { (fns.child_node)(column, bar) }
}

/// The innermost row among the last children under `column`, which ends in
/// "Dismiss message".
fn last_row(
   fns: &Fns,
   children: &[[*mut c_void; 2]],
   column: *mut c_void,
) -> Option<*mut c_void> {
   // GPUI's `FlexDirection::Column`.
   const COLUMN: u8 = 1;
   let mut at = column;
   let mut row = None;
   // A body is a few levels deep.
   for _ in 0..16 {
      let Some([_, last]) = children.iter().rfind(|[parent, _]| *parent == at) else {
         break;
      };
      at = *last;
      style(fns, at, |s| {
         if s.read(s.at.display) == Some(FLEX) && s.read(s.at.flex_direction) != Some(COLUMN) {
            row = Some(at);
         }
      });
   }
   row
}

/// ` • label` as Discord writes "Dismiss message", with presses on the label
/// going to the plugin that showed `message`.
fn link(fns: &Fns, message: u64, label: &str) -> Option<*mut c_void> {
   use crate::gpui::zoomed;
   let colors = crate::markup::palette();
   // SAFETY: Discord's own `node_new`, which takes nothing.
   let new = || Some(unsafe { (fns.new)() }).filter(|node| !node.is_null());
   let part = |text: &str, color: [f32; 4]| {
      let node = new()?;
      style(fns, node, |s| {
         s.length(s.at.font_size, zoomed(12.0));
         s.length(s.at.line_height, zoomed(16.0));
         s.hsla(s.at.text_color, color);
      });
      let text = SmolStr::borrowed(kept(text));
      // SAFETY: a live handle, and a `SmolStr` that owns nothing.
      Some(unsafe { (fns.push)(node, &raw const text) }).filter(|node| !node.is_null())
   };
   let row = new()?;
   style(fns, row, |s| {
      s.set(s.at.display, FLEX);
      s.length(s.at.margin[3], zoomed(4.0));
   });
   let dot = part("•", colors.muted)?;
   let name = part(label, colors.link)?;
   style(fns, name, |s| {
      s.length(s.at.margin[3], zoomed(4.0));
      s.set(s.at.mouse_cursor, crate::gpui::CURSOR_POINTING_HAND);
      if let Some(fill) = crate::double_click::action_fill(message) {
         s.solid_background(fill);
      }
   });
   // SAFETY: live handles, each child with no parent yet.
   Some(unsafe { (fns.child_node)((fns.child_node)(row, dot), name) })
      .filter(|row| !row.is_null())
}

/// A bar filled `done` of the way, 0 to 1.
fn bar(fns: &Fns, done: f32) -> Option<*mut c_void> {
   use crate::{
      gpui::{
         W_FULL,
         fraction,
         zoomed,
      },
      mana_theme::color_to_hsla,
   };
   const HEIGHT: f32 = 6.0;
   let palette = crate::mana_theme::sunbird_palette();
   let part = |width: u64, color: [f32; 4]| {
      // SAFETY: Discord's own `node_new`, which takes nothing.
      let node = unsafe { (fns.new)() };
      if node.is_null() {
         return None;
      }
      style(fns, node, |s| {
         s.length(s.at.size[0], width);
         s.length(s.at.size[1], zoomed(HEIGHT));
         s.lengths(&s.at.corner_radii, zoomed(HEIGHT / 2.0));
         s.solid_background(color);
      });
      Some(node)
   };
   let track = part(W_FULL, color_to_hsla(palette.border, Some(0.35)))?;
   style(fns, track, |s| {
      s.length(s.at.max_size[0], zoomed(crate::gpui::PROGRESS_WIDTH));
      s.length(s.at.margin[0], zoomed(6.0));
      s.length(s.at.margin[2], zoomed(4.0));
   });
   let filled = part(fraction(done), color_to_hsla(palette.accent, None))?;
   // SAFETY: two live handles, the second with no parent yet.
   Some(unsafe { (fns.child_node)(track, filled) })
}

/// Runs `build` with the message's earlier versions going into the column.
///
/// # Safety
///
/// As [`building`].
unsafe fn with_versions(
   message_id: u64,
   config: *mut c_void,
   build: impl FnOnce() -> *mut c_void,
) -> *mut c_void {
   if !phoenix_runtime::wasm_decorates(Decoration::MessageEdits) {
      return build();
   }
   // SAFETY: the caller's live config.
   let color = unsafe { crate::accessories::body_text_color(config) };
   PENDING.set(Some((message_id, color)));
   let out = build();
   PENDING.set(None);
   PLACED.set(None);
   out
}

unsafe extern "C" fn node_new_detour() -> *mut c_void {
   // SAFETY: Discord's own `node_new`, which takes nothing.
   let node = unsafe { (NODE_NEW.wait())() };
   if FIRST.get().is_none() {
      FIRST.set(Some(node));
   }
   let (Some(fns), Some((message_id, color))) = (FNS.get(), PENDING.take()) else {
      return node;
   };
   if node.is_null() {
      return node;
   }
   let edits = crate::accessories::cached_edits(message_id);
   if edits.is_empty() {
      return node;
   }
   let Some(versions) = versions(fns, &edits, color) else {
      return node;
   };
   PLACED.set(Some(Placed {
      message: message_id,
      color,
      column: node,
      versions,
      named: false,
   }));
   // SAFETY: two live handles, the second with no parent yet.
   unsafe { (fns.child_node)(node, versions) }
}

unsafe extern "C" fn child_node_detour(node: *mut c_void, child: *mut c_void) -> *mut c_void {
   let Some(fns) = FNS.get() else {
      return node;
   };
   CHILDREN.with_borrow_mut(|children| {
      if let Some(children) = children {
         children.push([node, child]);
      }
   });
   // SAFETY: forwards `child_node`'s own arguments.
   let node = unsafe { (fns.child_node)(node, child) };
   let Some(placed) = PLACED
      .get()
      .filter(|placed| placed.named && placed.column == node)
   else {
      return node;
   };
   PLACED.set(None);
   let edits = crate::accessories::cached_edits(placed.message);
   let Some(versions) = versions(fns, &edits, placed.color) else {
      return node;
   };
   // A child can't be moved, so the ones ahead of the header are hidden.
   style(fns, placed.versions, |s| {
      s.set(s.at.display, crate::gpui::DISPLAY_NONE);
   });
   // SAFETY: two live handles, the second with no parent yet.
   unsafe { (fns.child_node)(node, versions) }
}

/// Runs `f` on the style of `node`, a live handle.
fn style(fns: &Fns, node: *mut c_void, f: impl FnOnce(&crate::gpui::Style)) {
   // SAFETY: the located getter on a live handle.
   if let Some(style) = unsafe { crate::gpui::Style::of_node(fns.style, node) } {
      f(&style);
   }
}

/// A node with a line per version: its text dimmed from the body's `color`,
/// then Discord's "(edited)" in the muted color.
fn versions(fns: &Fns, edits: &[String], color: u32) -> Option<*mut c_void> {
   std::panic::catch_unwind(|| lines(fns, edits, color))
      .ok()
      .filter(|versions| !versions.is_null())
}

fn lines(fns: &Fns, edits: &[String], color: u32) -> *mut c_void {
   // GPUI's `AlignItems::Baseline`.
   const BASELINE: u8 = 5;
   let edited = crate::settings::translated(
      "MESSAGE_EDITED",
      crate::discord_text::xxh64(b"MESSAGE_EDITED"),
      "edited",
   )
   .unwrap_or_else(|| "edited".to_owned());
   let marker = format!("({edited})");
   let muted = crate::mana_theme::sunbird_palette()
      .text_muted
      .to_rgba_u32();
   // SAFETY: Discord's own `node_new`, which takes nothing.
   let mut column = unsafe { (fns.new)() };
   if column.is_null() {
      return column;
   }
   for text in edits {
      // SAFETY: runs on the render thread inside the body builder, where
      // Discord makes its own nodes; each call takes a live handle and
      // returns one, and `push` moves a `SmolStr` that owns nothing.
      unsafe {
         let mut line = (fns.new)();
         if line.is_null() {
            break;
         }
         style(fns, line, |s| {
            s.set(s.at.display, FLEX);
            s.set(s.at.align_items, BASELINE);
            // Discord's line height for message text.
            s.length(s.at.line_height, crate::gpui::zoomed(22.0));
         });
         line = (fns.color)(line, dim(color));
         let version = SmolStr::borrowed(kept(text));
         line = (fns.push)(line, &raw const version);
         let mut mark = (fns.new)();
         if !mark.is_null() {
            // Sized as Discord's own. GPUI aligns the bottoms of the lines
            // rather than their baselines, which 18px puts level.
            style(fns, mark, |s| {
               s.length(s.at.font_size, crate::gpui::zoomed(10.0));
               s.length(s.at.line_height, crate::gpui::zoomed(18.0));
               s.length(s.at.margin[3], crate::gpui::zoomed(4.0));
            });
            mark = (fns.color)(mark, muted);
            let marker = SmolStr::borrowed(kept(&marker));
            mark = (fns.push)(mark, &raw const marker);
            line = (fns.child_node)(line, mark);
         }
         if line.is_null() {
            break;
         }
         column = (fns.child_node)(column, line);
         if column.is_null() {
            break;
         }
      }
   }
   column
}

/// `0xRRGGBBAA` at 80% brightness, as Vencord dims earlier versions.
const fn dim(rgba: u32) -> u32 {
   let [r, g, b, a] = rgba.to_be_bytes();
   u32::from_be_bytes([r / 5 * 4, g / 5 * 4, b / 5 * 4, a])
}

/// `text` borrowed for good.
pub fn kept(text: &str) -> &'static str {
   let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(&known) = kept.0.get(text) {
      return known;
   }
   if kept.1 > MAX_KEPT_BYTES {
      return "…";
   }
   let cut = text.floor_char_boundary(MAX_VERSION);
   let text = if cut == text.len() {
      text.to_owned()
   } else {
      format!("{}…", &text[..cut])
   };
   if let Some(&known) = kept.0.get(text.as_str()) {
      return known;
   }
   kept.1 += text.len();
   let leaked: &'static str = Box::leak(text.into_boxed_str());
   kept.0.insert(leaked);
   leaked
}

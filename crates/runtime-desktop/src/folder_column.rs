//! A column beside the server list with the servers of the open folders, for
//! the `folder-column` tweak. The list then draws each open folder closed.
//!
//! It runs inside the server list's hooks in [`crate::server_list`]: the entry
//! detour empties an open folder for its own draw, and the render detour puts
//! the list's `Div` in a row beside a column of the open folders, each drawn
//! open by the entry renderer. The server list's cached view then lays out
//! wider by the column, and the user panel below moves back over it and widens
//! with it.

use std::{
   cell::Cell,
   collections::HashSet,
   ffi::c_void,
   mem::MaybeUninit,
   ptr,
   sync::{
      Once,
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::rail::{
   CachedView,
   Folders,
};

use crate::gpui::{
   self,
   RawAnyElement,
   RawDiv,
};

const COLUMN_PX: f32 = 72.0;
/// The end of the server list's view's type name, whose crate was renamed
/// before.
const RAIL_VIEW: &[u8] = b"::rail::view::RailView";
/// `Overflow::Scroll`.
const OVERFLOW_SCROLL: u8 = 3;
/// `AlignItems::Stretch`.
const ALIGN_STRETCH: u8 = 6;
/// Past this many buckets the set is not the open folders, and past this many
/// entries the list is not the server list.
const MAX_BUCKETS: usize = 1 << 16;
const MAX_ENTRIES: usize = 1 << 14;

/// `fn(out: &mut Div, Div, px) -> out`, a length setter.
type SetFn = unsafe extern "C" fn(out: usize, div: usize, px: f32) -> usize;
type RequestLayoutFn = unsafe extern "C" fn(
   out: *mut u8,
   view: *mut u8,
   id: usize,
   inspector: usize,
   window: usize,
   cx: usize,
) -> *mut u8;

static FOLDERS: OnceLock<Folders> = OnceLock::new();
static VIEW: OnceLock<(CachedView, RequestLayoutFn)> = OnceLock::new();
/// Discord's read-only segments, where a view's `type_name` is.
static CONSTANTS: OnceLock<Vec<(usize, usize)>> = OnceLock::new();
static PANEL_LEFT: OnceLock<SetFn> = OnceLock::new();
static PANEL_WIDTH: OnceLock<SetFn> = OnceLock::new();
static PANEL_READY: AtomicBool = AtomicBool::new(false);
/// Whether the last render showed the column, which the server list's view
/// then lays out wider.
static SHOWN: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);

thread_local! {
   /// Set while the column draws a folder, which then draws open.
   static IN_COLUMN: Cell<bool> = const { Cell::new(false) };
}

/// Finds the server list's folders and hooks the layout of cached views, which
/// lays the server list's out wider while the column shows, from
/// [`crate::prepare`] after [`crate::server_list::install`].
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !crate::server_list::ready() {
      log::warn!("folder column: the server list isn't hooked, folders stay in the list");
      return;
   }
   let found = crate::located::RAIL_FOLDERS
      .get(ix)
      .and_then(|folders| Ok((folders, crate::located::CACHED_VIEW.get(ix)?)));
   let (folders, view) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("folder column: {err}, folders stay in the list");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `request_layout` has the
   // view layout's ABI with the return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<RequestLayoutFn>(
         image,
         view.request_layout,
         request_layout as *const () as usize,
         "cached view layout",
      )
   }) else {
      return;
   };
   let _ = CONSTANTS.set(
      image
         .segments
         .iter()
         .filter(|segment| !segment.writable)
         .map(|segment| (segment.addr, segment.addr + segment.bytes.len()))
         .collect(),
   );
   let _ = VIEW.set((view, original));
   let _ = FOLDERS.set(folders);
   if let Err(err) = hook_panel(image, ix) {
      log::warn!("folder column: {err}, the user panel keeps its place");
   }
}

/// Points the user panel's left inset and width setters at [`panel_left`] and
/// [`panel_width`], which move it back over the column and widen it by it:
/// its parent starts where the server list's view ends less the list's own
/// width, so the column pushes it right.
fn hook_panel(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) -> Result<(), String> {
   let panel = crate::located::PANEL.get(ix)?;
   let style = &gpui::layout().ok_or("GPUI layouts did not decode")?.style;
   if usize::try_from(panel.left_field).ok() != Some(style.inset[3])
      || usize::try_from(panel.width_field).ok() != Some(style.size[0])
   {
      return Err(format!(
         "the panel's setters write {panel:x?}, not its left and width"
      ));
   }
   for (site, detour, slot) in [
      (panel.left, panel_left as *const () as usize, &PANEL_LEFT),
      (panel.width, panel_width as *const () as usize, &PANEL_WIDTH),
   ] {
      // SAFETY: runs before Discord's threads, and both detours have the
      // setters' ABI.
      let original = unsafe { crate::hook_call::<SetFn>(image, site, detour, "user panel") }
         .ok_or("a setter did not hook")?;
      let _ = slot.set(original);
   }
   PANEL_READY.store(true, Ordering::Release);
   Ok(())
}

/// How far the column moves the panel, while it shows.
/// Neither setter changes the panel unless both hooked.
fn panel_shift() -> f32 {
   if PANEL_READY.load(Ordering::Acquire) && SHOWN.load(Ordering::Acquire) {
      COLUMN_PX
   } else {
      0.0
   }
}

extern "C" fn panel_left(out: usize, div: usize, px: f32) -> usize {
   // The call is pointed here just before `PANEL_LEFT` is set, all before
   // Discord runs.
   // SAFETY: the original setter with Discord's arguments.
   unsafe { PANEL_LEFT.wait()(out, div, px - panel_shift()) }
}

extern "C" fn panel_width(out: usize, div: usize, px: f32) -> usize {
   // As in `panel_left`.
   // SAFETY: the original setter with Discord's arguments.
   unsafe { PANEL_WIDTH.wait()(out, div, px + panel_shift()) }
}

/// Lays the server list's cached view out as much wider as the column has slid
/// open, so the channel list makes room for it.
extern "C" fn request_layout(
   out: *mut u8,
   view: *mut u8,
   id: usize,
   inspector: usize,
   window: usize,
   cx: usize,
) -> *mut u8 {
   // The jump is written just before `VIEW` is set, all before Discord runs.
   let &(found, original) = VIEW.wait();
   // SAFETY: the trampoline runs the original with Discord's arguments.
   let forward = || unsafe { original(out, view, id, inspector, window, cx) };
   let extra = if SHOWN.load(Ordering::Acquire) {
      COLUMN_PX
   } else {
      0.0
   };
   let Some(width_at) = gpui::layout().map(|layout| layout.style.size[0]) else {
      return forward();
   };
   if extra <= 0.0 || view.is_null() {
      return forward();
   }
   // SAFETY: `view` is the live `AnyView` being laid out, its fields where
   // `sigs` read them in this function, and the type name is read only once
   // it lies within one of Discord's read-only segments.
   unsafe {
      let style = view.offset(found.style);
      if read::<u32>(style, 0) == found.uncached {
         return forward();
      }
      let (name, len) = read::<(*const u8, usize)>(view, found.type_name);
      let name_at = name as usize;
      let constant = CONSTANTS.get().is_some_and(|segments| {
         segments.iter().any(|&(start, end)| {
            name_at >= start && name_at.checked_add(len).is_some_and(|stop| stop <= end)
         })
      });
      if !constant
         || len < RAIL_VIEW.len()
         || len > 256
         || !std::slice::from_raw_parts(name, len).ends_with(RAIL_VIEW)
      {
         return forward();
      }
      // The `Option` keeps its tag in a niche of the style.
      let width = style.add(width_at);
      let saved = read::<u64>(width, 0);
      // `Some(Pixels(px))` has a zero low word and `Some(Rems(rems))` a one,
      // rems a 16th of the pixels at 100% zoom.
      let grown = match saved & 0xFFFF_FFFF {
         0 => gpui::gpui_px(f32::from_bits((saved >> 32) as u32) + extra),
         1 => gpui::gpui_rems(f32::from_bits((saved >> 32) as u32) + extra / 16.0),
         _ => {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
               log::warn!("folder column: the server list's width is {saved:#x}, not a length");
            });
            return forward();
         },
      };
      write(width, grown);
      let out = forward();
      write(width, saved);
      out
   }
}

/// Whether the column can be drawn on this build.
pub fn ready() -> bool {
   // The column's entries are pushed into it, or open folders would vanish.
   FOLDERS.get().is_some() && gpui::layout().is_some() && gpui::supports_push_any()
}

/// Turns the column on or off. The list measures its entries again, since the
/// open folders change height.
pub fn enable(on: bool) {
   if ENABLED.swap(on, Ordering::AcqRel) == on {
      return;
   }
   crate::server_list::remeasure();
}

/// Draws entry `index` through `draw`, with an open folder emptied so the list
/// draws it closed, at a closed folder's height.
///
/// # Safety
///
/// `rail` is the live `Rail` Discord handed the entry renderer.
pub unsafe fn entry(
   rail: *mut u8,
   index: usize,
   draw: impl FnOnce() -> *mut RawAnyElement,
) -> *mut RawAnyElement {
   let Some(folders) = FOLDERS.get().filter(|_| ENABLED.load(Ordering::Acquire)) else {
      return draw();
   };
   if IN_COLUMN.get() || rail.is_null() {
      return draw();
   }
   // SAFETY: forwarded from the caller.
   let Some(tile) = (unsafe { open_tile(folders, rail, index) }) else {
      return draw();
   };
   // The list's render still lists the folder's servers from the tile, which
   // the entry renderer copies before it draws, so only this draw sees it
   // empty.
   // SAFETY: `open_tile` bounds-checked the tile, whose server `Vec` length
   // sits at `servers + 8`.
   unsafe {
      let len = tile.offset(folders.servers + 8);
      let saved = read::<usize>(len, 0);
      write(len, 0usize);
      let out = draw();
      write(len, saved);
      out
   }
}

/// Puts the list's `Div` at `out` in a row with a column of the open folders,
/// drawn by `draw(sret, index)`.
///
/// # Safety
///
/// `out` holds the `Div` the list's render just wrote and `rail` is the live
/// `Rail` it rendered, with that render's `window` and `cx`, on GPUI's thread.
pub unsafe fn decorate(
   out: *mut u8,
   rail: *mut u8,
   window: *mut c_void,
   cx: *mut c_void,
   draw: impl Fn(*mut RawAnyElement, usize) -> *mut RawAnyElement,
) {
   let (Some(folders), Some(layout)) = (FOLDERS.get(), gpui::layout()) else {
      return;
   };
   if out.is_null() || rail.is_null() {
      return;
   }
   // A render that began before the column turned off leaves `SHOWN` to the
   // next one, which clears it.
   let open = if ENABLED.load(Ordering::Acquire) {
      // SAFETY: forwarded from the caller.
      unsafe { open_entries(folders, rail) }
   } else {
      Vec::new()
   };
   let shown = !open.is_empty();
   // The view was laid out at the last render's width, before this one, so
   // the list renders again next frame when it changes.
   if SHOWN.swap(shown, Ordering::AcqRel) != shown {
      // SAFETY: `cx` is the render's `Context<Rail>`, which starts with its
      // `&mut App`, and the rest is forwarded from the caller.
      let app = (!cx.is_null()).then(|| unsafe { cx.cast::<*mut c_void>().read() });
      // SAFETY: forwarded from the caller.
      if !app.is_some_and(|app| unsafe { crate::modal::request_animation_frame(window, app) }) {
         crate::server_list::invalidate();
      }
      // The user panel's width is laid out in the workspace's render.
      crate::accessories::invalidate_discord_windows();
   }
   if !shown {
      return;
   }
   let (Some(mut column), Some(mut row)) = (gpui::v_stack(8.0), gpui::h_row(0.0, false)) else {
      return;
   };
   gpui::style_div(&mut column, |s| {
      s.length(s.at.padding[0], gpui::gpui_px(12.0));
      s.length(s.at.padding[2], gpui::gpui_px(12.0));
      s.length(s.at.size[0], gpui::gpui_px(COLUMN_PX));
      s.length(s.at.size[1], gpui::W_FULL);
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.border_widths[3], gpui::gpui_px(1.0));
      s.hsla(s.at.border_color, [0.0, 0.0, 1.0, 0.06]);
   });
   for index in open {
      let mut element = MaybeUninit::<RawAnyElement>::uninit();
      IN_COLUMN.set(true);
      let drawn = draw(element.as_mut_ptr(), index);
      IN_COLUMN.set(false);
      if drawn.is_null() {
         continue;
      }
      // SAFETY: the entry renderer wrote an `AnyElement` there.
      let mut element = unsafe { element.assume_init() };
      gpui::push_any(&mut column, &mut element);
   }
   // An id keeps the column's own scroll offset, apart from the list's.
   if crate::modal::set_div_id(&mut column, "sunbird-folder-column") {
      gpui::style_div(&mut column, |s| s.set(s.at.overflow_y, OVERFLOW_SCROLL));
   }
   gpui::style_div(&mut row, |s| {
      s.set(s.at.align_items, ALIGN_STRETCH);
      s.length(s.at.size[1], gpui::W_FULL);
      s.float(s.at.flex_shrink, 0.0);
   });
   let size = layout.div.size;
   if size > size_of::<RawDiv>() {
      return;
   }
   let mut list = RawDiv::zeroed();
   // SAFETY: the render wrote its `size`-byte `Div` at `out`, which is moved
   // into the row and replaced by it, `size` checked against `RawDiv` above.
   unsafe {
      ptr::copy_nonoverlapping(out, list.as_mut_ptr(), size);
      gpui::style_div(&mut list, |s| s.float(s.at.flex_shrink, 0.0));
      let mut row = gpui::push_div(gpui::push_div(row, list), column);
      ptr::copy_nonoverlapping(row.as_mut_ptr(), out, size);
   }
}

/// A field of `base` at `offset`.
///
/// # Safety
///
/// `base + offset` is readable for a `T`.
const unsafe fn read<T>(base: *const u8, offset: isize) -> T {
   // SAFETY: forwarded from the caller.
   unsafe { base.offset(offset).cast::<T>().read_unaligned() }
}

/// Writes `value` at `at`.
///
/// # Safety
///
/// `at` is writable for a `T`.
const unsafe fn write<T>(at: *mut u8, value: T) {
   // SAFETY: forwarded from the caller.
   unsafe { at.cast::<T>().write_unaligned(value) };
}

/// The ids in the `HashSet<u64>` whose raw table starts at `table`.
///
/// # Safety
///
/// `table` is a live `hashbrown` table of `u64`s.
unsafe fn set_ids(table: *const u8) -> HashSet<u64> {
   // SAFETY: the caller hands a live table, `[ctrl, bucket_mask, growth_left,
   // items]`, whose buckets sit just below its control bytes, one per control
   // byte, full where the top bit is clear.
   unsafe {
      let ctrl = read::<*const u8>(table, 0);
      let mask = read::<usize>(table, 8);
      if ctrl.is_null() || mask >= MAX_BUCKETS || !(mask + 1).is_power_of_two() {
         return HashSet::new();
      }
      let full = (0..=mask)
         .filter(|&slot| *ctrl.add(slot) & 0x80 == 0)
         .collect::<Vec<_>>();
      // A table laid out otherwise does not count its full slots there.
      if full.len() != read::<usize>(table, 24) {
         return HashSet::new();
      }
      full
         .into_iter()
         .map(|slot| read::<u64>(ctrl.sub((slot + 1) * size_of::<u64>()), 0))
         .collect()
   }
}

/// The folder tile of entry `index`, with its id.
///
/// # Safety
///
/// `rail` is the live `Rail` the hooks were handed.
const unsafe fn tile_at(
   folders: &Folders,
   rail: *const u8,
   index: usize,
) -> Option<(*mut u8, u64)> {
   // SAFETY: the offsets come from the list's render, which reads them the
   // same way and bounds-checks against the same lengths.
   unsafe {
      let entries = read::<*const u8>(rail, folders.items);
      if entries.is_null() || index >= read::<usize>(rail, folders.items + 8) {
         return None;
      }
      let entry = entries.add(index * folders.entry_size);
      if read::<u32>(entry, 0) != folders.tile_kind {
         return None;
      }
      let tile_index = read::<usize>(entry, 8);
      let tiles = read::<*mut u8>(rail, folders.tiles);
      if tiles.is_null() || tile_index >= read::<usize>(rail, folders.tiles + 8) {
         return None;
      }
      let tile = tiles.add(tile_index * folders.tile_size);
      // Servers hold `u64::MAX` here, and `u64::MAX - 1` is the `None` niche.
      if read::<u64>(tile, 0) >= u64::MAX - 1 {
         return None;
      }
      Some((tile, read::<u64>(tile, folders.folder_id)))
   }
}

/// The tile of entry `index` when it is an open folder.
///
/// # Safety
///
/// `rail` is the live `Rail` the hooks were handed.
unsafe fn open_tile(folders: &Folders, rail: *const u8, index: usize) -> Option<*mut u8> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let (tile, id) = tile_at(folders, rail, index)?;
      set_ids(rail.offset(folders.open))
         .contains(&id)
         .then_some(tile)
   }
}

/// The entries of the open folders, in list order.
///
/// # Safety
///
/// `rail` is the live `Rail` the hooks were handed.
unsafe fn open_entries(folders: &Folders, rail: *const u8) -> Vec<usize> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let open = set_ids(rail.offset(folders.open));
      if open.is_empty() {
         return Vec::new();
      }
      let len = read::<usize>(rail, folders.items + 8).min(MAX_ENTRIES);
      (0..len)
         .filter(|&index| tile_at(folders, rail, index).is_some_and(|(_, id)| open.contains(&id)))
         .collect()
   }
}

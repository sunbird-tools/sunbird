//! Plugin rows in the message box's `:` autocomplete, after Discord's own
//! emoji matches, and favorite emoji sorted ahead of them.
//!
//! Each row is one of Discord's mention items without a user id, which draws
//! its label beside an avatar showing the label's first letter. Discord's
//! accept inserts its text and a space, as for any item. Rows match when the
//! state builder returns, against names lowercased once when a plugin adds
//! them. Favorite emoji keep Discord's order among themselves and for the
//! rest, and are matched by the name or id their label or insert carries.

use std::{
   collections::HashSet,
   mem::MaybeUninit,
   sync::{
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   UiRefusal,
   WasmCompletions,
   WasmFavoriteEmojis,
};
use phoenix_sigs::locate::autocomplete::Autocomplete;

use crate::discord::{
   HostAllocFn,
   HostDeallocFn,
};

/// Some arguments are narrow integers with unspecified high bits. Forward their
/// object representation in the platform's integer registers and stack slots.
type Word = std::mem::MaybeUninit<usize>;
type BuildFn = unsafe extern "C" fn(
   *mut u8,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
   Word,
) -> *mut u8;

/// Discord's emoji search keeps its first 20 matches (gbd95647), and plugin
/// rows stop at as many.
const MAX_ROWS: usize = 20;
/// The longest query read off the state.
const MAX_QUERY: usize = 256;
/// The longest label or insert read off an item.
const MAX_TEXT: usize = 512;
/// The most items a state is believed to hold.
const MAX_ITEMS: usize = 4096;
/// The most bytes one item in a state is believed to take.
const MAX_ITEM: usize = 4096;
/// Items hold `u64`s and `String`s.
const ITEM_ALIGN: usize = 8;

/// A plugin's row, with its name lowercased for matching.
#[derive(Clone)]
struct Row {
   key:    String,
   name:   String,
   insert: String,
}

/// A `String` or `Vec` as its three words: capacity, pointer, length.
#[repr(C)]
#[derive(Clone, Copy)]
struct Raw {
   cap: usize,
   ptr: *mut u8,
   len: usize,
}

struct Registration {
   id:     u64,
   plugin: String,
   rows:   Vec<Row>,
   bytes:  usize,
}

struct FavoriteRegistration {
   id:     u64,
   plugin: String,
   keys:   HashSet<String>,
   bytes:  usize,
}

static FOUND: OnceLock<Autocomplete> = OnceLock::new();
static BUILD: OnceLock<BuildFn> = OnceLock::new();
static ROWS: RwLock<Vec<Registration>> = RwLock::new(Vec::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static FAVORITES: RwLock<Vec<FavoriteRegistration>> = RwLock::new(Vec::new());
static FAVORITES_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Locates and hooks the autocomplete state builder.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   // arm64 returns the state through `x8`, which this detour doesn't take.
   if !crate::X86_CODE {
      return;
   }
   let found = match crate::located::AUTOCOMPLETE.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("autocomplete: {err}");
         return;
      },
   };
   let target = found.build;
   let _ = FOUND.set(found);
   // SAFETY: the x64 locator verifies the first argument is the return slot and
   // exactly twelve integer words include it. The native C ABI forwards the
   // Win64 shadow space and eight stack arguments, or the six SysV stack
   // arguments, before inspecting out.
   let Some(orig) = (unsafe {
      crate::hook::<BuildFn>(
         image,
         target,
         build as *const () as usize,
         "autocomplete: hook failed",
      )
   }) else {
      return;
   };
   let _ = BUILD.set(orig);
   log::info!("autocomplete: hooked {target:#x}");
}

pub fn added(completions: WasmCompletions) -> Result<(), UiRefusal> {
   let (alloc, dealloc) = crate::discord::host_allocator();
   if BUILD.get().is_none() || alloc.is_none() || dealloc.is_none() {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   let rows: Vec<_> = completions
      .rows
      .into_iter()
      .map(|row| {
         Row {
            key:    row.name.to_lowercase(),
            name:   row.name,
            insert: row.insert,
         }
      })
      .collect();
   let bytes = rows
      .iter()
      .map(|row| row.key.len() + row.name.len() + row.insert.len())
      .sum::<usize>();
   let mut all = ROWS.write().unwrap_or_else(PoisonError::into_inner);
   let own = all
      .iter()
      .filter(|set| set.plugin == completions.plugin)
      .map(|set| set.rows.len())
      .sum::<usize>();
   if own + rows.len() > 1024
      || all.iter().map(|set| set.rows.len()).sum::<usize>() + rows.len() > 4096
      || all.iter().map(|set| set.bytes).sum::<usize>() + bytes > 1024 * 1024
   {
      return Err(UiRefusal::Failed);
   }
   ACTIVE.store(true, Ordering::Release);
   all.push(Registration {
      id: completions.id,
      plugin: completions.plugin,
      rows,
      bytes,
   });
   drop(all);
   Ok(())
}

pub fn removed(id: u64) {
   let mut all = ROWS.write().unwrap_or_else(PoisonError::into_inner);
   all.retain(|set| set.id != id);
   ACTIVE.store(!all.is_empty(), Ordering::Release);
}

pub fn favorite_emojis_set(favorites: WasmFavoriteEmojis) -> Result<(), UiRefusal> {
   if BUILD.get().is_none() {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   if favorites.emojis.is_empty() {
      return Ok(());
   }
   let keys: HashSet<String> = favorites
      .emojis
      .into_iter()
      .map(|emoji| emoji.to_lowercase())
      .collect();
   let bytes = keys.iter().map(String::len).sum::<usize>();
   let mut all = FAVORITES.write().unwrap_or_else(PoisonError::into_inner);
   let own = all
      .iter()
      .filter(|set| set.plugin == favorites.plugin)
      .map(|set| set.keys.len())
      .sum::<usize>();
   if own + keys.len() > 1024
      || all.iter().map(|set| set.keys.len()).sum::<usize>() + keys.len() > 4096
      || all.iter().map(|set| set.bytes).sum::<usize>() + bytes > 1024 * 1024
   {
      return Err(UiRefusal::Failed);
   }
   FAVORITES_ACTIVE.store(true, Ordering::Release);
   all.push(FavoriteRegistration {
      id: favorites.id,
      plugin: favorites.plugin,
      keys,
      bytes,
   });
   drop(all);
   Ok(())
}

pub fn favorite_emojis_removed(id: u64) {
   let mut all = FAVORITES.write().unwrap_or_else(PoisonError::into_inner);
   all.retain(|set| set.id != id);
   FAVORITES_ACTIVE.store(!all.is_empty(), Ordering::Release);
}

unsafe extern "C" fn build(
   out: *mut u8,
   a1: Word,
   a2: Word,
   a3: Word,
   a4: Word,
   a5: Word,
   a6: Word,
   a7: Word,
   a8: Word,
   a9: Word,
   a10: Word,
   a11: Word,
) -> *mut u8 {
   // The jump is written just before `BUILD` is set, all before Discord runs.
   let original = *BUILD.wait();
   // SAFETY: forwards Discord's arguments to the original builder.
   let ret = unsafe { original(out, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11) };
   if !out.is_null()
      && (ACTIVE.load(Ordering::Acquire) || FAVORITES_ACTIVE.load(Ordering::Acquire))
      && let Some(found) = FOUND.get()
   {
      // SAFETY: the builder just built its state in `out`, which its caller
      // owns on this thread.
      let _ = std::panic::catch_unwind(|| unsafe {
         if FAVORITES_ACTIVE.load(Ordering::Acquire) {
            sort_favorites(found, out);
         }
         if ACTIVE.load(Ordering::Acquire) {
            append(found, out);
         }
      });
   }
   ret
}

/// Appends the rows matching an open `:` query to the state at `state`.
///
/// # Safety
///
/// `state` is a live autocomplete state laid out as `found` says, which no
/// other thread touches.
unsafe fn append(found: &Autocomplete, state: *mut u8) {
   // SAFETY: the state is live and its layout is the locator's.
   if !unsafe { colon_state(found, state) } {
      return;
   }
   // SAFETY: the query is a `String` inside the state.
   let Some(query) = (unsafe { query_at(state.add(found.query)) }) else {
      return;
   };
   let rows = matching(&query);
   if rows.is_empty() {
      return;
   }
   let (Some(alloc), Some(dealloc)) = crate::discord::host_allocator() else {
      return;
   };
   // SAFETY: the items are a `Vec` inside the state, from Discord's allocator.
   unsafe { push(found, state.add(found.items), &rows, alloc, dealloc) };
}

/// Whether `state`, at its discriminant and trigger, is an open `:`
/// autocomplete.
///
/// # Safety
///
/// `state` is a live autocomplete state laid out as `found` says.
unsafe fn colon_state(found: &Autocomplete, state: *mut u8) -> bool {
   // SAFETY: an empty state initializes only the discriminant.
   if unsafe { state.cast::<u32>().read_unaligned() } == found.none {
      return false;
   }
   // SAFETY: the returned state is open and the locator bounds its trigger field.
   (unsafe { state.add(found.trigger).cast::<u32>().read_unaligned() }) == u32::from(':')
}

/// The favorite keys of every plugin holding them, lowercased.
fn favorite_keys() -> HashSet<String> {
   FAVORITES
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .flat_map(|set| set.keys.iter().cloned())
      .collect()
}

/// Moves the emoji matching a favorite ahead of the rest in the state's
/// items, keeping Discord's order for both groups.
///
/// # Safety
///
/// `state` is a live autocomplete state laid out as `found` says, which no
/// other thread touches.
unsafe fn sort_favorites(found: &Autocomplete, state: *mut u8) {
   // SAFETY: the state is live and its layout is the locator's.
   if !unsafe { colon_state(found, state) } {
      return;
   }
   let keys = favorite_keys();
   if keys.is_empty() {
      return;
   }
   // SAFETY: the state is live and its layout is the locator's.
   unsafe { reorder(found, state, &keys) };
}

/// Reorders the state's items according to `keys`.
///
/// # Safety
///
/// `state` is a live autocomplete state laid out as `found` says, which no
/// other thread touches.
unsafe fn reorder(found: &Autocomplete, state: *mut u8, keys: &HashSet<String>) {
   let size = found.item_size;
   if size == 0 || size > MAX_ITEM {
      return;
   }
   let vec = unsafe { state.add(found.items) };
   // SAFETY: the items are a `Vec` inside the state, three words.
   let raw = unsafe { read_raw(vec) };
   let (cap, data, len) = (raw.cap, raw.ptr, raw.len);
   if len < 2
      || len > cap
      || cap > MAX_ITEMS
      || (cap > 0 && (data.is_null() || !data.addr().is_multiple_of(ITEM_ALIGN)))
   {
      return;
   }
   let mut favorite = Vec::with_capacity(len);
   let mut any = false;
   for index in 0..len {
      // SAFETY: `index` is inside the Vec's initialized items, whose stride
      // is the locator's item size.
      let item = unsafe { data.add(index * size) };
      // SAFETY: `item` is a live item in the state.
      let is_favorite = unsafe { item_favorite(found, item, keys) };
      any |= is_favorite;
      favorite.push(is_favorite);
   }
   if !any {
      return;
   }
   // Items can hold uninitialized padding, so move them through MaybeUninit
   // bytes rather than typed reads.
   let mut scratch = vec![MaybeUninit::<u8>::uninit(); size];
   let mut write = 0;
   for (read, is_favorite) in favorite.into_iter().enumerate() {
      if !is_favorite {
         continue;
      }
      if write != read {
         // SAFETY: both item offsets are inside the Vec, `scratch` has one
         // item's bytes, and the backward copy moves the initialized prefix
         // into the range the favorite vacates.
         unsafe {
            let item = data.add(read * size);
            let at = data.add(write * size);
            std::ptr::copy(item.cast::<MaybeUninit<u8>>(), scratch.as_mut_ptr(), size);
            std::ptr::copy(
               at.cast::<MaybeUninit<u8>>(),
               at.add(size).cast::<MaybeUninit<u8>>(),
               (read - write) * size,
            );
            std::ptr::copy(scratch.as_ptr(), at.cast::<MaybeUninit<u8>>(), size);
         }
      }
      write += 1;
   }
}

/// Whether `item`'s label or insert names a favorite emoji.
///
/// # Safety
///
/// `item` is a live autocomplete item laid out as `found` says.
unsafe fn item_favorite(
   found: &Autocomplete,
   item: *const u8,
   keys: &HashSet<String>,
) -> bool {
   let [first, second] = found.emoji;
   // SAFETY: the locator bounds the first emoji String inside the item.
   let first = unsafe { text_at(item.add(first)) };
   // SAFETY: the locator bounds the second emoji String inside the item.
   let second = unsafe { text_at(item.add(second)) };
   [first, second]
      .into_iter()
      .flatten()
      .any(|text| names_favorite(text, keys))
}

/// `<:name:id>` or `<a:name:id>`'s name and id.
fn custom_emoji(text: &str) -> Option<(&str, &str)> {
   let inner = text.trim().strip_prefix('<')?.strip_suffix('>')?;
   let inner = inner
      .strip_prefix("a:")
      .or_else(|| inner.strip_prefix(':'))?;
   inner.rsplit_once(':')
}

/// Whether `text`, a label or insert, carries a favorite name or custom emoji
/// id.
fn names_favorite(text: &str, keys: &HashSet<String>) -> bool {
   let text = text.trim();
   if text.is_empty() {
      return false;
   }
   if let Some((name, id)) = custom_emoji(text)
      && (keys.contains(&id.to_lowercase()) || keys.contains(&name.to_lowercase()))
   {
      return true;
   }
   let bare = text
      .strip_prefix(':')
      .and_then(|text| text.strip_suffix(':'))
      .unwrap_or(text);
   keys.contains(&bare.to_lowercase())
}

/// `field` as `str`, bounded by [`MAX_TEXT`].
///
/// # Safety
///
/// `field` is a live `String` inside an item or state of Discord's.
unsafe fn text_at<'a>(field: *const u8) -> Option<&'a str> {
   // SAFETY: the caller's `String`, three words.
   let raw = unsafe { read_raw(field) };
   if raw.len > raw.cap
      || raw.len > MAX_TEXT
      || ((raw.len > 0 || raw.cap > 0) && raw.ptr.is_null())
   {
      return None;
   }
   if raw.len == 0 {
      return Some("");
   }
   // SAFETY: a `String`'s first `len` bytes are initialized and live with it.
   let bytes = unsafe { std::slice::from_raw_parts(raw.ptr, raw.len) };
   std::str::from_utf8(bytes).ok()
}

/// The lowercased text after `:`, when there is any.
///
/// # Safety
///
/// `field` is a live `String`.
unsafe fn query_at(field: *const u8) -> Option<String> {
   // SAFETY: the caller's `String`, three words.
   let raw = unsafe { read_raw(field) };
   if raw.ptr.is_null() || raw.len > raw.cap || raw.len > MAX_QUERY {
      return None;
   }
   // SAFETY: a `String`'s first `len` bytes are initialized and live with it.
   let bytes = unsafe { std::slice::from_raw_parts(raw.ptr, raw.len) };
   let text = std::str::from_utf8(bytes).ok()?;
   let text = text.strip_prefix(':').unwrap_or(text);
   (!text.is_empty()).then(|| text.to_lowercase())
}

/// The rows whose name starts with `query`, at most [`MAX_ROWS`].
fn matching(query: &str) -> Vec<Row> {
   ROWS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .flat_map(|set| &set.rows)
      .filter(|row| row.key.starts_with(query))
      .take(MAX_ROWS)
      .cloned()
      .collect()
}

/// Pushes a mention item per row onto the items `Vec` at `vec`, growing it
/// through Discord's allocator.
///
/// # Safety
///
/// `vec` is a live `Vec` of `found.item_size`-byte items Discord allocated,
/// which no other thread touches.
unsafe fn push(
   found: &Autocomplete,
   vec: *mut u8,
   rows: &[Row],
   alloc: HostAllocFn,
   dealloc: HostDeallocFn,
) {
   let size = found.item_size;
   // SAFETY: the caller's `Vec`, three words.
   let raw = unsafe { read_raw(vec) };
   let (cap, data, len) = (raw.cap, raw.ptr, raw.len);
   if len > cap
      || cap > MAX_ITEMS
      || (cap > 0 && (data.is_null() || !data.addr().is_multiple_of(ITEM_ALIGN)))
   {
      return;
   }
   let total = len + rows.len();
   if total > MAX_ITEMS {
      return;
   }
   let data = if cap >= total {
      data
   } else {
      // SAFETY: the original allocation and its initialized prefix belong to this
      // Vec.
      let Some(grown) = (unsafe { grow(data, cap, len, total, size, alloc, dealloc) }) else {
         return;
      };
      // SAFETY: the header is exclusively borrowed. The new buffer owns its old
      // prefix.
      unsafe {
         vec.cast::<Raw>().write_unaligned(Raw {
            cap: total,
            ptr: grown,
            len,
         });
      }
      grown
   };
   for (index, row) in rows.iter().enumerate() {
      let Some(label) = host_string(&row.name, alloc) else {
         break;
      };
      let Some(insert) = host_string(&row.insert, alloc) else {
         // SAFETY: label has not moved into an item yet.
         unsafe { free_string(label, dealloc) };
         break;
      };
      // SAFETY: the locator reads every owned field off the item's drop glue,
      // and the stride off the builder. Zero leaves the id, color, flags and
      // kind as plain values the drop never frees. Each nullable String and the
      // optional server avatar have a verified absent niche. Publish length
      // only after both owned Strings and every niche are initialized.
      unsafe {
         let next = data.add((len + index) * size);
         next.write_bytes(0, size);
         for &offset in &found.absent {
            next.add(offset).cast::<u64>().write_unaligned(u64::MAX);
         }
         next.add(found.label).cast::<Raw>().write_unaligned(label);
         next.add(found.insert).cast::<Raw>().write_unaligned(insert);
         vec.add(16).cast::<usize>().write_unaligned(len + index + 1);
      }
   }
}

/// A buffer of `total` items holding the first `len` of `data`, which it
/// frees.
///
/// # Safety
///
/// `data` holds `cap` items of `size` bytes from Discord's allocator, `len`
/// of them initialized.
unsafe fn grow(
   data: *mut u8,
   cap: usize,
   len: usize,
   total: usize,
   size: usize,
   alloc: HostAllocFn,
   dealloc: HostDeallocFn,
) -> Option<*mut u8> {
   let bytes = total.checked_mul(size)?;
   // SAFETY: Discord's `__rust_alloc`, which returns null when it fails.
   let grown = unsafe { alloc(bytes, ITEM_ALIGN) };
   if grown.is_null() {
      return None;
   }
   if cap > 0 {
      // SAFETY: the old buffer's `len` items move to the new one, which no
      // longer overlaps it, and the old one goes back with its own layout.
      unsafe {
         std::ptr::copy_nonoverlapping(data, grown, len * size);
         dealloc(data, cap * size, ITEM_ALIGN);
      }
   }
   Some(grown)
}

/// `text` copied to Discord's heap.
fn host_string(text: &str, alloc: HostAllocFn) -> Option<Raw> {
   if text.is_empty() {
      return Some(Raw {
         cap: 0,
         ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(),
         len: 0,
      });
   }
   // SAFETY: Discord's `__rust_alloc`, which returns null when it fails.
   let ptr = unsafe { alloc(text.len(), 1) };
   if ptr.is_null() {
      return None;
   }
   // SAFETY: `ptr` holds `text.len()` fresh bytes.
   unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len()) };
   Some(Raw {
      cap: text.len(),
      ptr,
      len: text.len(),
   })
}

/// # Safety
///
/// `raw` came from [`host_string`] and nothing else holds it.
unsafe fn free_string(raw: Raw, dealloc: HostDeallocFn) {
   if raw.cap > 0 {
      // SAFETY: allocated by Discord's allocator with this size and align.
      unsafe { dealloc(raw.ptr, raw.cap, 1) };
   }
}

/// # Safety
///
/// `field` points at three readable words.
const unsafe fn read_raw(field: *const u8) -> Raw {
   // SAFETY: the live String or Vec has the three-word host layout.
   unsafe { field.cast::<Raw>().read_unaligned() }
}

#[cfg(test)]
mod tests {
   use std::collections::HashSet;

   use super::{
      Autocomplete,
      Raw,
      names_favorite,
      reorder,
   };

   #[test]
   fn favorite_names_and_custom_ids_match() {
      let keys = HashSet::from(["smile".to_owned(), "123456789".to_owned()]);
      assert!(names_favorite(":smile:", &keys));
      assert!(names_favorite("smile", &keys));
      assert!(names_favorite("<:grin:123456789>", &keys));
      assert!(names_favorite("<a:grin:123456789>", &keys));
      assert!(!names_favorite("<:grin:987654321>", &keys));
      assert!(!names_favorite(":sad:", &keys));
   }

   #[test]
   fn favorites_keep_discords_order_and_the_rest_too() {
      const SIZE: usize = 48;
      let labels = [":one:", ":fav1:", ":two:", ":fav2:", ":three:"];
      let inserts = ["one", "fav1", "two", "fav2", "three"];
      let mut data = vec![0u8; labels.len() * SIZE];
      for (index, (label, insert)) in labels.iter().zip(inserts).enumerate() {
         let raw = |text: &str| Raw {
            cap: text.len(),
            ptr: text.as_ptr().cast_mut(),
            len: text.len(),
         };
         // SAFETY: the buffer has room for both three-word Raw values.
         unsafe {
            let item = data.as_mut_ptr().add(index * SIZE);
            item.cast::<Raw>().write_unaligned(raw(label));
            item.add(24).cast::<Raw>().write_unaligned(raw(insert));
         }
      }
      let len = labels.len();
      let mut state = [0u8; 32];
      // SAFETY: the state buffer holds the discriminant, trigger and items Vec
      // the reorder reads.
      unsafe {
         state.as_mut_ptr().cast::<u32>().write_unaligned(1);
         state.as_mut_ptr().add(4).cast::<u32>().write_unaligned(u32::from(':'));
         state.as_mut_ptr().add(8).cast::<Raw>().write_unaligned(Raw {
            cap: len,
            ptr: data.as_mut_ptr(),
            len,
         });
      }
      let found = Autocomplete {
         build: 0,
         state_size: 32,
         none: 0,
         trigger: 4,
         query: 0,
         items: 8,
         item_size: SIZE,
         label: 0,
         insert: 24,
         emoji: [0, 24],
         absent: Vec::new(),
      };
      let keys = HashSet::from(["fav1".to_owned(), "fav2".to_owned()]);
      // SAFETY: the synthetic state and items are live and laid out as found.
      unsafe { reorder(&found, state.as_mut_ptr(), &keys) };
      let mut order = Vec::new();
      for index in 0..len {
         // SAFETY: every item's label still points at a live static string.
         let raw = unsafe {
            data.as_ptr()
               .add(index * SIZE)
               .cast::<Raw>()
               .read_unaligned()
         };
         // SAFETY: `raw` came from the labels above.
         let label = unsafe { std::slice::from_raw_parts(raw.ptr, raw.len) };
         order.push(std::str::from_utf8(label).unwrap());
      }
      assert_eq!(order, [":fav1:", ":fav2:", ":one:", ":two:", ":three:"]);
   }
}

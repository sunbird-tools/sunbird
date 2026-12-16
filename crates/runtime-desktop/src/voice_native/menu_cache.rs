//! Invalidate Phoenix's cached participant menu when the selected ceiling
//! changes.

use std::{
   collections::HashSet,
   hash::BuildHasher,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::voice_native::VoiceNative;

type CacheLookup = unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type CacheDrop = unsafe extern "C" fn(*mut u8);

static CACHE_LOOKUP: OnceLock<CacheLookup> = OnceLock::new();
static CACHE_DROP: OnceLock<CacheDrop> = OnceLock::new();

// No native entry pointers, participant IDs or levels survive the lookup.
// Eviction can only cause an extra rebuild on the next visit.
static SEEN: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
const MAX_MENUS: usize = 1024;

pub(super) fn invalidate() {
   SEEN.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

fn first_visit(seen: &mut HashSet<u64>, cache: usize, key: [u8; 10]) -> bool {
   let id = seen.hasher().hash_one((cache, key));
   if seen.len() == MAX_MENUS && !seen.contains(&id) {
      seen.clear();
   }
   seen.insert(id)
}

#[test]
fn rebuilds_each_menu_once_per_limit_and_bounds_history() {
   let mut seen = HashSet::new();
   let voice = [0; 10];
   let mut stream = voice;
   stream[8] = 1;
   for _ in 0..3 {
      seen.clear();
      for (cache, key) in [(1, voice), (1, stream), (2, voice)] {
         assert!(first_visit(&mut seen, cache, key));
         assert!(!first_visit(&mut seen, cache, key));
      }
   }
   for cache in 0..=MAX_MENUS {
      first_visit(&mut seen, cache, voice);
      assert!(seen.len() <= MAX_MENUS);
   }
}

pub(super) fn install(image: &Image<'static>, found: &VoiceNative) -> Option<()> {
   // SAFETY: this menu call takes a return slot, its entry vector and the
   // participant key. The locator also checks the menu's matching drop call.
   let lookup = unsafe {
      crate::hook_call::<CacheLookup>(
         image,
         found.cache_lookup_call,
         cache_lookup as *const () as usize,
         "native voice menu cache",
      )
   }?;
   CACHE_LOOKUP.set(lookup).ok()?;
   // SAFETY: the located drop function takes the same owned 32-byte cloned
   // `Entity` handle returned by the cache lookup while LRU-retaining the
   // cached entry.
   let drop: CacheDrop = unsafe { std::mem::transmute(found.cache_drop) };
   CACHE_DROP.set(drop).ok()
}

extern "C" fn cache_lookup(out: *mut u8, entries: *mut u8, key: *mut u8) -> *mut u8 {
   let stale = super::VOLUME_MENU.get() && !entries.is_null() && !key.is_null() && {
      // SAFETY: the menu passes a live key. Only the participant and two
      // context bytes are initialized, so never read or write its padding.
      let fields = unsafe { key.cast::<[u8; 10]>().read() };
      first_visit(
         &mut SEEN.lock().unwrap_or_else(PoisonError::into_inner),
         entries as usize,
         fields,
      )
   };
   // SAFETY: the original lookup returns an owned cloned `Entity` handle while
   // LRU-retaining the entry; on a forced miss, `menu`'s insert path drops the
   // stale entry via `retain`.
   let result = unsafe { CACHE_LOOKUP.wait()(out, entries, key) };
   if stale && !out.is_null() {
      // SAFETY: a nonzero tag means the original lookup returned the
      // owned 32-byte element that this menu normally drops at its end.
      unsafe {
         if out.cast::<u32>().read_unaligned() != 0 {
            CACHE_DROP.wait()(out);
            out.cast::<u32>().write_unaligned(0);
         }
      }
   }
   result
}

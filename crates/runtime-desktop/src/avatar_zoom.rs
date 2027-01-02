//! Avatar crop zoom past 200% for the `avatar-zoom-<n>` tweak
//! ([`phoenix_sigs::locate::avatar_zoom`]).
//!
//! The crop tool's "Image scale" slider gets its 1.0 to 2.0 range from a
//! `movabs rax` immediate, and what a drag sets is clamped to a 2.0 constant.
//! Before Discord's threads run, both are turned to the same two floats in
//! fresh memory within reach of the image: the `movabs` into a RIP-relative
//! load padded with a `nop` to the same length, and the clamp's load by its
//! displacement. The block holds 1.0 and 2.0 until a plugin takes the tweak.
//! Taking it only stores a new maximum there, so no code is written while
//! Discord runs. The highest maximum any plugin holds wins, and after the last
//! hold goes it is 2.0 again.

use std::sync::atomic::{
   AtomicU32,
   AtomicUsize,
   Ordering,
};

use phoenix_hook::image::Image;
use phoenix_runtime::Tweak;
use phoenix_sigs::locate::avatar_zoom::{
   self,
   RANGE,
};

/// The `movabs rax, imm64` being replaced, and the `mov rax, [rip+disp32]`
/// with a 3-byte `nop` that replaces it.
const MOVABS_LEN: usize = 10;
const LOAD_LEN: usize = 7;
const LOAD: [u8; 3] = [0x48, 0x8B, 0x05];
const NOP3: [u8; 3] = [0x0F, 0x1F, 0x00];
/// The clamp's `movss xmm, [rip+disp32]`, and where its displacement is.
const MOVSS_LEN: usize = 8;
const MOVSS_DISP: usize = 4;
/// The highest scale in the block, after the lowest.
const MAX_AT: usize = size_of::<f32>();

/// Where the range is, or 0 before [`install`] rewrites the load.
static RANGE_AT: AtomicUsize = AtomicUsize::new(0);

/// Rewrites both loads from [`crate::prepare`], before Discord's
/// threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("avatar_zoom::avatar_zoom", || {
      avatar_zoom::avatar_zoom(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("avatar zoom: {err}, the crop stops at 2 times");
         return;
      },
   };
   let rels = |block: usize| {
      Some((
         rel(found.range + LOAD_LEN, block)?,
         rel(found.limit + MOVSS_LEN, block + MAX_AT)?,
      ))
   };
   let Some(block) = image.alloc_in_reach(size_of::<[f32; 2]>(), |block| rels(block).is_some())
   else {
      log::warn!("avatar zoom: no memory within reach of the crop's code");
      return;
   };
   let Some((range, limit)) = rels(block) else {
      return;
   };
   // SAFETY: `block` is fresh writable memory, aligned to a page, that nothing
   // reads before the loads are rewritten below.
   unsafe { (block as *mut [f32; 2]).write(RANGE) };
   let mut code = [0; MOVABS_LEN];
   code[..3].copy_from_slice(&LOAD);
   code[3..LOAD_LEN].copy_from_slice(&range.to_le_bytes());
   code[LOAD_LEN..].copy_from_slice(&NOP3);
   // The clamp goes first: without it, a wider slider would only stop part of
   // the way along.
   // SAFETY: runs before Discord's threads, and each load reads the same value
   // as before, from the block.
   let written = unsafe {
      image
         .write_code(found.limit + MOVSS_DISP, &limit.to_le_bytes())
         .and_then(|()| image.write_code(found.range, &code))
   };
   if let Err(err) = written {
      log::error!("avatar zoom: {err}");
      return;
   }
   RANGE_AT.store(block, Ordering::Release);
   log::info!("avatar zoom: the crop's range and limit are read from {block:#x}");
}

/// The displacement to `to` of an instruction that ends at `end`, when it fits.
fn rel(end: usize, to: usize) -> Option<i32> {
   let to = i64::try_from(to).ok()?;
   let end = i64::try_from(end).ok()?;
   i32::try_from(to - end).ok()
}

pub fn ready() -> bool {
   RANGE_AT.load(Ordering::Acquire) != 0
}

/// Lets the crop zoom up to the highest of `held`, each a percentage, or to
/// 200 when it is empty.
pub fn set(held: impl IntoIterator<Item = u16>) {
   let block = RANGE_AT.load(Ordering::Acquire);
   if block == 0 {
      return;
   }
   let max = held.into_iter().max().map_or(RANGE[1], |percent| {
      f32::from(percent.clamp(Tweak::MIN_AVATAR_ZOOM, Tweak::MAX_AVATAR_ZOOM)) / 100.0
   });
   // SAFETY: the block lives as long as the process and holds two aligned
   // `f32`s that Discord's loads only read.
   let at = unsafe { AtomicU32::from_ptr((block + MAX_AT) as *mut u32) };
   at.store(max.to_bits(), Ordering::Release);
}

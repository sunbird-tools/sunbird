//! Apple silicon's focused call and tile ABI.

use std::{
   ffi::c_void,
   sync::{
      OnceLock,
      atomic::{AtomicUsize, Ordering},
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::focused_stream::{Arm64Fit, arm64_branch, arm64_fit, arm64_islands};

use super::{
   CodeEdit,
   InstallError,
   MEMBER_STRIP_ORIGINAL,
   MEMBER_STRIP_RETURN,
   SPACER_ORIGINAL,
   STAGE_ORIGINAL,
   Sites,
   arm_spacer,
   capture_member_strip,
   install::Transaction,
   overlays,
   place_tile,
   prepare,
   take_viewport,
};
use crate::gpui::RawAnyElement;

type TileFn = unsafe extern "C" fn(
   *mut RawAnyElement,
   *mut c_void,
   *mut c_void,
   usize,
   usize,
   *mut c_void,
   *mut c_void,
   f32,
   f32,
);

static TILE: OnceLock<TileFn> = OnceLock::new();
static NAME_BOTTOM_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static NAME_BADGE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ZOOM_LIFT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub(super) fn install(image: &Image<'static>, sites: &Sites) -> Result<(), InstallError> {
   if TILE.get().is_some() {
      return Err("focused stream: tile call already installed".into());
   }
   let fit = arm64_fit(image, sites.stage)?;
   let (stage_shim, spacer_shim): (extern "C" fn(), extern "C" fn()) = match fit {
      Arm64Fit::Helper => (stage_shim, spacer_shim),
      Arm64Fit::Inlined => (inlined_stage_shim, inlined_spacer_shim),
   };
   let resume_sites = [
      (
         sites.stage,
         stage_shim,
         &STAGE_ORIGINAL,
         Some(fit.stage_word()),
      ),
      (
         sites.tile.spacer,
         spacer_shim,
         &SPACER_ORIGINAL,
         Some(fit.spacer_word()),
      ),
      (sites.name, name_bottom_shim, &NAME_BOTTOM_ORIGINAL, None),
      (sites.zoom, zoom_lift_shim, &ZOOM_LIFT_ORIGINAL, None),
      (sites.badge, name_badge_shim, &NAME_BADGE_ORIGINAL, None),
      (
         sites.strip.geometry,
         member_strip_shim,
         &MEMBER_STRIP_ORIGINAL,
         Some(0xa943_a7e8),
      ),
   ];
   let site = sites.tile.call_site;
   let [stage, spacer, name, zoom, badge, strip] = resume_sites.map(|(site, ..)| site);
   let base = arm64_islands(image, &[stage, spacer, name, zoom, badge, strip, site])?;
   let mut patches = Vec::with_capacity(resume_sites.len() + 1);
   let mut islands = Vec::new();
   for (site, shim, storage, word) in resume_sites {
      let island = base + islands.len();
      let code = frame_island(image, site, island, shim as *const () as usize, word)?;
      storage.store(island + 24, Ordering::Release);
      let branch =
         arm64_branch(site, island, false).ok_or("focused stream: unreachable frame island")?;
      patches.push(CodeEdit::new(image, site, branch.to_le_bytes().to_vec())?);
      islands.extend(code);
      islands.resize(islands.len().next_multiple_of(64), 0);
   }

   if call_target(image, site) != Some(sites.tile.entry) {
      return Err("focused stream: verified call no longer targets the tile wrapper".into());
   }
   let branch = arm64_branch(site, base + islands.len(), true)
      .ok_or("focused stream: unreachable tile island")?;
   islands.extend(phoenix_hook::arm64::sret_callee(
      tile_detour as *const () as usize,
      None,
   ));
   patches.push(CodeEdit::new(image, site, branch.to_le_bytes().to_vec())?);
   let islands = CodeEdit::new(image, base, islands)?;
   let original = phoenix_hook::image::sret_caller(sites.tile.entry)
      .ok_or("focused stream: could not allocate tile call thunk")?;
   // SAFETY: the verified wrapper uses this signature with x8 moved first.
   let original = unsafe { std::mem::transmute::<usize, TileFn>(original) };
   MEMBER_STRIP_RETURN.store(sites.strip.return_to, Ordering::Release);
   Transaction::run(image, |transaction| {
      transaction.write_islands(islands)?;
      for patch in patches {
         transaction.write(patch)?;
      }
      // The outer installation lock prevents duplicate writers, and the
      // renderer cannot enter until this call-through is ready.
      TILE.set(original)
         .map_err(|_| "focused stream: tile call already installed".to_owned())
   })
}

fn call_target(image: &Image<'_>, site: usize) -> Option<usize> {
   let word = image.read_u32(site)?;
   if word >> 26 != 0b10_0101 {
      return None;
   }
   let delta = i64::from(word & 0x01ff_ffff) - i64::from(word & 0x0200_0000);
   site.checked_add_signed(isize::try_from(delta * 4).ok()?)
}

fn frame_island(
   image: &Image<'static>,
   site: usize,
   island: usize,
   shim: usize,
   instruction: Option<u32>,
) -> Result<Vec<u8>, String> {
   let return_to = site
      .checked_add(4)
      .ok_or("focused stream: invalid resume address")?;
   let target = match instruction {
      Some(word) if image.read_u32(site) == Some(word) => return_to,
      Some(_) => return Err(format!("focused stream: instruction at {site:#x} changed")),
      None => call_target(image, site)
         .filter(|&addr| image.is_code(addr))
         .ok_or_else(|| format!("focused stream: expected a native call at {site:#x}"))?,
   };
   let resume = arm64_branch(island + 36, target, false)
      .ok_or("focused stream: native continuation is out of range")?;
   let mut code = Vec::with_capacity(48);
   let entry = [
      0xa9bf_47f0_u32, // stp x16, x17, [sp, #-16]!
      0x5800_0070,     // ldr x16, [pc, #12]
      0xd61f_0200,     // br x16
      0xd503_201f,     // align the shim pointer
   ];
   code.extend(entry.into_iter().flat_map(u32::to_le_bytes));
   code.extend(shim.to_le_bytes());
   let continuation = [
      0xf940_43f0_u32, // ldr x16, [sp, #0x80]
      0x910b_03ff,     // add sp, sp, #0x2c0
      // Recreate BL's original link register, or replay the verified load.
      instruction.unwrap_or(0x5800_005e), // ldr x30, [pc, #8]
      resume,
   ];
   code.extend(continuation.into_iter().flat_map(u32::to_le_bytes));
   code.extend(return_to.to_le_bytes());
   Ok(code)
}

macro_rules! hook_frame {
   ($invoke:path, $original:path, $($capture:literal),+ $(,)?) => { core::arch::naked_asm!(
      // This is a mid-function hook, so even volatile registers are live.
      "ldp x16, x17, [sp], #16",
      "sub sp, sp, #0x2c0",
      "stp x0, x1, [sp, #0x0]",
      "stp x2, x3, [sp, #0x10]",
      "stp x4, x5, [sp, #0x20]",
      "stp x6, x7, [sp, #0x30]",
      "stp x8, x9, [sp, #0x40]",
      "stp x10, x11, [sp, #0x50]",
      "stp x12, x13, [sp, #0x60]",
      "stp x14, x15, [sp, #0x70]",
      "stp x16, x17, [sp, #0x80]",
      "stp q0, q1, [sp, #0xa0]",
      "stp q2, q3, [sp, #0xc0]",
      "stp q4, q5, [sp, #0xe0]",
      "stp q6, q7, [sp, #0x100]",
      "stp q8, q9, [sp, #0x120]",
      "stp q10, q11, [sp, #0x140]",
      "stp q12, q13, [sp, #0x160]",
      "stp q14, q15, [sp, #0x180]",
      "stp q16, q17, [sp, #0x1a0]",
      "stp q18, q19, [sp, #0x1c0]",
      "stp q20, q21, [sp, #0x1e0]",
      "stp q22, q23, [sp, #0x200]",
      "stp q24, q25, [sp, #0x220]",
      "stp q26, q27, [sp, #0x240]",
      "stp q28, q29, [sp, #0x260]",
      "stp q30, q31, [sp, #0x280]",
      "mrs x16, nzcv",
      "stp x30, x16, [sp, #0x90]",
      $($capture,)+
      "bl {invoke}",
      "ldp x30, x16, [sp, #0x90]",
      "msr nzcv, x16",
      "ldp x0, x1, [sp, #0x0]",
      "ldp x2, x3, [sp, #0x10]",
      "ldp x4, x5, [sp, #0x20]",
      "ldp x6, x7, [sp, #0x30]",
      "ldp x8, x9, [sp, #0x40]",
      "ldp x10, x11, [sp, #0x50]",
      "ldp x12, x13, [sp, #0x60]",
      "ldp x14, x15, [sp, #0x70]",
      "ldp x16, x17, [sp, #0x80]",
      "ldp q0, q1, [sp, #0xa0]",
      "ldp q2, q3, [sp, #0xc0]",
      "ldp q4, q5, [sp, #0xe0]",
      "ldp q6, q7, [sp, #0x100]",
      "ldp q8, q9, [sp, #0x120]",
      "ldp q10, q11, [sp, #0x140]",
      "ldp q12, q13, [sp, #0x160]",
      "ldp q14, q15, [sp, #0x180]",
      "ldp q16, q17, [sp, #0x1a0]",
      "ldp q18, q19, [sp, #0x1c0]",
      "ldp q20, q21, [sp, #0x1e0]",
      "ldp q22, q23, [sp, #0x200]",
      "ldp q24, q25, [sp, #0x220]",
      "ldp q26, q27, [sp, #0x240]",
      "ldp q28, q29, [sp, #0x260]",
      "ldp q30, q31, [sp, #0x280]",
      "adrp x16, {original}@PAGE",
      "ldr x16, [x16, {original}@PAGEOFF]",
      "br x16",
      invoke = sym $invoke,
      original = sym $original,
   ) };
}

#[unsafe(naked)]
extern "C" fn stage_shim() {
   hook_frame!(prepare, STAGE_ORIGINAL,
      "ldr s0, [sp, #0x2fc]",
      "str s0, [sp, #0x2a0]",
      "str s12, [sp, #0x2a4]",
      "str s9, [sp, #0x2a8]",
      "str s15, [sp, #0x2ac]",
      "str s13, [sp, #0x2b0]",
      "add x0, sp, #0x2a0",
      "add x1, sp, #0x3a4",
      "add x2, sp, #0x3a8",
      "mov x3, x21",
   );
}

#[unsafe(naked)]
extern "C" fn spacer_shim() {
   hook_frame!(arm_spacer, SPACER_ORIGINAL, "add x0, sp, #0x3a4", "add x1, sp, #0x3ac");
}

#[unsafe(naked)]
extern "C" fn inlined_stage_shim() {
   hook_frame!(prepare, STAGE_ORIGINAL,
      "ldr s0, [sp, #0x31c]", // original sp+0x5c
      "str s0, [sp, #0x2a0]",
      "str s13, [sp, #0x2a4]",
      "str s9, [sp, #0x2a8]",
      "str s11, [sp, #0x2ac]",
      "str s12, [sp, #0x2b0]",
      "add x0, sp, #0x2a0",
      "add x1, sp, #0x2ec", // original sp+0x2c
      "add x2, sp, #0x180", // saved s14, replayed to the row top slot
      "mov x3, x22",
   );
}

#[unsafe(naked)]
extern "C" fn inlined_spacer_shim() {
   hook_frame!(arm_spacer, SPACER_ORIGINAL, "add x0, sp, #0x2ec", "add x1, sp, #0x3f4");
}

#[unsafe(naked)]
extern "C" fn member_strip_shim() {
   hook_frame!(capture_member_strip, MEMBER_STRIP_ORIGINAL,
      "ldr x0, [x29, #8]",
      "ldr x1, [sp, #0x300]",
      "ldr x2, [sp, #0x308]",
      "cmn x2, #1",
      "cset w2, ne",
      "add x3, sp, #0x330",
   );
}

#[unsafe(naked)]
extern "C" fn name_bottom_shim() {
   hook_frame!(overlays::move_name, NAME_BOTTOM_ORIGINAL, "ldr x1, [sp]", "add x0, sp, #0xa0");
}

#[unsafe(naked)]
extern "C" fn name_badge_shim() {
   hook_frame!(overlays::place_name, NAME_BADGE_ORIGINAL, "ldr x0, [sp]");
}

#[unsafe(naked)]
extern "C" fn zoom_lift_shim() {
   hook_frame!(overlays::place_zoom, ZOOM_LIFT_ORIGINAL, "ldr x1, [sp]", "add x0, sp, #0xa0");
}

unsafe extern "C" fn tile_detour(
   sret: *mut RawAnyElement,
   tile: *mut c_void,
   state: *mut c_void,
   mode: usize,
   flags: usize,
   window: *mut c_void,
   cx: *mut c_void,
   width: f32,
   height: f32,
) {
   let Some(original) = TILE.get() else {
      return;
   };
   let viewport = take_viewport();
   let (width, height) = viewport.map_or((width, height), |view| (view.rect.width, view.rect.height));
   let render = || {
      // SAFETY: the detour has Phoenix's ABI and forwards its live arguments.
      unsafe { original(sret, tile, state, mode, flags, window, cx, width, height) };
   };
   overlays::render_tile(viewport, render);
   if let Some(viewport) = viewport {
      // SAFETY: the builder initialized its AnyElement output.
      unsafe { place_tile(sret, viewport) };
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   static TEST_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

   core::arch::global_asm!(
      ".section __TEXT,__call_hook_test,regular,pure_instructions",
      ".p2align 14",
      ".globl _sunbird_call_hook_test",
      "_sunbird_call_hook_test:",
      "mov x16, #0x1234",
      "mov x17, #0xface",
      "nop",
      "eor x0, x16, x17",
      "ret",
      ".p2align 3",
      ".space 48",
      ".p2align 14",
      ".text",
   );

   extern "C" fn capture() {}

   #[unsafe(naked)]
   extern "C" fn shim() {
      hook_frame!(
         capture,
         TEST_ORIGINAL,
         "mov x16, #0x5678",
         "mov x17, #0xffff"
      );
   }

   #[test]
   fn mid_function_hook_preserves_both_arm64_scratch_registers() {
      unsafe extern "C" {
         fn sunbird_call_hook_test() -> u64;
      }
      let entry = sunbird_call_hook_test as *const () as usize;
      let site = entry + 8;
      let island = entry + 24;
      // SAFETY: the current executable stays mapped for the process lifetime.
      let modules = unsafe { Image::loaded() };
      let image = modules.iter().find(|image| image.is_code(entry)).unwrap();
      let code = frame_island(
         image,
         site,
         island,
         shim as *const () as usize,
         Some(0xd503_201f),
      )
      .unwrap();
      let branch = arm64_branch(site, island, false).unwrap().to_le_bytes();
      TEST_ORIGINAL.store(island + 24, Ordering::Release);
      let outcome = Transaction::run(image, |transaction| {
         transaction.write_islands(CodeEdit::new(image, island, code)?)?;
         transaction.write(CodeEdit::new(image, site, branch.to_vec())?)?;
         // SAFETY: the fixture has no inputs and only this test calls it.
         assert_eq!(unsafe { sunbird_call_hook_test() }, 0x1234 ^ 0xface);
         Err("exercise rollback".to_owned())
      });
      assert!(matches!(outcome, Err(InstallError::Unavailable(ref error)) if error == "exercise rollback"));
      assert_eq!(image.read_u32(site), Some(0xd503_201f));
   }
}

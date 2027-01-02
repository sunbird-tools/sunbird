//! The avatar crop tool's zoom range, which `avatar-zoom-<n>` widens.
//!
//! Two places hold a new avatar's crop to 2 times. `discord-desktop-app-api`'s
//! image crop builds its "Image scale" slider with a range of 1.0 to 2.0
//! written as one `movabs rax` immediate, which it then stores to the slider's
//! frame. A drag of it goes to `libdiscord_media`'s image crop, which clamps
//! the scale to the same 1.0 and 2.0, the 2.0 loaded from a constant. The
//! slider's range alone would only make the knob stop part of the way along.
//!
//! Both are found by byte patterns. The range's are from 2.0.101686 for Windows
//! and 2.0.102043 for Linux, which keeps the slider under `rsp`, and must have
//! the slider's 0.025 step after it. The clamp's hold from 2.0.101652, and must
//! load a 2.0. Each must match once, so a build that moved any of them reports
//! the miss instead of patching something else.

use phoenix_hook::{
   image::Format,
   pattern::Pattern,
};

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
};

/// Why a macOS build reports no range: no pattern was taken from its code.
pub const NOT_ON_MAC: &str = "Windows and Linux only";
/// Why an arm64 build reports none.
pub const X86_ONLY: &str = "arm64 not supported yet";

/// The name of the slider whose range is found here. Builds before it, such as
/// 2.0.101652, make their zoom slider another way.
pub const SLIDER: &[u8] = b"image-crop-zoom-slider";

/// The slider's lowest and highest scale.
pub const RANGE: [f32; 2] = [1.0, 2.0];

/// `movabs rax, {1.0, 2.0}`, then `mov [rbp+0x88], rax`.
const RANGE_LOAD: Pattern = Pattern::new("48 B8 00 00 80 3F 00 00 00 40 48 89 85 88 00 00 00");
/// `mov dword [rbp+0x90], 0.025`, the slider's step.
const STEP: Pattern = Pattern::new("C7 85 90 00 00 00 CD CC CC 3C");
/// `movabs rax, {1.0, 2.0}`, then `mov [rsp+0x130], rax`.
const RANGE_LOAD_LINUX: Pattern =
   Pattern::new("48 B8 00 00 80 3F 00 00 00 40 48 89 84 24 30 01 00 00");
/// `mov dword [rsp+0x138], 0.025`, the slider's step.
const STEP_LINUX: Pattern = Pattern::new("C7 84 24 38 01 00 00 CD CC CC 3C");
/// How far past the range the step may be stored.
const STEP_WITHIN: usize = 0x100;

/// `maxss xmm0, xmm1`, `movss xmm4, [rip+2.0]`, `minss xmm4, xmm0`, then the
/// image's width and height from `rcx`, each times the scale in `xmm4`.
const LIMIT: Pattern = Pattern::new(
   "F3 0F 5F C1 F3 0F 10 25 ?? ?? ?? ?? F3 0F 5D E0 F3 0F 10 51 08 F3 0F 59 D4 F3 0F 10 69 0C F3 \
    0F 59 EC",
);
/// The same with the scale in `xmm0` and the image in `rdi`.
const LIMIT_LINUX: Pattern = Pattern::new(
   "F3 0F 5F C8 F3 0F 10 25 ?? ?? ?? ?? F3 0F 5D E1 F3 0F 10 57 08 F3 0F 59 D4 F3 0F 10 6F 0C F3 \
    0F 59 EC",
);
/// From the start of either to its `movss`.
const LIMIT_LOAD: usize = 4;

/// What stops the crop at 2 times.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AvatarZoom {
   /// The `movabs` that loads the slider's range, 10 bytes long.
   pub range: usize,
   /// The `movss xmm, [rip+disp32]` that loads the highest scale, 8 bytes long
   /// with its displacement last.
   pub limit: usize,
}

pub fn avatar_zoom(ix: &Index<'_>) -> Found<AvatarZoom> {
   Ok(AvatarZoom {
      range: range_load(ix)?,
      limit: limit_load(ix)?,
   })
}

fn limit_load(ix: &Index<'_>) -> Found<usize> {
   let pattern = match ix.image.format {
      Format::Elf => LIMIT_LINUX,
      Format::Pe | Format::MachO => LIMIT,
   };
   let at = crate::only(ix.image.scan(pattern), "avatar crop zoom limit")? + LIMIT_LOAD;
   let value = ix
      .image
      .read_u32(at + 4)
      .and_then(|rel| (at + 8).checked_add_signed(rel.cast_signed() as isize))
      .and_then(|constant| ix.image.read_u32(constant))
      .map(f32::from_bits);
   if value != Some(RANGE[1]) {
      return Err(format!("avatar zoom: the limit at {at:#x} is {value:?}"));
   }
   Ok(at)
}

fn range_load(ix: &Index<'_>) -> Found<usize> {
   let (load, step) = match ix.image.format {
      Format::Pe => (RANGE_LOAD, STEP),
      Format::Elf => (RANGE_LOAD_LINUX, STEP_LINUX),
      Format::MachO => return Err(NOT_ON_MAC.to_owned()),
   };
   if ix.isa == Isa::Aarch64 {
      return Err(X86_ONLY.to_owned());
   }
   let at = crate::only(ix.image.scan(load), "avatar crop zoom range")?;
   let after = ix
      .image
      .read(at, STEP_WITHIN)
      .ok_or_else(|| format!("avatar zoom: {at:#x} is unmapped"))?;
   if step.find_in(after).is_empty() {
      return Err(format!("avatar zoom: no 0.025 step after {at:#x}"));
   }
   Ok(at)
}

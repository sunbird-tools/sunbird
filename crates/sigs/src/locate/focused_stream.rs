//! Finds the inline call and stream renderers across desktop Phoenix builds.
//!
//! These accessibility IDs live in the Rust UI code on macOS, Windows, and
//! Linux. A locator fails closed when an ID disappears or stops identifying a
//! unique renderer.

use phoenix_hook::{arm64, image::Format};

use crate::{
   Found,
   index::{Func, Index, Isa, Op},
};

#[cfg(desktop_locators)]
use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize)]
pub struct InlinePath {
   pub spacer:    usize,
   pub call_site: usize,
   pub entry:     usize,
   pub return_to: usize,
}

/// Where the ARM64 focused renderer keeps its fit results.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm64Fit {
   Helper,
   Inlined,
}

#[cfg(desktop_locators)]
impl Arm64Fit {
   #[must_use]
   pub const fn stage_word(self) -> u32 {
      match self {
         Self::Helper => 0xbd40_3fe0,  // ldr s0, [sp, #0x3c]
         Self::Inlined => 0xbd01_33ee, // str s14, [sp, #0x130]
      }
   }

   #[must_use]
   pub const fn spacer_word(self) -> u32 {
      match self {
         Self::Helper => 0xbd40_e7e0,  // ldr s0, [sp, #0xe4]
         Self::Inlined => 0xbd40_2fe0, // ldr s0, [sp, #0x2c]
      }
   }
}

#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize)]
pub struct MemberStripPath {
   pub geometry:  usize,
   pub return_to: usize,
}

/// Whether the runtime has a focused call adapter for this binary.
#[must_use]
pub const fn supports_platform(isa: Isa, format: Format) -> bool {
   matches!(
      (isa, format),
      (Isa::Aarch64, Format::MachO)
         | (Isa::X86_64 { win64: true }, Format::Pe)
         | (Isa::X86_64 { win64: false }, Format::Elf)
   )
}

/// Geometry immediately before the focused member strip iterates its tiles.
/// The guards cover the saved caller, tile dimensions, and item count slots.
#[cfg(desktop_locators)]
pub fn member_strip_path(ix: &Index<'_>) -> Found<MemberStripPath> {
   let strip = ix.literal(b"focused-strip-tiles").one("focused member strip renderer")?;
   let (prefix, shape): (&[u8], &[u8]) = match ix.isa {
      Isa::Aarch64 => (
         &[0xfd, 0x7b, 0x06, 0xa9, 0xfd, 0x83, 0x01, 0x91, 0xff, 0x43, 0x07, 0xd1],
         &[0xe1, 0x03, 0x0f, 0x2d, 0xe8, 0xa7, 0x43, 0xa9,
           0x09, 0x15, 0x09, 0x8b, 0xea, 0xc3, 0x00, 0x91,
           0x4a, 0x61, 0x00, 0x91, 0xeb, 0x27, 0x40, 0xf9],
      ),
      Isa::X86_64 { win64: true } => (
         &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
           0x48, 0x81, 0xec, 0x28, 0x02, 0x00, 0x00, 0x48, 0x8d, 0xac, 0x24, 0x80, 0x00, 0x00, 0x00],
         &[0xf3, 0x0f, 0x11, 0x40, 0x04, 0x48, 0x8d, 0x4d, 0x48, 0x4c, 0x8b, 0x41, 0xf0,
           0x4c, 0x8b, 0x49, 0xf8, 0x49, 0xc1, 0xe1, 0x05],
      ),
      Isa::X86_64 { win64: false } => (
         &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53,
           0x48, 0x81, 0xec, 0xe8, 0x01, 0x00, 0x00],
         &[0xf3, 0x0f, 0x11, 0x40, 0x04, 0x48, 0x8d, 0x8c, 0x24, 0x38, 0x01, 0x00, 0x00,
           0x48, 0x8b, 0x51, 0xf0, 0x48, 0x8b, 0x79, 0xf8, 0x48, 0xc1, 0xe7, 0x05],
      ),
      _ => return Err("no member strip geometry adapter for this ISA".to_owned()),
   };
   let (prefix_offset, write_size) = match ix.isa {
      Isa::Aarch64 => (12, 4),
      _ => (0, 5),
   };
   if ix.image.read(strip.start + prefix_offset, prefix.len()) != Some(prefix) {
      return Err("member strip call frame changed".to_owned());
   }
   let body = ix.image.read(strip.start, strip.size()).ok_or("member strip code unavailable")?;
   let mut candidates = body.windows(shape.len()).enumerate().filter(|(_, bytes)| *bytes == shape);
   let (offset, _) = candidates.next().ok_or("member strip geometry changed")?;
   if candidates.next().is_some() {
      return Err("member strip geometry matched more than once".to_owned());
   }
   let geometry = strip.start + offset + write_size;

   let layout = call_layout(ix)?;
   let return_to = if matches!(ix.isa, Isa::X86_64 { win64: false }) {
      // Linux dispatches the strip through the GOT. The verified continuation
      // restores two arguments and reads the row's Y in the focused renderer.
      let continuation = [
         0x48, 0x83, 0xc4, 0x10, 0x48, 0x8d, 0xbc, 0x24, 0xe0, 0, 0, 0,
         0xf3, 0x0f, 0x10, 0x44, 0x24, 0x34,
      ];
      let body = ix
         .image
         .read(layout.start, layout.size())
         .ok_or("focused layout code unavailable")?;
      let mut sites =
         body
            .windows(6 + continuation.len())
            .enumerate()
            .filter_map(|(offset, op)| {
               let site = layout.start + offset;
               (op[6..] == continuation
                  && phoenix_hook::x86::call_target(ix.image, op, site) == Some((6, strip.start)))
               .then_some(site + 6)
            });
      sites.next().filter(|_| sites.next().is_none())
   } else {
      let steps = layout.steps();
      let mut calls = steps.windows(2).filter(|pair| {
         matches!(pair[0].op, Op::Call(addr) if addr == strip.start)
      });
      let first = calls.next().map(|pair| pair[1].at);
      first.filter(|_| calls.next().is_none())
   }.ok_or("focused call did not identify the member strip caller")?;
   Ok(MemberStripPath { geometry, return_to })
}

/// The main inline stream's spacer and tile call.
///
/// The same builder is also used by other tiles, and the inputs have been rounded or
/// scaled since the fitting pass, so neither the builder nor its size is an id.
#[cfg(desktop_locators)]
pub fn inline_path(ix: &Index<'_>) -> Found<InlinePath> {
   let layout = call_layout(ix)?;
   let stage = geometry_ready(ix)?;
   let tile = call_tile_builder(ix)?.start;
   let arm64_spacer;
   let spacer_load: &[u8] = match ix.isa {
      Isa::Aarch64 => {
         arm64_spacer = arm64_fit(ix.image, stage)?.spacer_word().to_le_bytes();
         &arm64_spacer
      },
      Isa::X86_64 { win64: true } => &[0xf3, 0x0f, 0x10, 0x8d, 0xec, 0x02, 0x00, 0x00],
      Isa::X86_64 { win64: false } => &[0xf3, 0x0f, 0x10, 0x44, 0x24, 0x4c],
      _ => return Err("no inline stream adapter for this ISA".to_owned()),
   };
   let steps = layout.steps();
   let mut matches = Vec::new();
   for spacer in steps.iter().filter(|step| step.at > stage) {
      if ix.image.read(spacer.at, spacer_load.len()) != Some(spacer_load) {
         continue;
      }
      // The spacer is built just before a call through two small wrappers.
      // Require that chain to end at the accessibility-marked tile builder.
      for pair in steps.windows(2).filter(|pair| {
         pair[0].at > spacer.at && pair[0].at - spacer.at <= 0xa0
      }) {
         let Op::Call(entry) = pair[0].op else { continue };
         if leads_to_tile(ix, entry, tile) {
            matches.push(InlinePath {
               spacer: spacer.at,
               call_site: pair[0].at,
               entry,
               return_to: pair[1].at,
            });
         }
      }
   }
   match matches.as_slice() {
      [path] => {
         verify_abi(ix.image, ix.isa, stage, *path)?;
         if ix.isa == Isa::Aarch64 {
            let name = name_bottom(ix)?;
            arm64_islands(
               ix.image,
               &[
                  stage,
                  path.spacer,
                  name,
                  zoom_lift(ix)?,
                  name_badge_after(ix, name)?,
                  member_strip_path(ix)?.geometry,
                  path.call_site,
               ],
            )?;
         }
         Ok(*path)
      },
      _ => Err(format!("primary inline stream path matched {} times", matches.len())),
   }
}

#[cfg(desktop_locators)]
fn leads_to_tile(ix: &Index<'_>, entry: usize, tile: usize) -> bool {
   let small_wrapper = |addr| ix.function(addr).filter(|func| {
      func.start == addr && func.size() <= 0x400
   });
   small_wrapper(entry).is_some_and(|wrapper| wrapper.calls().into_iter().any(|callee| {
      callee == tile || small_wrapper(callee).is_some_and(|inner| inner.calls().contains(&tile))
   }))
}

pub fn call_layout<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   ix.literal(b"focused-strip-popout")
      .one("focused call layout renderer")
}

/// The zoomed picture used by a focused stream and by its pop-out viewer.
/// Both IDs must still be loaded by the same renderer after a Phoenix update.
pub fn zoom_picture<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   let picture = ix
      .literal(b"stream-zoom-picture")
      .one("stream zoom picture renderer")?;
   let scale = ix
      .literal(b"stream-zoom-scale")
      .one("stream zoom scale renderer")?;
   if picture.start != scale.start {
      return Err("stream zoom picture and scale moved to different renderers".to_owned());
   }
   Ok(picture)
}

/// The call tile applies its animated lift to the native zoom panel.
pub fn zoom_lift(ix: &Index<'_>) -> Found<usize> {
   let tile = call_tile_builder(ix)?;
   let lift = ix.literal(b"stream-zoom-lift")
      .filter(|func| func.start == tile.start)
      .one("call tile zoom lift")?;
   // Linux hands the animation scalar to the stream overlay child, which
   // scales it and makes the same bottom margin call as the other builds.
   let renderer = if matches!(ix.isa, Isa::X86_64 { win64: false }) {
      stream_overlay(ix)?
   } else {
      lift
   };
   let arm64_overlay;
   let renderers: &[Func<'_>] = if ix.isa == Isa::Aarch64 {
      // Newer Apple silicon builds style the zoom panel beside the name,
      // where Linux already does it. Validate the same native margin setter.
      arm64_overlay = [renderer, stream_overlay(ix)?];
      &arm64_overlay
   } else {
      std::slice::from_ref(&renderer)
   };
   let mut matches: Vec<_> = renderers.iter().flat_map(Func::steps).filter_map(|step| {
      let Op::Call(setter) = step.op else { return None };
      let is_lift = match ix.isa {
         Isa::Aarch64 => arm64_zoom_input(ix, lift.start, &step)
            && ix.image.read_u32(setter + 0x20) == Some(0x1e26_0108)
            && ix.image.read_u32(setter + 0x24) == Some(0xd360_7d08)
            && ix.image.read_u32(setter + 0x28) == Some(0xf901_1408),
         Isa::X86_64 { win64: true } => {
            ix.image.read(step.at - 4, 4) == Some(&[0x41, 0x0f, 0x28, 0xd1][..])
               && ix.image.read(setter + 0x2b, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xf1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0x28, 2, 0, 0,
               ][..])
         },
         Isa::X86_64 { win64: false } => {
            ix.image.read(step.at - 3, 3) == Some(&[0x0f, 0x28, 0xc1][..])
               && ix.image.read(setter + 0x1f, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xc1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0x28, 2, 0, 0,
               ][..])
         },
         _ => false,
      };
      is_lift.then_some(step.at)
   }).collect();
   matches.sort_unstable();
   matches.dedup();
   match matches.as_slice() {
      [site] => Ok(*site),
      _ => Err(format!("stream zoom lift setter matched {} times", matches.len())),
   }
}

fn arm64_zoom_input(ix: &Index<'_>, tile: usize, step: &crate::index::Step) -> bool {
   let image = ix.image;
   if ix.function(step.at).is_some_and(|renderer| renderer.start == tile) {
      return image.read_u32(step.at - 8) == Some(0x1e20_0960); // fmul s0, s11, s0
   }

   // The overlay passes its own Div in x0 and the scaled animation value in
   // s0. The outliner moved the x0/x8 address setup to a leaf helper.
   if image.read_u32(step.at - 12) != Some(0x1e20_0920) // fmul s0, s9, s0
      || image.read_u32(step.at - 8) != Some(0x911d_83f6) // add x22, sp, #0x760
   {
      return false;
   }
   let site = step.at - 4;
   let Some(branch) = image.read_u32(site) else { return false };
   let arm64::Insn::Bl { target } = arm64::decode(branch, site) else {
      return false;
   };
   arm64_words(image, target, &[0x9111_03e8, 0x911d_83e0, 0xd65f_03c0])
}

/// The name badge's bottom inset setter in the call stream overlay.
pub fn name_bottom(ix: &Index<'_>) -> Found<usize> {
   let overlay = stream_overlay(ix)?;
   let mut matches = Vec::new();
   let children = overlay.calls().into_iter().filter_map(|entry| ix.function(entry));
   for div in std::iter::once(overlay).chain(children) {
      for step in div.steps() {
         let Op::Call(style) = step.op else { continue };
         let is_bottom = match ix.isa {
            Isa::Aarch64 => ix.image.read_u32(style + 0x20) == Some(0x1e26_0108)
               && ix.image.read_u32(style + 0x24) == Some(0xd360_7d08)
               && ix.image.read_u32(style + 0x28) == Some(0xf900_ec08),
            Isa::X86_64 { win64: false } => {
               ix.image.read(step.at - 3, 3) == Some(&[0x0f, 0x28, 0xc1][..])
                  && ix.image.read(style + 0x1f, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xc1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0xd8, 1, 0, 0,
               ][..])
            },
            Isa::X86_64 { win64: true } => {
               ix.image.read(step.at - 3, 3) == Some(&[0x0f, 0x28, 0xd7][..])
                  && ix.image.read(style + 0x2b, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xf1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0xd8, 1, 0, 0,
               ][..])
            },
            _ => false,
         };
         if is_bottom {
            matches.push(step.at);
         }
      }
   }
   matches.sort_unstable();
   matches.dedup();
   match matches.as_slice() {
      [site] => Ok(*site),
      _ => Err(format!("stream name bottom setter matched {} times", matches.len())),
   }
}

/// The badge's own margin setter, before the name and zoom become siblings
/// in the outer stream overlay row.
pub fn name_badge(ix: &Index<'_>) -> Found<usize> {
   name_badge_after(ix, name_bottom(ix)?)
}

/// Locates the inner badge after a previously verified outer inset setter.
pub fn name_badge_after(ix: &Index<'_>, bottom: usize) -> Found<usize> {
   let renderer = ix.function(bottom).ok_or("missing stream name renderer")?;
   let mut matches = renderer.steps().into_iter().filter_map(|step| {
      let Op::Call(setter) = step.op else { return None };
      if step.at <= bottom || step.at - bottom > 0x200 {
         return None;
      }
      let margin_right = match ix.isa {
         Isa::Aarch64 => ix.image.read_u32(step.at - 4) == Some(0x4ea8_1d00)
            && ix.image.read_u32(setter + 0x20) == Some(0x1e26_0108)
            && ix.image.read_u32(setter + 0x24) == Some(0xd360_7d08)
            && ix.image.read_u32(setter + 0x28) == Some(0xf901_1008),
         Isa::X86_64 { win64: true } => {
            ix.image.read(step.at - 3, 3) == Some(&[0x0f, 0x28, 0xd6][..])
               && ix.image.read(setter + 0x2b, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xf1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0x20, 2, 0, 0,
               ][..])
         },
         Isa::X86_64 { win64: false } => {
            ix.image.read(step.at - 6, 6) == Some(&[0xf3, 0x0f, 0x10, 0x44, 0x24, 8][..])
               && ix.image.read(setter + 0x1f, 15) == Some(&[
                  0x66, 0x0f, 0x7e, 0xc1, 0x48, 0xc1, 0xe1, 0x20,
                  0x48, 0x89, 0x88, 0x20, 2, 0, 0,
               ][..])
         },
         _ => false,
      };
      margin_right.then_some(step.at)
   });
   match (matches.next(), matches.next()) {
      (Some(site), None) => Ok(site),
      _ => Err("stream badge margin setter is missing or ambiguous".to_owned()),
   }
}

fn stream_overlay<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   ix.literal(b"stream-options-sr-{}-{}").one("stream tile overlay renderer")
}

/// The call tile builder in the focused call layout.
///
/// Phoenix includes an older tile with this label, so require the builder to sit beside the
/// focused layout's renderer instead of accepting either copy.
pub fn call_tile_builder<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   let layout = call_layout(ix)?;
   ix.literal(b"CALL_TILE_A11Y_LABEL_STREAM")
      .filter(|func| func.start > layout.start && func.start - layout.start < 0x20000)
      .one("focused call tile builder")
}

/// The stream video tile rendered inside a call.
pub fn tile_video_ready<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   ix.literal(b"stream-tile-video-ready")
      .one("call stream video tile renderer")
}

/// The first instruction after Phoenix calculates the usable height and fitted size.
///
/// The layout's incoming height still
/// includes call chrome, so a hook at its entry would enlarge the tile too
/// far. macOS and Windows call a small geometry helper; Linux inlines it.
/// Constrain the search to the focused call layout and verify its surrounding
/// instruction shape, failing closed if a compiler update changes that shape.
#[cfg(desktop_locators)]
pub fn geometry_ready(ix: &Index<'_>) -> Found<usize> {
   let layout = call_layout(ix)?;
   let steps = layout.steps();
   let mut sites = Vec::new();
   if ix.isa == Isa::Aarch64 {
      sites.extend(steps.iter().filter_map(|step| {
         (arm64_fit(ix.image, step.at) == Ok(Arm64Fit::Inlined)).then_some(step.at)
      }));
   }
   for (i, step) in steps.iter().enumerate() {
      if !matches!(step.op, Op::Imm { value: 2, .. }) {
         continue;
      }
      match ix.isa {
         Isa::Aarch64 => {
            // The helper's five floats are ready just after the call. The
            // selection of stream layout mode 2 follows a few comparisons.
            let Some((call_index, callee)) = i.checked_sub(5).and_then(|start| {
               steps[start..i].iter().enumerate().find_map(|(j, before)| {
                  let Op::Call(callee) = before.op else {
                     return None;
                  };
                  Some((start + j, callee))
               })
            }) else {
               continue;
            };
            let Some(helper) = ix.function(callee) else {
               continue;
            };
            if !(100..=500).contains(&helper.size()) || !helper.calls().is_empty() {
               continue;
            }
            if call_index + 5 != i {
               continue;
            }
            let ready = steps[call_index + 1].at;
            if arm64_fit(ix.image, ready) == Ok(Arm64Fit::Helper) {
               sites.push(ready);
            }
         },
         Isa::X86_64 { win64: true } => {
            let Some(before) = i.checked_sub(1).and_then(|j| steps.get(j)) else {
               continue;
            };
            let Op::Call(callee) = before.op else {
               continue;
            };
            let Some(helper) = ix.function(callee) else {
               continue;
            };
            if !(200..=700).contains(&helper.size()) {
               continue;
            }
            sites.push(step.at);
         },
         Isa::X86_64 { win64: false } => {
            // The Linux compiler writes the fit outputs in the caller's frame.
            if i < 8 || !linux_fit_outputs(ix.image, &steps[i - 8..i]) {
               continue;
            }
            sites.push(step.at);
         },
         _ => {},
      }
   }
   match sites.as_slice() {
      [site] => Ok(*site),
      _ => Err(format!(
         "focused geometry ready site matched {} times",
         sites.len()
      )),
   }
}

#[cfg(desktop_locators)]
fn linux_fit_outputs(image: &phoenix_hook::image::Image<'_>, steps: &[crate::index::Step]) -> bool {
   use Register::{RSP, XMM0, XMM1, XMM2};

   // (frame slot, scalar register, is store), in program order.
   let operands = [
      (0xa4, XMM0, true),
      (0x48, XMM0, false),
      (0xa8, XMM0, true),
      (0x4c, XMM0, false),
      (0xac, XMM0, true),
      (0x34, XMM2, true),
      (0xb0, XMM2, true),
      (0xb4, XMM1, true),
   ];
   steps.len() == operands.len()
      && steps
         .iter()
         .zip(operands)
         .all(|(step, (slot, register, store))| {
            let Some(bytes) = image.read(step.at, 15) else {
               return false;
            };
            let insn = Decoder::with_ip(64, bytes, step.at as u64, DecoderOptions::NONE).decode();
            let (memory, scalar) = if store { (0, 1) } else { (1, 0) };
            insn.mnemonic() == Mnemonic::Movss
               && insn.op_kind(memory) == OpKind::Memory
               && insn.op_register(scalar) == register
               && insn.memory_base() == RSP
               && insn.memory_index() == Register::None
               && insn.memory_displacement64() == slot
         })
}

/// Checks the native call frame and wrapper ABI used by the adapter.
#[cfg(desktop_locators)]
pub fn verify_abi(
   image: &phoenix_hook::image::Image<'_>,
   isa: Isa,
   stage: usize,
   path: InlinePath,
) -> Found<()> {
   if stage < 0x600 || path.return_to < 0x18 {
      return Err("focused call addresses out of range".to_owned());
   }
   match isa {
      Isa::Aarch64 => verify_arm64_abi(image, stage, path),
      Isa::X86_64 { win64 } => verify_x86_abi(image, stage, path, win64),
      Isa::Thumb2 => Err("no focused call ABI for this ISA".to_owned()),
   }
}

/// Verified zero padding in the mapped Mach-O header, before its first
/// section. Each adapter branch island occupies one 64-byte slot here.
#[cfg(desktop_locators)]
pub fn arm64_islands(image: &phoenix_hook::image::Image<'_>, sites: &[usize; 7]) -> Found<usize> {
   let padding = image
      .mach_text_padding
      .as_ref()
      .ok_or("missing Mach-O text padding")?;
   let span = sites.len() * 64;
   let start = (padding.end & !7)
      .checked_sub(span)
      .filter(|&start| start >= padding.start)
      .ok_or("Mach-O text padding is too small for focused call islands")?;
   let bytes = image
      .read(start, span)
      .ok_or("unmapped Mach-O text padding")?;
   if bytes.iter().any(|&byte| byte != 0) {
      return Err("Mach-O text padding is occupied".to_owned());
   }
   for (i, &site) in sites.iter().enumerate() {
      let island = start + i * 64;
      let word = image
         .read_u32(site)
         .ok_or("unmapped focused call hook site")?;
      let resumed = if word >> 26 == 0b10_0101 {
         let delta = i64::from(word & 0x01ff_ffff) - i64::from(word & 0x0200_0000);
         site
            .checked_add_signed(isize::try_from(delta * 4).map_err(|err| err.to_string())?)
            .ok_or("invalid ARM call target")?
      } else {
         site + 4
      };
      if arm64_branch(site, island, false).is_none()
         || arm64_branch(island + 36, resumed, false).is_none()
      {
         return Err("focused call is out of range of Mach-O text padding".to_owned());
      }
   }
   Ok(start)
}

#[cfg(desktop_locators)]
#[must_use]
pub fn arm64_branch(from: usize, to: usize, link: bool) -> Option<u32> {
   let delta = i64::try_from(to).ok()? - i64::try_from(from).ok()?;
   if delta % 4 != 0 || !(-(1 << 27)..1 << 27).contains(&delta) {
      return None;
   }
   let immediate = u32::try_from((delta / 4) & 0x03ff_ffff).ok()?;
   Some((if link { 0x9400_0000 } else { 0x1400_0000 }) | immediate)
}

#[cfg(desktop_locators)]
pub fn arm64_fit(image: &phoenix_hook::image::Image<'_>, stage: usize) -> Found<Arm64Fit> {
   let word = image.read_u32(stage);
   if word == Some(Arm64Fit::Helper.stage_word())
      && arm64_words(image, stage - 0x20, &[0x1e27_034f, 0x9103_73e8, 0x4eaf_1de0])
   {
      return Ok(Arm64Fit::Helper);
   }
   if word == Some(Arm64Fit::Inlined.stage_word())
      && arm64_words(image, stage - 0x14, &[
         0x2d04_97e6, // stp s6, s5, [sp, #0x24]: fitted height and width
         0xbd01_27e5, // str s5, [sp, #0x124]
         0xbd01_2be6, // str s6, [sp, #0x128]
         0xbd00_2fe7, // str s7, [sp, #0x2c]: inline spacer
         0xbd01_2fe7, // str s7, [sp, #0x12c]
         0xbd01_33ee, // str s14, [sp, #0x130]: member row top, also live in s14
         0xbd01_37e0, // str s0, [sp, #0x134]: toggle top
         0xbd40_5fe0, // ldr s0, [sp, #0x5c]: available width
         0x1e20_2140, // fcmp s10, s0
         0x1e29_b5a0, // fccmp s13, s9, #0, lt
      ])
   {
      return Ok(Arm64Fit::Inlined);
   }
   Err("focused stream: unrecognized ARM64 fit outputs".to_owned())
}

fn arm64_words(image: &phoenix_hook::image::Image<'_>, start: usize, words: &[u32]) -> bool {
   words.iter().enumerate().all(|(i, word)| image.read_u32(start + i * 4) == Some(*word))
}

#[cfg(desktop_locators)]
fn verify_arm64_abi(
   image: &phoenix_hook::image::Image<'_>,
   stage: usize,
   path: InlinePath,
) -> Found<()> {
   let fit = arm64_fit(image, stage)?;
   let shape = match fit {
      Arm64Fit::Helper => [
         (stage - 0x1c8, 0xbd00_3fea),         // available width at sp+0x3c
         (stage - 0x118, 0x1e20_292c),         // usable stage height in s12
         (stage - 0x130, 0xaa15_03e0),         // focused tile in x21
         (stage - 0x128, 0x4ea0_1c0d),         // aspect ratio in s13
         (stage + 0x8c, 0xbd40_ebe0),          // member row top at sp+0xe8
         (path.spacer + 0x8c, 0x9103_73e8),    // fit output at sp+0xdc
         (path.spacer + 0x90, 0x9100_4108),    // toggle top, fit output + 0x10
         (path.return_to - 0x18, 0xaa15_03e1), // same focused tile goes to wrapper
         (path.entry + 0x20, 0x3901_43e3),     // byte flag from x3
      ],
      Arm64Fit::Inlined => [
         (stage - 0x2b8, 0xbd00_5fea),         // available width at sp+0x5c
         (stage - 0x1b0, 0x1e20_292d),         // usable stage height in s13, call height in s9
         (stage - 0x1f4, 0xaa16_03e0),         // focused tile in x22
         (stage - 0x1cc, 0x1e21_180c),         // aspect ratio in s12
         (stage - 0xa4, 0x1e20_cc4b),          // clamped member progress in s11
         (stage + 0xb8, 0x4eae_1dc0),          // member row reads the live top from s14
         (path.spacer + 0xd0, 0x9104_93e8),    // fit output at sp+0x124
         (path.return_to - 0x18, 0xaa16_03e1), // same focused tile goes to wrapper
         (path.entry + 0x20, 0x3901_4be3),     // byte flag from x3
      ],
   };
   if image.read_u32(path.spacer) != Some(fit.spacer_word())
      || image.read_u32(path.entry) != Some(0xd102_43ff) // wrapper stack frame
      || image.read_u32(path.entry + 0x14) != Some(0xaa02_03f5) // layout mode from x2
      || shape.iter().any(|&(at, word)| image.read_u32(at) != Some(word))
   {
      return Err("focused stream: call layout ABI guard failed".to_owned());
   }
   if fit == Arm64Fit::Inlined && image.read_u32(path.spacer + 0xd4) != Some(0x9100_4108) {
      return Err("focused stream: member toggle slot moved".to_owned());
   }
   Ok(())
}

#[cfg(desktop_locators)]
fn verify_x86_abi(
   image: &phoenix_hook::image::Image<'_>,
   stage: usize,
   path: InlinePath,
   win64: bool,
) -> Found<()> {
   let geometry_guard = if win64 {
      image.read(stage, 6) == Some(&[0x41, 0xb7, 0x02, 0x45, 0x84, 0xed][..]) // mov r15b, 2; test r13b, r13b
      && has(image, stage - 0x500, 0x500, &[0xf3, 0x0f, 0x10, 0xbd, 0x58, 0x04, 0x00, 0x00]) // raw height -> xmm7
      && has(image, stage - 0x500, 0x500, &[0xf3, 0x44, 0x0f, 0x10, 0x85, 0x50, 0x04, 0x00, 0x00]) // width -> xmm8
      && has(image, stage - 0x500, 0x500, &[0xf3, 0x44, 0x0f, 0x58, 0xcf]) // usable height -> xmm9
      && image.read(stage - 0x2b, 5) == Some(&[0x66, 0x44, 0x0f, 0x6e, 0xfe][..]) // animation sample -> xmm15
      && image.read(stage + 0x75, 5) == Some(&[0xf3, 0x45, 0x0f, 0x5e, 0xf4][..]) // divide by aspect in xmm12
      && image.read(stage + 0x103, 8) == Some(&[0xf3, 0x0f, 0x10, 0x8d, 0xf0, 2, 0, 0][..]) // member row top
   } else {
      image.read(stage, 6) == Some(&[0x41, 0xb6, 0x02, 0x45, 0x84, 0xed][..]) // mov r14b, 2; test r13b, r13b
      && has(image, stage - 0x600, 0x600, &[0x0f, 0x29, 0x44, 0x24, 0x70]) // raw width saved
      && has(image, stage - 0x600, 0x600, &[0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x08]) // raw height saved
      && has(image, stage - 0x600, 0x600, &[0xf3, 0x0f, 0x58, 0xc2, 0xf3, 0x0f, 0x11, 0x44, 0x24, 0x28]) // usable height
      && image.read(stage - 0x143, 10) == Some(&[0xf3, 0x0f, 0x5d, 0xc1, 0xf3, 0x0f, 0x11, 0x44, 0x24, 0x30][..]) // save animation sample
      && image.read(stage - 0x118, 6) == Some(&[0xf3, 0x0f, 0x5e, 0x44, 0x24, 0x10][..]) // divide by saved aspect
      && image.read(stage - 0x4a4, 5) == Some(&[0x48, 0x89, 0x5c, 0x24, 0x38][..]) // save the focused tile
      && image.read(stage + 0x138, 6) == Some(&[0xf3, 0x0f, 0x10, 0x44, 0x24, 0x34][..]) // member row top
      && image.read(stage + 0x36a, 5) == Some(&[0x48, 0x8b, 0x5c, 0x24, 0x38][..]) // restore the focused tile
   };
   let tile_guard = if win64 {
      image.read(path.entry, 9) == Some(&[0x55, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec][..])
      && has(image, path.entry, 0x50, &[0xf3, 0x0f, 0x10, 0x85, 0x90, 0, 0, 0]) // Win64 stack height
      && image.read(path.spacer + 0x11d, 7) == Some(&[0x48, 0x8d, 0x85, 0xf4, 0x02, 0, 0][..]) // member toggle y slot
      && image.read(path.return_to - 0x10, 7) == Some(&[0x4c, 0x8b, 0x85, 0x48, 4, 0, 0][..]) // focused tile argument
   } else {
      image.read(path.entry, 12) == Some(&[0x55, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x68, 0x89, 0xcd][..])
      && has(image, path.entry, 0x40, &[0x44, 0x88, 0x40, 0x12]) // fifth integer argument is a byte flag
      && image.read(path.spacer + 0xec, 8) == Some(&[0x48, 0x8d, 0x8c, 0x24, 0xb4, 0, 0, 0][..]) // member toggle y slot
      && image.read(path.return_to - 0x1b, 3) == Some(&[0x48, 0x89, 0xda][..]) // focused tile argument
   };

   if !geometry_guard || !tile_guard {
      return Err("focused stream: x86 viewer ABI guard failed".to_owned());
   }
   Ok(())
}

#[cfg(desktop_locators)]
fn has(image: &phoenix_hook::image::Image<'_>, start: usize, len: usize, pattern: &[u8]) -> bool {
   image
      .read(start, len)
      .is_some_and(|bytes| bytes.windows(pattern.len()).any(|window| window == pattern))
}

#[cfg(all(test, desktop_locators))]
mod padding_tests {
   use std::borrow::Cow;

   use phoenix_hook::image::{Image, Segment};

   use super::*;

   #[test]
   fn branch_islands_require_a_verified_clear_and_reachable_span() {
      let padding = 0x1000..0x1200;
      let site = 0x2000;
      let mut image = Image {
         path: String::new(),
         format: Format::MachO,
         build_id: None,
         segments: vec![
            Segment { addr: 0x1000, bytes: Cow::Owned(vec![0; 0x200]), executable: false, writable: false },
            Segment { addr: site, bytes: Cow::Borrowed(&[0x1f, 0x20, 0x03, 0xd5]), executable: true, writable: false },
         ],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: None,
         pointer_width: 8,
         function_starts: None,
         mach_text_padding: None,
         data_hits: Default::default(),
      };
      assert!(arm64_islands(&image, &[site; 7]).is_err());
      image.mach_text_padding = Some(0x1080..padding.end);
      assert!(arm64_islands(&image, &[site; 7]).is_err());

      image.mach_text_padding = Some(padding);
      assert_eq!(arm64_islands(&image, &[site; 7]), Ok(0x1040));
      image.segments[0].bytes.to_mut()[0x40] = 1;
      assert!(arm64_islands(&image, &[site; 7]).is_err());
      image.segments[0].bytes.to_mut()[0x40] = 0;

      let distant = 0x1000_0000;
      image.segments[1].addr = distant;
      assert!(arm64_islands(&image, &[distant; 7]).is_err());
   }
}

//! Windows participant menu and Phoenix's separate voice and stream volume
//! writers.

use iced_x86::{
   ConditionCode, Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register,
};
use phoenix_hook::{
   image::{Format, Image},
   pattern::Pattern,
};

use crate::{
   Found,
   index::{
      Func, Index, Native, Op, Step, Value,
      flow::{self, Val},
   },
   locate::{memory_operand, regs_of, rep_movsb},
};

const FORWARD: Pattern = Pattern::new("48 83 EC 28 F3 0F 5A C0 E8 ?? ?? ?? ?? F2 0F 5A C0");
// 101652 inlines the old double-precision helper. Both directions start
// with a zero guard, but only the forward path divides the input in xmm2.
const INLINE_FORWARD: Pattern =
   Pattern::new("48 83 EC 28 0F 28 C8 0F 57 C0 0F 2E C1 73 ?? F3 0F 5A D1 F2 0F 5E 15 ?? ?? ?? ??");
const INVERSE: Pattern =
   Pattern::new("48 83 EC 28 0F 28 C8 0F 57 C0 0F 2E C1 73 ?? F3 0F 5A C1 F2 0F 5E 05 ?? ?? ?? ??");
const INLINE_INVERSE: Pattern = Pattern::new(
   "48 83 EC 28 0F 28 C8 0F 57 C0 0F 2E C1 73 ?? 0F 57 C0 F3 0F 5A C1 F2 0F 5E 05 ?? ?? ?? ??",
);

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct VoiceNative {
   pub interface_slot:          usize,
   pub media_load_call:         usize,
   pub slider_callback:         usize,
   pub forward_call:            usize,
   pub voice_task:              usize,
   pub writer_call:             usize,
   pub writer:                  usize,
   pub writer_clamp:            usize,
   pub stream_writer:           usize,
   pub stream_writer_clamp:     usize,
   pub driver_clamp:            usize,
   pub menu:                    usize,
   pub cache_lookup_call:       usize,
   pub cache_drop:              usize,
   pub inverse_call:            usize,
   pub slider_constructor_call: usize,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct VoiceAudio {
   pub converter_call:    usize,
   pub converter:         usize,
   pub command:           usize,
   pub participant_clamp: usize,
   pub reapply_clamp:     usize,
}

/// Locate the per-user media command and its volume clamps.
///
/// The wrapper sends participant and source IDs with normalized gain. Its
/// stock converter caps the raw input at 200 percent before the command.
pub fn locate_audio(image: &Image<'_>) -> Found<VoiceAudio> {
   // Anchor on the conversion and the tail call. The context field can use
   // either a short or a wide displacement depending on the media build.
   const WRAPPER: Pattern = Pattern::new(
      "48 83 C3 10 E8 ?? ?? ?? ?? 48 89 D9 48 89 FA 49 89 F0 0F 28 D8 48 83 C4 20 5B 5F 5E E9 ?? \
       ?? ?? ??",
   );
   const ENTRY: Pattern = Pattern::new("56 57 53 48 83 EC 20 0F 28 C3 4C 89 C6 48 89 D7");
   const CONVERTER: Pattern = Pattern::new(
      "66 0F 7E C0 01 C0 3D FF FF FF FE 76 ?? F3 0F 10 05 ?? ?? ?? ?? C3 0F 57 C9 F3 0F 5F C8 F3 \
       0F 10 05 ?? ?? ?? ?? F3 0F 5D C1 F3 0F 5E 05 ?? ?? ?? ?? C3",
   );
   // `runtime-desktop` patches these exact `minss` ModRM bytes (`0xF0`, `0xC8`).
   const PARTICIPANT_CLAMP: Pattern = Pattern::new("F3 0F 10 35 ?? ?? ?? ?? F3 0F 5D F0");
   const REAPPLY_CLAMP: Pattern = Pattern::new("F3 0F 10 0D ?? ?? ?? ?? F3 0F 5D C8");

   if image.format != Format::Pe || image.pointer_width != 8 {
      return Err("native voice audio: requires Windows PE64".into());
   }
   let candidate = |wrapper| {
      let (start, end) = image.function_bounds(wrapper)?;
      let entry = image.read(start, wrapper.checked_sub(start)?)?;
      if ENTRY.find_in(entry).as_slice() != [0]
         || !matches!(entry.get(16..)?, [0x48, 0x8B, 0x59, _] | [0x48, 0x8B, 0x99, _, _, _, _])
         || end != wrapper + 33
      {
         return None;
      }
      let site = wrapper + 4;
      let converter = call(image, site)?;
      if CONVERTER.find_in(image.read(converter, 50)?).as_slice() != [0] {
         return None;
      }
      for (offset, expected) in [(17, 1.0), (33, 200.0), (45, 100.0)] {
         float_ref(image, converter + offset, expected)?;
      }
      let command = relative(image, wrapper + 29)?;
      is_audio_command(image, command).then_some((site, converter, command))
   };
   let found = image.scan(WRAPPER).into_iter().filter_map(candidate).collect::<Vec<_>>();
   let (converter_call, converter, command) = crate::one("native voice audio", &found)?;

   let participant_clamp = clamp_where(image, PARTICIPANT_CLAMP, 2.0, None, "participant", |at| {
      decode_one(image, at).is_some_and(|i| {
         i.mnemonic() == Mnemonic::Movss
            && i.op0_kind() == OpKind::Memory
            && !i.is_ip_rel_memory_operand()
            && i.memory_base().is_gpr64()
            && i.op1_register() == Register::XMM6
      })
   })?;
   let bounds = image
      .function_bounds(participant_clamp)
      .ok_or("native voice: missing participant function")?;
   let reapply_clamp = clamp_where(image, REAPPLY_CLAMP, 2.0, Some(bounds), "reapply", |at| {
      image.read(at, bounds.1.saturating_sub(at).min(32)).is_some_and(|code| {
         decode(code, at, 5).into_iter().try_for_each(|i| {
            if usize::try_from(i.ip()).is_ok_and(|ip| call(image, ip).is_some()) {
               return Err(true);
            }
            if i.flow_control() != FlowControl::Next || writes_xmm(&i, Register::XMM1) {
               return Err(false);
            }
            Ok(())
         }) == Err(true)
      })
   })?;
   Ok(VoiceAudio { converter_call, converter, command, participant_clamp, reapply_clamp })
}

fn is_audio_command(image: &Image<'_>, command: usize) -> bool {
   let Some(body) = function_body(image, command) else {
      return false;
   };
   let (mut kinds, mut gains) = (Vec::new(), Vec::new());
   for i in decode(body, command, usize::MAX) {
      if i.op0_kind() == OpKind::Memory
         && i.memory_index() == Register::None
         && matches!(i.memory_base(), Register::RSP | Register::RBP)
         && let Ok(off) = isize::try_from(i.memory_displacement64().cast_signed())
      {
         if i.mnemonic() == Mnemonic::Mov && i.memory_size().size() == 8 && i.try_immediate(1).ok() == Some(0x0B) {
            kinds.push((i.ip(), i.memory_base(), off));
         } else if i.mnemonic() == Mnemonic::Movss && i.op1_register().is_xmm() {
            gains.push((i.ip(), i.memory_base(), off));
         }
      }
   }
   // Command 11 carries its gain 32 bytes after the discriminant.
   matches!(
      (kinds.as_slice(), gains.as_slice()),
      ([(k_ip, k_b, k_off)], [(g_ip, g_b, g_off)]) if k_ip < g_ip && k_b == g_b && k_off.checked_add(32) == Some(*g_off)
   )
}

fn decode(bytes: &[u8], start: usize, limit: usize) -> Vec<Instruction> {
   let mut decoder = Decoder::with_ip(64, bytes, start as u64, DecoderOptions::NONE);
   let mut out = Vec::new();
   while decoder.can_decode() && out.len() < limit {
      out.push(decoder.decode());
   }
   out
}

fn decode_one(image: &Image<'_>, at: usize) -> Option<Instruction> {
   let seg = image.segments.iter().find(|seg| seg.executable && seg.contains(at))?;
   let off = at - seg.addr;
   let mut d = Decoder::with_ip(64, &seg.bytes[off..off + (seg.bytes.len() - off).min(15)], at as u64, DecoderOptions::NONE);
   d.can_decode().then(|| d.decode())
}

fn is_xmm_zero(insn: &Instruction, reg: Register) -> bool {
   matches!(insn.mnemonic(), Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor)
      && insn.op0_register() == reg
      && insn.op1_register() == reg
}

fn writes_xmm(insn: &Instruction, reg: Register) -> bool {
   insn.op0_kind() == OpKind::Register
      && insn.op0_register() == reg
      && !matches!(insn.mnemonic(), Mnemonic::Ucomiss | Mnemonic::Ucomisd | Mnemonic::Comiss)
}

fn has_zero_floor(image: &Image<'_>, steps: &[Step], idx: usize, reg: Register) -> bool {
   let Some(max) = idx.checked_sub(1).and_then(|i| decode_one(image, steps[i].at)) else {
      return false;
   };
   if max.mnemonic() != Mnemonic::Maxss || max.op0_register() != reg || !max.op1_register().is_xmm() {
      return false;
   }
   for step in steps[idx.saturating_sub(5)..idx - 1].iter().rev() {
      let Some(i) = decode_one(image, step.at) else {
         return false;
      };
      if is_xmm_zero(&i, reg) {
         return true;
      }
      if i.flow_control() != FlowControl::Next || writes_xmm(&i, reg) {
         return false;
      }
   }
   false
}

fn float_ref(image: &Image<'_>, disp: usize, expected: f32) -> Option<usize> {
   let addr = relative(image, disp)?;
   (image.read(addr, 4)? == expected.to_le_bytes()).then_some(addr)
}

fn clamp_where(
   image: &Image<'_>,
   pattern: Pattern,
   cap: f32,
   bounds: Option<(usize, usize)>,
   name: &str,
   after: impl Fn(usize) -> bool,
) -> Found<usize> {
   let sites = image
      .scan(pattern)
      .into_iter()
      .filter(|&load| {
         bounds.is_none_or(|(start, end)| load >= start && load + 12 <= end)
            && float_ref(image, load + 4, cap).is_some()
            && after(load + 12)
      })
      .map(|load| load + 8)
      .collect::<Vec<_>>();
   crate::one(&format!("native voice {name} clamp"), &sites)
}

fn relative(image: &Image<'_>, disp: usize) -> Option<usize> {
   let delta = i32::from_le_bytes(image.read(disp, 4)?.try_into().ok()?);
   disp.checked_add(4)?.checked_add_signed(delta as isize)
}

fn call(image: &Image<'_>, site: usize) -> Option<usize> {
   (image.read(site, 1)? == [0xE8]).then(|| relative(image, site + 1)).flatten()
}

fn function_body<'a>(image: &'a Image<'_>, at: usize) -> Option<&'a [u8]> {
   let (start, end) = image.function_bounds(at)?;
   (start == at).then(|| image.read(start, end.checked_sub(start)?))?
}

fn has(image: &Image<'_>, at: usize, pattern: Pattern) -> bool {
   function_body(image, at).is_some_and(|body| pattern.find_in(body).as_slice() == [0])
}

fn stock_divisor(image: &Image<'_>, disp: usize) -> bool {
   relative(image, disp).and_then(|at| image.read(at, 8)) == Some(&100.0_f64.to_le_bytes())
}

fn direct_calls_matching(
   image: &Image<'_>,
   func: Func<'_>,
   predicate: impl Fn(&Image<'_>, usize) -> bool,
) -> Vec<usize> {
   func
      .calls_at()
      .into_iter()
      .filter_map(|(site, callee)| {
         (call(image, site) == Some(callee) && predicate(image, callee)).then_some(site)
      })
      .collect()
}

fn writer_clamps(ix: &Index<'_>, target: usize) -> Vec<(usize, usize)> {
   // `runtime-desktop` patches `minss xmm6, xmm0` (`F3 0F 5D F0`).
   const CLAMP: Pattern = Pattern::new("F3 0F 10 35 ?? ?? ?? ?? F3 0F 5D F0");
   let Some(func) = ix.function(target).filter(|func| func.start == target) else {
      return Vec::new();
   };
   let hits = ix.image.read(target, func.size()).map_or_else(Vec::new, |body| CLAMP.find_in(body));
   if hits.is_empty() {
      return Vec::new();
   }
   let steps = func.steps();
   hits
      .into_iter()
      .filter_map(|off| {
         let at = target + off;
         let ceiling = float_ref(ix.image, at + 4, 200.0)?;
         let idx = steps.iter().position(|step| step.at == at)?;
         has_zero_floor(ix.image, &steps, idx, Register::XMM0).then_some((at + 8, ceiling))
      })
      .collect()
}

/// The stream task dispatches to either local audio map. Require both the
/// known voice writer and exactly one distinct writer with the same ceiling.
fn stream_writer(ix: &Index<'_>, voice: usize, ceiling: usize) -> Found<(usize, usize)> {
   let mut candidates = Vec::new();
   for task in ix.source("discord-desktop-voice/src/voice/stream_volume.rs").iter() {
      let calls = task.calls();
      if !calls.contains(&voice) {
         continue;
      }
      for target in calls.into_iter().filter(|&target| target != voice) {
         candidates.extend(
            writer_clamps(ix, target)
               .into_iter()
               .filter(|&(_, limit)| limit == ceiling)
               .map(|(site, _)| (target, site)),
         );
      }
   }
   crate::one("native stream volume writer", &candidates)
}

// The driver bounds a finite level and forwards it as the fourth argument.
// The object layout and intervening calls changed between the two pins.
fn driver(ix: &Index<'_>) -> Found<usize> {
   // `runtime-desktop` patches `minss xmm6, xmm1` (`F3 0F 5D F1`).
   const LIMIT: Pattern = Pattern::new("F3 0F 10 35 ?? ?? ?? ?? F3 0F 5D F1");
   let sites = ix
      .image
      .scan(LIMIT)
      .into_iter()
      .filter_map(|at| {
         float_ref(ix.image, at + 4, 200.0)?;
         let steps = ix.function(at)?.steps();
         let idx = steps.iter().position(|step| step.at == at)?;
         if !has_zero_floor(ix.image, &steps, idx, Register::XMM1) {
            return None;
         }
         let (mut fwd, mut calls) = (false, 0usize);
         for step in steps.get(idx + 2..)? {
            if let Some(i) = decode_one(ix.image, step.at) {
               let copy = matches!(i.mnemonic(), Mnemonic::Movaps | Mnemonic::Movapd | Mnemonic::Movups | Mnemonic::Movss | Mnemonic::Movdqa)
                  && i.op0_register() == Register::XMM3
                  && i.op1_register() == Register::XMM6;
               fwd = copy || (fwd && !writes_xmm(&i, Register::XMM3));
            }
            if matches!(step.op, Op::Call(_)) {
               calls += usize::from(fwd);
               fwd = false;
            } else if matches!(step.op, Op::Jump(_) | Op::Branch(_) | Op::Ret) || flow::calls(step) {
               fwd = false;
            }
         }
         (calls == 1).then_some(at + 8)
      })
      .collect::<Vec<_>>();
   crate::one("native voice driver clamp", &sites)
}

fn check_callers(ix: &Index<'_>, writer: usize, stream_writer: usize, menu: usize) -> Found<()> {
   // Phoenix shares the voice writer across four callers. Reject
   // changes in the scope of any entry hook, even if its body still matches.
   for (target, expected, name) in [(writer, 4, "voice writer"), (stream_writer, 1, "stream writer"), (menu, 1, "volume menu")] {
      let count = ix.func(target)?.callers().len();
      if count != expected {
         return Err(format!("native voice: {name} has {count} callers, expected {expected}"));
      }
   }
   Ok(())
}

// Phoenix loads the engine before looking up its first interface. Restrict
// the call to that function (or a unique single-caller helper when outlined)
// and verify the resolved import again at runtime.
fn media_load(ix: &Index<'_>) -> Found<(usize, usize)> {
   const EXPORT: &[u8] = b"dme_get_interface\0";
   let import = |at| {
      let slot = (ix.image.read(at, 2) == Some(&[0xFF, 0x15]))
         .then(|| relative(ix.image, at + 2))
         .flatten()?;
      (ix.image.guard_dispatch != Some(slot)).then_some(slot)
   };
   let find_loads = |steps: &[Step], regs: &[flow::Regs]| {
      steps
         .iter()
         .enumerate()
         .filter_map(|(i, s)| {
            (import(s.at).is_some() && regs[i][2] == Val::Imm(0) && regs[i][8] == Val::Imm(0x1100))
               .then_some(s.at)
         })
         .collect::<Vec<_>>()
   };
   let find_imports = |steps: &[Step]| {
      steps
         .iter()
         .filter_map(|c| {
            (matches!(c.native, Native::X86(Mnemonic::Call)) && c.op == Op::Other)
               .then(|| import(c.at))
               .flatten()
         })
         .collect::<Vec<_>>()
   };
   let mut sites = Vec::new();
   for func in ix.literal(EXPORT).iter().filter(|func| func.callers().len() == 1) {
      let steps = func.steps();
      let regs = regs_of(ix, &steps);
      let exports = steps
         .iter()
         .enumerate()
         .filter_map(|(i, step)| match step.op {
            Op::Addr { target, .. } if ix.image.read(target, EXPORT.len()) == Some(EXPORT) => {
               Some((i, target))
            },
            _ => None,
         })
         .collect::<Vec<_>>();
      for (exp_i, exp_addr) in exports {
         let mut loads = find_loads(&steps[..exp_i], &regs[..exp_i]);
         if loads.is_empty() {
            for step in &steps[..exp_i] {
               if let Op::Call(target) = step.op
                  && let Ok(helper) = ix.func(target)
                  && helper.callers().len() == 1
               {
                  let helper_steps = helper.steps();
                  let helper_regs = regs_of(ix, &helper_steps);
                  loads.extend(find_loads(&helper_steps, &helper_regs));
               }
            }
         }
         let [load_site] = loads.as_slice() else {
            continue;
         };
         let after = &steps[exp_i + 1..steps.len().min(exp_i + 24)];
         let mut lookups = find_imports(after);
         if lookups.is_empty()
            && let Some((offset, Op::Call(target))) = after
               .iter()
               .enumerate()
               .take(5)
               .find_map(|(o, s)| matches!(s.op, Op::Call(_)).then_some((o, s.op)))
            && [1, 2, 8].into_iter().any(|r| regs[exp_i + 1 + offset][r] == Val::Addr(exp_addr))
            && let Ok(helper) = ix.func(target)
         {
            lookups = find_imports(&helper.steps());
         }
         if let [slot] = lookups.as_slice() {
            sites.push((*load_site, *slot));
         }
      }
   }
   crate::one("native voice media loader", &sites)
}

fn slider_calls(image: &Image<'_>, target: Func<'_>) -> Vec<usize> {
   const LOAD_MAX: Pattern = Pattern::new("F3 0F 10 15 ?? ?? ?? ??");
   let Some(body) = image.read(target.start, target.size()) else {
      return Vec::new();
   };
   let hits = LOAD_MAX.find_in(body);
   if hits.is_empty() {
      return Vec::new();
   }
   let step_bits = u64::from(1.0_f32.to_bits());
   let steps = target.steps();
   hits
      .into_iter()
      .filter_map(|off| {
         let at = target.start + off;
         float_ref(image, at + 4, 200.0)?;
         let idx = steps.iter().position(|s| s.at == at)?;
         let call_i = (idx + 1..steps.len().min(idx + 5))
            .find(|&i| matches!(steps[i].op, Op::Call(_)) && call(image, steps[i].at).is_some())?;
         let setup = &steps[idx.saturating_sub(3)..call_i];
         let has_min0 = setup.iter().any(|s| decode_one(image, s.at).is_some_and(|i| is_xmm_zero(&i, Register::XMM1)));
         let has_val = setup.iter().any(|s| decode_one(image, s.at).is_some_and(|i| writes_xmm(&i, Register::XMM3)));
         let has_step = steps[call_i + 1..steps.len().min(call_i + 5)].iter().any(|s| {
            matches!(s.op, Op::Store { value: Value::Imm(v), size: 4, .. } if v == step_bits)
         });
         (has_min0 && has_val && has_step).then_some(steps[call_i].at)
      })
      .collect()
}

fn stack_slot(regs: &flow::Regs, base: u8, offset: isize) -> Option<isize> {
   match regs[usize::from(base)] {
      Val::Stack(at) => at.checked_add(offset),
      _ => None,
   }
}

fn copied_from_out(
   ix: &Index<'_>,
   steps: &[Step],
   regs: &[flow::Regs],
   miss: usize,
   (out, elem): (isize, isize),
   rax_is_out: bool,
) -> bool {
   if elem == out {
      return true;
   }
   let is_copy = |m| {
      matches!(
         m,
         Mnemonic::Mov | Mnemonic::Movq | Mnemonic::Vmovq | Mnemonic::Movups | Mnemonic::Movaps
            | Mnemonic::Movdqu | Mnemonic::Movdqa | Mnemonic::Vmovups | Mnemonic::Vmovaps
            | Mnemonic::Vmovdqu | Mnemonic::Vmovdqa
      )
   };
   let (mut out_regs, mut loaded, mut copied) =
      (u32::from(rax_is_out), Vec::<(Register, usize, usize)>::new(), 0_u32);
   let resolve = |r: &flow::Regs, b: u8, o: isize, mask: u32| {
      stack_slot(r, b, o).or_else(|| (mask & (1 << b) != 0).then(|| out.checked_add(o)).flatten())
   };
   for (step, r) in steps.iter().zip(regs) {
      if step.at == miss {
         break;
      }
      if rep_movsb(ix, step) {
         if resolve(r, 7, 0, out_regs) == Some(elem)
            && resolve(r, 6, 0, out_regs) == Some(out)
            && matches!(r[1], Val::Imm(n) if n >= 16)
         {
            return true;
         }
         break;
      }
      if matches!(step.op, Op::Call(_)) {
         if resolve(r, 1, 0, out_regs) == Some(elem)
            && resolve(r, 2, 0, out_regs) == Some(out)
            && matches!(r[8], Val::Imm(n) if n >= 16)
         {
            return true;
         }
         break;
      }
      if matches!(step.op, Op::Jump(_) | Op::Branch(_) | Op::Ret)
         || flow::calls(step)
         || flow::jumps_away(step)
      {
         break;
      }
      let (mut next, mut clobber) = (None, None);
      if let Some(ins) = decode_one(ix.image, step.at) {
         if ins.op_count() >= 1 && ins.op0_kind() == OpKind::Register {
            clobber = Some(ins.op0_register().full_register());
         }
         if is_copy(ins.mnemonic()) && ins.op_count() == 2 {
            match (ins.op0_kind(), ins.op1_kind()) {
               (OpKind::Register, OpKind::Memory) => {
                  next = memory_operand(&ins)
                     .and_then(|(b, o, sz)| Some((resolve(r, b, o, out_regs)?, sz)))
                     .and_then(|(slot, sz)| Some((usize::try_from(slot.checked_sub(out)?).ok()?, sz)))
                     .filter(|&(off, sz)| off < 32 && sz > 0)
                     .map(|(off, sz)| (ins.op0_register().full_register(), off, sz));
               },
               (OpKind::Memory, OpKind::Register) => {
                  let src = ins.op1_register().full_register();
                  if let Some(&(_, off, lsz)) = loaded.iter().find(|&&(reg, _, _)| reg == src)
                     && let Some((b, o, ssz)) = memory_operand(&ins)
                     && ssz == lsz
                     && resolve(r, b, o, out_regs) == elem.checked_add_unsigned(off)
                  {
                     for bit in off..(off + ssz).min(32) {
                        copied |= 1_u32 << bit;
                     }
                  }
               },
               (OpKind::Register, OpKind::Register) => {
                  let src = ins.op1_register().full_register();
                  next = loaded
                     .iter()
                     .find(|&&(reg, _, _)| reg == src)
                     .map(|&(_, off, sz)| (ins.op0_register().full_register(), off, sz));
               },
               _ => {},
            }
         }
      }
      if let Some(dst) = clobber {
         loaded.retain(|&(reg, _, _)| reg != dst);
      }
      if step.writes != 0 {
         loaded.retain(|&(reg, _, _)| !reg.is_gpr64() || step.writes & (1 << reg.number()) == 0);
      }
      loaded.extend(next);
      let moved = matches!(step.op, Op::Move { src, .. } if out_regs & (1 << src) != 0);
      out_regs &= !step.writes;
      if moved && let Op::Move { dst, .. } = step.op {
         out_regs |= 1 << dst;
      }
   }
   copied & 0xFFFF == 0xFFFF
}

fn is_entity_drop_glue(ix: &Index<'_>, target: usize) -> bool {
   let Ok(func) = ix.func(target) else {
      return false;
   };
   let steps = func.steps();
   if steps.len() > 24 {
      return false;
   }
   let regs = regs_of(ix, &steps);
   let mut arg = [None; 32];
   arg[1] = Some(0_isize);
   let (mut spills, mut calls, mut ended) = (Vec::<(isize, isize)>::new(), Vec::new(), false);
   for (i, step) in steps.iter().enumerate() {
      match step.op {
         Op::Branch(_) => return false,
         Op::Jump(dst) if (func.start..func.end).contains(&dst) || !ix.image.is_code(dst) => {
            return false;
         },
         Op::Jump(callee) => {
            calls.push((callee, arg[1]));
            ended = true;
            break;
         },
         Op::Call(callee) => calls.push((callee, arg[1])),
         Op::Ret => {
            ended = true;
            break;
         },
         _ if flow::calls(step) || flow::jumps_away(step) => return false,
         _ => {},
      }
      let before = arg;
      if let Op::Store { value, base, offset, size } = step.op
         && let Some(slot) = stack_slot(&regs[i], base, offset)
      {
         spills.retain(|&(s, _)| s + 8 <= slot || slot + isize::from(size) <= s);
         if size == 8
            && let Value::Reg(src) = value
            && let Some(off) = before[usize::from(src)]
         {
            spills.push((slot, off));
         }
      }
      let clobbered = step.writes | if matches!(step.op, Op::Call(_)) { ix.isa.caller_saved() } else { 0 };
      for (r, val) in arg.iter_mut().enumerate() {
         if clobbered & (1 << r) != 0 {
            *val = None;
         }
      }
      match step.op {
         Op::Move { dst, src } => arg[usize::from(dst)] = before[usize::from(src)],
         Op::Offset { reg, base, offset } => {
            arg[usize::from(reg)] = before[usize::from(base)].and_then(|o| o.checked_add(offset));
         },
         Op::Load { reg, base, offset, size: 8 } => {
            arg[usize::from(reg)] = stack_slot(&regs[i], base, offset)
               .and_then(|s| spills.iter().find_map(|&(slot, off)| (slot == s).then_some(off)));
         },
         _ => {},
      }
   }
   ended && matches!(calls.as_slice(), [(a, Some(0)), (b, Some(8))] if a != b)
}

fn menu_cache_calls(ix: &Index<'_>, menu: Func<'_>, inverse_site: usize) -> Option<(usize, usize)> {
   let image = ix.image;
   let steps = menu.steps();
   let regs = regs_of(ix, &steps);
   let stores = steps
      .iter()
      .zip(&regs)
      .take_while(|(s, _)| s.at < inverse_site)
      .filter_map(|(s, r)| match s.op {
         Op::Store { value: Value::Reg(_), base, offset, size } => {
            Some((s.at, stack_slot(r, base, offset)?, size))
         },
         _ => None,
      })
      .collect::<Vec<_>>();
   let (mut lookups, mut drops) = (Vec::new(), Vec::new());
   for (i, step) in steps.iter().enumerate() {
      let Op::Call(target) = step.op else {
         continue;
      };
      if call(image, step.at) != Some(target) || ix.func(target).is_err() {
         continue;
      }
      if step.at < inverse_site
         && let (Val::Stack(out), Val::Stack(key)) = (regs[i][1], regs[i][8])
         && [(0, 8), (8, 1), (9, 1)].iter().all(|&(o, sz)| {
            stores.iter().any(|&(at, s, size)| at < step.at && s == key + o && size == sz)
         })
         && let Some(ci) = (i + 1..steps.len().min(i + 3))
            .find(|&idx| !matches!(steps[idx].native, Native::X86(Mnemonic::Nop)))
         && let Op::CmpMem { base, offset, size: 4, value: 0 } = steps[ci].op
         && (stack_slot(&regs[ci], base, offset) == Some(out) || (base == 0 && offset == 0))
         && let Some(br) = steps.get(ci + 1)
         && let Op::Branch(miss) = br.op
         && decode_one(image, br.at).is_some_and(|ins| ins.condition_code() == ConditionCode::e)
      {
         lookups.push((step.at, i, ci + 2, miss, out));
      } else if step.at > inverse_site
         && let Val::Stack(elem) = regs[i][1]
         && steps[i + 1..].iter().find_map(|s| {
            if s.op == Op::Ret {
               Some(true)
            } else if matches!(s.op, Op::Call(_) | Op::Jump(_) | Op::Branch(_)) || flow::calls(s) {
               Some(false)
            } else {
               None
            }
         }) == Some(true)
      {
         drops.push((target, elem));
      }
   }
   let [(lookup, lookup_i, hit_start, miss, out)] = lookups.as_slice() else {
      return None;
   };
   let rax_out = steps[*lookup_i + 1..*hit_start].iter().all(|s| s.writes & 1 == 0);
   let drops = drops
      .into_iter()
      .filter(|&(target, elem)| {
         copied_from_out(ix, &steps[*hit_start..], &regs[*hit_start..], *miss, (*out, elem), rax_out)
            && is_entity_drop_glue(ix, target)
      })
      .map(|(target, _)| target)
      .collect::<Vec<_>>();
   match drops.as_slice() {
      [drop_fn] => Some((*lookup, *drop_fn)),
      _ => None,
   }
}

/// Identify the shared menu by the participant key and the calls it makes.
pub fn locate(ix: &Index<'_>) -> Found<VoiceNative> {
   let image = ix.image;
   if image.format != Format::Pe || image.pointer_width != 8 {
      return Err("native voice: requires Windows PE64".into());
   }
   let is_forward = |img: &Image<'_>, at| {
      has(img, at, FORWARD) || (has(img, at, INLINE_FORWARD) && stock_divisor(img, at + 23))
   };
   let is_inverse = |img: &Image<'_>, at| {
      (has(img, at, INVERSE) && stock_divisor(img, at + 23))
         || (has(img, at, INLINE_INVERSE) && stock_divisor(img, at + 26))
   };
   let mut writers = Vec::new();
   let mut callbacks = Vec::new();
   for function in ix.source("discord-desktop-voice/src/voice/user_volume.rs").iter() {
      for (site, callee) in function.calls_at() {
         for (clamp, ceiling) in writer_clamps(ix, callee) {
            writers.push((function.start, site, callee, clamp, ceiling));
         }
      }
      for site in direct_calls_matching(image, *function, is_forward) {
         callbacks.push((function.start, site));
      }
   }
   let (voice_task, writer_call, writer, writer_clamp, ceiling) =
      crate::one("native voice writer", &writers)?;
   let (stream_writer, stream_writer_clamp) = stream_writer(ix, writer, ceiling)?;
   let (slider_callback, forward_call) = crate::one("native voice slider callback", &callbacks)?;
   if voice_task == slider_callback {
      return Err("native voice: task and slider callback overlap".into());
   }

   let mut inverse_fns = [INVERSE, INLINE_INVERSE]
      .into_iter()
      .flat_map(|pat| image.scan(pat))
      .filter(|&at| is_inverse(image, at))
      .collect::<Vec<_>>();
   inverse_fns.sort_unstable();
   inverse_fns.dedup();

   let mut menus = Vec::new();
   for menu in ix.funcs(inverse_fns.iter().flat_map(|&inv| ix.call_sites(inv))) {
      let inverse = direct_calls_matching(image, menu, is_inverse);
      let [inverse_site] = inverse.as_slice() else {
         continue;
      };
      let mut callees = menu.calls();
      callees.sort_unstable();
      callees.dedup();
      let slider = callees
         .into_iter()
         .filter_map(|c| ix.function(c).filter(|t| t.start == c))
         .flat_map(|target| slider_calls(image, target))
         .collect::<Vec<_>>();
      let [slider_site] = slider.as_slice() else {
         continue;
      };
      if let Some((lookup, drop)) = menu_cache_calls(ix, menu, *inverse_site) {
         menus.push((menu.start, *inverse_site, *slider_site, lookup, drop));
      }
   }
   let (menu, inverse_call, slider_constructor_call, cache_lookup_call, cache_drop) =
      crate::one("native voice menu", &menus)?;
   check_callers(ix, writer, stream_writer, menu)?;
   let driver_clamp = driver(ix)?;
   let (media_load_call, interface_slot) = media_load(ix)?;
   Ok(VoiceNative {
      interface_slot,
      media_load_call,
      slider_callback,
      forward_call,
      voice_task,
      writer_call,
      writer,
      writer_clamp,
      stream_writer,
      stream_writer_clamp,
      driver_clamp,
      menu,
      cache_lookup_call,
      cache_drop,
      inverse_call,
      slider_constructor_call,
   })
}

#[cfg(test)]
mod tests {
   use phoenix_hook::{
      image::{DataHits, Format, Image, Pdata, Segment},
      pattern::Pattern,
   };

   use super::{
      FORWARD, INVERSE, clamp_where, direct_calls_matching, has, media_load, menu_cache_calls,
      stock_divisor, writer_clamps,
   };
   use crate::index::{Index, Isa};

   const BASE: usize = 0x10_0000;
   const CODE_RVA: usize = 0x1000;
   const PDATA_RVA: usize = 0x8000;

   fn pe64_image(code: Vec<u8>, funcs: &[(usize, usize)]) -> Image<'static> {
      let mut pdata_bytes = Vec::with_capacity(funcs.len() * 12);
      for &(start, end) in funcs {
         pdata_bytes.extend_from_slice(&u32::try_from(start - BASE).unwrap().to_le_bytes());
         pdata_bytes.extend_from_slice(&u32::try_from(end - BASE).unwrap().to_le_bytes());
         pdata_bytes.extend_from_slice(&0_u32.to_le_bytes());
      }
      Image {
         path: String::new(),
         format: Format::Pe,
         build_id: None,
         segments: vec![
            Segment { addr: BASE + CODE_RVA, bytes: code.into(), executable: true, writable: false },
            Segment { addr: BASE + PDATA_RVA, bytes: pdata_bytes.into(), executable: false, writable: false },
         ],
         eh_frame_hdr: None,
         arm_exidx: None,
         pdata: Pdata::new(0x8664, BASE, BASE + PDATA_RVA, funcs.len() * 12),
         guard_dispatch: None,
         pointer_width: 8,
         function_starts: None,
         data_hits: DataHits::default(),
      }
   }

   fn emit_rel32(code: &mut Vec<u8>, opcode: u8, target: usize) -> usize {
      let site = code.len();
      code.push(opcode);
      code.extend_from_slice(&i32::try_from(target.cast_signed() - (site + 5).cast_signed()).unwrap().to_le_bytes());
      site
   }

   fn add_fn(code: &mut Vec<u8>, funcs: &mut Vec<(usize, usize)>, body: impl FnOnce(&mut Vec<u8>)) -> usize {
      let start = code.len();
      body(code);
      funcs.push((BASE + CODE_RVA + start, BASE + CODE_RVA + code.len()));
      start
   }

   #[test]
   fn clamp_requires_one_matching_limit_in_the_selected_function() {
      const LOAD: Pattern = Pattern::new("F3 0F 10 35 ?? ?? ?? ?? F3 0F 5D F0");
      let mut code = vec![0xF3, 0x0F, 0x10, 0x35, 4, 0, 0, 0, 0xF3, 0x0F, 0x5D, 0xF0];
      code.extend(2.0_f32.to_le_bytes());
      code.extend_from_within(..);
      let image = pe64_image(code, &[]);
      let base = BASE + CODE_RVA;
      let find = |cap, bounds| clamp_where(&image, LOAD, cap, bounds, "test", |_| true);
      assert!(find(2.0, None).is_err());
      assert!(find(2.0, Some((base, base + 0xB))).is_err());
      assert!(find(200.0, Some((base, base + 0x10))).is_err());
      assert_eq!(find(2.0, Some((base + 0x10, base + 0x20))), Ok(base + 0x18));
   }

   #[test]
   fn forward_and_inverse_reject_tail_jumps_and_writer_validates_modrm() {
      let mut code = Vec::new();
      let base = BASE + CODE_RVA;
      let helper = code.len();
      code.push(0xC3);
      let forward = code.len();
      code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28, 0xF3, 0x0F, 0x5A, 0xC0]);
      emit_rel32(&mut code, 0xE8, helper);
      code.extend_from_slice(&[0xF2, 0x0F, 0x5A, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
      let forward_end = code.len();

      let hundred = code.len();
      code.extend_from_slice(&100.0_f64.to_le_bytes());
      let c200 = code.len();
      code.extend_from_slice(&200.0_f32.to_le_bytes());
      let inverse = code.len();
      code.extend_from_slice(&[
         0x48, 0x83, 0xEC, 0x28, 0x0F, 0x28, 0xC8, 0x0F, 0x57, 0xC0, 0x0F, 0x2E, 0xC1, 0x73, 0x0C,
         0xF3, 0x0F, 0x5A, 0xC1, 0xF2, 0x0F, 0x5E, 0x05,
      ]);
      code.extend_from_slice(&i32::try_from(hundred.cast_signed() - (code.len() + 4).cast_signed()).unwrap().to_le_bytes());
      code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
      let inverse_end = code.len();

      let fwd_tail = code.len();
      let fwd_tail_site = emit_rel32(&mut code, 0xE9, forward);
      let fwd_call = code.len();
      let fwd_call_site = emit_rel32(&mut code, 0xE8, forward);
      code.push(0xC3);
      let inv_tail = code.len();
      let inv_tail_site = emit_rel32(&mut code, 0xE9, inverse);
      let inv_call = code.len();
      let inv_call_site = emit_rel32(&mut code, 0xE8, inverse);
      code.push(0xC3);
      let good_writer = code.len();
      code.extend_from_slice(&[0x66, 0x0F, 0xEF, 0xC0, 0xF3, 0x0F, 0x5F, 0xC6, 0xF3, 0x0F, 0x10, 0x35]);
      code.extend_from_slice(&i32::try_from(c200.cast_signed() - (code.len() + 4).cast_signed()).unwrap().to_le_bytes());
      let good_clamp = code.len();
      code.extend_from_slice(&[0xF3, 0x0F, 0x5D, 0xF0, 0xC3]);
      let bad_writer = code.len();
      code.extend_from_slice(&[0x66, 0x0F, 0xEF, 0xC0, 0xF3, 0x0F, 0x5F, 0xC6, 0xF3, 0x0F, 0x10, 0x35]);
      code.extend_from_slice(&i32::try_from(c200.cast_signed() - (code.len() + 4).cast_signed()).unwrap().to_le_bytes());
      code.extend_from_slice(&[0xF3, 0x0F, 0x5D, 0xF1, 0xC3]);
      let end = code.len();

      let image = pe64_image(code, &[
         (base + helper, base + forward),
         (base + forward, base + forward_end),
         (base + inverse, base + inverse_end),
         (base + fwd_tail, base + fwd_call),
         (base + fwd_call, base + inv_tail),
         (base + inv_tail, base + inv_call),
         (base + inv_call, base + good_writer),
         (base + good_writer, base + bad_writer),
         (base + bad_writer, base + end),
      ]);
      let ix = Index::new(&image, Isa::X86_64 { win64: true });
      let is_fwd = |img: &Image<'_>, at| has(img, at, FORWARD);
      let is_inv = |img: &Image<'_>, at| has(img, at, INVERSE) && stock_divisor(img, at + 23);
      assert_eq!(ix.func(base + fwd_tail).unwrap().calls_at(), vec![(base + fwd_tail_site, base + forward)]);
      assert_eq!(ix.func(base + inv_tail).unwrap().calls_at(), vec![(base + inv_tail_site, base + inverse)]);
      assert_eq!(direct_calls_matching(&image, ix.func(base + fwd_tail).unwrap(), is_fwd), Vec::<usize>::new());
      assert_eq!(direct_calls_matching(&image, ix.func(base + fwd_call).unwrap(), is_fwd), vec![base + fwd_call_site]);
      assert_eq!(direct_calls_matching(&image, ix.func(base + inv_tail).unwrap(), is_inv), Vec::<usize>::new());
      assert_eq!(direct_calls_matching(&image, ix.func(base + inv_call).unwrap(), is_inv), vec![base + inv_call_site]);
      assert_eq!(writer_clamps(&ix, base + good_writer), vec![(base + good_clamp, base + c200)]);
      assert_eq!(writer_clamps(&ix, base + bad_writer), Vec::<(usize, usize)>::new());
   }

   #[test]
   fn menu_cache_drop_requires_linked_slot_and_two_call_drop_glue() {
      let base = BASE + CODE_RVA;
      let (mut code, mut funcs) = (Vec::new(), Vec::new());
      let lookup = add_fn(&mut code, &mut funcs, |c| c.push(0xC3));
      let inverse = add_fn(&mut code, &mut funcs, |c| c.push(0xC3));
      let entity_drop = add_fn(&mut code, &mut funcs, |c| c.push(0xC3));
      let weak_drop = add_fn(&mut code, &mut funcs, |c| c.push(0xC3));

      let mut emit_spill_drop = |first: usize, add8: bool, second: usize| {
         add_fn(&mut code, &mut funcs, |c| {
            c.extend_from_slice(&[
               0x55, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x8D, 0x6C, 0x24, 0x30, 0x48, 0x89, 0x4D, 0xF0,
            ]);
            emit_rel32(c, 0xE8, first);
            c.extend_from_slice(&[0x48, 0x8B, 0x4D, 0xF0]);
            if add8 {
               c.extend_from_slice(&[0x48, 0x83, 0xC1, 0x08]);
            }
            c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x30, 0x5D]);
            emit_rel32(c, 0xE9, second);
         })
      };
      let spill_drop = emit_spill_drop(entity_drop, true, weak_drop);
      let zero_off_drop = emit_spill_drop(entity_drop, false, weak_drop);
      let same_callee_drop = emit_spill_drop(entity_drop, true, entity_drop);
      // Callee-saved register + non-tail call shape.
      let reg_drop = add_fn(&mut code, &mut funcs, |c| {
         c.extend_from_slice(&[0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE]);
         emit_rel32(c, 0xE8, entity_drop);
         c.extend_from_slice(&[0x48, 0x8D, 0x4E, 0x08]);
         emit_rel32(c, 0xE8, weak_drop);
         c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3]);
      });
      // Wrong call count: only 1 call.
      let one_call_drop = add_fn(&mut code, &mut funcs, |c| {
         c.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
         emit_rel32(c, 0xE8, entity_drop);
         c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
      });

      let mut emit_menu = |hit_mode: u8, drop_disp: u8, drop_target: usize| -> (usize, usize, usize) {
         let (mut lookup_site, mut inv_site) = (0, 0);
         let start = add_fn(&mut code, &mut funcs, |c| {
            // push rbp; sub rsp, 0x60; lea rbp, [rsp+0x60]
            // key=[rbp-0x50], out=[rbp-0x40], elem=[rbp-0x20]
            c.extend_from_slice(&[
               0x55, 0x48, 0x83, 0xEC, 0x60, 0x48, 0x8D, 0x6C, 0x24, 0x60, 0x48, 0x89, 0x55, 0xB0,
               0x44, 0x88, 0x45, 0xB8, 0x44, 0x88, 0x4D, 0xB9, 0x48, 0x8D, 0x4D, 0xC0, 0x4C, 0x8D,
               0x45, 0xB0,
            ]);
            lookup_site = emit_rel32(c, 0xE8, lookup);
            match hit_mode {
               0 => {
                  // cmp [rbp-0x40], 0; je +18; copy [rbp-0x40..0x20] -> [rbp-0x20..0x00]; jmp +5
                  c.extend_from_slice(&[
                     0x83, 0x7D, 0xC0, 0x00, 0x74, 0x12, 0x0F, 0x10, 0x45, 0xC0, 0x0F, 0x10, 0x4D,
                     0xD0, 0x0F, 0x29, 0x45, 0xE0, 0x0F, 0x29, 0x4D, 0xF0, 0xEB, 0x05,
                  ]);
               },
               1 => {
                  // cmp [rax], 0; je +17; copy [rax..+0x20] -> [rbp-0x20..0x00]; jmp +5
                  c.extend_from_slice(&[
                     0x83, 0x38, 0x00, 0x74, 0x11, 0x0F, 0x10, 0x00, 0x0F, 0x10, 0x48, 0x10, 0x0F,
                     0x29, 0x45, 0xE0, 0x0F, 0x29, 0x4D, 0xF0, 0xEB, 0x05,
                  ]);
               },
               2 => {
                  // cmp [rbp-0x40], 0; je +23; copy [rbp-0x40..0x20] -> [rbp-0x20..0x00]; call entity_drop; jmp +5
                  c.extend_from_slice(&[
                     0x83, 0x7D, 0xC0, 0x00, 0x74, 0x17, 0x0F, 0x10, 0x45, 0xC0, 0x0F, 0x10, 0x4D,
                     0xD0, 0x0F, 0x29, 0x45, 0xE0, 0x0F, 0x29, 0x4D, 0xF0,
                  ]);
                  emit_rel32(c, 0xE8, entity_drop);
                  c.extend_from_slice(&[0xEB, 0x05]);
               },
               _ => {
                  // cmp [rbp-0x40], 0; je +2; jmp +5 (in-place elem == out)
                  c.extend_from_slice(&[0x83, 0x7D, 0xC0, 0x00, 0x74, 0x02, 0xEB, 0x05]);
               },
            }
            inv_site = emit_rel32(c, 0xE8, inverse);
            c.extend_from_slice(&[0x48, 0x8D, 0x4D, drop_disp]);
            emit_rel32(c, 0xE8, drop_target);
            c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x60, 0x5D, 0xC3]);
         });
         (base + start, base + lookup_site, base + inv_site)
      };

      let copied_ok = emit_menu(0, 0xE0, spill_drop);
      let rax_copied_ok = emit_menu(1, 0xE0, spill_drop);
      let fallthrough_call_ok = emit_menu(2, 0xE0, spill_drop);
      let inplace_ok = emit_menu(3, 0xC0, reg_drop);
      let wrong_slot = emit_menu(0, 0xB0, spill_drop);
      let wrong_offset = emit_menu(0, 0xE0, zero_off_drop);
      let same_callee = emit_menu(0, 0xE0, same_callee_drop);
      let one_call = emit_menu(0, 0xE0, one_call_drop);

      let image = pe64_image(code, &funcs);
      let ix = Index::new(&image, Isa::X86_64 { win64: true });
      let run = |(m, _, inv)| menu_cache_calls(&ix, ix.func(m).unwrap(), inv);
      assert_eq!(run(copied_ok), Some((copied_ok.1, base + spill_drop)));
      assert_eq!(run(rax_copied_ok), Some((rax_copied_ok.1, base + spill_drop)));
      assert_eq!(run(fallthrough_call_ok), Some((fallthrough_call_ok.1, base + spill_drop)));
      assert_eq!(run(inplace_ok), Some((inplace_ok.1, base + reg_drop)));
      assert_eq!(run(wrong_slot), None);
      assert_eq!(run(wrong_offset), None);
      assert_eq!(run(same_callee), None);
      assert_eq!(run(one_call), None);
   }

   #[test]
   fn media_load_supports_inlined_and_single_caller_outlined_helpers() {
      const DATA_RVA: usize = 0x9000;
      const EXPORT_ADDR: usize = BASE + DATA_RVA;
      const LOAD_SLOT: usize = BASE + DATA_RVA + 0x20;
      const LOOKUP_SLOT: usize = BASE + DATA_RVA + 0x28;
      let base = BASE + CODE_RVA;
      let emit_rip = |code: &mut Vec<u8>, prefix: &[u8], target: usize| -> usize {
         let site = code.len();
         code.extend_from_slice(prefix);
         let next = base + code.len() + 4;
         code.extend_from_slice(
            &i32::try_from(target.cast_signed() - next.cast_signed()).unwrap().to_le_bytes(),
         );
         site
      };
      let build = |outlined: bool, extra_load_caller: bool| {
         let (mut code, mut funcs) = (Vec::new(), Vec::new());
         let mut load_site = 0;
         let load_helper = outlined.then(|| {
            add_fn(&mut code, &mut funcs, |c| {
               c.extend_from_slice(&[0x31, 0xD2, 0x41, 0xB8, 0x00, 0x11, 0x00, 0x00]);
               load_site = emit_rip(c, &[0xFF, 0x15], LOAD_SLOT);
               c.push(0xC3);
            })
         });
         let lookup_helper = outlined.then(|| {
            add_fn(&mut code, &mut funcs, |c| {
               emit_rip(c, &[0xFF, 0x15], LOOKUP_SLOT);
               c.push(0xC3);
            })
         });
         let loader = add_fn(&mut code, &mut funcs, |c| {
            if let (Some(load_fn), Some(lookup_fn)) = (load_helper, lookup_helper) {
               emit_rel32(c, 0xE8, load_fn);
               emit_rip(c, &[0x4C, 0x8D, 0x05], EXPORT_ADDR);
               emit_rel32(c, 0xE8, lookup_fn);
            } else {
               c.extend_from_slice(&[0x31, 0xD2, 0x41, 0xB8, 0x00, 0x11, 0x00, 0x00]);
               load_site = emit_rip(c, &[0xFF, 0x15], LOAD_SLOT);
               emit_rip(c, &[0x48, 0x8D, 0x0D], EXPORT_ADDR);
               emit_rip(c, &[0xFF, 0x15], LOOKUP_SLOT);
               // Second reference to the export name in the error path.
               emit_rip(c, &[0x48, 0x8D, 0x35], EXPORT_ADDR);
            }
            c.push(0xC3);
         });
         let _once_caller = add_fn(&mut code, &mut funcs, |c| {
            emit_rel32(c, 0xE8, loader);
            c.push(0xC3);
         });
         if extra_load_caller && let Some(load_fn) = load_helper {
            let _other = add_fn(&mut code, &mut funcs, |c| {
               emit_rel32(c, 0xE8, load_fn);
               c.push(0xC3);
            });
         }
         let mut data = vec![0_u8; 0x40];
         data[..18].copy_from_slice(b"dme_get_interface\0");
         let mut image = pe64_image(code, &funcs);
         image.segments.push(Segment {
            addr: BASE + DATA_RVA,
            bytes: data.into(),
            executable: false,
            writable: false,
         });
         (image, base + load_site)
      };

      let (inlined, inlined_load) = build(false, false);
      let ix = Index::new(&inlined, Isa::X86_64 { win64: true });
      assert_eq!(media_load(&ix), Ok((inlined_load, LOOKUP_SLOT)));

      let (outlined, outlined_load) = build(true, false);
      let ix = Index::new(&outlined, Isa::X86_64 { win64: true });
      assert_eq!(media_load(&ix), Ok((outlined_load, LOOKUP_SLOT)));

      let (shared_load, _) = build(true, true);
      let ix = Index::new(&shared_load, Isa::X86_64 { win64: true });
      assert!(media_load(&ix).is_err());
   }
}

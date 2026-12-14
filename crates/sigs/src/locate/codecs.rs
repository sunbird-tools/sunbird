//! The codec list a voice connection advertises to Discord's voice server.
//!
//! `SelectProtocol` (op 1, in its `udp` and `webrtc` forms) and the codec update
//! (op 14) turn their `codecs: Vec<Codec>` into a `serde_json::Value` through
//! one function, `fn(out, &Vec<Codec>)`, the one their serializers call with
//! the `codecs` key loaded. `Codec`'s derived `Serialize` passes each field's
//! address, which gives its layout.

use std::collections::HashSet;

use crate::{
   Found,
   index::{
      Index,
      Op,
   },
   locate::serde_layout,
};

/// Every field `Codec` serializes, all of which the size accounts for.
const FIELDS: [&[u8]; 7] = [
   b"name",
   b"type",
   b"priority",
   b"payload_type",
   b"rtx_payload_type",
   b"encode",
   b"decode",
];

/// Calls from the list serializer down to `Codec`'s: the element serializer,
/// then on Windows a thunk dereferencing `&&Codec`.
const MOST_HOPS: usize = 4;

/// Steps of the list serializer that read the `Vec`'s pointer and length.
const HEAD_STEPS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodecList {
   /// `fn(out: *mut Result<Value, Error>, codecs: &Vec<Codec>)`.
   pub serialize: usize,
   /// `size_of::<Codec>()`, the list serializer's stride.
   pub size:      usize,
   /// `name: String`.
   pub name:      usize,
   /// `type: String`, `"audio"` or `"video"`.
   pub kind:      usize,
   /// `priority: u32`, lower first.
   pub priority:  usize,
   /// `encode: Option<bool>`.
   pub encode:    usize,
   /// `decode: Option<bool>`.
   pub decode:    usize,
}

pub fn codec_list(ix: &Index<'_>) -> Found<CodecList> {
   let codec = serde_layout::struct_serializer(ix, b"Codec", &FIELDS)?;
   let steps = codec.flat_steps();
   let at = |name: &[u8]| serde_layout::offset(ix, &steps, name);
   // Each field's offset and size: `String` is three words, `Option<u8>` two
   // bytes, `Option<bool>` and `u8` one.
   let fields = [
      (at(b"name")?, 24),
      (at(b"type")?, 24),
      (at(b"priority")?, 4),
      (at(b"payload_type")?, 1),
      (at(b"rtx_payload_type")?, 2),
      (at(b"encode")?, 1),
      (at(b"decode")?, 1),
   ];
   let mut spans = fields.to_vec();
   spans.sort_unstable();
   if spans.windows(2).any(|pair| pair[0].0 + pair[0].1 > pair[1].0)
      || fields[..2].iter().any(|&(offset, _)| offset % 8 != 0)
      || fields[2].0 % 4 != 0
   {
      return Err(format!("Codec fields overlap or are misaligned: {fields:x?}"));
   }
   let size = spans
      .iter()
      .map(|&(offset, len)| offset + len)
      .max()
      .unwrap_or_default()
      .next_multiple_of(8);
   let serialize = list_serializer(ix, codec.start, size)?;
   Ok(CodecList {
      serialize,
      size,
      name: fields[0].0,
      kind: fields[1].0,
      priority: fields[2].0,
      encode: fields[5].0,
      decode: fields[6].0,
   })
}

/// The function the `codecs` key's serializers call that reaches `codec`
/// within [`MOST_HOPS`] calls, reads a `Vec` through its first argument, and
/// steps through it by `size`.
fn list_serializer(ix: &Index<'_>, codec: usize, size: usize) -> Found<usize> {
   let keyed = ix
      .text(b"codecs")
      .into_iter()
      .flat_map(|hit| ix.flat_loaders(hit..hit + 1))
      .map(|func| func.start)
      .collect::<HashSet<_>>();
   let called_by_key = |func: usize| callers(ix, func).iter().any(|caller| keyed.contains(caller));
   let mut seen = HashSet::from([codec]);
   let mut level = vec![codec];
   for _ in 0..=MOST_HOPS {
      let found = level
         .iter()
         .copied()
         .filter(|&func| called_by_key(func))
         .collect::<Vec<_>>();
      if !found.is_empty() {
         let serialize = crate::one("codec list serializer", &found)?;
         return reads_vec(ix, serialize, size).map(|()| serialize);
      }
      level = level
         .iter()
         .flat_map(|&func| callers(ix, func))
         .filter(|&caller| seen.insert(caller))
         .collect();
   }
   Err(format!(
      "none of the {} functions loading the codecs key reach Codec's serializer {codec:#x}",
      keyed.len()
   ))
}

/// The functions calling `func`, or loading a pointer to it: Linux builds
/// call the element serializer through a pointer read once before the loop.
fn callers(ix: &Index<'_>, func: usize) -> Vec<usize> {
   let direct = ix
      .call_sites(func)
      .into_iter()
      .filter_map(|site| ix.function(site));
   let through = ix
      .image
      .pointers_to(func)
      .into_iter()
      .flat_map(|slot| ix.loaders(slot..slot + 1));
   direct.chain(through).map(|caller| caller.start).collect()
}

/// Whether `func` loads a `Vec { cap, ptr, len }`'s pointer and length through
/// its first argument and advances a pointer by `size`.
fn reads_vec(ix: &Index<'_>, func: usize, size: usize) -> Found<()> {
   let arg = ix.isa.slot_arg(0).ok_or("no argument registers")?;
   let func = ix.func(func)?;
   // arm64 builds load the `Vec` in outlined stubs.
   let steps = func.flat_steps();
   let head = &steps[..steps.len().min(HEAD_STEPS)];
   let loads = |offset: isize| {
      head.iter().any(|step| {
         match step.op {
            Op::Load {
               base, offset: at, ..
            } => base == arg && at == offset,
            Op::LoadPair {
               base, offset: at, ..
            } => base == arg && (at == offset || at + 8 == offset),
            _ => false,
         }
      })
   };
   if !loads(8) || !loads(16) {
      return Err(format!(
         "codec list serializer {:#x} does not read a Vec",
         func.start
      ));
   }
   let size = isize::try_from(size).map_err(|err| err.to_string())?;
   let strides = steps.iter().any(|step| {
      matches!(step.op, Op::Offset { reg, base, offset } if reg == base && offset == size)
         || step
            .writeback
            .is_some_and(|(_, by)| by == size)
   });
   if strides {
      Ok(())
   } else {
      Err(format!(
         "codec list serializer {:#x} does not step by {size:#x}",
         func.start
      ))
   }
}

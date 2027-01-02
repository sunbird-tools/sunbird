//! `libdiscord_gateway`'s `SocketSink`, whose `start_send` takes every frame
//! the gateway sends, and the `WsMessage` streams split from the same socket.

use std::collections::HashMap;

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
   },
   locate::{
      entry_hookable,
      regs_of,
   },
   one,
};

const ADOPT_ANCHOR: &[u8] = b"gateway connect adopted the early socket";
const START_SEND_PANIC: &[u8] = b"assertion failed: this.state.is_none()";
const DISPATCH_OBSERVER_PANIC: &[u8] = b"dispatch observer panicked";
const VOICE_SEND_ARROW: &[u8] = b"voice gateway ->";
const VOICE_SEND_FAILED: &[u8] = b"voice: gateway send failed";
const VOICE_DRIVER: &str = "voice/src/call/driver.rs";
const FEED_AFTER_COMPLETION: &[u8] = b"polled Feed after completion";
const START_SEND_SLOT: usize = 32;
const POLL_NEXT_SLOT: usize = 24;
/// `RwLock<Vec<_>>` puts the `Vec`'s capacity, pointer and length after its
/// lock word.
const OBSERVERS_PTR: isize = 0x10;
const OBSERVERS_LEN: isize = 0x18;
const REGISTER_HEAD: usize = 24;
const VTABLE_REACH: usize = 16;
/// Each observer type registers through its own generic wrapper, 28 on 2498.
const MIN_OBSERVERS: usize = 10;
/// `DispatchObserver::on_dispatch`'s vtable slot, after `drop_in_place`,
/// size, align and the event filter.
pub const ON_DISPATCH_SLOT: usize = 0x20;

/// `WsMessage::Text(String)`'s tag in `libdiscord_gateway::transport`.
pub const WS_MESSAGE_TEXT_TAG: u64 = 2;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GatewaySend {
   pub start_send_slots: Vec<usize>,
   pub start_send_fn:    usize,
   pub ok_tag:           u64,
}

/// A `dyn Stream` of `WsMessage`s the gateway reads, with every vtable slot
/// holding its `poll_next`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GatewayStream {
   pub poll_next: usize,
   pub slots:     Vec<usize>,
}

/// The read halves Discord splits from a gateway socket, one per connect path.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GatewayRecv {
   pub streams: Vec<GatewayStream>,
}

/// `libdiscord`'s `RwLock<Vec<Arc<dyn DispatchObserver>>>` registration,
/// taking the client, the observer's `ArcInner` and its vtable.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct DispatchObservers {
   pub register: usize,
   /// The list's lock word in the client, ahead of the `Vec`.
   pub lock:     isize,
}

/// Finds where `libdiscord` registers its dispatch observers.
///
/// The list is the one the fan-out after each gateway reducer reads. Linux
/// inlines that fan-out into the dispatcher, so the registration is the one
/// hook every OS has.
pub fn dispatch_observers(ix: &Index<'_>) -> Found<DispatchObservers> {
   // The batch-end and local-state-event panics go on with " at a " and
   // " on a ".
   let anchors = ix
      .text(DISPATCH_OBSERVER_PANIC)
      .into_iter()
      .filter(|&addr| {
         ix.image
            .read(addr + DISPATCH_OBSERVER_PANIC.len(), 1)
            .is_some_and(|next| next[0] != b' ')
      })
      .collect::<Vec<usize>>();
   let anchor = one("dispatch observer panicked anchor", &anchors)?;
   let fan_outs = ix.loaders(anchor..anchor + 1);
   let mut locks = fan_outs
      .iter()
      .flat_map(|func| list_locks(ix.isa, &func.steps()))
      .collect::<Vec<isize>>();
   if locks.is_empty() {
      // 101321 macOS x64's callers read other lists too, so a caller that calls the fan-out
      // gives only the locks it reads before that call.
      let starts = fan_outs.iter().map(|func| func.start).collect::<Vec<usize>>();
      let callers = fan_outs
         .iter()
         .flat_map(|func| func.callers().into_iter().collect::<Vec<_>>())
         .map(|caller| caller.steps())
         .collect::<Vec<_>>();
      locks = callers
         .iter()
         .filter_map(|steps| {
            let call = steps
               .iter()
               .rposition(|step| matches!(step.op, Op::Call(to) if starts.contains(&to)))?;
            Some(list_locks(ix.isa, &steps[..call]))
         })
         .flatten()
         .collect();
      if locks.is_empty() {
         locks = callers
            .iter()
            .flat_map(|steps| list_locks(ix.isa, steps))
            .collect();
      }
   }
   locks.sort_unstable();
   locks.dedup();
   // Other lists sit beside the observers. The registration is the one
   // function pushing to one of them that each observer type's wrapper calls
   // with its own vtable.
   let touches = |op: Op| {
      match op {
         Op::Offset { offset, .. } | Op::Load { offset, .. } => locks.binary_search(&offset).ok(),
         Op::Imm { value, .. } => {
            isize::try_from(value)
               .ok()
               .and_then(|value| locks.binary_search(&value).ok())
         },
         _ => None,
      }
   };
   let found = ix
      .heads(REGISTER_HEAD, |head| {
         far_ops(ix.isa, head).any(|op| touches(op).is_some())
      })
      .into_iter()
      .filter_map(|func| {
         let steps = func.steps();
         let lock = locks[far_ops(ix.isa, &steps).find_map(touches)?];
         // A constructor filling a client on its stack stores there too.
         let pushes = far_ops(ix.isa, &steps).any(|op| {
            matches!(op, Op::Store { base, offset, size: 8, .. }
               if offset == lock + OBSERVERS_LEN && base != ix.isa.sp())
         });
         (pushes && vtables_passed(ix, &func) >= MIN_OBSERVERS).then_some((func.start, lock))
      })
      .collect::<Vec<(usize, isize)>>();
   // macOS x64 takes its locks from the dispatcher, where a lock word at 8
   // belongs to a list that 119 generic functions push to. The observers'
   // list has one registration.
   let found = found
      .iter()
      .copied()
      .filter(|&(_, lock)| found.iter().filter(|other| other.1 == lock).count() == 1)
      .collect::<Vec<(usize, isize)>>();
   let (register, lock) = one("dispatch observer registration", &found)?;
   entry_hookable(ix, register)?;
   Ok(DispatchObservers { register, lock })
}

/// How many distinct addresses `func`'s callers load into its third argument
/// just before calling it.
fn vtables_passed(ix: &Index<'_>, func: &Func<'_>) -> usize {
   let Some(vtable_arg) = ix.isa.arg(2) else {
      return 0;
   };
   let mut vtables = func
      .flat_call_sites()
      .into_iter()
      .filter_map(|site| {
         let steps = ix.function(site)?.steps();
         let at = steps.iter().position(|step| step.at == site)?;
         steps[at.saturating_sub(VTABLE_REACH)..at]
            .iter()
            .rev()
            .find_map(|step| {
               match step.op {
                  Op::Addr { reg, target } if reg == vtable_arg => Some(target),
                  _ => None,
               }
            })
      })
      .collect::<Vec<usize>>();
   vtables.sort_unstable();
   vtables.dedup();
   vtables.len()
}

/// What each of `steps` does, with the offset of an access through a register
/// holding a pointer plus a constant counted from that pointer. arm64 reaches
/// a field past 32 KB that way, from `mov w8, #0x8318; add x22, x9, x8` or `add
/// x20, x9, #8, lsl #12`, and an `ldp` there comes as the two loads it is.
fn far_ops(isa: Isa, steps: &[Step]) -> impl Iterator<Item = Op> + '_ {
   /// The least constant that takes such an `add`.
   const FAR: isize = 0x1000;
   let mut consts = [None::<isize>; 32];
   let mut far = [0_isize; 32];
   steps.iter().flat_map(move |step| {
      let mut op = step.op;
      if isa != Isa::Aarch64 {
         return [Some(op), None].into_iter().flatten();
      }
      if let Op::Load { base, offset, .. }
      | Op::LoadPair { base, offset, .. }
      | Op::Store { base, offset, .. }
      | Op::Offset { base, offset, .. } = &mut op
      {
         *offset += far[usize::from(*base)];
      }
      let sum = match (op, step.native) {
         (Op::Offset { reg, base, offset }, _) if base != isa.sp() => Some((reg, offset)),
         // `add rd, rn, rm`.
         (_, Native::Arm64(Insn::Other(word))) if word & 0xFFE0_FC00 == 0x8B00_0000 => {
            let [rd, rn, rm] = [0, 5, 16].map(|shift| (word >> shift & 0x1F) as Reg);
            consts[usize::from(rm)].map(|by| (rd, far[usize::from(rn)] + by))
         },
         _ => None,
      };
      let call = flow::calls(step);
      for reg in 0..32 {
         if step.writes & 1 << reg != 0 || call && isa.caller_saved() & 1 << reg != 0 {
            consts[reg] = None;
            far[reg] = 0;
         }
      }
      if let Some((reg, offset)) = sum.filter(|&(_, offset)| offset >= FAR) {
         far[usize::from(reg)] = offset;
      }
      match op {
         Op::Imm { reg, value } => {
            consts[usize::from(reg)] = isize::try_from(value).ok();
            [Some(op), None]
         },
         Op::LoadPair {
            regs,
            base,
            offset,
            size,
         } if offset >= FAR => {
            [(regs[0], offset), (regs[1], offset + isize::from(size))].map(|(reg, offset)| {
               Some(Op::Load {
                  reg,
                  base,
                  offset,
                  size,
               })
            })
         },
         _ => [Some(op), None],
      }
      .into_iter()
      .flatten()
   })
}

/// The lock word of each `RwLock<Vec<_>>` whose pointer and length `steps`
/// load back to back after touching the lock.
fn list_locks(isa: Isa, steps: &[Step]) -> Vec<isize> {
   let ops = far_ops(isa, steps).collect::<Vec<_>>();
   ops
      .windows(2)
      .enumerate()
      .filter_map(|(at, pair)| {
         let (
            Op::Load {
               reg,
               base,
               offset: ptr,
               size: 8,
            },
            Op::Load {
               base: len_base,
               offset: len,
               size: 8,
               ..
            },
         ) = (pair[0], pair[1])
         else {
            return None;
         };
         let lock = ptr - OBSERVERS_PTR;
         (reg != base && base == len_base && len == lock + OBSERVERS_LEN && lock > 0)
            .then_some(lock)
            .filter(|&lock| {
               ops[..at].iter().any(|op| {
                  matches!(*op, Op::Offset { offset, .. } | Op::Load { offset, .. } if offset == lock)
               })
            })
      })
      .collect()
}

/// `SocketSink::start_send`, every vtable slot holding it, and its `Ok(())`.
pub fn send(ix: &Index<'_>) -> Found<GatewaySend> {
   let (vtable, start_send_fn, ok_tag) = sink(ix)?;
   let mut start_send_slots = ix
      .image
      .pointers_to(start_send_fn)
      .into_iter()
      .filter(|&slot| {
         slot
            .checked_sub(START_SEND_SLOT)
            .and_then(|table| start_send(ix, table))
            == Some(start_send_fn)
      })
      .collect::<Vec<_>>();
   start_send_slots.push(vtable + START_SEND_SLOT);
   start_send_slots.sort_unstable();
   start_send_slots.dedup();
   Ok(GatewaySend {
      start_send_slots,
      start_send_fn,
      ok_tag,
   })
}

/// Each function boxing the `SocketSink` loads its stream's vtable next,
/// after the sink's own (an arm64 `adrp` loads only a page).
pub fn recv(ix: &Index<'_>) -> Found<GatewayRecv> {
   let (sink, ..) = sink(ix)?;
   let mut polls = ix
      .loads_of(sink..sink + 1)
      .into_iter()
      .filter_map(|(site, _)| {
         let next = ix.function(site)?.steps().into_iter().find_map(|step| {
            match (step.op, step.native) {
               (_, Native::Arm64(Insn::Adrp { .. })) => None,
               (Op::Addr { target, .. }, _) if step.at > site && target != sink => Some(target),
               _ => None,
            }
         })?;
         poll_next(ix, next)
      })
      .collect::<Vec<_>>();
   polls.sort_unstable();
   polls.dedup();
   if polls.is_empty() {
      return Err("no gateway stream vtable follows the SocketSink".to_owned());
   }
   let streams = polls
      .into_iter()
      .map(|poll| {
         let slots = ix
            .image
            .pointers_to(poll)
            .into_iter()
            .filter(|&slot| {
               slot
                  .checked_sub(POLL_NEXT_SLOT)
                  .and_then(|table| poll_next(ix, table))
                  == Some(poll)
            })
            .collect();
         GatewayStream {
            poll_next: poll,
            slots,
         }
      })
      .collect();
   Ok(GatewayRecv { streams })
}

/// `(vtable, start_send, ok_tag)` of the `SocketSink` the gateway connect
/// boxes. Linux arm64 loads the anchor twice (the connect and its error path),
/// so every loading function is read and only one vtable may match.
fn sink(ix: &Index<'_>) -> Found<(usize, usize, u64)> {
   if ix.image.pointer_width != 8 {
      return Err("not a 64-bit image".to_owned());
   }
   let anchor = one("gateway adopt anchor", &ix.text(ADOPT_ANCHOR))?;
   let opens = ix.loaders(anchor..anchor + 1);
   if opens.is_empty() {
      return Err("gateway adopt anchor is never loaded".to_owned());
   }
   let panics = ix.text(START_SEND_PANIC);
   if panics.is_empty() {
      return Err("start_send panic string not found".to_owned());
   }

   let mut matches = opens
      .iter()
      .flat_map(Func::steps)
      .filter_map(|step| {
         let Op::Addr { target: vtable, .. } = step.op else {
            return None;
         };
         let start_send = start_send(ix, vtable)?;
         let steps = ix.func(start_send).ok()?.steps();
         steps
            .iter()
            .any(|step| matches!(step.op, Op::Addr { target, .. } if panics.contains(&target)))
            .then_some(())?;
         Some((vtable, start_send, ok_tag(ix, &steps)?))
      })
      .collect::<Vec<_>>();
   matches.sort_unstable();
   matches.dedup_by_key(|&mut (_, start_send, _)| start_send);
   one("SocketSink vtable", &matches)
}

/// The `Ok(())` niche tag, `u64::MAX - 1` or `u64::MAX`, that `start_send`
/// stores to its return slot.
fn ok_tag(ix: &Index<'_>, steps: &[Step]) -> Option<u64> {
   let regs = regs_of(ix, steps);
   let mut index = 0;
   let mut tag = None;
   flow::follow(ix.isa, steps, ix.isa.sret(), |step, holds| {
      let before = &regs[index];
      index += 1;
      let Op::Store {
         value,
         base,
         offset: 0,
         size: 8,
      } = step.op
      else {
         return;
      };
      let value = match value {
         Value::Imm(value) => Val::Imm(value),
         Value::Reg(reg) => before[usize::from(reg)],
      };
      if let Val::Imm(found @ (0xFFFF_FFFF_FFFF_FFFE | 0xFFFF_FFFF_FFFF_FFFF)) = value
         && holds(base)
      {
         tag.get_or_insert(found);
      }
   });
   tag
}

/// The words of a Rust vtable at `vtable`: drop, size, align, then methods.
fn vtable_words<const N: usize>(ix: &Index<'_>, vtable: usize) -> Option<[usize; N]> {
   if !vtable.is_multiple_of(8) {
      return None;
   }
   let mut words = [0; N];
   for (slot, word) in words.iter_mut().enumerate() {
      *word = ix.image.read_usize(vtable.checked_add(slot * 8)?)?;
   }
   let [_, size, align, ..] = words[..] else {
      return None;
   };
   ((0x20..=0x2000).contains(&size) && align.is_power_of_two() && align <= 64).then_some(words)
}

/// `start_send` of a `dyn Sink` vtable: `poll_ready`, `start_send`,
/// `poll_flush`, `poll_close`.
fn start_send(ix: &Index<'_>, vtable: usize) -> Option<usize> {
   let [
      drop_fn,
      _,
      _,
      poll_ready,
      start_send,
      poll_flush,
      poll_close,
   ] = vtable_words::<7>(ix, vtable)?;
   [drop_fn, poll_ready, start_send, poll_flush, poll_close]
      .into_iter()
      .all(|func| ix.image.is_function(func))
      .then_some(start_send)
}

/// `poll_next` of a `dyn Stream` vtable: `poll_next`, `size_hint`. Windows'
/// default `size_hint` is a leaf with no `.pdata` entry.
fn poll_next(ix: &Index<'_>, vtable: usize) -> Option<usize> {
   let [drop_fn, _, _, poll, size_hint] = vtable_words::<5>(ix, vtable)?;
   (ix.image.is_function(drop_fn) && ix.image.is_function(poll) && ix.image.is_code(size_hint))
      .then_some(poll)
}

/// Outgoing voice gateway `Send::poll` and the `tungstenite::Message` /
/// `bytes::Bytes` layout needed to rewrite or drop text frames in place.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct VoiceGatewaySend {
   pub send_poll:      usize,
   pub bytes_from_vec: usize,
   pub drop_msg:       usize,
   pub msg_size:       usize,
   pub bytes_offset:   usize,
   pub ptr_offset:     usize,
   pub len_offset:     usize,
   pub text_tag:       u64,
   pub none_tag:       u64,
   pub ok_tag:         u8,
   pub pending_tag:    u8,
}

/// Locates Discord Phoenix's voice gateway `Send::poll` and its message layout.
pub fn voice_send(ix: &Index<'_>) -> Found<VoiceGatewaySend> {
   if ix.image.pointer_width != 8 {
      return Err("not a 64-bit image".to_owned());
   }
   let send_loop = locate_voice_send_loop(ix)?;
   let (send_poll, feed_poll) = locate_voice_feed_poll(ix, send_loop)?;
   entry_hookable(ix, send_poll.start)?;
   let driver = ix.source(VOICE_DRIVER);
   if let Some(other) = send_poll
      .callers()
      .iter()
      .find(|caller| !driver.iter().any(|func| func.start == caller.start))
   {
      return Err(format!("voice Send::poll is shared with {other:?}"));
   }

   let (msg_size, none_tag, start_send_fn, ok_tag, pending_tag) = decode_feed_poll(ix, feed_poll)?;
   let (drop_msg, ptr_offset, len_offset) = decode_message_drop(ix, start_send_fn, msg_size)?;
   let (bytes_from_vec, bytes_offset, text_tag) = locate_bytes_from_vec(
      ix,
      send_loop,
      send_poll.start,
      msg_size,
      ptr_offset,
      len_offset,
   )?;

   Ok(VoiceGatewaySend {
      send_poll: send_poll.start,
      bytes_from_vec,
      drop_msg,
      msg_size,
      bytes_offset,
      ptr_offset,
      len_offset,
      text_tag,
      none_tag,
      ok_tag,
      pending_tag,
   })
}

fn locate_voice_send_loop<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   let exact = |needle: &[u8]| {
      ix.text(needle)
         .into_iter()
         .flat_map(|hit| ix.flat_loaders(hit..hit + 1))
         .map(|func| func.start)
         .collect::<Vec<_>>()
   };
   let mut arrows = exact(VOICE_SEND_ARROW);
   let mut failed = exact(VOICE_SEND_FAILED);
   if arrows.is_empty() {
      arrows = ix
         .literal(VOICE_SEND_ARROW)
         .iter()
         .map(|f| f.start)
         .collect();
   }
   if failed.is_empty() {
      failed = ix
         .literal(VOICE_SEND_FAILED)
         .iter()
         .map(|f| f.start)
         .collect();
   }
   let mut common = arrows
      .into_iter()
      .filter(|start| failed.contains(start))
      .collect::<Vec<_>>();
   common.sort_unstable();
   common.dedup();
   let start = one("voice gateway send loop", &common)?;
   ix.func(start)
}

fn locate_voice_feed_poll<'ix>(
   ix: &'ix Index<'ix>,
   send_loop: Func<'ix>,
) -> Found<(Func<'ix>, Func<'ix>)> {
   let feed_panics = ix.text(FEED_AFTER_COMPLETION);
   if feed_panics.is_empty() {
      return Err("Feed::poll panic string not found".to_owned());
   }
   let loads_panic = |func: Func<'_>| {
      func
         .flat_steps()
         .iter()
         .any(|step| matches!(step.op, Op::Addr { target, .. } if feed_panics.contains(&target)))
   };
   let mut callees = send_loop.calls();
   callees.sort_unstable();
   callees.dedup();

   let mut matches = Vec::new();
   for callee_addr in callees {
      let Ok(callee) = ix.func(callee_addr) else {
         continue;
      };
      if loads_panic(callee) {
         matches.push((callee, callee));
         continue;
      }
      let mut inner = callee.calls();
      inner.sort_unstable();
      inner.dedup();
      matches.extend(
         inner
            .into_iter()
            .filter_map(|addr| ix.func(addr).ok())
            .filter(|&func| loads_panic(func))
            .map(|feed| (callee, feed)),
      );
   }
   match matches.as_slice() {
      [only] => Ok(*only),
      _ => Err(format!("voice Send::poll matched {} times", matches.len())),
   }
}

fn decode_feed_poll(ix: &Index<'_>, feed_poll: Func<'_>) -> Found<(usize, u64, usize, u8, u8)> {
   let this_reg = ix
      .isa
      .slot_arg(0)
      .ok_or_else(|| "target ISA has no slot_arg(0)".to_owned())?;
   let steps = feed_poll.flat_steps();
   let regs = regs_of(ix, &steps);

   let mut msg_size = None;
   let mut none_store = None;
   let mut index = 0;
   flow::follow(ix.isa, &steps, this_reg, |step, holds| {
      let before = &regs[index];
      index += 1;
      match step.op {
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if holds(base) && (32..=128).contains(&offset) => {
            if let Ok(size) = usize::try_from(offset) {
               msg_size.get_or_insert(size);
            }
         },
         Op::Store {
            value,
            base,
            offset: 0,
            size: 8,
         } if holds(base) => {
            let val = match value {
               Value::Imm(imm) => Some(imm),
               Value::Reg(reg) => {
                  if let Val::Imm(imm) = before[usize::from(reg)] {
                     Some(imm)
                  } else {
                     None
                  }
               },
            };
            if let Some(tag @ (0xFFFF_FFFF_FFFF_FFFE | 0xFFFF_FFFF_FFFF_FFFF)) = val {
               none_store.get_or_insert((index - 1, tag));
            }
         },
         _ => {},
      }
   });

   let msg_size = msg_size.ok_or_else(|| "could not determine Option<Message> size".to_owned())?;
   let (clear_at, none_tag) =
      none_store.ok_or_else(|| "could not locate Option<Message>::take store".to_owned())?;

   let poll_ready_at = steps[..clear_at]
      .iter()
      .rposition(|step| matches!(step.op, Op::Call(_)))
      .ok_or_else(|| "could not locate Sink::poll_ready call in Feed::poll".to_owned())?;
   let (start_send_at, start_send_fn) = steps[clear_at + 1..]
      .iter()
      .enumerate()
      .find_map(|(rel, step)| {
         let Op::Call(target) = step.op else {
            return None;
         };
         Some((clear_at + 1 + rel, target))
      })
      .ok_or_else(|| "could not locate Sink::start_send call in Feed::poll".to_owned())?;

   let byte_cmp = |step: &Step| -> Option<u8> {
      match step.op {
         Op::Cmp { value, .. } | Op::CmpMem { size: 1, value, .. } => u8::try_from(value).ok(),
         _ => None,
      }
   };
   let ok_tag = steps[start_send_at + 1..]
      .iter()
      .find_map(byte_cmp)
      .ok_or_else(|| "could not determine start_send Ok tag".to_owned())?;
   let pending_tag = steps[poll_ready_at + 1..clear_at]
      .iter()
      .filter_map(byte_cmp)
      .find(|&tag| tag != ok_tag)
      .ok_or_else(|| "could not determine Poll::Pending tag".to_owned())?;

   Ok((msg_size, none_tag, start_send_fn, ok_tag, pending_tag))
}

fn decode_message_drop(
   ix: &Index<'_>,
   start_send_fn: usize,
   msg_size: usize,
) -> Found<(usize, usize, usize)> {
   let msg_arg = ix
      .isa
      .arg(0)
      .ok_or_else(|| "target ISA has no arg(0)".to_owned())?;
   let ptr_arg = ix
      .isa
      .arg(1)
      .ok_or_else(|| "target ISA has no arg(1)".to_owned())?;
   let len_arg = ix
      .isa
      .arg(2)
      .ok_or_else(|| "target ISA has no arg(2)".to_owned())?;

   let start_send = ix.func(start_send_fn)?;
   let mut callees = start_send.calls();
   callees.sort_unstable();
   callees.dedup();

   let mut found = Vec::new();
   for callee_addr in callees {
      let Ok(callee) = ix.func(callee_addr) else {
         continue;
      };
      if callee.size() > 512 {
         continue;
      }
      let steps = callee.flat_steps();
      let has_indirect = steps.iter().any(|step| {
         matches!(
            step.native,
            Native::Arm64(Insn::Br { .. } | Insn::Blr { .. })
         ) || matches!(
            step.native,
            Native::X86(iced_x86::Mnemonic::Jmp | iced_x86::Mnemonic::Call)
         ) && step.op == Op::Other
      });
      let has_close_check = steps.iter().any(|step| {
         matches!(
            step.op,
            Op::Cmp {
               value: 4 | 0xFFFF | 0xFFFF_FFFF_FFFF_FFFF,
               ..
            } | Op::CmpMem {
               value: 4 | 0xFFFF | 0xFFFF_FFFF_FFFF_FFFF,
               ..
            } | Op::Imm { value: 0xFFFF, .. }
         )
      });
      if !has_indirect || !has_close_check {
         continue;
      }

      let mut ptr_offset = None;
      let mut len_offset = None;
      follow_cfg(ix.isa, &steps, msg_arg, |step, holds| {
         match step.op {
            Op::Load {
               reg,
               base,
               offset,
               size: 8,
            } if holds(base) => {
               if reg == ptr_arg {
                  ptr_offset = usize::try_from(offset).ok();
               } else if reg == len_arg {
                  len_offset = usize::try_from(offset).ok();
               }
            },
            Op::LoadPair {
               regs: [r0, r1],
               base,
               offset,
               size: 8,
            } if holds(base) => {
               if r0 == ptr_arg {
                  ptr_offset = usize::try_from(offset).ok();
               } else if r0 == len_arg {
                  len_offset = usize::try_from(offset).ok();
               }
               if r1 == ptr_arg {
                  ptr_offset = usize::try_from(offset + 8).ok();
               } else if r1 == len_arg {
                  len_offset = usize::try_from(offset + 8).ok();
               }
            },
            _ => {},
         }
      });

      if let (Some(ptr), Some(len)) = (ptr_offset, len_offset)
         && (8..msg_size).contains(&ptr)
         && (8..msg_size).contains(&len)
         && ptr != len
         && ptr.is_multiple_of(8)
         && len.is_multiple_of(8)
      {
         found.push((callee.start, ptr, len));
      }
   }

   one("tungstenite::Message drop", &found)
}

fn locate_bytes_from_vec(
   ix: &Index<'_>,
   send_loop: Func<'_>,
   send_poll: usize,
   msg_size: usize,
   ptr_offset: usize,
   len_offset: usize,
) -> Found<(usize, usize, u64)> {
   let steps = send_loop.flat_steps();
   let mut near_calls = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      if step.op == Op::Call(send_poll) {
         for prior in &steps[at.saturating_sub(32)..at] {
            if let Op::Call(target) = prior.op
               && target != send_poll
            {
               near_calls.push(target);
            }
         }
      }
   }
   near_calls.sort_unstable();
   near_calls.dedup();

   let mut wrappers = Vec::new();
   let mut candidates = Vec::new();
   let mut visited = HashMap::new();
   for target in near_calls {
      wrappers.extend(inspect_msg_from_string(ix, target));
      collect_bytes_from_vec_candidates(ix, target, 2, &mut visited, &mut candidates);
   }
   candidates.sort_unstable();
   candidates.dedup();
   let bytes_from_vec = one("Bytes::from(Vec<u8>)", &candidates)?;

   wrappers.sort_unstable();
   wrappers.dedup();
   let (bytes_offset, text_tag) = one("Message::Text wrapper", &wrappers)?;
   if bytes_offset + 32 > msg_size || bytes_offset > ptr_offset.min(len_offset) {
      return Err(format!(
         "invalid Bytes offset {bytes_offset:#x} for msg_size {msg_size:#x} (ptr {ptr_offset:#x}, \
          len {len_offset:#x})"
      ));
   }
   Ok((bytes_from_vec, bytes_offset, text_tag))
}

/// Checks whether `target` wraps `Bytes::from(Vec<u8>)` into
/// `Message::Text(Utf8Bytes)` by storing tag 0 at `[sret + 0]` and passing
/// `sret + offset` to its callee.
fn inspect_msg_from_string(ix: &Index<'_>, target: usize) -> Option<(usize, u64)> {
   let func = ix.func(target).ok()?;
   if func.size() > 96 {
      return None;
   }
   let sret = ix.isa.sret();
   let steps = func.flat_steps();
   let mut bytes_offset = None;
   let mut zero_tag = false;
   flow::follow(ix.isa, &steps, sret, |step, holds| {
      match step.op {
         Op::Offset { reg, base, offset }
            if reg == sret && holds(base) && (8..=32).contains(&offset) =>
         {
            bytes_offset = usize::try_from(offset).ok();
         },
         Op::Store {
            value,
            base,
            offset: 0,
            size: 8,
         } if holds(base) && ix.isa.is_zero(value) => {
            zero_tag = true;
         },
         _ => {},
      }
   });
   if zero_tag
      && let Some(off) = bytes_offset
      && func.calls().len() == 1
   {
      return Some((off, 0));
   }
   None
}

fn collect_bytes_from_vec_candidates(
   ix: &Index<'_>,
   addr: usize,
   depth: u8,
   visited: &mut HashMap<usize, u8>,
   out: &mut Vec<usize>,
) {
   if visited
      .get(&addr)
      .is_some_and(|&searched| searched >= depth)
   {
      return;
   }
   visited.insert(addr, depth);
   let Ok(func) = ix.func(addr) else {
      return;
   };
   if is_bytes_from_vec(ix, func) {
      out.push(func.start);
      return;
   }
   if depth == 0 {
      return;
   }
   for callee in func.calls() {
      collect_bytes_from_vec_candidates(ix, callee, depth - 1, visited, out);
   }
}

fn is_bytes_from_vec(ix: &Index<'_>, func: Func<'_>) -> bool {
   if !(64..=512).contains(&func.size()) {
      return false;
   }
   let Some(vec_arg) = ix.isa.slot_arg(0) else {
      return false;
   };
   let steps = func.flat_steps();
   let mut loads_0 = false;
   let mut loads_16 = false;
   follow_cfg(ix.isa, &steps, vec_arg, |step, holds| {
      match step.op {
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if holds(base) => {
            match offset {
               0 => loads_0 = true,
               16 => loads_16 = true,
               _ => {},
            }
         },
         Op::VecLoad {
            base,
            offset,
            size: 16,
            ..
         } if holds(base) => {
            match offset {
               0 => loads_0 = true,
               8 => loads_16 = true,
               _ => {},
            }
         },
         _ => {},
      }
   });
   if !loads_0 || !loads_16 {
      return false;
   }
   let (Some(arg0), Some(arg1)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return false;
   };
   steps.iter().zip(regs_of(ix, &steps)).any(|(step, regs)| {
      matches!(step.op, Op::Call(_))
         && matches!(regs[usize::from(arg0)], Val::Imm(24))
         && matches!(regs[usize::from(arg1)], Val::Imm(8))
   })
}

/// Like [`flow::follow`], but resets register state across early-return
/// epilogues so a popped callee-saved register in a cold return branch does not
/// poison subsequent basic blocks.
fn follow_cfg(
   isa: Isa,
   steps: &[Step],
   entry: Reg,
   mut visit: impl FnMut(&Step, &dyn Fn(Reg) -> bool),
) {
   let mut copies = 1_u32 << entry;
   let mut incoming = HashMap::<usize, u32>::new();
   let mut ended = false;
   for (index, step) in steps.iter().enumerate() {
      if let Some(joined) = incoming.remove(&step.at) {
         copies = if ended { joined } else { copies & joined };
         ended = false;
      }
      if ended {
         continue;
      }
      let holds = |reg: Reg| copies & (1_u32 << reg) != 0;
      visit(step, &holds);
      let alias = match step.op {
         Op::Move { dst, src } if holds(src) => Some(dst),
         _ => None,
      };
      copies &= !step.writes;
      if flow::calls(step) && !flow::probes_stack(isa, steps, index) {
         copies &= !isa.caller_saved();
      }
      if let Some(dst) = alias {
         copies |= 1_u32 << dst;
      }
      match step.op {
         Op::Branch(target) => {
            incoming
               .entry(target)
               .and_modify(|mask| *mask &= copies)
               .or_insert(copies);
         },
         Op::Jump(target) => {
            incoming
               .entry(target)
               .and_modify(|mask| *mask &= copies)
               .or_insert(copies);
            ended = true;
         },
         Op::Ret => ended = true,
         _ if flow::jumps_away(step) => ended = true,
         _ => {},
      }
   }
}

#[test]
fn a_list_past_a_loads_reach_is_read_and_pushed_to() {
   use crate::index::test_image::{BASE, arm64};

   // The observers' list at 0x8318 in 2.0.102170 for macOS: the dispatcher
   // reading it, and their registration.
   let reads = [
      0x5290_6308, // mov w8, #0x8318
      0xF940_77E9, // ldr x9, [sp, #0xe8]
      0x8B08_0136, // add x22, x9, x8
      0xF940_02C8, // ldr x8, [x22]
      0xA941_4ED5, // ldp x21, x19, [x22, #0x10]
      0xD65F_03C0, // ret
   ];
   let pushes = [
      0xF940_0009, // ldr x9, [x0]
      0x9140_2134, // add x20, x9, #8, lsl #12
      0x910C_6293, // add x19, x20, #0x318
      0xF901_9A88, // str x8, [x20, #0x330]
      0xD65F_03C0, // ret
   ];
   arm64(&reads, |ix| {
      let locks = list_locks(ix.isa, &ix.func(BASE).unwrap().steps());
      assert_eq!(locks, [0x8318]);
   });
   arm64(&pushes, |ix| {
      let ops = far_ops(ix.isa, &ix.func(BASE).unwrap().steps()).collect::<Vec<_>>();
      assert!(matches!(ops[2], Op::Offset { offset: 0x8318, .. }));
      assert!(matches!(ops[3], Op::Store { offset: 0x8330, .. }));
   });
}

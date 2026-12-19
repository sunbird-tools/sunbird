//! The chat's message rows: `MessageRow::render`, the body builder it calls,
//! and the fields their arguments keep the message in.

use std::ops::Range;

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
      flow,
   },
};

/// Where a row or a message keeps a field the locators read.
const FIELD: Range<isize> = 0x100..0x2000;

/// How far before a `message-content-` load its id argument is formed. The
/// `&message.id` helper on Linux branches between two templates in between.
const ARG_REACH: usize = 32;

/// `MessageRow::render`, and both paths from its row to the message id.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageRow {
   pub func:       usize,
   /// `row + id` holds the row's own copy of the id.
   pub id:         usize,
   /// `row + rc` holds the message's `Rc`.
   pub rc:         usize,
   /// The message inside the `Rc` allocation.
   pub value:      usize,
   /// `message + message_id` holds the id.
   pub message_id: usize,
   /// Whether `func` hands back an `AnyElement`, which the runtime may wrap.
   /// The row's helper, which `func` falls back to when no render is found,
   /// builds the row's own 0x260-byte element in place instead.
   pub any_element: bool,
   pub redraw:      Option<super::gpui::RenderArgs>,
}

/// The one caller of every helper formatting `message-content-{id}`. One
/// helper takes the row, opens with `message = row.rc + value` and formats
/// `&row.id`. The others take the message and format `&message.id`.
pub fn message_row(ix: &Index<'_>) -> Found<MessageRow> {
   const NEEDLE: &[u8] = b"\x10message-content-";
   let templates = ix.text(NEEDLE);
   // Flattened: arm64 ELF builds form the field address inside outlined
   // stubs. From build 101557 another view formats an id copied to its own
   // stack, which no field of a row or message holds.
   let helpers = ix
      .literal(NEEDLE)
      .iter()
      .filter_map(|helper| {
         let steps = helper.flat_steps();
         Some((*helper, formatted(ix, &steps, &templates)?, steps))
      })
      .collect::<Vec<_>>();
   if helpers.len() < 2 {
      return Err(format!(
         "{} message-content helpers format a field",
         helpers.len()
      ));
   }
   let common = helpers
      .iter()
      .map(|(helper, ..)| helper.callers())
      .reduce(|common, parents| common.and(&parents))
      .ok_or("no message-content helper")?;

   let (mut row, mut message, mut inlined) = (None, None, None);
   for (helper, id, steps) in &helpers {
      let id = *id;
      match (rc_deref(ix, steps), row) {
         (Some(path), None) => {
            row = Some((id, path));
            inlined = Some(*helper);
         },
         (Some(_), Some(_)) => return Err("two helpers take the row".to_owned()),
         (None, _) if message.is_some_and(|known| known != id) => {
            return Err("the message helpers format different fields".to_owned());
         },
         (None, _) => message = Some(id),
      }
   }
   let (id, (rc, value)) = row.ok_or("no message-content helper takes the row")?;
   // The render alone loads the visit id template. Build 2383 reaches the
   // helpers only through a function pointer, and 2.0.3 through a closure
   // that becomes their one common caller, so that caller is a fallback.
   let render = ix
      .literal(b"chat-visit-")
      .one("MessageRow::render")
      .or_else(|err| common.one("MessageRow::render").map_err(|_| err));
   let (func, any_element, redraw) = match render {
      Ok(func) => (func.start, true, super::gpui::render_args(ix, &func)),
      // Then only a table of renderers reaches the row's helper.
      Err(err) => {
         let helper = inlined
            .filter(|helper| helper.callers().is_empty() && takes_row(ix, helper, rc))
            .ok_or(err)?;
         (helper.start, false, None)
      },
   };
   Ok(MessageRow {
      func,
      id,
      rc,
      value,
      message_id: message.ok_or("no message-content helper takes the message")?,
      any_element,
      redraw,
   })
}

/// Whether `render` reads `row.rc` straight off the row, its first argument
/// besides the hidden return pointer, as `MessageRow::render` does.
fn takes_row(ix: &Index<'_>, render: &Func<'_>, rc: usize) -> bool {
   const HEAD: usize = 64;
   let (Some(row), Ok(rc)) = (ix.isa.slot_arg(0), isize::try_from(rc)) else {
      return false;
   };
   render.flat_steps().iter().take(HEAD).any(|step| {
      matches!(step.op, Op::Load { base, offset, size: 8, .. } if base == row && offset == rc)
   })
}

/// The stack pointer and the frame pointers the prologue sets from it, like
/// Win64's `lea rbp, [rsp + n]` and arm64's `add x29, sp, #n`.
pub(crate) fn frame(ix: &Index<'_>, steps: &[Step]) -> Vec<Reg> {
   const PROLOGUE: usize = 16;
   let sp = ix.isa.sp();
   let mut regs = vec![sp];
   regs.extend(steps.iter().take(PROLOGUE).filter_map(|step| {
      match step.op {
         Op::Offset { reg, base, .. }
         | Op::Move {
            dst: reg,
            src: base,
         } if base == sp => Some(reg),
         _ => None,
      }
   }));
   regs
}

/// The field whose address is formed last before a load of `templates`.
fn formatted(ix: &Index<'_>, steps: &[Step], templates: &[usize]) -> Option<usize> {
   let frame = frame(ix, steps);
   steps
      .iter()
      .enumerate()
      .filter(|(_, step)| matches!(step.op, Op::Addr { target, .. } if templates.contains(&target)))
      .find_map(|(at, _)| {
         steps[at.saturating_sub(ARG_REACH)..at]
            .iter()
            .rev()
            .find_map(|step| {
               match step.op {
                  Op::Offset { base, offset, .. }
                     if !frame.contains(&base) && FIELD.contains(&offset) =>
                  {
                     usize::try_from(offset).ok()
                  },
                  _ => None,
               }
            })
      })
}

/// `(rc, value)` from a head that loads `row.rc` and takes `value` past the
/// pointer within twelve instructions (arm64 ELF builds put an outlined
/// stub's register moves in between, and Windows arm64 2.0.100825 nine steps
/// spilling its arguments and setting drop flags).
fn rc_deref(ix: &Index<'_>, steps: &[Step]) -> Option<(usize, usize)> {
   const HEAD: usize = 64;
   const NEXT: usize = 12;
   let frame = frame(ix, steps);
   let head = &steps[..steps.len().min(HEAD)];
   head.iter().enumerate().find_map(|(at, step)| {
      let Op::Load {
         reg,
         base,
         offset: rc,
         size: 8,
      } = step.op
      else {
         return None;
      };
      if frame.contains(&base) || !FIELD.contains(&rc) {
         return None;
      }
      // macOS inlines a thunk that loads `[[x0] + rc]`, a field of another
      // object than the row.
      let chased = head[..at]
         .iter()
         .rev()
         .find(|prev| prev.writes & (1 << base) != 0)
         .is_some_and(|prev| matches!(prev.op, Op::Load { .. }));
      if chased {
         return None;
      }
      // Up to the first step that writes `reg` or calls out.
      let mut value = None;
      for next in &head[at + 1..head.len().min(at + 1 + NEXT)] {
         match next.op {
            Op::Offset { base, offset, .. } if base == reg && (1..0x40).contains(&offset) => {
               value = Some(offset);
               break;
            },
            Op::Call(_) | Op::Jump(_) | Op::Ret => break,
            _ if next.writes & (1 << reg) != 0 => break,
            _ => {},
         }
      }
      let value = value?;
      Some((usize::try_from(rc).ok()?, usize::try_from(value).ok()?))
   })
}

/// `build_message_body(&MessageViewData, &mut config, ..)`, and where the
/// message keeps its id and the config its text colors.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageBody {
   pub func:       usize,
   pub message_id: usize,
   /// `&config.row_colors`, a block of `u32` colors.
   pub row_colors: usize,
}

/// The function `render_row` calls that loads the `message-edited-` template.
///
/// Its head loads the id off the first argument, and the colors' address is
/// taken off the second, or a copy of it reloaded from the stack.
pub fn message_body(ix: &Index<'_>, render_row: usize) -> Found<MessageBody> {
   const HEAD: usize = 0x60;
   const BLOCK: usize = 0x100;
   const COLORS: Range<u64> = 0x80..0x400;
   let (message, config) = (
      ix.isa.arg(0).ok_or("no first argument register")?,
      ix.isa.arg(1).ok_or("no second argument register")?,
   );
   let func = body_builder(ix, render_row)?;
   let flat = func.flat_steps();
   // From build 101557 Linux calls the body through a wrapper that packs its
   // arguments, the message first and the config second, into one struct.
   let packed = packed_args(ix, &func, &flat, config, HEAD);
   // Each read is followed from where its register gets the argument.
   let from = |at: usize| {
      let next = flat
         .iter()
         .position(|step| step.at == at)
         .map_or(0, |at| at + 1);
      &flat[next..]
   };
   let (hooked, message_steps, message, config_steps, config) = match packed {
      Some(Packed {
         wrapper,
         message: (message_at, message),
         config: (config_at, config),
      }) => {
         (
            wrapper.start,
            from(message_at),
            message,
            from(config_at),
            config,
         )
      },
      None => (func.start, &flat[..], message, &flat[..], config),
   };
   let head = &message_steps[..message_steps.len().min(HEAD)];

   let mut message_id = None;
   flow::follow(ix.isa, &without_restores(ix.isa, head), message, |step, holds| {
      if let Op::Load {
         base,
         offset,
         size: 8,
         ..
      } = step.op
         && message_id.is_none()
         && holds(base)
         && (0x100..0x800).contains(&offset)
      {
         message_id = usize::try_from(offset).ok();
      }
   });
   let message_id = message_id.ok_or("message body id load not found")?;

   let mut row_colors = None;
   // arm64 101056 steps a copy of the config with `ldr x8, [x11, #0xc0]!` and
   // takes the colors off the stepped copy.
   let mut stepped = [0_isize; 32];
   flow::follow(
      ix.isa,
      &without_restores(ix.isa, &config_steps[..config_steps.len().min(BLOCK)]),
      config,
      |step, holds| {
         if let Op::Offset { base, offset, .. } = step.op
            && row_colors.is_none()
            && holds(base)
         {
            row_colors = u64::try_from(offset + stepped[usize::from(base)])
               .ok()
               .filter(|offset| COLORS.contains(offset))
               .and_then(|offset| usize::try_from(offset).ok());
         }
         for (reg, by) in stepped.iter_mut().enumerate() {
            if step.writes & 1 << reg != 0 {
               *by = 0;
            }
         }
         if let Some((base, by)) = step.writeback
            && holds(base)
         {
            stepped[usize::from(base)] += by;
         }
      },
   );
   Ok(MessageBody {
      func: hooked,
      message_id,
      row_colors: row_colors.ok_or("message body colors not found")?,
   })
}

/// The loader of the `message-edited-` template that `render_row` calls.
fn body_builder<'ix>(ix: &'ix Index<'_>, render_row: usize) -> Found<Func<'ix>> {
   let called = |func: &Func<'_>| {
      func
         .callers()
         .iter()
         .any(|caller| caller.start == render_row)
   };
   let loaders = ix.literal(b"\x0fmessage-edited-");
   // Build 2383 reaches the builder only through its dispatch table, like the
   // render itself, and 2.0.3 through a wrapper. The builder's helper loads
   // the template too, so the builder is the loader no other loader calls.
   if loaders.iter().any(called) {
      loaders.filter(called).one("message body builder")
   } else {
      // From build 101557 the builder reaches its helper through a
      // function in between.
      const DEPTH: usize = 2;
      let starts = loaders.iter().map(|func| func.start).collect::<Vec<_>>();
      loaders
         .filter(|func| {
            let mut level = func.callers();
            for _ in 0..DEPTH {
               if level.iter().any(|caller| starts.contains(&caller.start)) {
                  return false;
               }
               level = level.callers();
            }
            true
         })
         .one("message body builder")
   }
}

/// A wrapper packing the body's arguments into a struct, and where the body
/// takes each back out, as the step's address and the register it loads.
struct Packed<'ix> {
   wrapper: Func<'ix>,
   message: (usize, Reg),
   config:  (usize, Reg),
}

/// [`Packed`] for `func`, when its one caller packs its arguments.
fn packed_args<'ix>(
   ix: &'ix Index<'_>,
   func: &Func<'ix>,
   flat: &[Step],
   args: Reg,
   head: usize,
) -> Option<Packed<'ix>> {
   let wrapper = func
      .callers()
      .one("")
      .ok()
      .filter(|wrapper| packs_args(ix, wrapper, func.start))?;
   let unpacked = |field: isize| {
      let mut at = None;
      flow::follow(ix.isa, &flat[..flat.len().min(head)], args, |step, holds| {
         if let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = step.op
            && at.is_none()
            && offset == field
            && holds(base)
         {
            at = Some((step.at, reg));
         }
      });
      at
   };
   Some(Packed {
      wrapper,
      message: unpacked(0)?,
      config: unpacked(8)?,
   })
}

/// Whether `wrapper` stores its first two arguments 8 bytes apart on its stack
/// and hands their address to `inner` as its second argument.
fn packs_args(ix: &Index<'_>, wrapper: &Func<'_>, inner: usize) -> bool {
   let (Some(first), Some(second)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return false;
   };
   let steps = wrapper.flat_steps();
   let regs = crate::locate::regs_of(ix, &steps);
   let stored = |arg: Reg, field: isize| {
      steps.iter().zip(&regs).find_map(|(step, regs)| {
         match step.op {
            Op::Store {
               value: Value::Reg(value),
               base,
               offset,
               size: 8,
            } if value == arg => {
               match regs[usize::from(base)] {
                  flow::Val::Stack(at) => Some(at + offset - field),
                  _ => None,
               }
            },
            _ => None,
         }
      })
   };
   let (Some(start), Some(next)) = (stored(first, 0), stored(second, 8)) else {
      return false;
   };
   start == next
      && steps.iter().zip(&regs).any(|(step, regs)| {
         step.op == Op::Call(inner) && regs[usize::from(second)] == flow::Val::Stack(start)
      })
}

/// `steps` without the loads and pops that put a register back from the slot
/// the prologue saved it in. macOS 100825 and every 101056 return early before
/// reading the id or taking the colors' address, and their epilogue would
/// otherwise end the copy the body keeps of an argument in a callee-saved
/// register.
fn without_restores(isa: Isa, steps: &[Step]) -> Vec<Step> {
   const PROLOGUE: usize = 16;
   let sp = isa.sp();
   let mut saves = Vec::<(Reg, isize)>::new();
   for step in steps.iter().take(PROLOGUE) {
      match step.op {
         Op::Store {
            value: Value::Reg(reg),
            base,
            offset,
            size: 8,
         } if base == sp => saves.push((reg, offset)),
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } if base == sp => saves.extend([(first, offset), (second, offset + 8)]),
         _ => {},
      }
   }
   let restores = |step: &Step| {
      // `push imm; pop reg` lowers to `Op::Imm`, which sets a value.
      if matches!(step.writeback, Some((base, 8)) if base == sp) && matches!(step.op, Op::Other) {
         return true;
      }
      match step.op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } => base == sp && saves.contains(&(reg, offset)),
         Op::LoadPair {
            regs: [first, second],
            base,
            offset,
            size: 8,
         } => {
            base == sp && saves.contains(&(first, offset)) && saves.contains(&(second, offset + 8))
         },
         _ => false,
      }
   };
   steps
      .iter()
      .filter(|step| !restores(step))
      .copied()
      .collect()
}

/// Where callers enter `serialize`. 100825 serializes with a third argument,
/// a flag its one wrapper computes from the message before tail-jumping in
/// with the other two untouched, so that wrapper takes the two arguments
/// [`MessageWriter::serialize`] is called with.
fn entry(ix: &Index<'_>, serialize: &Func<'_>) -> Found<usize> {
   const WRAPPER: usize = 0x20;
   let (Some(first), Some(second), Some(flag)) = (ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2))
   else {
      return Err("no argument registers".to_owned());
   };
   let wrappers = serialize
      .callers()
      .filter(|func| {
         let steps = func.steps();
         let Some((last, body)) = steps.split_last() else {
            return false;
         };
         let writes = body.iter().fold(0_u32, |mask, step| mask | step.writes);
         func.size() <= WRAPPER
            && last.op == Op::Jump(serialize.start)
            && !body.iter().any(flow::calls)
            && writes & 1 << flag != 0
            && writes & (1 << first | 1 << second) == 0
      })
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   match wrappers.as_slice() {
      [] => Ok(serialize.start),
      [wrapper] => Ok(*wrapper),
      _ => {
         Err(format!(
            "the Message serializer has {} flag wrappers",
            wrappers.len()
         ))
      },
   }
}

/// `<Message as Serialize>::serialize` into a `serde_json` writer.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageWriter {
   /// `fn(&Message, &mut Serializer<&mut Vec<u8>>) -> Option<Box<Error>>`.
   pub serialize:  usize,
   /// The message's id, the first field it writes.
   pub message_id: usize,
}

/// Locates [`MessageWriter`].
///
/// The serializer is the one function loading `"mention_everyone"` whose
/// first strings are `{` and the `id` key, with `channel_id` and `guild_id`
/// keys and no `kind`. It passes `&message.id` in the fourth argument
/// register beside the `id` key.
pub fn message_writer(ix: &Index<'_>) -> Found<MessageWriter> {
   let (serialize, message_id) = the_serializer(ix, |func, code| Some((func.start, code.id(ix)?)))?;
   Ok(MessageWriter {
      serialize: entry(ix, &ix.func(serialize)?)?,
      message_id,
   })
}

/// Where a `Message` keeps its id and its channel's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageIds {
   /// `Message::id`.
   pub id:         usize,
   /// `Message::channel_id`.
   pub channel_id: usize,
}

/// [`MessageIds`], as the [`MessageWriter`] serializer reads them, each
/// beside its own key. The serializer is picked as [`message_writer`] picks
/// it, so the two never settle on different ones.
pub fn message_ids(ix: &Index<'_>) -> Found<MessageIds> {
   let (id, channel_id) = the_serializer(ix, |_, code| {
      Some((code.id(ix)?, code.field(ix, b"channel_id")))
   })?;
   Ok(MessageIds {
      id,
      channel_id: channel_id.ok_or("no channel_id beside its key in the Message serializer")?,
   })
}

/// What `read` makes of the one serializer among the functions loading
/// `"mention_everyone"`.
fn the_serializer<T>(
   ix: &Index<'_>,
   read: impl Fn(&Func<'_>, &Serializer) -> Option<T>,
) -> Found<T> {
   let mut loaders = ix
      .text(b"mention_everyone")
      .into_iter()
      .flat_map(|hit| ix.flat_loaders(hit..hit + 1))
      .collect::<Vec<_>>();
   loaders.sort_unstable_by_key(|func| func.start);
   loaders.dedup_by_key(|func| func.start);
   let mut found = loaders
      .iter()
      .filter_map(|func| {
         let code = serializer(ix, func)?;
         read(func, &code)
      })
      .collect::<Vec<_>>();
   if found.len() != 1 {
      return Err(format!("{} Message serializers", found.len()));
   }
   Ok(found.remove(0))
}

/// The serializer's code, its key loads and the register it keeps the
/// message in.
struct Serializer {
   code:  Vec<Step>,
   keys:  Vec<KeyLoad>,
   moved: usize,
   base:  Reg,
}

/// A string the serializer loads the address of.
struct KeyLoad {
   /// The index in the serializer's code of the step that loads it.
   step:  usize,
   bytes: Vec<u8>,
}

impl Serializer {
   /// The offset of the field serialized beside the one key `key`. `None`
   /// unless exactly one call takes it.
   fn field(&self, ix: &Index<'_>, key: &[u8]) -> Option<usize> {
      let mut keys = self
         .keys
         .iter()
         .filter(|load| load.bytes.starts_with(key) && self.takes(ix, load.step, key.len()));
      let key_at = keys.next()?.step;
      if keys.next().is_some() {
         return None;
      }
      self.beside(ix, key_at)
   }

   /// The offset of `Message::id`, beside the `id` key the serializer opens
   /// with, so a later key that starts with `id` doesn't make it ambiguous.
   fn id(&self, ix: &Index<'_>) -> Option<usize> {
      let key_at = self.keys.get(1)?.step;
      self.takes(ix, key_at, 2).then_some(())?;
      self.beside(ix, key_at)
   }

   /// Whether the call after the key loaded at step `key_at` takes it, `len`
   /// bytes long, so a longer key that starts with it doesn't count.
   fn takes(&self, ix: &Index<'_>, key_at: usize, len: usize) -> bool {
      let sized = ix
         .isa
         .arg(2)
         .zip(u64::try_from(len).ok())
         .map(|(reg, value)| Op::Imm { reg, value });
      sized.is_some() && self.last_write(ix, key_at, 2) == sized && self.takes_last(key_at)
   }

   /// The offset of the field the call after the key loaded at step `key_at`
   /// serializes, from the address in its fourth argument register. The scan
   /// covers both sides of the key: x86 forms the address before it, arm64
   /// after.
   fn beside(&self, ix: &Index<'_>, key_at: usize) -> Option<usize> {
      let value = ix.isa.arg(3)?;
      match self.last_write(ix, key_at, 3)? {
         Op::Offset { reg, base, offset } if reg == value && base == self.base => {
            self.moved.checked_add_signed(offset)
         },
         _ => None,
      }
   }

   /// Whether the call after the key loaded at step `key_at` takes that key:
   /// no other key is loaded between them.
   fn takes_last(&self, key_at: usize) -> bool {
      self.around(key_at).is_some_and(|(_, to)| {
         !self
            .keys
            .iter()
            .any(|other| other.step > key_at && other.step < to)
      })
   }

   /// The steps from the call before the key loaded at step `key_at` to the
   /// call after it, that one left out. `None` with no call after.
   fn around(&self, key_at: usize) -> Option<(usize, usize)> {
      let from = self
         .code
         .get(..key_at)?
         .iter()
         .rposition(flow::calls)
         .map_or(0, |call| call + 1);
      let to = key_at + self.code.get(key_at..)?.iter().position(flow::calls)?;
      Some((from, to))
   }

   /// The last write to argument register `arg` from the call before the key
   /// loaded at step `key_at` to the call after it, the one that takes the
   /// key. `None` without one or with no call after.
   fn last_write(&self, ix: &Index<'_>, key_at: usize, arg: usize) -> Option<Op> {
      let reg = ix.isa.arg(arg)?;
      let (from, to) = self.around(key_at)?;
      self.code[from..to]
         .iter()
         .rev()
         .find(|step| step.writes & 1 << reg != 0)
         .map(|step| step.op)
   }
}

/// `func`'s code when it is the serializer.
fn serializer(ix: &Index<'_>, func: &Func<'_>) -> Option<Serializer> {
   let code = func.flat_steps();
   let loads = code
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         match (step.op, step.native) {
            (Op::Addr { .. }, Native::Arm64(insn)) if !matches!(insn, Insn::AddImm { .. }) => None,
            (Op::Addr { target, .. }, _) => Some((at, target)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let strings = loads
      .iter()
      .filter_map(|&(at, target)| Some((at, ix.image.read(target, 16)?)))
      .collect::<Vec<_>>();
   let [(_, open), (_, id), ..] = strings.as_slice() else {
      return None;
   };
   let has = |key: &[u8]| strings.iter().any(|(_, text)| text.starts_with(key));
   if !(open.starts_with(b"{")
      && id.starts_with(b"id")
      && has(b"channel_id")
      && has(b"guild_id")
      && !has(b"kind"))
   {
      return None;
   }
   let (moved, base) = message_base(ix, &code)?;
   Some(Serializer {
      code,
      keys: strings
         .into_iter()
         .map(|(step, bytes)| {
            KeyLoad {
               step,
               bytes: bytes.to_vec(),
            }
         })
         .collect(),
      moved,
      base,
   })
}

/// The register the serializer keeps `&Message` in and how far it moved it
/// first: arm64 moves its base once (`ldr xT, [xB, #w]!`), x86 copies the
/// first argument (`mov rbx, rdi`).
fn message_base(ix: &Index<'_>, code: &[Step]) -> Option<(usize, Reg)> {
   let message = ix.isa.arg(0)?;
   code.iter().take(16).find_map(|step| {
      match (step.op, step.native) {
         (
            _,
            Native::Arm64(Insn::Writeback {
               rn,
               imm,
               load: true,
               ..
            }),
         ) => Some((usize::try_from(imm).ok()?, rn)),
         (Op::Move { dst, src }, Native::X86(_)) if src == message => Some((0, dst)),
         _ => None,
      }
   })
}

#[cfg(test)]
mod tests {
   use phoenix_hook::image::Format;

   use super::{
      KeyLoad,
      Serializer,
   };
   use crate::index::{
      Index,
      Isa,
      op,
      test_image::{
         BASE,
         image,
      },
   };

   const SYSV: Isa = Isa::X86_64 { win64: false };

   /// `lea rcx, [rbx + offset]`, the address of a field.
   fn lea(offset: i8) -> Vec<u8> {
      vec![0x48, 0x8D, 0x4B, offset.to_le_bytes()[0]]
   }

   /// `mov edx, 2`, standing in for a key's load: the length of `id`.
   const KEY: [u8; 5] = [0xBA, 2, 0, 0, 0];
   /// `mov edx, 15`, for a longer key.
   const LONG_KEY: [u8; 5] = [0xBA, 15, 0, 0, 0];
   /// `call` to the next instruction, standing in for a field's serializer.
   const CALL: [u8; 5] = [0xE8, 0, 0, 0, 0];

   /// What `read` makes of a serializer of `code`, with the message in `rbx`
   /// moved by 0x100, loading each of `keys` at its step.
   fn serializer_at(
      code: &[&[u8]],
      keys: &[(usize, &[u8])],
      read: impl Fn(&Serializer, &Index<'_>) -> Option<usize>,
   ) -> Option<usize> {
      let bytes = code.concat();
      let image = image(Format::Elf, bytes.clone());
      let ix = Index::new(&image, SYSV);
      let serializer = Serializer {
         code:  op::decode(&image, SYSV, BASE, BASE + bytes.len()),
         keys:  keys
            .iter()
            .map(|&(step, bytes)| {
               KeyLoad {
                  step,
                  bytes: bytes.to_vec(),
               }
            })
            .collect(),
         moved: 0x100,
         base:  3,
      };
      read(&serializer, &ix)
   }

   fn id_field(code: &[&[u8]], keys: &[(usize, &[u8])]) -> Option<usize> {
      serializer_at(code, keys, |serializer, ix| serializer.field(ix, b"id"))
   }

   #[test]
   fn a_field_is_the_address_its_call_gets_beside_its_key() {
      let one = id_field(&[&lea(0x18), &KEY, &CALL], &[(1, b"id")]);
      assert_eq!(one, Some(0x118));
      // The later address is the one the call reads.
      let two = id_field(&[&lea(0x18), &lea(0x20), &KEY, &CALL], &[(2, b"id")]);
      assert_eq!(two, Some(0x120));
      // A field before an arm64 base that moved past it.
      let back = id_field(&[&lea(-8), &KEY, &CALL], &[(1, b"id")]);
      assert_eq!(back, Some(0xF8));
      // A second load of the key leaves which one is the field's unknown.
      let twice = id_field(&[&lea(0x18), &KEY, &CALL, &lea(0x18), &KEY, &CALL], &[
         (1, b"id"),
         (4, b"id"),
      ]);
      assert_eq!(twice, None);
   }

   #[test]
   fn a_field_is_none_unless_its_own_call_gets_the_address() {
      // `mov rcx, [rbx + 0x18]` passes the field by value, so the address
      // the call before formed isn't this one's.
      let loaded = [0x48, 0x8B, 0x4B, 0x18];
      let code: [&[u8]; 6] = [&lea(0x10), &KEY, &CALL, &loaded, &KEY, &CALL];
      assert_eq!(id_field(&code, &[(1, b"{"), (4, b"id")]), None);
      // `mov rcx, r12` replaces the address before the call.
      let replaced = [0x4C, 0x89, 0xE1];
      assert_eq!(
         id_field(&[&lea(0x18), &replaced, &KEY, &CALL], &[(2, b"id")]),
         None
      );
      // No call reads it.
      assert_eq!(id_field(&[&lea(0x18), &KEY], &[(1, b"id")]), None);
   }

   #[test]
   fn the_id_is_beside_the_key_the_serializer_opens_with() {
      let code: [&[u8]; 6] = [&KEY, &lea(0x18), &KEY, &CALL, &LONG_KEY, &CALL];
      let keys: [(usize, &[u8]); 3] = [(0, b"{"), (2, b"id"), (4, b"idempotency_key")];
      // The longer key is passed with its own length, so `id` is only the
      // first.
      assert_eq!(id_field(&code, &keys), Some(0x118));
      assert_eq!(serializer_at(&code, &keys, Serializer::id), Some(0x118));
      // Read as a prefix without that, the one key is a longer one.
      let long = [(1, b"idempotency_key".as_slice())];
      assert_eq!(id_field(&[&lea(0x18), &LONG_KEY, &CALL], &long), None);
      // Nor is a serializer that opens with it.
      let opens_long: [&[u8]; 4] = [&KEY, &lea(0x18), &LONG_KEY, &CALL];
      let keys_long: [(usize, &[u8]); 2] = [(0, b"{"), (2, b"idempotency_key")];
      assert_eq!(serializer_at(&opens_long, &keys_long, Serializer::id), None);
      // A key loaded after it, before the call, is the one the call takes,
      // the opening `id` too.
      let replaced: [&[u8]; 5] = [&KEY, &lea(0x18), &KEY, &KEY, &CALL];
      let keys: [(usize, &[u8]); 3] = [(0, b"{"), (2, b"id"), (3, b"type")];
      assert_eq!(id_field(&replaced, &keys), None);
      assert_eq!(serializer_at(&replaced, &keys, Serializer::id), None);
   }
}

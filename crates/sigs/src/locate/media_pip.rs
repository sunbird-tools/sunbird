//! Discord's own floating player for chat's videos and audio, which `media-pip`
//! turns on. Two things keep it off: an experiment, and a "Sticky media
//! playback" setting that is off by default and only shown on a developer page.
//!
//! Discord keeps each experiment as a static of the values that count as on,
//! its name, its variants, its id and, last, the answer for an account in no
//! variant that counts. The runtime writes that last byte. The setting is a
//! value it reads by its name each time.
//!
//! The player also needs to know which of a message's media is playing, and
//! Discord names none for media in a forwarded message, whose own list of
//! attachments is empty.

use iced_x86::{
   Decoder,
   DecoderOptions,
   Instruction,
   Mnemonic,
   OpKind,
   Register,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Reg,
      Step,
      Value,
   },
   one,
};

const NAME: &[u8] = b"2026-11-media-picture-in-picture";
/// Where the static keeps its name, id and answer.
const NAME_AT: usize = 0x10;
const ID_AT: usize = 0x30;
const ANSWER_AT: usize = 0x38;
const SETTING: &[u8] = b"desktop.media_pip";
/// `lea` of a 64-bit register, which ends where its address starts, a byte
/// for the register later.
const LEA: [u8; 2] = [0x48, 0x8d];
/// The most steps from the namer's start to its test for a link's media, 12 on
/// Linux and 13 on Windows 2.0.102043.
const HEAD: usize = 20;

/// What keeps the floating player off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaPip {
   /// The aligned word whose lowest byte is the experiment's answer, 0 as
   /// Discord ships it.
   pub answer:  usize,
   /// `fn(cx: &App) -> u64`, the setting, packed. Bit 40 is whether it is on.
   pub setting: usize,
   pub namer:   Namer,
}

/// `fn(out: &mut Option<Source>, message: &Message, item: &Item)`, which names
/// the media the player shows, and what it reads to name an attachment.
///
/// An item opens with its attachment's id as an `Option<u64>`, then, at
/// [`LINK_AT`], the id of the link it came from as another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Namer {
   pub entry:       usize,
   /// The byte in an item that says it was forwarded.
   pub forwarded:   usize,
   /// Where an item keeps its place in the message's attachments.
   pub place:       usize,
   /// Where a message keeps its attachments' address, with their count after.
   pub attachments: usize,
   /// The size of an attachment, and where it keeps its id.
   pub stride:      usize,
   pub id:          usize,
}

/// Where an item says whether it came from a link.
pub const LINK_AT: usize = 0x10;

pub fn media_pip(ix: &Index<'_>) -> Found<MediaPip> {
   Ok(MediaPip {
      answer:  answer(ix)?,
      setting: setting(ix)?,
      namer:   namer(ix)?,
   })
}

fn namer(ix: &Index<'_>) -> Found<Namer> {
   let message = ix.isa.slot_arg(0).ok_or("no message register")?;
   let item = ix.isa.slot_arg(1).ok_or("no item register")?;
   let found = ix
      .heads(HEAD, |head| forwarded(head, item).is_some())
      .iter()
      .filter_map(|func| {
         let forwarded = forwarded(&func.head(HEAD), item)?;
         attachment(ix, *func, message, item, forwarded)
      })
      .collect::<Vec<_>>();
   one("floating player's media name", &found)
}

/// The byte an item is refused for: `cmp byte [item + n], 0`, `None` written
/// out, then `cmp byte [item + LINK_AT], 0`.
fn forwarded(head: &[Step], item: Reg) -> Option<usize> {
   let tested = |step: &Step| match step.op {
      Op::CmpMem {
         base,
         offset,
         size: 1,
         value: 0,
      } if base == item => usize::try_from(offset).ok(),
      _ => None,
   };
   let (first, flag) = head
      .iter()
      .enumerate()
      .find_map(|(at, step)| Some((at, tested(step)?)))?;
   let rest = &head[first + 1..];
   let none = rest.iter().position(|step| {
      matches!(step.op, Op::Store { value: Value::Imm(u64::MAX), offset: 0, size: 8, .. })
   })?;
   (rest[none..].iter().find_map(tested) == Some(LINK_AT)).then_some(flag)
}

/// Reads the bounds-checked `attachments[item.place].id == item.id`.
fn attachment(
   ix: &Index<'_>,
   func: Func<'_>,
   message: Reg,
   item: Reg,
   forwarded: usize,
) -> Option<Namer> {
   let code = ix.image.read(func.start, func.size())?;
   let insns = Decoder::with_ip(64, code, func.start as u64, DecoderOptions::NONE)
      .into_iter()
      .collect::<Vec<Instruction>>();
   let [message, item] = [message, item].map(|reg| Register::RAX + u32::from(reg));
   let field = |insn: &Instruction, base| {
      (insn.memory_base() == base && insn.memory_index() == Register::None)
         .then(|| usize::try_from(insn.memory_displacement64()).ok())
         .flatten()
   };
   let loads = |insn: &Instruction, base| {
      (insn.mnemonic() == Mnemonic::Mov && insn.op0_kind() == OpKind::Register)
         .then(|| field(insn, base))
         .flatten()
   };
   let (at, stride) = insns.iter().enumerate().find_map(|(at, insn)| {
      (insn.mnemonic() == Mnemonic::Imul && insn.op_count() == 3)
         .then(|| Some((at, usize::try_from(insn.immediate(2)).ok()?)))
         .flatten()
   })?;
   let same = insns.get(at + 1)?;
   let id = (same.mnemonic() == Mnemonic::Cmp
      && same.memory_index() == insns[at].op0_register())
   .then(|| usize::try_from(same.memory_displacement64()).ok())
   .flatten()?;
   let before = insns[..at].rsplit(|insn| insn.mnemonic() == Mnemonic::Je).next()?;
   let mut from_item = before.iter().filter_map(|insn| loads(insn, item));
   let (Some(8), Some(place), None) = (from_item.next(), from_item.next(), from_item.next())
   else {
      return None;
   };
   let attachments = before.iter().find_map(|insn| loads(insn, message))?;
   let counted = before
      .iter()
      .any(|insn| insn.mnemonic() == Mnemonic::Cmp && field(insn, message) == Some(attachments + 8));
   (counted && id + 8 <= stride).then_some(Namer {
      entry: func.start,
      forwarded,
      place,
      attachments,
      stride,
      id,
   })
}

fn answer(ix: &Index<'_>) -> Found<usize> {
   let words = ix
      .text(NAME)
      .into_iter()
      .flat_map(|name| ix.image.pointers_to(name))
      .filter_map(|slot| slot.checked_sub(NAME_AT))
      .filter(|&at| {
         let word = |offset| ix.image.read_usize(at + offset);
         word(NAME_AT + 8) == Some(NAME.len())
            && word(8) == Some(1)
            && word(0).and_then(|values| ix.image.read(values, 1)) == Some(&[1])
            && word(ID_AT).is_some_and(|id| id != 0 && u32::try_from(id).is_ok())
            && word(ANSWER_AT) == Some(0)
      })
      .map(|at| at + ANSWER_AT)
      .collect::<Vec<_>>();
   one("picture in picture experiment", &words)
}

/// The setting's name is a static that its writers copy whole, and that its
/// one reader takes by reference.
fn setting(ix: &Index<'_>) -> Found<usize> {
   let readers = ix
      .text(SETTING)
      .into_iter()
      .flat_map(|name| ix.image.pointers_to(name))
      .filter(|slot| ix.image.read_usize(slot + 8) == Some(SETTING.len()))
      .flat_map(|slot| ix.image.rip_refs(slot..slot + 1))
      .filter(|&(field, _)| ix.image.read(field - 3, 2) == Some(&LEA))
      .map(|(field, _)| field);
   Ok(ix.funcs(readers).one("sticky media playback setting")?.start)
}

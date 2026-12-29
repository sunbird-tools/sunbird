//! Where Discord takes files into a message, for
//! `file-picker.on-refused-files`.
//!
//! A drop, a paste and the file dialog all hand their files to one function,
//! which stages them or returns the error its callers show. It reports a
//! refusal under the same two names as the check before a send, itself or
//! through a helper only it calls. Both ask the same functions about the
//! account, first whether it has Nitro, then how large a file may be.

use iced_x86::{
   Mnemonic,
   OpKind,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Native,
      Step,
   },
   locate::{
      rows,
      stack_arity,
   },
};

/// What a refusal is reported as, for files too large together and for one.
const SUM: &[u8] = b"uploadSumTooLarge";
const ONE: &[u8] = b"showUploadFileSizeExceededError";
/// The arguments `runtime-desktop`'s detour passes on, with the return slot.
const ARGS: usize = 8;
/// The tag and pointer of a file's data, which follow its draft.
const SOURCE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Uploads {
   /// `fn(out, &client, eager, channel, kind, files, mode, id) -> out`, which
   /// owns the `Vec` at `files` and leaves the ids of the uploads in `out`, or
   /// why it refused them all.
   pub stage:  usize,
   /// `fn(&client) -> bool`, whether the account has Nitro, whose files are
   /// checked only once they upload.
   pub nitro:  usize,
   /// `fn(&client, channel) -> u64`, the most bytes a file may have there.
   pub limit:  usize,
   /// How large a file is in that `Vec`.
   pub file:   usize,
   /// Where a file keeps its size in bytes.
   pub size:   usize,
   /// Where a file keeps its data: a tag, then the `Arc` of its bytes for 0
   /// and of its path for 1.
   pub source: usize,
}

pub fn uploads(ix: &Index<'_>) -> Found<Uploads> {
   let reporting = || ix.literal(SUM).and(&ix.literal(ONE));
   let helpers = reporting().filter(|func| func.callers().len() == 1);
   let stage = if helpers.iter().next().is_none() {
      // Windows builds from 2.0.101989 on have the helper in the function
      // itself, which takes more than the check before a send.
      reporting()
         .filter(|func| stack_arity(ix, func) == Some(ARGS))
         .one("function staging files")?
   } else {
      helpers
         .one("function reporting a refused upload")?
         .callers()
         .one("function staging files")?
   };
   let sending = reporting()
      .filter(|func| func.callers().len() != 1 && func.start != stage.start)
      .one("function checking files before a send")?;
   match stack_arity(ix, &stage) {
      Some(ARGS) => {},
      arity => {
         return Err(format!(
            "{stage:?} takes {arity:?} arguments, expected {ARGS}"
         ));
      },
   }

   let staging = stage.calls();
   let mut shared = Vec::new();
   for callee in sending.calls() {
      if staging.contains(&callee) && !shared.contains(&callee) {
         shared.push(callee);
      }
   }
   let &[nitro, limit, ..] = shared.as_slice() else {
      return Err(format!("{stage:?} and {sending:?} share no two limits"));
   };
   if !staging.windows(2).any(|pair| pair == [nitro, limit]) {
      return Err(format!(
         "{stage:?} does not ask {nitro:#x} right before {limit:#x}"
      ));
   }

   // The check walks the drafts alone, so its stride is short of the file's.
   let files = strides(ix, &stage);
   let (source, size) = staging
      .iter()
      .find_map(|&callee| {
         let check = ix.func(callee).ok()?;
         let draft = strides(ix, &check)
            .into_iter()
            .find(|draft| files.contains(&(draft + SOURCE)))?;
         let size = check.steps().iter().find_map(|step| tested(ix, step))?;
         (size + size_of::<u64>() <= draft).then_some((draft, size))
      })
      .ok_or_else(|| format!("{stage:?} calls no check on the files' sizes"))?;
   Ok(Uploads {
      stage: stage.start,
      nitro,
      limit,
      file: source + SOURCE,
      size,
      source,
   })
}

/// What `func` multiplies counts by, the sizes of the elements it walks.
fn strides(ix: &Index<'_>, func: &Func<'_>) -> Vec<usize> {
   func
      .steps()
      .iter()
      .filter(|step| matches!(step.native, Native::X86(Mnemonic::Imul)))
      .filter_map(|step| usize::try_from(rows::decode(ix, step)?.try_immediate(2).ok()?).ok())
      .collect()
}

/// The field a `cmp qword [file + field], 0` tests, the size of a file that
/// may be empty.
fn tested(ix: &Index<'_>, step: &Step) -> Option<usize> {
   if !matches!(step.native, Native::X86(Mnemonic::Cmp)) {
      return None;
   }
   let insn = rows::decode(ix, step)?;
   let empty = insn.op0_kind() == OpKind::Memory
      && insn.memory_size().size() == size_of::<u64>()
      && insn.try_immediate(1).is_ok_and(|value| value == 0);
   empty.then(|| usize::try_from(insn.memory_displacement64()).ok())?
}

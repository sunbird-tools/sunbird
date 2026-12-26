//! The checks that stop a jump to a blocked or ignored person's message, which
//! `no-unblock-to-jump` turns off.
//!
//! Before any jump, whether from a Jump button or a reply's preview, Discord
//! asks one function why the message might need a prompt first: its author is
//! blocked, ignored or a likely spammer, or nothing at all. It asks for the
//! first two with a call each, and skips to the next question when the answer
//! is no:
//!
//! ```text
//!    call is_blocked ; test al, al ; je next
//!    …
//! next:
//!    call is_ignored ; test al, al ; je spam
//! ```
//!
//! Making both `je` a `jmp` answers no to both, so the jump goes ahead the way
//! it does for anyone else, and the spam prompt stays.
//!
//! The function is found by its spam test, a bit of the author's flags and then
//! the kind of the message: `and r32, 1 << 20`, `je`, `cmp byte [message + n],
//! 0x18`, `je`.

use phoenix_hook::pattern::Pattern;

use crate::{
   Found,
   index::{
      Index,
      Op,
      Step,
   },
   locate::CodePatch,
};

/// The spam test, with either length of the first `je`.
const SPAM: [Pattern; 2] = [
   Pattern::new("81 ?? 00 00 10 00 0F 84 ?? ?? ?? ?? 80 ?? ?? ?? 00 00 18"),
   Pattern::new("81 ?? 00 00 10 00 74 ?? 80 ?? ?? ?? 00 00 18"),
];
/// The most steps from where a question starts to its `je`: its arguments, the
/// call and the test.
const ASKS: usize = 8;

/// The patches answering no to "is the author blocked" and "is the author
/// ignored".
pub fn prompts(ix: &Index<'_>) -> Found<Vec<CodePatch>> {
   let spam = SPAM
      .into_iter()
      .flat_map(|pattern| ix.image.scan(pattern))
      .collect();
   let spam = crate::only(spam, "jump prompt spam test")?;
   let func = ix
      .function(spam)
      .ok_or_else(|| format!("{spam:#x} is in no function"))?;
   let steps = func.steps();
   let blocked = steps
      .windows(3)
      .position(asks)
      .map(|at| at + 2)
      .ok_or("jump prompt: no question at all")?;
   let next = target(&steps[blocked])
      .and_then(|next| steps.iter().position(|step| step.at == next))
      .ok_or("jump prompt: the first question skips out of the function")?;
   let ignored = steps[next..]
      .windows(3)
      .take(ASKS)
      .position(asks)
      .map(|at| next + at + 2)
      .ok_or("jump prompt: no question after the first")?;
   if steps[ignored].at > spam {
      return Err("jump prompt: the questions come after the spam test".to_owned());
   }
   [blocked, ignored]
      .into_iter()
      .map(|at| always(ix, steps[at].at))
      .collect()
}

/// Whether these three steps are a call, a test of its answer and a branch.
fn asks(steps: &[Step]) -> bool {
   matches!(steps, [call, test, branch]
      if matches!(call.op, Op::Call(_))
         && matches!(test.op, Op::Test { size: 1, .. })
         && matches!(branch.op, Op::Branch(_)))
}

fn target(step: &Step) -> Option<usize> {
   match step.op {
      Op::Branch(target) => Some(target),
      _ => None,
   }
}

/// The patch making the `je` at `site` always jump. Its two bytes must share an
/// aligned word, since Discord may run it as it's written.
fn always(ix: &Index<'_>, site: usize) -> Found<CodePatch> {
   match ix.image.read(site, 2) {
      // `je rel32` becomes `nop` and `jmp rel32`.
      Some([0x0F, 0x84]) if site % 8 != 7 => CodePatch::at(ix, site, &[0x90, 0xE9]),
      _ => {
         Err(format!(
            "jump prompt: the branch at {site:#x} is no patchable je"
         ))
      },
   }
}

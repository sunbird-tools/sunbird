//! What a phone's chat makes of the text in its message box as it sends it.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
   },
   one,
};

/// The functions a send runs on the box's trimmed text, in this order. Each is
/// `f(state: &State, channel: u64, text: *const u8, len: usize)`, writes its
/// answer where `x8` points and changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Outgoing {
   /// What a text like `s/old/new` does to another message instead of being
   /// sent, [`NO_SHORTCUT`] in the first word for any other text.
   pub shortcut: usize,
   /// The text with a mention for each name typed by hand, a `String`.
   pub mentions: usize,
   /// What goes out for that: a `String` with emoji for the smileys the user
   /// has converted and without `@silent`, then the message's flags. The first
   /// word is [`REFUSED`] for a text Discord won't send.
   pub content:  usize,
}

pub const NO_SHORTCUT: u64 = u64::MAX - 1;
pub const REFUSED: u64 = u64::MAX;

/// Locates [`Outgoing`].
///
/// The chat session's function for a send takes the state's lock and calls
/// `mentions`, then `content`. The composer's send tries `shortcut` before it.
/// 360.8 has both crates by another name.
pub fn outgoing(ix: &Index<'_>) -> Found<Outgoing> {
   /// The message flag `@silent` stands for.
   const SILENT: u64 = 1 << 12;

   let named = ix.source("expressions/src/plain_mentions.rs").callers();
   let sessions = ix
      .source("-workspace/src/chat_session.rs")
      .iter()
      .filter_map(|func| {
         let calls = func.calls();
         let at = calls
            .iter()
            .position(|&callee| named.iter().any(|func| func.start == callee))?;
         Some((*func, calls[at], *calls.get(at + 1)?))
      })
      .collect::<Vec<_>>();
   let (session, mentions, content) = one("chat session's outgoing text", &sessions)?;
   let silences = ix
      .func(content)?
      .steps()
      .iter()
      .any(|step| matches!(step.op, Op::Imm { value: SILENT, .. }));
   if !silences {
      return Err(format!("{content:#x} doesn't read @silent"));
   }

   // The shortcut's last step is a jump into the code for `s/old/new`, which
   // the index can count to the function before it.
   let edits = ix.source("expressions/src/search_replace.rs");
   let edited = |target: usize| {
      ix.function(target)
         .is_some_and(|func| edits.iter().any(|edit| edit.start == func.start))
   };
   let mut shortcuts = ix
      .source("-chat/src/session/composer.rs")
      .and(&session.callers())
      .iter()
      .flat_map(Func::calls)
      .filter(|&callee| {
         callee != session.start
            && ix
               .function(callee)
               .is_some_and(|func| func.calls().into_iter().any(edited))
      })
      .collect::<Vec<_>>();
   shortcuts.dedup();
   Ok(Outgoing {
      shortcut: one("message shortcut", &shortcuts)?,
      mentions,
      content,
   })
}

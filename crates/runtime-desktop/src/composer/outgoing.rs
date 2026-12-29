//! What the client makes of the message box's text, asked of the function the
//! box submits with. It sends nothing itself, so its answer is what would go
//! out, by the user's own settings.

use std::{
   cell::Cell,
   ffi::c_void,
};

use phoenix_runtime::Outgoing;

use crate::builtins;

/// More than any of the answers take.
const WORDS: usize = 32;

/// What sending `text` from `channel`'s message box does, which the pane at
/// `pane` draws. Files waiting with it don't change its text. Run on GPUI's
/// thread, where Discord submits too.
pub(super) fn of(pane: usize, channel: u64, text: &str) -> Outgoing {
   let Some(client) = crate::clients::pane_client(pane) else {
      return Outgoing::Unknown;
   };
   // The answers own strings only Discord's allocator can free.
   if crate::discord::host_allocator().1.is_none() {
      log::warn!("outgoing message: Discord's allocator isn't found, so none can be previewed");
      return Outgoing::Unknown;
   }
   // One of the `Arc`s `clients` keeps alive, passed as the one-word `&Client`
   // Discord's own callers use.
   let client = (&raw const client).cast::<c_void>();
   let command = Cell::new(false);
   let submitted = answered(text, |text| {
      let mut answer = [0; WORDS];
      // SAFETY: on the box's thread with its live client, and room for more
      // than the answer.
      command.set(unsafe { builtins::ask(answer.as_mut_ptr().cast(), client, channel, text) }?);
      Some(answer)
   });
   match submitted {
      None => Outgoing::Unknown,
      Some(Answer::Text(text)) if !command.get() && !types_plugin_command(&text) => {
         Outgoing::posting(&text)
      },
      Some(_) => Outgoing::Other,
   }
}

/// What the submit answers a text with.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
   /// The text that goes out.
   Text(String),
   /// A command, an error or nothing to send.
   Other,
}

/// Whether the request hook would run `text` as a plugin's command, which it
/// does with one Discord's own list has no room for.
fn types_plugin_command(text: &str) -> bool {
   crate::js::commands::typed(text).is_some_and(|(name, _)| {
      crate::commands::entries()
         .iter()
         .any(|entry| entry.name == name)
   })
}

/// What `ask` answers `text` with, or `None` when its answers can't be read.
fn answered(text: &str, ask: impl Fn(&str) -> Option<[usize; WORDS]>) -> Option<Answer> {
   // Nothing changes these two, so they show which answer is a text and where
   // it keeps that.
   let [first, second] = ["a", "bc"].map(|plain| {
      let answer = ask(plain)?;
      let at =
         (1..WORDS - 2).find(|&at| builtins::string_at(&answer[at]).as_deref() == Some(plain))?;
      free(&answer, at);
      Some((answer[0], at))
   });
   let (tag, at) = first.filter(|_| first == second)?;
   let answer = ask(text)?;
   if answer[0] != tag {
      return Some(Answer::Other);
   }
   let text = builtins::string_at(&answer[at])?;
   free(&answer, at);
   Some(Answer::Text(text))
}

/// Gives the `String` at word `at` of `answer` back to Discord's allocator.
fn free(answer: &[usize; WORDS], at: usize) {
   if answer[at] != 0
      && let (_, Some(dealloc)) = crate::discord::host_allocator()
   {
      // SAFETY: the capacity and address of a `String` the answer owned, which
      // nothing reads again.
      unsafe { dealloc(answer[at + 1] as *mut u8, answer[at], 1) };
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   /// An answer of `tag` with `text` at word `at`, which leaks here: a test
   /// has no Discord allocator to give it back to.
   fn answer(tag: usize, at: usize, text: String) -> [usize; WORDS] {
      let text = std::mem::ManuallyDrop::new(text);
      let mut words = [0; WORDS];
      words[0] = tag;
      words[at] = text.capacity();
      words[at + 1] = text.as_ptr().addr();
      words[at + 2] = text.len();
      words
   }

   #[test]
   fn an_answers_text_is_found_wherever_it_is() {
      for at in [1, 5, 12] {
         let said = answered("hi :)", |text| {
            Some(answer(12, at, text.replace(":)", "🙂")))
         });
         assert_eq!(said, Some(Answer::Text("hi 🙂".to_owned())), "at word {at}");
      }
   }

   #[test]
   fn an_answer_that_posts_no_text_is_told_apart() {
      let ask = |text: &str| {
         let tag = if text.starts_with('/') { 7 } else { 12 };
         Some(answer(tag, 1, text.to_owned()))
      };
      assert_eq!(answered("/shrug", ask), Some(Answer::Other));
      assert_eq!(
         answered("shrug", ask),
         Some(Answer::Text("shrug".to_owned()))
      );
   }

   #[test]
   fn answers_that_read_as_nothing_known_are_left_alone() {
      assert_eq!(answered("hi", |_| None), None);
      assert_eq!(answered("hi", |_| Some([0; WORDS])), None);
      // A text that is not the one asked about is no answer to it.
      let other = |_: &str| Some(answer(12, 1, "other".to_owned()));
      assert_eq!(answered("hi", other), None);
   }
}

//! What Discord makes of a message as it sends it, asked of the functions its
//! own send runs. They read the client's state, which every gateway handler
//! gets, so a question waits for the next one.

use std::{
   ffi::c_void,
   slice,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
      mpsc::{
         self,
         Receiver,
         Sender,
      },
   },
   time::Duration,
};

use phoenix_runtime::Outgoing;
use phoenix_sigs::locate::outgoing::{
   self as located,
   NO_SHORTCUT,
   REFUSED,
};

struct Question {
   channel:  u64,
   text:     String,
   answer:   Sender<Outgoing>,
   /// Set once nobody waits for the answer.
   given_up: Arc<AtomicBool>,
}

static ASKED: Mutex<Vec<Question>> = Mutex::new(Vec::new());
/// Whether [`ASKED`] may hold any, so other handler calls take no lock.
static WAITING: AtomicBool = AtomicBool::new(false);
static FUNCTIONS: OnceLock<Option<located::Outgoing>> = OnceLock::new();

/// How long a handler call may take to come. One comes at once while the
/// gateway is connected.
const PATIENCE: Duration = Duration::from_secs(5);

/// Room for the longest of the functions' answers, a shortcut's five words.
#[repr(C)]
struct Answer([u64; 8]);

type TextFn =
   unsafe extern "C" fn(state: *const c_void, channel: u64, text: *const u8, len: usize) -> Answer;

fn asked() -> MutexGuard<'static, Vec<Question>> {
   ASKED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Queues a question for the next handler call. Its answer comes on the first
/// of the two, and [`take_back`] ends it by the second.
fn queue(channel: u64, text: &str) -> (Receiver<Outgoing>, Arc<AtomicBool>) {
   let (answer, answered) = mpsc::channel();
   let given_up = Arc::new(AtomicBool::new(false));
   asked().push(Question {
      channel,
      text: text.to_owned(),
      answer,
      given_up: Arc::clone(&given_up),
   });
   (answered, given_up)
}

/// Takes a question back, also from a handler call that has yet to come to it.
fn take_back(given_up: &AtomicBool) {
   given_up.store(true, Ordering::Release);
   asked().retain(|question| !question.given_up.load(Ordering::Acquire));
}

/// What Discord does with `text` sent from `channel`'s message box. Blocks
/// until a gateway handler ran, so call it off the guest's thread.
pub fn ask(channel: u64, text: &str) -> Option<Outgoing> {
   (*FUNCTIONS.get_or_init(locate))?;
   let (answered, given_up) = queue(channel, text);
   WAITING.store(true, Ordering::Release);
   phoenix_runtime::gateway::wake();
   answered
      .recv_timeout(PATIENCE)
      .inspect_err(|_| {
         log::warn!("outgoing message: no gateway handler ran to ask in");
         take_back(&given_up);
      })
      .ok()
}

fn locate() -> Option<located::Outgoing> {
   let image = &phoenix_runtime::state()?.image;
   crate::located::get("outgoing", image, false, located::outgoing)
      .inspect_err(|err| log::warn!("outgoing message: {err}, so none can be previewed"))
      .ok()
}

/// Answers what waits for a handler call.
///
/// # Safety
///
/// `state` is the client's, which a gateway handler got and this runs inside.
pub unsafe fn answer(state: *const c_void) {
   if !WAITING.swap(false, Ordering::AcqRel) {
      return;
   }
   let asked = std::mem::take(&mut *asked());
   let Some(Some(functions)) = FUNCTIONS.get() else {
      return;
   };
   for question in asked {
      if question.given_up.load(Ordering::Acquire) {
         continue;
      }
      // SAFETY: the functions are the running client's, and the state is
      // forwarded from the caller.
      let outgoing = unsafe { sent(functions, state, question.channel, &question.text) };
      let _ = question.answer.send(outgoing);
   }
}

/// The steps of Discord's own send, up to the request.
///
/// # Safety
///
/// `functions` are [`located::Outgoing`]'s, and `state` is what they read.
unsafe fn sent(
   functions: &located::Outgoing,
   state: *const c_void,
   channel: u64,
   text: &str,
) -> Outgoing {
   let run = |function: usize, text: &str| {
      // SAFETY: forwarded from the caller. arm64 returns a value this long
      // through `x8` in Rust as in C.
      unsafe {
         std::mem::transmute::<usize, TextFn>(function)(state, channel, text.as_ptr(), text.len())
      }
      .0
   };
   let text = text.trim();
   // The chat looks commands up itself, ahead of these functions.
   if text.is_empty() || text.starts_with('/') || run(functions.shortcut, text)[0] != NO_SHORTCUT {
      return Outgoing::Other;
   }
   // SAFETY: the answer starts with a `String`.
   let named = unsafe { take(run(functions.mentions, text)) };
   let answer = run(functions.content, &named);
   if answer[0] == REFUSED {
      return Outgoing::Other;
   }
   let flags = answer[3];
   // SAFETY: as above, unless it is refused.
   let content = unsafe { take(answer) };
   if content.trim().is_empty() {
      return Outgoing::Other;
   }
   Outgoing::Message { content, flags }
}

/// Copies the client's `String` at the start of `answer`, and frees it.
///
/// # Safety
///
/// `answer` starts with a `String`'s capacity, address and length, and nothing
/// else frees it.
#[expect(
   clippy::cast_possible_truncation,
   reason = "arm64 keeps a length in these 64 bits"
)]
unsafe fn take([capacity, at, len, ..]: [u64; 8]) -> String {
   let at = at as *mut u8;
   // SAFETY: forwarded from the caller. The client allocates with `malloc`.
   unsafe {
      let text = String::from_utf8_lossy(slice::from_raw_parts(at, len as usize)).into_owned();
      if capacity != 0 {
         libc::free(at.cast());
      }
      text
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   /// A `String` as the client returns one, then `rest`.
   fn answered(text: &str, rest: u64) -> Answer {
      // SAFETY: a fresh allocation of the text's length.
      let at = unsafe {
         let at = libc::malloc(text.len().max(1)).cast::<u8>();
         at.copy_from(text.as_ptr(), text.len());
         at
      };
      Answer([
         text.len().max(1) as u64,
         at as u64,
         text.len() as u64,
         rest,
         0,
         0,
         0,
         0,
      ])
   }

   /// # Safety
   ///
   /// `text` and `len` are a `str`'s.
   unsafe fn said(text: *const u8, len: usize) -> String {
      // SAFETY: forwarded from the caller.
      unsafe { String::from_utf8_lossy(slice::from_raw_parts(text, len)).into_owned() }
   }

   unsafe extern "C" fn shortcut(
      _: *const c_void,
      channel: u64,
      text: *const u8,
      len: usize,
   ) -> Answer {
      assert_eq!(channel, 7);
      // SAFETY: called with a `str`'s parts.
      let edits = unsafe { said(text, len) }.starts_with("s/");
      Answer([if edits { 0 } else { NO_SHORTCUT }, 0, 0, 0, 0, 0, 0, 0])
   }

   unsafe extern "C" fn mentions(_: *const c_void, _: u64, text: *const u8, len: usize) -> Answer {
      // SAFETY: called with a `str`'s parts.
      answered(&unsafe { said(text, len) }.replace("@alex", "<@42>"), 0)
   }

   unsafe extern "C" fn content(_: *const c_void, _: u64, text: *const u8, len: usize) -> Answer {
      // SAFETY: called with a `str`'s parts.
      let text = unsafe { said(text, len) };
      if text.len() > 40 {
         return Answer([REFUSED, 0, 0, 0, 0, 0, 0, 0]);
      }
      let smiling = || answered(&text.replace(":)", "🙂"), 0);
      text
         .strip_prefix("@silent")
         .map_or_else(smiling, |quiet| answered(quiet.trim_start(), 1 << 12))
   }

   fn send(text: &str) -> Outgoing {
      let functions = located::Outgoing {
         shortcut: shortcut as *const () as usize,
         mentions: mentions as *const () as usize,
         content:  content as *const () as usize,
      };
      // SAFETY: the functions above read no state.
      unsafe { sent(&functions, std::ptr::null(), 7, text) }
   }

   #[test]
   fn a_text_goes_through_discords_own_steps() {
      let message = |content: &str, flags| {
         Outgoing::Message {
            content: content.to_owned(),
            flags,
         }
      };
      assert_eq!(send("  1+1=2 \n"), message("1+1=2", 0));
      assert_eq!(send("hi @alex :)"), message("hi <@42> 🙂", 0));
      assert_eq!(send("@silent 1+1=2"), message("1+1=2", 1 << 12));
   }

   #[test]
   fn a_question_taken_back_is_not_asked() {
      let (_late, given_up) = queue(7, "late");
      let (_waiting, _) = queue(7, "waiting");
      take_back(&given_up);
      let left = std::mem::take(&mut *asked());
      let left = left.iter().map(|question| &*question.text);
      assert_eq!(left.collect::<Vec<_>>(), ["waiting"]);
   }

   #[test]
   fn what_posts_no_message_is_told_apart() {
      for text in ["", "  ", "/shrug", "s/a/b", "@silent", &"a".repeat(41)] {
         assert_eq!(send(text), Outgoing::Other, "{text}");
      }
   }
}

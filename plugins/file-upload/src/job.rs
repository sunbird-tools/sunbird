//! One file on its way, and the message in the chat that tells how far it is.

use std::cell::{
   Cell,
   RefCell,
};

use crate::{
   Host,
   sunbird::plugin::{
      file_picker::PickedFile,
      host::now,
      messages::{
         LocalMessage,
         show_local,
      },
      types::Place,
   },
};

/// What the messages about uploads show as.
const AUTHOR: &str = "File Upload";
/// How long an upload runs before it tells the time left, which jumps at first.
const SETTLE_MS: u64 = 2000;

pub struct Job {
   pub file:    PickedFile,
   /// What its link says.
   pub title:   String,
   /// What the host gets as its name.
   pub name:    String,
   pub size:    u64,
   /// Where the user has it go.
   pub host:    Host,
   /// Where it goes now.
   target:      Cell<Host>,
   pub place:   Place,
   pub channel: u64,
   /// The account the link goes out as.
   pub me:      u64,
   /// Where in the file the request under way starts, once one is.
   from:        Cell<Option<u64>>,
   /// When the first byte went out.
   begun:       Cell<u64>,
   finishing:   Cell<bool>,
   failed:      RefCell<Option<String>>,
   message:     RefCell<Option<LocalMessage>>,
   told:        RefCell<String>,
}

impl Job {
   pub fn new(
      file: PickedFile,
      title: String,
      name: String,
      host: Host,
      place: Place,
      channel: u64,
      me: u64,
   ) -> Self {
      Self {
         size: file.size(),
         file,
         title,
         name,
         host,
         target: Cell::new(host),
         place,
         channel,
         me,
         from: Cell::new(None),
         begun: Cell::new(0),
         finishing: Cell::new(false),
         failed: RefCell::new(None),
         message: RefCell::new(None),
         told: RefCell::new(String::new()),
      }
   }

   /// Forgets how an earlier attempt went.
   pub fn begins(&self) {
      self.from.set(None);
      self.finishing.set(false);
      self.failed.replace(None);
      self.tell();
   }

   /// `host` gets the file from its start.
   pub fn goes_to(&self, host: Host) {
      self.target.set(host);
      self.from.set(None);
      self.finishing.set(false);
      self.tell();
   }

   /// The next request carries the file from `offset` on.
   pub fn sends_from(&self, offset: u64) {
      if self.from.get().is_none() {
         self.begun.set(now());
      }
      self.from.set(Some(offset));
   }

   /// The host has every byte and makes a link.
   pub fn finishes(&self) {
      self.finishing.set(true);
      self.tell();
   }

   /// The next [`Self::tell`] says so.
   pub fn fails(&self, why: String) {
      self.failed.replace(Some(why));
   }

   pub fn has_failed(&self) -> bool {
      self.failed.borrow().is_some()
   }

   /// Whether message `id` is the one about this file.
   pub fn is_told_by(&self, id: u64) -> bool {
      self
         .message
         .borrow()
         .as_ref()
         .is_some_and(|message| message.id() == id)
   }

   /// Brings the message in the chat up to date.
   pub fn tell(&self) {
      let text = self.text();
      if *self.told.borrow() == text {
         return;
      }
      let mut message = self.message.borrow_mut();
      match message.as_ref() {
         Some(message) => message.update(&text),
         None => *message = show_local(self.place, &text, AUTHOR),
      }
      if let Some(message) = message.as_ref() {
         message.show_progress(self.done());
         message.show_action(self.has_failed().then_some("Retry"));
      }
      self.told.replace(text);
   }

   /// How many bytes went out, once some could have.
   fn sent(&self) -> Option<u64> {
      let from = self.from.get()?;
      Some((from + self.file.sent()).min(self.size))
   }

   /// How far the bar is, 0 to 1, or none once it failed.
   #[expect(
      clippy::cast_precision_loss,
      clippy::cast_possible_truncation,
      reason = "a share of a bar"
   )]
   fn done(&self) -> Option<f32> {
      if self.has_failed() {
         return None;
      }
      if self.finishing.get() {
         return Some(1.0);
      }
      Some((self.sent().unwrap_or(0) as f64 / self.size.max(1) as f64) as f32)
   }

   fn text(&self) -> String {
      let name = &self.name;
      let host = self.target.get().name();
      if let Some(why) = self.failed.borrow().as_ref() {
         return format!(
            "\u{26A0}\u{FE0F} **Upload of `{name}` failed, nothing was sent.**\n{why}"
         );
      }
      let sent = self.sent();
      let done = sent.unwrap_or(0) * 100 / self.size.max(1);
      let stage = match sent {
         None => "Starting".to_owned(),
         _ if self.finishing.get() || done == 100 => {
            format!("Finishing: {host} has the file and makes its link")
         },
         Some(sent) => {
            let left = left(
               now().saturating_sub(self.begun.get()),
               sent,
               self.size - sent,
            );
            format!("{done}% \u{B7} {} of {}{left}", size(sent), size(self.size))
         },
      };
      format!("Uploading `{name}` to {host}\n{stage}")
   }
}

/// How long `left` bytes take after `sent` took `elapsed` ms.
fn left(elapsed: u64, sent: u64, left: u64) -> String {
   if elapsed < SETTLE_MS || sent == 0 {
      return String::new();
   }
   let seconds = (left * elapsed / sent).div_ceil(1000);
   let time = match seconds {
      // A number that ticks down one by one reads worse than a round one.
      0..=5 => "a few seconds".to_owned(),
      6..=90 => format!("about {} s", seconds.div_ceil(5) * 5),
      _ => format!("about {} min", seconds.div_ceil(60)),
   };
   format!(" \u{B7} {time} left")
}

/// `bytes` as people write sizes.
#[expect(clippy::cast_precision_loss, reason = "shown with one decimal")]
pub fn size(bytes: u64) -> String {
   const MB: f64 = 1_048_576.0;
   let mb = bytes as f64 / MB;
   if bytes < 1024 {
      format!("{bytes} B")
   } else if mb < 0.1 {
      format!("{} KB", bytes / 1024)
   } else if mb < 10.0 {
      format!("{mb:.1} MB")
   } else {
      format!("{mb:.0} MB")
   }
}

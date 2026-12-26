//! The message waiting in a message box, as one value plugins hand back. Its
//! account, channel and text were read together, so nothing done with it can
//! mix two of them.

use std::{
   path::Path,
   thread,
   time::{
      Duration,
      Instant,
   },
};

use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use super::{
   Guest,
   bindings::sunbird::plugin::messages::{
      self,
      PreviewError,
   },
   imports::{
      LocalMessage,
      ReplyBody,
      owner,
      past_request_hooks,
      past_send_hooks,
   },
   session::off_thread,
};
use crate::{
   ComposerDraft,
   DraftReply,
   Outgoing,
   PendingReply,
   gateway::Destination,
   local::{
      AllowedMentions,
      Reference,
   },
   store,
};

#[derive(Clone)]
pub struct Draft {
   held: ComposerDraft,
   read: Instant,
}

impl Draft {
   pub fn new(held: ComposerDraft) -> Self {
      Self {
         held,
         read: Instant::now(),
      }
   }

   /// Shows the message in its channel. Blocks on each plugin with a hook, and
   /// on the draft store where the message box couldn't name the reply.
   fn preview(self) -> Result<LocalMessage, PreviewError> {
      let front = self.held.account.ok_or(PreviewError::Unavailable)?;
      let target = Destination {
         front,
         store: None,
         behind: false,
      };
      // Discord must not hear of the preview, so where the client would tell
      // there is none.
      let platform = crate::platform()
         .filter(|platform| platform.hides_local())
         .ok_or(PreviewError::Unavailable)?;
      let database = crate::state()
         .and_then(|state| store::cache_for(&state.files_dir(), front))
         .filter(|_| target.active())
         .ok_or(PreviewError::Unavailable)?;
      let (text, flags, reply) = match &self.held.sent {
         Some(Outgoing::Other) => return Err(PreviewError::NoMessage),
         Some(Outgoing::Unknown) => return Err(PreviewError::Unavailable),
         Some(Outgoing::Message { content, flags }) => {
            (content.clone(), Some(*flags), self.reply(&database)?)
         },
         None => {
            let (text, reply) = self.stored(&database)?;
            (text, None, reply)
         },
      };
      let guild = store::channel_guild_in(&database, self.held.channel).map(|id| id.to_string());
      let channel = self.held.channel.to_string();
      let body = reply.as_ref().map(|reply| {
         ReplyBody {
            message_reference: Reference {
               message: reply.message_id.clone(),
               channel: channel.clone(),
               guild:   guild.clone(),
            },
            allowed_mentions:  (!reply.should_mention).then(AllowedMentions::without_reply),
         }
      });
      let text = past_send_hooks(&channel, text).ok_or(PreviewError::KeptBack)?;
      let (content, flags) = match flags {
         Some(flags) => (text, flags),
         None => {
            match platform.outgoing(self.held.channel, &text) {
               Some(Outgoing::Message { content, flags }) => (content, flags),
               Some(Outgoing::Other) => return Err(PreviewError::NoMessage),
               Some(Outgoing::Unknown) | None => return Err(PreviewError::Unavailable),
            }
         },
      };
      let posted = past_request_hooks(&channel, &content, flags, body)?;
      // Another account may have come to the front while the hooks ran.
      if !target.active() {
         return Err(PreviewError::Unavailable);
      }
      let id = crate::local::preview(
         front,
         &channel,
         guild.as_deref(),
         &posted,
         reply.as_ref(),
         target,
      )
      .ok_or(PreviewError::Unavailable)?;
      Ok(LocalMessage {
         target: Destination {
            behind: true,
            ..target
         },
         channel,
         id,
      })
   }
}

impl Draft {
   /// The message it answers.
   fn reply(&self, database: &Path) -> Result<Option<PendingReply>, PreviewError> {
      match &self.held.reply {
         DraftReply::None => Ok(None),
         DraftReply::To(reply) => Ok(Some(reply.clone())),
         DraftReply::Stored => {
            // What changed just before the read is saved by then.
            thread::sleep(self.saved().saturating_duration_since(Instant::now()));
            store::draft_reply(database, self.held.channel).map_err(|err| unread(&err))
         },
      }
   }

   /// The text behind the names a phone's box shows, and the message it
   /// answers. The draft store has both for this account and channel, so a box
   /// it does not match may be another's.
   fn stored(&self, database: &Path) -> Result<(String, Option<PendingReply>), PreviewError> {
      /// How long a slow phone may take past the usual time to save.
      const LATE: Duration = Duration::from_secs(2);
      const RETRY: Duration = Duration::from_millis(200);

      if matches!(self.held.reply, DraftReply::Stored) {
         // What changed just before the read is saved by then.
         thread::sleep(self.saved().saturating_duration_since(Instant::now()));
      }
      loop {
         let now = Instant::now();
         let (text, saved) =
            store::draft_whole(database, self.held.channel).map_err(|err| unread(&err))?;
         if let Some(text) = text
            && (text == self.held.text || now >= self.saved() && shows_as(&text, &self.held.text))
         {
            let reply = match &self.held.reply {
               DraftReply::None => None,
               DraftReply::To(reply) => Some(reply.clone()),
               // The bar over a phone's box also tells of a message being
               // edited.
               DraftReply::Stored => Some(saved.ok_or(PreviewError::NoMessage)?),
            };
            return Ok((text, reply));
         }
         if now >= self.saved() + LATE {
            log::warn!("preview: the draft store holds another text than the message box");
            return Err(PreviewError::Unavailable);
         }
         thread::sleep(RETRY);
      }
   }

   /// When the draft store has everything the box held as it was read.
   fn saved(&self) -> Instant {
      self.read + store::DRAFT_SAVED
   }
}

fn unread(err: &store::StoreError) -> PreviewError {
   log::warn!("preview: the stored draft: {err}");
   PreviewError::Unavailable
}

/// Whether `<markup>` is what Discord writes for a mention, a channel, a
/// command, an emoji or a time.
fn stands_for_a_name(markup: &str) -> bool {
   let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
   if let Some(who) = markup.strip_prefix('@') {
      return number(who.strip_prefix(['!', '&']).unwrap_or(who));
   }
   if let Some(channel) = markup.strip_prefix('#') {
      return number(channel);
   }
   if let Some(time) = markup.strip_prefix("t:") {
      let (seconds, style) = time.split_once(':').unwrap_or((time, "f"));
      return number(seconds.strip_prefix('-').unwrap_or(seconds))
         && matches!(style, "t" | "T" | "d" | "D" | "f" | "F" | "s" | "S" | "R");
   }
   ["/", ":", "a:"]
      .into_iter()
      .filter_map(|start| markup.strip_prefix(start)?.rsplit_once(':'))
      .any(|(name, id)| !name.is_empty() && number(id))
}

/// Whether a box showing `shown` can hold `text`: the same but for a name in
/// the place of each mention or emoji, `<…>` in `text`.
fn shows_as(text: &str, shown: &str) -> bool {
   let mut plain = Vec::new();
   let (mut from, mut after) = (0, 0);
   for (close, _) in text.match_indices('>') {
      if let Some(open) = text[after..close].rfind('<').map(|found| after + found)
         && stands_for_a_name(&text[open + 1..close])
      {
         plain.push(&text[from..open]);
         from = close + 1;
      }
      after = close + 1;
   }
   let rest = &text[from..];
   let Some((first, between)) = plain.split_first() else {
      return text == shown;
   };
   // A name is at least one character long.
   let past_name = |shown: &'_ str| {
      shown
         .char_indices()
         .nth(1)
         .map_or(shown.len(), |(at, _)| at)
   };
   let Some(mut shown) = shown.strip_prefix(first).filter(|shown| !shown.is_empty()) else {
      return false;
   };
   for plain in between {
      let from = past_name(shown);
      let Some(at) = shown[from..].find(plain) else {
         return false;
      };
      shown = &shown[from + at + plain.len()..];
      if shown.is_empty() {
         return false;
      }
   }
   shown[past_name(shown)..].ends_with(rest)
}

impl messages::HostDraft for Guest {
   fn text(&mut self, draft: Resource<Draft>) -> String {
      self
         .table
         .get(&draft)
         .map_or_else(|_| String::new(), |draft| draft.held.text.clone())
   }

   fn has_files(&mut self, draft: Resource<Draft>) -> Option<bool> {
      self.table.get(&draft).ok()?.held.files
   }

   fn drop(&mut self, draft: Resource<Draft>) -> wasmtime::Result<()> {
      self.table.delete(draft)?;
      Ok(())
   }
}

impl<T: Send> messages::HostDraftWithStore<T> for HasSelf<Guest> {
   async fn preview(
      accessor: &Accessor<T, Self>,
      draft: Resource<Draft>,
   ) -> Result<Resource<LocalMessage>, PreviewError> {
      let draft = accessor
         .with(|mut access| {
            let guest = access.get();
            // Its answer waits on the plugin's own hooks among others.
            (!guest.blocking).then(|| guest.table.get(&draft).ok().cloned())?
         })
         .ok_or(PreviewError::Unavailable)?;
      let message = off_thread(&owner(accessor), move || draft.preview())
         .await
         .ok_or(PreviewError::Unavailable)??;
      accessor
         .with(|mut access| access.get().table.push(message))
         .map_err(|_| PreviewError::Unavailable)
   }
}

#[cfg(test)]
mod tests {
   use super::shows_as;

   #[test]
   fn a_box_shows_a_name_for_each_mention_and_emoji() {
      assert!(shows_as("1+1=2", "1+1=2"));
      assert!(!shows_as("1+1=2", "1+1=3"));
      assert!(shows_as(
         "hi <@42>, see <#7> <:cat:9>",
         "hi @Alex, see #general :cat:"
      ));
      assert!(shows_as("<@42><@43>", "@a@b"));
      // Typed out by hand, it shows as typed.
      assert!(shows_as("a <b> c < d", "a <b> c < d"));

      assert!(shows_as(
         "<t:1700000000:R> </sum up:5> <a:cat:9> <@!1> <@&2>",
         "an hour ago /sum up :cat: @a @b"
      ));

      // Markup Discord doesn't write is text.
      assert!(!shows_as("hi <b> there", "hi @Alex there"));
      assert!(!shows_as("<t:1:bogus>", "an hour ago"));
      assert!(!shows_as("a <b <@42>", "a @Alex"));
      assert!(shows_as("a <b <@42>", "a <b @Alex"));
      assert!(!shows_as("hi <@42>", "hi "));
      assert!(!shows_as("hi <@42> there", "hi @Alex"));
      assert!(!shows_as("hi <@42> there", "bye @Alex there"));
      assert!(!shows_as("<@42><@43>", "@"));
      assert!(!shows_as("<@42> and <@43>", "@Alex or @Bea"));
   }
}

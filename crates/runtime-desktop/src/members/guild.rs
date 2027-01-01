//! The server rail supplies the scope missing from Desktop's member rows.
//! Keep these labels out of the shared cache used by DMs and profiles.

use std::sync::{
   LazyLock,
   Mutex,
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
   mpsc,
};

use phoenix_runtime::{
   Decoration,
   GuildMember,
   OwnerCrown,
   Rendered,
   wasm::decorations::members::{
      self,
      Answers,
   },
};

use super::{
   MAX_CACHE_ENTRIES,
   MIN_SNOWFLAKE,
   Place,
   Row,
};
use crate::{
   accessories::RenderedAccessory,
   cache::{
      BoundedCache,
      batch,
   },
};

struct Rows {
   guild: Option<u64>,
   cache: BoundedCache<Labels>,
}

/// Kept for every user a row drew, so that others need no redraw.
struct Labels {
   crown:  OwnerCrown,
   /// Shown until the worker answers.
   items:  Vec<Label>,
   answer: Answer,
}

/// The worker's answer for a user.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
   /// The next row to draw them asks for it.
   Outdated,
   Pending,
   Ready,
}

/// A row the worker still has to answer for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingRender {
   member:   GuildMember,
   revision: u64,
   crown:    OwnerCrown,
}

#[derive(Clone, PartialEq, Eq)]
struct Label {
   decorator: u64,
   item:      RenderedAccessory,
}

impl Label {
   fn new(rendered: &Rendered) -> Self {
      Self {
         decorator: rendered.decorator,
         item:      RenderedAccessory::guild_member(rendered),
      }
   }
}

/// `answers` with what `drawn` has from the decorators that didn't answer.
fn merge(answers: &Answers, mut drawn: Vec<Label>) -> Vec<Label> {
   drawn.retain(|label| !answers.answered.contains(&label.decorator));
   drawn.extend(answers.labels.iter().map(Label::new));
   // Ids rise in the order decorators register, which settles ties.
   drawn.sort_by_key(|label| (label.item.priority, label.decorator));
   drawn
}

impl Rows {
   fn new() -> Self {
      Self {
         guild: None,
         cache: BoundedCache::new(MAX_CACHE_ENTRIES),
      }
   }

   fn select(&mut self, guild: Option<u64>) -> bool {
      let guild = guild.filter(|&id| id >= MIN_SNOWFLAKE);
      if self.guild == guild {
         return false;
      }
      self.guild = guild;
      // Clearing preserves the revision counter, including on A -> B -> A.
      self.cache.clear();
      true
   }

   fn lookup(
      &mut self,
      row: Row,
      user: u64,
      tx: &mpsc::Sender<u64>,
   ) -> Option<Vec<RenderedAccessory>> {
      let Row::Member(crown) = row else {
         return None;
      };
      let member = GuildMember {
         guild: self.guild?,
         user,
      };
      let published = members::published(Decoration::GuildMemberName, member, crown);
      let labels = self.labels(user, crown, published.as_ref(), tx);
      (!labels.is_empty()).then(|| labels.into_iter().map(|label| label.item).collect())
   }

   /// A publication supersedes even a completed worker result. In particular,
   /// an empty answer may revoke a label or hide a duplicate native crown.
   fn labels(
      &mut self,
      user: u64,
      crown: OwnerCrown,
      published: Option<&Answers>,
      tx: &mpsc::Sender<u64>,
   ) -> Vec<Label> {
      match published {
         Some(published) if published.complete => {
            let items = merge(published, Vec::new());
            self.cache.insert(user, Labels {
               crown,
               items: items.clone(),
               answer: Answer::Outdated,
            });
            items
         },
         Some(published) => merge(published, self.drawn(user, crown, tx)),
         None => self.drawn(user, crown, tx),
      }
   }

   /// What the worker drew for `user`, or what showed before when it has to be
   /// asked.
   fn drawn(&mut self, user: u64, crown: OwnerCrown, tx: &mpsc::Sender<u64>) -> Vec<Label> {
      let mut items = Vec::new();
      if let Some(cached) = self.cache.get(user)
         && cached.crown == crown
      {
         items.clone_from(&cached.items);
         if cached.answer != Answer::Outdated {
            return items;
         }
      }
      if tx.send(user).is_ok() {
         self.cache.insert(user, Labels {
            crown,
            items: items.clone(),
            answer: Answer::Pending,
         });
      } else {
         log::error!("desktop members: guild decoration worker stopped");
      }
      items
   }

   /// Has the worker asked again about `user`, whose older answer would come
   /// back once a label is evicted. False when no row drew them.
   fn outdate(&mut self, user: u64) -> bool {
      let Some(cached) = self.cache.revise(user) else {
         return false;
      };
      cached.answer = Answer::Outdated;
      true
   }

   /// False when no row drew any of `members`.
   fn published(&mut self, members: &[GuildMember]) -> bool {
      let mut drawn = false;
      for &GuildMember { guild, user } in members {
         drawn |= self.guild == Some(guild) && self.outdate(user);
      }
      drawn
   }

   fn pending(&self, user: u64) -> Option<PendingRender> {
      let cached = self.cache.get(user)?;
      if cached.answer != Answer::Pending {
         return None;
      }
      Some(PendingRender {
         member:   GuildMember {
            guild: self.guild?,
            user,
         },
         revision: self.cache.revision(user)?,
         crown:    cached.crown,
      })
   }

   /// Whether `answers` change what shows, unless `render` was asked for again
   /// or given up since. Asks again when a decorator was too busy, since a kept
   /// row never would.
   fn publish(&mut self, render: PendingRender, answers: &Answers, tx: &mpsc::Sender<u64>) -> bool {
      let user = render.member.user;
      let (drawn, answer) = match self.cache.get(user) {
         Some(cached) if !answers.complete => (cached.items.clone(), Answer::Pending),
         _ => (Vec::new(), Answer::Ready),
      };
      let labels = Labels {
         crown: render.crown,
         items: merge(answers, drawn),
         answer,
      };
      let Some(shown) = self.cache.replace_at(user, render.revision, labels) else {
         return false;
      };
      if !answers.complete {
         let _ = tx.send(user);
      }
      self
         .cache
         .get(user)
         .is_some_and(|cached| cached.items != shown.items)
   }
}

pub struct GuildMembers {
   installed: AtomicBool,
   rows:      LazyLock<Mutex<Rows>>,
   worker:    OnceLock<mpsc::Sender<u64>>,
}

pub static GUILD_MEMBERS: GuildMembers = GuildMembers {
   installed: AtomicBool::new(false),
   rows:      LazyLock::new(|| Mutex::new(Rows::new())),
   worker:    OnceLock::new(),
};

pub(super) fn active() -> bool {
   phoenix_runtime::wasm_decorates(Decoration::GuildMemberName)
}

impl GuildMembers {
   pub(super) fn installed(&self) {
      self.installed.store(true, Ordering::Release);
   }

   pub fn ready(&'static self) -> bool {
      if !self.installed.load(Ordering::Acquire) || !crate::folder_toggle::tracks_selection() {
         return false;
      }
      // Serialize registration. A failed start leaves the next attempt free to
      // retry.
      let Ok(_guard) = self.rows.lock() else {
         return false;
      };
      if self.worker.get().is_some() {
         return true;
      }
      let (tx, rx) = mpsc::channel();
      let again = tx.clone();
      if let Err(err) = std::thread::Builder::new()
         .name("sunbird-guild-members".to_owned())
         .spawn(move || self.render_requests(&rx, &again))
      {
         log::error!("desktop members: guild decoration worker failed: {err}");
         return false;
      }
      self.worker.set(tx).is_ok()
   }

   pub fn select(&self, guild: Option<u64>) {
      if self.rows.lock().is_ok_and(|mut rows| rows.select(guild)) && active() {
         Place::Members.redraw();
      }
   }

   pub fn redecorate(&self, user: Option<u64>) {
      let Ok(mut rows) = self.rows.lock() else {
         return;
      };
      let drawn = if let Some(user) = user {
         rows.outdate(user)
      } else {
         rows.cache.clear();
         true
      };
      drop(rows);
      if drawn {
         Place::Members.redraw();
      }
   }

   pub fn published(&self, members: &[GuildMember]) {
      if self
         .rows
         .lock()
         .is_ok_and(|mut rows| rows.published(members))
      {
         Place::Members.redraw();
      }
   }

   pub(super) fn lookup(&self, row: Row, user: u64) -> Option<Vec<RenderedAccessory>> {
      if !active() {
         return None;
      }
      let tx = self.worker.get()?;
      self.rows.lock().ok()?.lookup(row, user, tx)
   }

   fn render_requests(&self, rx: &mpsc::Receiver<u64>, tx: &mpsc::Sender<u64>) {
      while let Ok(first) = rx.recv() {
         let mut changed = false;
         for user in batch(first, rx) {
            let Some(render) = self.rows.lock().ok().and_then(|rows| rows.pending(user)) else {
               continue;
            };
            let answers = phoenix_runtime::wasm_decorate_member(render.member, render.crown);
            changed |= self
               .rows
               .lock()
               .is_ok_and(|mut rows| rows.publish(render, &answers, tx));
         }
         if changed {
            Place::Members.redraw();
         }
      }
   }
}

#[cfg(test)]
mod tests {
   use std::sync::mpsc;

   use phoenix_runtime::{
      GuildMember,
      OwnerCrown,
      Rendered,
      wasm::decorations::members::Answers,
   };

   use super::{
      Label,
      Rows,
      merge,
   };
   use crate::members::{
      MIN_SNOWFLAKE,
      Row,
   };

   const ROW: Row = Row::Member(OwnerCrown::Unknown);

   const fn label(decorator: u64, priority: i32) -> Rendered {
      Rendered {
         priority,
         pieces: Vec::new(),
         tint: Some(17),
         decorator,
      }
   }

   /// The only decorator's answer.
   fn answered(labels: Vec<Rendered>) -> Answers {
      Answers {
         labels,
         answered: vec![9],
         complete: true,
      }
   }

   #[test]
   fn a_published_label_replaces_only_what_its_decorator_drew() {
      let published = Answers {
         labels:   vec![label(2, 0)],
         answered: vec![2, 5],
         complete: false,
      };
      let drawn = [(3, -1), (1, 0), (2, 7), (5, 0), (4, 1)]
         .map(|(decorator, priority)| Label::new(&label(decorator, priority)));
      let order = merge(&published, drawn.into())
         .iter()
         .map(|label| (label.decorator, label.item.priority))
         .collect::<Vec<_>>();
      assert_eq!(order, [(3, -1), (1, 0), (2, 0), (4, 1)]);
   }

   #[test]
   fn the_same_user_gets_fresh_labels_on_each_server() {
      let mut rows = Rows::new();
      let (tx, _rx) = mpsc::channel();
      let (a, b, user) = (MIN_SNOWFLAKE, MIN_SNOWFLAKE + 1, MIN_SNOWFLAKE + 2);
      rows.select(Some(a));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      let first = rows.pending(user).unwrap();
      assert_eq!(first.member.guild, a);
      assert!(!rows.select(Some(a)));
      assert_eq!(rows.pending(user), Some(first));
      rows.select(Some(b));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      let second = rows.pending(user).unwrap();
      assert_eq!(second.member.guild, b);
      let answers = answered(vec![label(9, 0)]);
      assert!(!rows.publish(first, &answers, &tx));
      assert!(rows.publish(second, &answers, &tx));
      rows.select(Some(a));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      assert_eq!(rows.pending(user).unwrap().member.guild, a);
      assert!(!rows.publish(first, &answers, &tx));
   }

   #[test]
   fn a_native_crown_change_invalidates_ready_and_pending_labels() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let user = MIN_SNOWFLAKE + 1;
      let plain = Row::Member(OwnerCrown::Absent);
      let crowned = Row::Member(OwnerCrown::Drawn);
      let answers = answered(vec![label(9, 0)]);
      rows.select(Some(MIN_SNOWFLAKE));
      assert!(rows.lookup(plain, user, &tx).is_none());
      let first = rows.pending(user).unwrap();
      assert_eq!(first.crown, OwnerCrown::Absent);
      assert!(rows.publish(first, &answers, &tx));
      assert!(rows.lookup(plain, user, &tx).is_some());
      assert!(rows.lookup(crowned, user, &tx).is_none());
      let second = rows.pending(user).unwrap();
      assert_eq!(second.crown, OwnerCrown::Drawn);
      assert!(rows.lookup(crowned, user, &tx).is_none());
      assert!(rows.lookup(plain, user, &tx).is_none());
      assert!(!rows.publish(second, &answers, &tx));
      let third = rows.pending(user).unwrap();
      assert_eq!(third.crown, OwnerCrown::Absent);
      assert!(rows.publish(third, &answers, &tx));
      assert_eq!(rx.try_iter().count(), 3);
   }

   #[test]
   fn a_new_label_outdates_what_was_drawn_before_it() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let (guild, user) = (MIN_SNOWFLAKE, MIN_SNOWFLAKE + 2);
      let member = GuildMember { guild, user };
      let answers = answered(vec![label(9, 0)]);
      rows.select(Some(guild));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      let first = rows.pending(user).unwrap();
      assert!(!rows.published(&[GuildMember {
         guild: guild + 1,
         user,
      }]));
      assert!(!rows.published(&[GuildMember {
         guild,
         user: user + 1,
      }]));
      assert!(rows.publish(first, &answers, &tx));
      assert!(rows.published(&[member]));
      // What showed stays until the worker answers again.
      assert!(rows.lookup(ROW, user, &tx).is_some());
      let second = rows.pending(user).unwrap();
      // Nor may an answer still on its way take its place.
      assert!(rows.published(&[member]));
      assert!(!rows.publish(second, &answered(Vec::new()), &tx));
      assert!(rows.lookup(ROW, user, &tx).is_some());
      let third = rows.pending(user).unwrap();
      assert!(rows.publish(third, &answered(Vec::new()), &tx));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      assert_eq!(rx.try_iter().count(), 3);
   }

   #[test]
   fn only_members_a_row_drew_need_a_redraw() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let (guild, user, crown) = (MIN_SNOWFLAKE, MIN_SNOWFLAKE + 2, OwnerCrown::Unknown);
      let member = GuildMember { guild, user };
      let published = answered(vec![label(9, 0)]);
      rows.select(Some(guild));
      assert!(!rows.published(&[member]));
      assert_eq!(rows.labels(user, crown, Some(&published), &tx).len(), 1);
      assert!(rows.published(&[member]));
      // The worker is asked once its decorator has no answer any more.
      assert!(rx.try_recv().is_err());
      assert_eq!(rows.labels(user, crown, None, &tx).len(), 1);
      let render = rows.pending(user).unwrap();
      assert!(!rows.publish(render, &published, &tx));
      assert_eq!(rx.try_iter().count(), 1);
   }

   #[test]
   fn a_busy_decorator_keeps_its_label_and_is_asked_again() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let (guild, user) = (MIN_SNOWFLAKE, MIN_SNOWFLAKE + 2);
      let drawn = |rows: &Rows| {
         rows
            .cache
            .get(user)
            .unwrap()
            .items
            .iter()
            .map(|label| label.decorator)
            .collect::<Vec<_>>()
      };
      let busy = Answers {
         complete: false,
         ..answered(vec![label(9, 0)])
      };
      rows.select(Some(guild));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      assert_eq!(rx.try_iter().count(), 1);
      let first = rows.pending(user).unwrap();
      // The other one's label needn't wait.
      assert!(rows.publish(first, &busy, &tx));
      assert_eq!(drawn(&rows), [9]);
      assert_eq!(rx.try_iter().collect::<Vec<_>>(), [user]);
      let both = Answers {
         labels:   vec![label(4, 0), label(9, 0)],
         answered: vec![4, 9],
         complete: true,
      };
      let second = rows.pending(user).unwrap();
      assert!(rows.publish(second, &both, &tx));
      assert!(rows.pending(user).is_none());
      assert!(rows.published(&[GuildMember { guild, user }]));
      assert!(rows.lookup(ROW, user, &tx).is_some());
      assert_eq!(rx.try_iter().count(), 1);
      let third = rows.pending(user).unwrap();
      assert!(!rows.publish(third, &busy, &tx));
      assert_eq!(drawn(&rows), [4, 9]);
      // Nobody waits for the last server's answers.
      rows.select(None);
      assert_eq!(rx.try_iter().count(), 1);
      assert!(!rows.publish(third, &busy, &tx));
      assert!(rx.try_recv().is_err());
   }

   #[test]
   fn private_rows_and_home_never_request_or_reuse_guild_labels() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let user = MIN_SNOWFLAKE + 1;
      assert!(rows.lookup(ROW, user, &tx).is_none());
      rows.select(Some(MIN_SNOWFLAKE));
      assert!(rows.lookup(Row::User, user, &tx).is_none());
      assert!(rx.try_recv().is_err());
      assert!(rows.lookup(ROW, user, &tx).is_none());
      assert_eq!(rx.try_recv().unwrap(), user);
      let render = rows.pending(user).unwrap();
      assert!(rows.publish(render, &answered(vec![label(9, 0)]), &tx));
      assert!(rows.lookup(ROW, user, &tx).is_some());
      assert!(rows.lookup(Row::User, user, &tx).is_none());
      rows.select(None);
      assert!(rows.lookup(ROW, user, &tx).is_none());
      rows.select(Some(0));
      assert!(rows.lookup(ROW, user, &tx).is_none());
      assert!(rx.try_recv().is_err());
   }
}

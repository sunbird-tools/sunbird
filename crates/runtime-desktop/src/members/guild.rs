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

use phoenix_runtime::Decoration;

use super::{
   MAX_CACHE_ENTRIES,
   MIN_SNOWFLAKE,
   Row,
};
use crate::{
   accessories::RenderedAccessory,
   cache::{
      BoundedCache,
      batch,
   },
   redraw::{
      self,
      Target,
   },
};

struct Rows {
   guild:  Option<u64>,
   labels: BoundedCache<Labels>,
}

struct Labels {
   owner_crown: Option<bool>,
   /// An empty vector is a completed render without a label. None is in flight.
   items:       Option<Vec<RenderedAccessory>>,
}

impl Rows {
   fn new() -> Self {
      Self {
         guild:  None,
         labels: BoundedCache::new(MAX_CACHE_ENTRIES),
      }
   }

   fn select(&mut self, guild: Option<u64>) -> bool {
      let guild = guild.filter(|&id| id >= MIN_SNOWFLAKE);
      if self.guild == guild {
         return false;
      }
      self.guild = guild;
      // Clearing preserves the revision counter, including on A -> B -> A.
      self.labels.clear();
      true
   }

   fn lookup(
      &mut self,
      row: Row,
      user: u64,
      tx: &mpsc::Sender<u64>,
   ) -> Option<Vec<RenderedAccessory>> {
      let Row::Member(owner_crown) = row else {
         return None;
      };
      let guild = self.guild?;
      // A publication supersedes even a completed worker result. In particular,
      // an empty answer may revoke a label or hide a duplicate native crown.
      if let Some(labels) = phoenix_runtime::wasm::decorations::published(
         Decoration::GuildMemberName,
         guild,
         user,
         owner_crown,
      ) {
         return (!labels.is_empty())
            .then(|| labels.iter().map(RenderedAccessory::guild_member).collect());
      }
      if let Some(cached) = self.labels.get(user)
         && cached.owner_crown == owner_crown
      {
         return cached
            .items
            .as_ref()
            .filter(|items| !items.is_empty())
            .cloned();
      }
      if tx.send(user).is_ok() {
         self.labels.insert(user, Labels {
            owner_crown,
            items: None,
         });
      } else {
         log::error!("desktop members: guild decoration worker stopped");
      }
      None
   }

   fn pending(&self, user: u64) -> Option<(u64, u64, Option<bool>)> {
      let cached = self.labels.get(user)?;
      if cached.items.is_some() {
         return None;
      }
      Some((self.guild?, self.labels.revision(user)?, cached.owner_crown))
   }

   fn publish(
      &mut self,
      user: u64,
      revision: u64,
      owner_crown: Option<bool>,
      items: Vec<RenderedAccessory>,
   ) -> bool {
      let labels = Labels {
         owner_crown,
         items: Some(items),
      };
      self.labels.replace_at(user, revision, labels).is_some()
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

fn redraw() {
   redraw::invalidate_or_fallback(&[Target::Members]);
}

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
      if let Err(err) = std::thread::Builder::new()
         .name("sunbird-guild-members".to_owned())
         .spawn(move || self.render_requests(&rx))
      {
         log::error!("desktop members: guild decoration worker failed: {err}");
         return false;
      }
      self.worker.set(tx).is_ok()
   }

   pub fn select(&self, guild: Option<u64>) {
      if self.rows.lock().is_ok_and(|mut rows| rows.select(guild)) && active() {
         redraw();
      }
   }

   pub fn clear_cache(&self) {
      if let Ok(mut rows) = self.rows.lock() {
         rows.labels.clear();
      }
   }

   pub fn redecorate(&self, user: Option<u64>) {
      if let Some(user) = user {
         if let Ok(mut rows) = self.rows.lock() {
            rows.labels.remove(user);
         }
      } else {
         self.clear_cache();
      }
      redraw();
   }

   pub(super) fn lookup(&self, row: Row, user: u64) -> Option<Vec<RenderedAccessory>> {
      if !active() {
         return None;
      }
      let tx = self.worker.get()?;
      self.rows.lock().ok()?.lookup(row, user, tx)
   }

   fn render_requests(&self, rx: &mpsc::Receiver<u64>) {
      while let Ok(first) = rx.recv() {
         let mut changed = false;
         for user in batch(first, rx) {
            let Some((guild, revision, owner_crown)) =
               self.rows.lock().ok().and_then(|rows| rows.pending(user))
            else {
               continue;
            };
            let items = phoenix_runtime::wasm_decorate_member(guild, user, owner_crown)
               .into_iter()
               .map(|item| RenderedAccessory::guild_member(&item))
               .collect::<Vec<_>>();
            let visible = !items.is_empty();
            let published = self
               .rows
               .lock()
               .is_ok_and(|mut rows| rows.publish(user, revision, owner_crown, items));
            changed |= visible && published;
         }
         if changed {
            redraw();
         }
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn the_same_user_gets_fresh_labels_on_each_server() {
      let mut rows = Rows::new();
      let (tx, _rx) = mpsc::channel();
      let (a, b, user) = (MIN_SNOWFLAKE, MIN_SNOWFLAKE + 1, MIN_SNOWFLAKE + 2);
      rows.select(Some(a));
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      let (guild, first, _) = rows.pending(user).unwrap();
      assert_eq!(guild, a);
      assert!(!rows.select(Some(a)));
      assert_eq!(rows.pending(user), Some((a, first, None)));
      rows.select(Some(b));
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      let (guild, second, _) = rows.pending(user).unwrap();
      assert_eq!(guild, b);
      assert!(!rows.publish(user, first, None, vec![]));
      assert!(rows.publish(user, second, None, vec![]));
      rows.select(Some(a));
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      assert_eq!(rows.pending(user).unwrap().0, a);
      assert!(!rows.publish(user, first, None, vec![]));
   }

   #[test]
   fn a_native_crown_change_invalidates_ready_and_pending_labels() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let user = MIN_SNOWFLAKE + 1;
      let plain = Row::Member(Some(false));
      let crowned = Row::Member(Some(true));
      rows.select(Some(MIN_SNOWFLAKE));
      assert!(rows.lookup(plain, user, &tx).is_none());
      let (_, first, crown) = rows.pending(user).unwrap();
      assert_eq!(crown, Some(false));
      assert!(rows.publish(user, first, crown, vec![RenderedAccessory::default()]));
      assert!(rows.lookup(plain, user, &tx).is_some());
      assert!(rows.lookup(crowned, user, &tx).is_none());
      let (_, second, crown) = rows.pending(user).unwrap();
      assert_eq!(crown, Some(true));
      assert!(rows.lookup(crowned, user, &tx).is_none());
      assert!(rows.lookup(plain, user, &tx).is_none());
      assert!(!rows.publish(user, second, crown, vec![]));
      let (_, third, crown) = rows.pending(user).unwrap();
      assert_eq!(crown, Some(false));
      assert!(rows.publish(user, third, crown, vec![]));
      assert_eq!(rx.try_iter().count(), 3);
   }

   #[test]
   fn private_rows_and_home_never_request_or_reuse_guild_labels() {
      let mut rows = Rows::new();
      let (tx, rx) = mpsc::channel();
      let user = MIN_SNOWFLAKE + 1;
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      rows.select(Some(MIN_SNOWFLAKE));
      assert!(rows.lookup(Row::User, user, &tx).is_none());
      assert!(rx.try_recv().is_err());
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      assert_eq!(rx.try_recv().unwrap(), user);
      let (_, revision, crown) = rows.pending(user).unwrap();
      assert!(rows.publish(user, revision, crown, vec![RenderedAccessory::default()]));
      assert!(rows.lookup(Row::Member(None), user, &tx).is_some());
      assert!(rows.lookup(Row::User, user, &tx).is_none());
      rows.select(None);
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      rows.select(Some(0));
      assert!(rows.lookup(Row::Member(None), user, &tx).is_none());
      assert!(rx.try_recv().is_err());
   }
}

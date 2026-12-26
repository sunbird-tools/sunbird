//! Server-scoped answers prepared by decorators before a name is painted.
//! A miss leaves the regular per-item renderer responsible for every plugin.

use std::{
   collections::{
      HashMap,
      VecDeque,
   },
   hash::Hash,
   sync::{
      Arc,
      LazyLock,
      Mutex,
   },
};

use serde_json::Value;

use super::{
   REGISTRATIONS,
   active,
};
use crate::{
   Decoration,
   Rendered,
   wasm::{
      entities::snowflake,
      lock,
   },
};

const LIMIT: usize = 16384;

#[derive(Default)]
pub(super) struct Recent<K, V> {
   values: HashMap<K, V>,
   order:  VecDeque<K>,
}

impl<K: Copy + Hash + Eq, V: PartialEq> Recent<K, V> {
   pub(super) fn insert(&mut self, key: K, value: V) -> bool {
      if let Some(stored) = self.values.get_mut(&key) {
         if *stored == value {
            return false;
         }
         *stored = value;
         return true;
      }
      if self.order.len() == LIMIT
         && let Some(oldest) = self.order.pop_front()
      {
         self.values.remove(&oldest);
      }
      self.values.insert(key, value);
      self.order.push_back(key);
      true
   }
}

pub(super) type Labels = Recent<(u64, u64), (Option<Arc<Rendered>>, bool)>;

/// Some(empty) is a completed answer. Never wait on a plugin or its registry
/// on the UI thread, or suppress another decorator which still needs render.
#[must_use]
pub fn published(
   at: Decoration,
   guild: u64,
   user: u64,
   crown: Option<bool>,
) -> Option<Vec<Rendered>> {
   if guild == 0 || !active(at) {
      return None;
   }
   let registrations = REGISTRATIONS.try_lock().ok()?;
   let mut answers = Vec::new();
   let mut found = false;
   for registration in registrations
      .iter()
      .filter(|reg| reg.decorator.decoration == at)
   {
      let (item, skip) = registration.members.values.get(&(guild, user))?;
      found = true;
      if let Some(item) = item
         && !(*skip && crown == Some(true))
      {
         answers.push((**item).clone());
      }
   }
   drop(registrations);
   answers.sort_by_key(|answer| answer.priority);
   found.then_some(answers)
}

// History may lack guild_id. Learn channel ownership from the gateway,
// independently of the selected server and without a database read at paint.
static CHANNELS: LazyLock<Mutex<Recent<u64, u64>>> = LazyLock::new(Default::default);

#[must_use]
pub fn guild_for_channel(channel: u64) -> Option<u64> {
   CHANNELS
      .try_lock()
      .ok()?
      .values
      .get(&channel)
      .copied()
      .filter(|&guild| guild != 0)
}

pub fn reset_members() {
   *lock(&CHANNELS) = Recent::default();
   for reg in lock(&REGISTRATIONS).iter_mut() {
      reg.members = Labels::default();
   }
}

fn add_guild(map: &mut Recent<u64, u64>, guild: &Value) {
   let Some(id) = guild.get("id").and_then(snowflake) else {
      return;
   };
   for field in ["channels", "threads"] {
      if let Some(channels) = guild.get(field).and_then(Value::as_array) {
         for channel in channels {
            if let Some(key) = channel.get("id").and_then(snowflake) {
               map.insert(key, id);
            }
         }
      }
   }
}

pub fn observe_channels(event: &str, data: &Value) {
   if !active(Decoration::MessageAuthor) {
      return;
   }
   match event {
      "READY" => {
         let mut map = Recent::default();
         if let Some(guilds) = data.get("guilds").and_then(Value::as_array) {
            for guild in guilds {
               add_guild(&mut map, guild);
            }
         }
         *lock(&CHANNELS) = map;
      },
      "INITIAL_GUILD" | "GUILD_CREATE" => add_guild(&mut lock(&CHANNELS), data),
      "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE"
      | "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
         let field = if event.starts_with("MESSAGE_") {
            "channel_id"
         } else {
            "id"
         };
         if let Some(channel) = data.get(field).and_then(snowflake)
            && let Some(guild) = data.get("guild_id").and_then(snowflake)
         {
            lock(&CHANNELS).insert(channel, guild);
         }
      },
      _ => {},
   }
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::*;

   #[test]
   fn bounded_members_keep_the_same_user_separate_across_guilds() {
      let mut labels = Labels::default();
      assert!(labels.insert((1, 1), (None, true)));
      assert!(!labels.insert((1, 1), (None, true)));
      for id in 2..=LIMIT as u64 + 1 {
         labels.insert((id, 1), (None, false));
      }
      assert_eq!(labels.order.len(), LIMIT);
      assert!(!labels.values.contains_key(&(1, 1)));
      assert!(labels.values.contains_key(&(2, 1)));
   }

   #[test]
   fn channel_ownership_includes_threads_and_ignores_missing_servers() {
      let mut channels = Recent::default();
      add_guild(
         &mut channels,
         &json!({"id":"5","channels":[{"id":"8"}],"threads":[{"id":9}]}),
      );
      add_guild(&mut channels, &json!({"channels":[{"id":"10"}]}));
      assert_eq!(channels.values, HashMap::from([(8, 5), (9, 5)]));
   }
}

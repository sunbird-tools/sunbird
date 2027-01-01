//! Server-scoped answers prepared by decorators before a name is painted.
//! A miss leaves only that decorator to the regular per-item renderer.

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
   Registration,
   active,
};
use crate::{
   Decoration,
   GuildMember,
   OwnerCrown,
   Rendered,
   WasmDecorator,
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

/// A decorator's answer for one member.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Prepared {
   pub label:      Option<Arc<Rendered>>,
   /// Leaves the label out where Discord draws its own owner crown.
   pub skip_crown: bool,
}

pub(super) type Labels = Recent<GuildMember, Prepared>;

impl Labels {
   fn forget(&mut self, user: u64) {
      self.order.retain(|key| {
         let keep = key.user != user;
         if !keep {
            self.values.remove(key);
         }
         keep
      });
   }
}

/// Drops what `decorator` prepared for user `id`, or for everyone, so that
/// drawing them asks the plugin again.
pub(super) fn forget(decorator: &WasmDecorator, id: Option<u64>) {
   // A message's id says nothing about its author's other messages.
   if id.is_some() && decorator.decoration != Decoration::GuildMemberName {
      return;
   }
   if let Some(registration) = lock(&REGISTRATIONS)
      .iter_mut()
      .find(|registration| registration.decorator.id == decorator.id)
   {
      match id {
         Some(user) => registration.members.forget(user),
         None => registration.members = Labels::default(),
      }
   }
}

/// What the decorators at one place answered for one item.
#[derive(Debug, PartialEq, Eq)]
pub struct Answers {
   pub labels:   Vec<Rendered>,
   /// The decorators that answered, including those without a label.
   pub answered: Vec<u64>,
   /// Whether no decorator still has to render.
   pub complete: bool,
}

/// None when no decorator answered. Never wait on a plugin or its registry on
/// the UI thread, or suppress another decorator which still needs render.
#[must_use]
pub fn published(at: Decoration, member: GuildMember, crown: OwnerCrown) -> Option<Answers> {
   if member.guild == 0 || !active(at) {
      return None;
   }
   answers(&REGISTRATIONS.try_lock().ok()?, at, member, crown)
}

fn answers(
   registrations: &[Registration],
   at: Decoration,
   member: GuildMember,
   crown: OwnerCrown,
) -> Option<Answers> {
   let mut found = Answers {
      labels:   Vec::new(),
      answered: Vec::new(),
      complete: true,
   };
   for registration in registrations
      .iter()
      .filter(|reg| reg.decorator.decoration == at)
   {
      let Some(prepared) = registration.members.values.get(&member) else {
         found.complete = false;
         continue;
      };
      found.answered.push(registration.decorator.id);
      if let Some(label) = &prepared.label
         && !(prepared.skip_crown && crown == OwnerCrown::Drawn)
      {
         found.labels.push((**label).clone());
      }
   }
   found.labels.sort_by_key(|label| label.priority);
   (!found.answered.is_empty()).then_some(found)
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

/// Another account can have other roles in the same servers, so what the
/// platform kept from the last one goes along with the labels.
pub fn reset_members() {
   *lock(&CHANNELS) = Recent::default();
   let mut decorators = Vec::new();
   for reg in lock(&REGISTRATIONS).iter_mut() {
      reg.members = Labels::default();
      if matches!(
         reg.decorator.decoration,
         Decoration::GuildMemberName | Decoration::MessageAuthor
      ) {
         decorators.push(reg.decorator.clone());
      }
   }
   if let Some(platform) = crate::platform() {
      for decorator in decorators {
         platform.redecorate(&decorator, None);
      }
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
   use std::{
      collections::{
         HashMap,
         VecDeque,
      },
      sync::{
         Arc,
         Weak,
      },
   };

   use serde_json::json;

   use super::{
      Answers,
      LIMIT,
      Labels,
      Prepared,
      Recent,
      add_guild,
      answers,
      forget,
   };
   use crate::{
      Decoration,
      GuildMember,
      OwnerCrown,
      Rendered,
      WasmDecorator,
      wasm::{
         decorations::{
            REGISTRATIONS,
            Registration,
         },
         lock,
      },
   };

   const fn member(guild: u64, user: u64) -> GuildMember {
      GuildMember { guild, user }
   }

   #[test]
   fn bounded_members_keep_the_same_user_separate_across_guilds() {
      let mut labels = Labels::default();
      assert!(labels.insert(member(1, 1), Prepared::default()));
      assert!(!labels.insert(member(1, 1), Prepared::default()));
      for id in 2..=LIMIT as u64 + 1 {
         labels.insert(member(id, 1), Prepared::default());
      }
      assert_eq!(labels.order.len(), LIMIT);
      assert!(!labels.values.contains_key(&member(1, 1)));
      assert!(labels.values.contains_key(&member(2, 1)));
   }

   fn registration(id: u64, decoration: Decoration, members: Labels) -> Registration {
      Registration {
         decorator: WasmDecorator {
            id,
            plugin: "labels".into(),
            decoration,
            priority: 0,
            title: String::new(),
         },
         session: Weak::new(),
         tag: 0,
         members,
      }
   }

   #[test]
   fn a_decorator_without_an_answer_leaves_the_others_theirs() {
      let at = Decoration::GuildMemberName;
      let label = Rendered {
         priority:  0,
         pieces:    Vec::new(),
         tint:      None,
         decorator: 2,
      };
      let labeled = Prepared {
         label:      Some(Arc::new(label.clone())),
         skip_crown: false,
      };
      let mut registrations = [
         (1, None),
         (2, Some(labeled)),
         (3, Some(Prepared::default())),
      ]
      .map(|(id, answer)| {
         let mut members = Labels::default();
         if let Some(prepared) = answer {
            members.insert(member(1, 5), prepared);
         }
         registration(id, at, members)
      });
      let mut published = Answers {
         labels:   vec![label],
         answered: vec![2, 3],
         complete: false,
      };
      let ask = |all: &_, user| answers(all, at, member(1, user), OwnerCrown::Unknown);
      assert_eq!(ask(&registrations, 6), None);
      assert_eq!(ask(&registrations, 5).as_ref(), Some(&published));
      registrations[0]
         .members
         .insert(member(1, 5), Prepared::default());
      published.answered.insert(0, 1);
      published.complete = true;
      assert_eq!(ask(&registrations, 5), Some(published));
   }

   #[test]
   fn a_forgotten_user_is_asked_about_again() {
      let mut members = Labels::default();
      let all = [member(1, 5), member(2, 5), member(1, 6)];
      for key in all {
         members.insert(key, Prepared::default());
      }
      let added = registration(u64::MAX, Decoration::MessageAuthor, members);
      let mut decorator = added.decorator.clone();
      lock(&REGISTRATIONS).push(added);
      let kept = || {
         lock(&REGISTRATIONS)
            .iter()
            .find(|reg| reg.decorator.id == u64::MAX)
            .map(|reg| (reg.members.values.len(), reg.members.order.clone()))
      };
      forget(&decorator, Some(5));
      assert_eq!(kept(), Some((3, all.into())), "that id is a message's");
      decorator.decoration = Decoration::GuildMemberName;
      forget(&decorator, Some(5));
      assert_eq!(kept(), Some((1, VecDeque::from([member(1, 6)]))));
      forget(&decorator, None);
      assert_eq!(kept(), Some((0, VecDeque::new())));
      lock(&REGISTRATIONS).retain(|reg| reg.decorator.id != decorator.id);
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

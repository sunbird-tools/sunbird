use std::collections::{
   HashMap,
   HashSet,
};

use crate::{
   FromJson,
   Hook,
   STATE,
   Target,
   sunbird::plugin::{
      gateway::Payload,
      host::sleep,
      json::{
         Kind,
         Value,
      },
      log::{
         Level,
         write,
      },
      stores::{
         Cell,
         drawn_message,
         find_message,
         sql,
      },
   },
};

/// As many people as the host keeps labels for.
const MEMBERS: usize = 16384;

/// A person's permissions belong to a server, even if the same user appears in
/// several panes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Key {
   pub guild: u64,
   pub user:  u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Rank {
   Owner,
   Admin,
   Staff,
   Mod,
   Voice,
}

pub(super) enum Changed {
   Members(HashSet<Key>),
   Guild,
}

#[derive(Default)]
struct Server {
   owner:       Option<u64>,
   permissions: HashMap<u64, u64>,
   loaded:      bool,
}

impl Server {
   fn rank(&self, Key { guild, user }: Key, member: Option<&Membership>) -> Option<Rank> {
      const ADMINISTRATOR: u64 = 1 << 3;
      const MANAGE_CHANNELS_SERVER_ROLES: u64 = (1 << 4) | (1 << 5) | (1 << 28);
      const KICK_BAN_MANAGE_MESSAGES_TIMEOUT: u64 = (1 << 1) | (1 << 2) | (1 << 13) | (1 << 40);
      const MUTE_DEAFEN_MOVE: u64 = (1 << 22) | (1 << 23) | (1 << 24);

      let roles = match member {
         Some(Membership::Left) => return None,
         _ if self.owner == Some(user) => return Some(Rank::Owner),
         Some(Membership::Roles(roles) | Membership::History(_, roles)) => roles,
         None => return None,
      };
      // The server id doubles as the id of @everyone.
      let permissions = roles
         .iter()
         .chain([&guild])
         .filter_map(|id| self.permissions.get(id))
         .fold(0, |mask, permission| mask | permission);
      if permissions & ADMINISTRATOR != 0 {
         Some(Rank::Admin)
      } else if permissions & MANAGE_CHANNELS_SERVER_ROLES != 0 {
         Some(Rank::Staff)
      } else if permissions & KICK_BAN_MANAGE_MESSAGES_TIMEOUT != 0 {
         Some(Rank::Mod)
      } else if permissions & MUTE_DEAFEN_MOVE != 0 {
         Some(Rank::Voice)
      } else {
         None
      }
   }
}

#[derive(sunbird_sdk::FromJson)]
struct User {
   id:  u64,
   #[json(default)]
   bot: bool,
}

#[derive(sunbird_sdk::FromJson)]
struct Member {
   user:     Option<User>,
   user_id:  Option<u64>,
   guild_id: Option<u64>,
   roles:    Option<Vec<u64>>,
}

#[derive(sunbird_sdk::FromJson)]
struct MemberBatch {
   guild_id: Option<u64>,
   id:       Option<u64>,
   #[json(default)]
   members:  Vec<Member>,
   #[json(default)]
   ops:      Vec<ListOp>,
}

#[derive(sunbird_sdk::FromJson)]
struct ListOp {
   op:    String,
   item:  Option<ListItem>,
   #[json(default)]
   items: Vec<ListItem>,
}

#[derive(sunbird_sdk::FromJson)]
struct ListItem {
   member: Option<Member>,
}

#[derive(sunbird_sdk::FromJson)]
struct Message {
   author:     User,
   guild_id:   Option<u64>,
   channel_id: Option<u64>,
   member:     Option<Member>,
}

#[derive(sunbird_sdk::FromJson)]
struct Role {
   id:          Option<u64>,
   permissions: u64,
}

#[derive(sunbird_sdk::FromJson)]
struct RoleChange {
   guild_id: u64,
   role:     Option<Role>,
   role_id:  Option<u64>,
}

#[derive(sunbird_sdk::FromJson)]
struct Properties {
   owner_id: Option<u64>,
}

#[derive(sunbird_sdk::FromJson)]
struct Guild {
   id:         Option<u64>,
   guild_id:   Option<u64>,
   owner_id:   Option<u64>,
   properties: Option<Properties>,
   roles:      Option<Value>,
   #[json(default)]
   members:    Vec<Member>,
}

#[derive(sunbird_sdk::FromJson)]
struct Ready {
   #[json(default)]
   guilds: Vec<Guild>,
}

impl Guild {
   fn into_server(self) -> Server {
      let mut permissions = HashMap::new();
      if let Some(roles) = self.roles {
         // Cache rows can store an object keyed by role, gateway payloads an
         // array.
         let entries = if roles.kind() == Kind::Object {
            roles.entries()
         } else {
            roles
               .items()
               .into_iter()
               .map(|role| (String::new(), role))
               .collect()
         };
         for (key, value) in entries {
            if let Some(role) = Role::from_json(value)
               && let Some(id) = role.id.or_else(|| key.parse().ok())
            {
               permissions.insert(id, role.permissions);
            }
         }
      }
      Server {
         owner: self
            .owner_id
            .or_else(|| self.properties.and_then(|properties| properties.owner_id)),
         loaded: !permissions.is_empty(),
         permissions,
      }
   }
}

/// Leaving a server also loses @everyone. A stale cache read must not restore
/// it.
#[derive(PartialEq, Eq)]
enum Membership {
   Roles(Vec<u64>),
   /// What a message carried, so nothing later than that message's id.
   History(u64, Vec<u64>),
   Left,
}

struct Record {
   membership: Membership,
   /// When it last arrived, by [`Cache::clock`].
   seen:       u64,
}

#[derive(Default)]
pub(super) struct Cache {
   servers:      HashMap<u64, Server>,
   members:      HashMap<Key, Record>,
   clock:        u64,
   bots:         HashSet<u64>,
   /// Those met since the last redraw, which may have a tag to hide.
   pub new_bots: HashSet<u64>,
   authors:      HashMap<u64, Key>,
}

impl Cache {
   pub(super) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
      let owners = self.servers.iter().filter_map(|(&guild, server)| {
         let key = Key {
            guild,
            user: server.owner?,
         };
         (!self.members.contains_key(&key)).then_some(key)
      });
      self.members.keys().copied().chain(owners)
   }

   fn guild_keys(&self, guild: u64) -> HashSet<Key> {
      self.keys().filter(|key| key.guild == guild).collect()
   }

   fn guild(&mut self, mut guild: Guild, initial: bool) -> Option<Changed> {
      let id = guild.guild_id.or(guild.id)?;
      let mut changed = std::mem::take(&mut guild.members)
         .into_iter()
         .filter_map(|member| self.member(id, member, false))
         .collect::<HashSet<_>>();
      let server = self.servers.entry(id).or_default();
      let update = guild.into_server();
      let former = server.owner;
      if let Some(owner) = update.owner {
         server.owner = Some(owner);
         changed.insert(Key {
            guild: id,
            user:  owner,
         });
      }
      let refresh = update.loaded && (!server.loaded || server.permissions != update.permissions);
      if refresh {
         server.permissions = update.permissions;
         server.loaded = true;
      }
      if former.is_some() && former != server.owner {
         // A former owner may never have had a membership row.
         return Some(Changed::Guild);
      }
      if refresh && !initial {
         changed.extend(self.guild_keys(id));
      }
      Some(Changed::Members(changed))
   }

   // A late cache read can only fill in what the gateway hasn't supplied.
   fn fill_server(&mut self, guild: u64, mut found: Server) -> bool {
      let server = self.servers.entry(guild).or_default();
      let added_owner = server.owner.is_none() && found.owner.is_some();
      server.owner = server.owner.or(found.owner);
      if server.loaded || !found.loaded {
         return added_owner;
      }
      found.owner = server.owner;
      found.permissions.extend(server.permissions.drain());
      *server = found;
      true
   }

   pub(super) fn key(&self, target: Target) -> Option<Key> {
      match target {
         Target::Message(id) => self.authors.get(&id).copied(),
         Target::Member(key) => Some(key),
      }
   }

   pub(super) fn is_bot(&self, user: u64) -> bool {
      self.bots.contains(&user)
   }

   fn mark_bot(&mut self, user: u64) {
      if self.bots.insert(user) {
         self.new_bots.insert(user);
      }
   }

   fn membership(&self, key: Key) -> Option<&Membership> {
      Some(&self.members.get(&key)?.membership)
   }

   /// Whether the current rank is known, which labels someone everywhere.
   pub(super) fn known(&self, key: Key) -> bool {
      self.servers.get(&key.guild).is_some_and(|server| {
         server.owner == Some(key.user) || (server.loaded && self.has_member_record(key))
      })
   }

   /// Whether `target` can be labeled. The roles an old message carried say
   /// nothing about who holds them now, so they only label their author's
   /// messages up to that one.
   pub(super) fn answers(&self, target: Target) -> bool {
      let Some(key) = self.key(target) else {
         return false;
      };
      self.known(key)
         || matches!(
            (target, self.membership(key)),
            (Target::Message(id), Some(&Membership::History(last, _))) if id <= last
         ) && self
            .servers
            .get(&key.guild)
            .is_some_and(|server| server.loaded)
   }

   pub(super) fn rank(&self, key: Key) -> Option<Rank> {
      self
         .servers
         .get(&key.guild)?
         .rank(key, self.membership(key))
   }

   fn author(&mut self, id: u64, guild: u64, user: User) -> Key {
      let key = Key {
         guild,
         user: user.id,
      };
      if user.bot {
         self.mark_bot(user.id);
      }
      self.authors.insert(id, key);
      key
   }

   /// A change needs to find every name still on screen. When an index fills,
   /// true has the host drop what it cached from it too.
   pub(super) fn trim(&mut self) -> bool {
      let (authors, members) = (self.authors.len() >= 8192, self.members.len() >= MEMBERS);
      if authors {
         self.authors.clear();
      }
      if members {
         // Departures go last, since a stale read could restore them.
         let mut oldest = self
            .members
            .iter()
            .map(|(&key, record)| (record.membership == Membership::Left, record.seen, key))
            .collect::<Vec<_>>();
         oldest.sort_unstable_by_key(|&(left, seen, _)| (left, seen));
         oldest.truncate(oldest.len() - MEMBERS / 4 * 3);
         for (.., key) in oldest {
            self.members.remove(&key);
         }
      }
      if authors || members {
         let users = self
            .keys()
            .chain(self.authors.values().copied())
            .map(|key| key.user)
            .collect::<HashSet<_>>();
         self.bots.retain(|user| users.contains(user));
      }
      authors || members
   }

   fn has_member_record(&self, key: Key) -> bool {
      matches!(
         self.membership(key),
         Some(Membership::Roles(_) | Membership::Left)
      )
   }

   fn needs_retry(&self, target: Target) -> bool {
      let Some(key) = self.key(target) else {
         return true;
      };
      key.guild != 0 && !self.known(key)
   }

   fn update(&mut self, key: Key, membership: Membership) -> bool {
      self.clock += 1;
      let seen = self.clock;
      let Some(record) = self.members.get_mut(&key) else {
         self.members.insert(key, Record { membership, seen });
         return true;
      };
      record.seen = seen;
      // A history snapshot is only useful until a member record arrives.
      // Message ids order snapshots even when scrollback loads out of order.
      if let Membership::History(id, _) = &membership
         && !matches!(&record.membership, Membership::History(previous, _) if previous < id)
      {
         return false;
      }
      if record.membership == membership {
         return false;
      }
      record.membership = membership;
      true
   }

   fn member(&mut self, guild: u64, member: Member, removed: bool) -> Option<Key> {
      if member.guild_id.is_some_and(|id| id != guild) {
         return None;
      }
      let user = member
         .user
         .as_ref()
         .map(|user| user.id)
         .or(member.user_id)?;
      let key = Key { guild, user };
      if member.user.is_some_and(|user| user.bot) {
         self.mark_bot(user);
      }
      let membership = if removed {
         Membership::Left
      } else {
         Membership::Roles(member.roles?)
      };
      self.update(key, membership).then_some(key)
   }

   pub(super) fn event(&mut self, tag: Hook, payload: &Payload) -> Option<Changed> {
      let value = payload.json();
      match tag {
         Hook::Ready => {
            for guild in Ready::from_json(value)?.guilds {
               self.guild(guild, true);
            }
            Some(Changed::Guild)
         },
         Hook::Message | Hook::Edit => {
            let message = Message::from_json(value)?;
            let id = payload.id()?;
            let guild = message.guild_id?;
            let key = self.author(id, guild, message.author);
            let roles = message.member?.roles?;
            let membership = if matches!(tag, Hook::Edit) {
               Membership::History(id, roles)
            } else {
               Membership::Roles(roles)
            };
            self
               .update(key, membership)
               .then(|| Changed::Members(HashSet::from([key])))
         },
         Hook::Member | Hook::Remove => {
            let member = Member::from_json(value)?;
            let key = self.member(member.guild_id?, member, matches!(tag, Hook::Remove))?;
            Some(Changed::Members(HashSet::from([key])))
         },
         Hook::MemberBatch => {
            // Large servers send members in chunks or as the visible range
            // changes. Dropping a row from that range isn't a guild leave.
            let batch = MemberBatch::from_json(value)?;
            let guild = batch.guild_id.or(batch.id)?;
            let visible = batch
               .ops
               .into_iter()
               .filter(|op| matches!(op.op.as_str(), "SYNC" | "INSERT" | "UPDATE"))
               .flat_map(|op| op.items.into_iter().chain(op.item))
               .filter_map(|item| item.member);
            let keys = batch
               .members
               .into_iter()
               .chain(visible)
               .filter_map(|member| self.member(guild, member, false))
               .collect::<HashSet<_>>();
            (!keys.is_empty()).then_some(Changed::Members(keys))
         },
         Hook::Role => {
            let change = RoleChange::from_json(value)?;
            let (id, permission) = match change.role {
               Some(role) => (role.id?, role.permissions),
               // Keep a deletion ahead of a cache read still in flight.
               None => (change.role_id?, 0),
            };
            self
               .servers
               .entry(change.guild_id)
               .or_default()
               .permissions
               .insert(id, permission);
            Some(Changed::Members(self.guild_keys(change.guild_id)))
         },
         Hook::Guild => self.guild(Guild::from_json(value)?, false),
         _ => None,
      }
   }
}

async fn rows(query: &str, args: Vec<String>) -> Vec<Vec<Cell>> {
   match sql(query.to_owned(), args).await {
      Ok(rows) => rows.rows,
      Err(err) => {
         write(
            Level::Warn,
            &format!("Could not read staff tags from the cache: {err}"),
         );
         Vec::new()
      },
   }
}

async fn first(query: &str, id: u64) -> Option<String> {
   let row = rows(query, vec![format!("{id:020}")])
      .await
      .into_iter()
      .next()?;
   match row.into_iter().next()? {
      Cell::Text(text) => Some(text),
      _ => None,
   }
}

async fn read_server(id: u64) -> Option<Server> {
   let text = first("SELECT CAST(v AS TEXT) FROM guilds WHERE k = ? LIMIT 1", id).await?;
   Some(Guild::parse(&text)?.into_server())
}

/// Read just the server policies up front. Individual members arrive in
/// visible ranges, chunks and messages, independently of this read.
pub(super) async fn prime(session: u64) {
   let result = rows(
      "SELECT k, json_object('owner_id', COALESCE(json_extract(CAST(v AS TEXT), '$.owner_id'), \
       json_extract(CAST(v AS TEXT), '$.properties.owner_id')), 'roles', json_extract(CAST(v AS \
       TEXT), '$.roles')) FROM guilds",
      Vec::new(),
   )
   .await;
   STATE.with_borrow_mut(|state| {
      if state.session != session {
         return;
      }
      let mut loaded = HashSet::new();
      for row in result {
         if let [Cell::Text(key), Cell::Text(text)] = row.as_slice()
            && let (Ok(guild), Some(policy)) = (key.parse(), Guild::parse(text))
            && state.cache.fill_server(guild, policy.into_server())
         {
            loaded.insert(guild);
         }
      }
      if !loaded.is_empty() {
         let keys = state
            .cache
            .keys()
            .filter(|key| loaded.contains(&key.guild))
            .collect();
         state.redraw_members(keys);
      }
   });
}

/// A newly joined guild may have been absent from the startup cache.
pub(super) async fn prime_guild(session: u64, guild: u64) {
   if STATE.with_borrow(|state| {
      state.session != session || state.cache.servers.get(&guild).is_some_and(|s| s.loaded)
   }) {
      return;
   }
   if let Some(found) = read_server(guild).await {
      STATE.with_borrow_mut(|state| {
         if state.session == session && state.cache.fill_server(guild, found) {
            let keys = state.cache.guild_keys(guild);
            state.redraw_members(keys);
         }
      });
   }
}

async fn read_members(keys: &[Key], session: u64, changed: &mut HashSet<Key>) {
   let marks = vec!["?"; keys.len()].join(", ");
   let query = format!(
      "SELECT m.k, CAST(m.v AS TEXT), json_extract(CAST(u.v AS TEXT), '$.bot') FROM members m \
       LEFT JOIN users u ON u.k = substr(m.k, 22) WHERE m.k IN ({marks})"
   );
   let args = keys
      .iter()
      .map(|Key { guild, user }| format!("{guild:020}:{user:020}"))
      .collect();
   let found = rows(&query, args).await;
   STATE.with_borrow_mut(|state| {
      if state.session != session {
         return;
      }
      for row in found {
         let [Cell::Text(key), Cell::Text(text), bot] = row.as_slice() else {
            continue;
         };
         let Some((guild, user)) = key.split_once(':') else {
            continue;
         };
         if let (Ok(guild), Ok(user), Some(member)) =
            (guild.parse(), user.parse(), Member::parse(text))
         {
            if matches!(bot, Cell::Integer(1)) || member.user.is_some_and(|user| user.bot) {
               state.cache.mark_bot(user);
            }
            let key = Key { guild, user };
            if let Some(roles) = member.roles
               && !state.cache.has_member_record(key)
               && state.cache.update(key, Membership::Roles(roles))
            {
               changed.insert(key);
            }
         }
      }
   });
}

/// History can omit guild_id. The channel in that message is authoritative even
/// if the user has since switched to a different server or opened a DM.
async fn read_author(
   id: u64,
   session: u64,
   channels: &mut HashMap<u64, u64>,
) -> Option<(Key, Option<Vec<u64>>)> {
   let message = Message::from_json(find_message(id).await?.json())?;
   let guild = if let Some(guild) = message.guild_id {
      guild
   } else {
      let channel = message.channel_id?;
      if let Some(guild) = channels.get(&channel) {
         *guild
      } else {
         let query = "SELECT k FROM channels WHERE k GLOB '*:' || ? LIMIT 1";
         let key = first(query, channel).await?;
         let guild = key.split_once(':')?.0.parse().ok()?;
         channels.insert(channel, guild);
         guild
      }
   };
   STATE.with_borrow_mut(|state| {
      (state.session == session).then(|| {
         let key = state.cache.author(id, guild, message.author);
         (key, message.member.and_then(|member| member.roles))
      })
   })
}

/// Desktop can retain a member on a cached message even when both the
/// drawn copy and the members table lack it. Look up all the missing people
/// together, as each query reads the whole table, and return only the latest
/// role snapshot per guild and user.
async fn read_snapshots(keys: &HashSet<Key>, session: u64, changed: &mut HashSet<Key>) {
   let pairs = vec!["(?, ?)"; keys.len()].join(", ");
   // With one MAX, SQLite takes the other columns from the same row. The
   // message id in the key is zero-padded, so its text order is chronological.
   let query = format!(
      "WITH wanted(guild,author) AS (VALUES {pairs}), hits AS MATERIALIZED (SELECT substr(k,1,20) \
       AS channel, substr(k,22) AS mid, CAST(json_extract(CAST(v AS TEXT),'$.guild_id') AS TEXT) \
       AS gid, CAST(json_extract(CAST(v AS TEXT),'$.author.id') AS TEXT) AS uid, \
       json_extract(CAST(v AS TEXT),'$.member.roles') AS roles, json_extract(CAST(v AS \
       TEXT),'$.author.bot') AS bot FROM messages WHERE uid IN (SELECT author FROM wanted) AND \
       json_type(CAST(v AS TEXT),'$.member.roles')='array') SELECT w.guild, w.author, MAX(h.mid), \
       h.roles, h.bot FROM hits h JOIN wanted w ON h.uid=w.author WHERE CASE WHEN h.gid IS NOT \
       NULL THEN h.gid=w.guild ELSE EXISTS(SELECT 1 FROM channels WHERE \
       k=printf('%020d',w.guild)||':'||h.channel) END GROUP BY w.guild, w.author"
   );
   let args = keys
      .iter()
      .flat_map(|Key { guild, user }| [guild.to_string(), user.to_string()])
      .collect();
   let found = rows(&query, args).await;
   STATE.with_borrow_mut(|state| {
      if state.session != session {
         return;
      }
      for row in found {
         let [
            Cell::Text(guild),
            Cell::Text(user),
            Cell::Text(id),
            Cell::Text(roles),
            bot,
         ] = row.as_slice()
         else {
            continue;
         };
         if let (Ok(guild), Ok(user), Ok(id), Some(roles)) = (
            guild.parse(),
            user.parse(),
            id.parse(),
            Vec::<u64>::parse(roles),
         ) {
            let key = Key { guild, user };
            if matches!(bot, Cell::Integer(1)) {
               state.cache.mark_bot(user);
            }
            if state.cache.update(key, Membership::History(id, roles)) {
               changed.insert(key);
            }
         }
      }
   });
}

async fn read_pending(session: u64, pending: &HashSet<Target>, retry: bool) {
   let mut channels = HashMap::new();
   let mut keys = HashSet::new();
   let mut history = Vec::new();
   let mut unresolved = Vec::new();
   for &target in pending {
      if STATE.with_borrow(|state| state.session != session) {
         return;
      }
      if let Some(key) = STATE.with_borrow(|state| state.cache.key(target)) {
         if key.guild == 0 {
            continue;
         }
         // An earlier batch may have finished loading this guild after
         // render returned empty but before this batch started.
         if !retry || !STATE.with_borrow(|state| state.cache.answers(target)) {
            unresolved.push(target);
         }
         keys.insert(key);
         // An early gateway event may have supplied only the author. The
         // client can replace the drawn copy without another gateway event.
         if let Target::Message(id) = target
            && !STATE.with_borrow(|state| state.cache.has_member_record(key))
            && let Some(message) = drawn_message(id).and_then(|m| Message::from_json(m.json()))
            && message.author.id == key.user
            && message.guild_id.is_none_or(|guild| guild == key.guild)
            && let Some(roles) = message.member.and_then(|member| member.roles)
         {
            history.push((id, key, roles));
         }
      } else if let Target::Message(id) = target
         && let Some((key, roles)) = read_author(id, session, &mut channels).await
         && key.guild != 0
      {
         unresolved.push(target);
         keys.insert(key);
         if let Some(roles) = roles {
            history.push((id, key, roles));
         }
      }
   }

   let (servers, members) = STATE.with_borrow(|state| {
      let servers = keys
         .iter()
         .map(|key| key.guild)
         .filter(|id| {
            !state
               .cache
               .servers
               .get(id)
               .is_some_and(|server| server.loaded)
         })
         .collect::<HashSet<_>>();
      let members = keys
         .into_iter()
         .filter(|&key| !state.cache.has_member_record(key))
         .collect::<Vec<_>>();
      (servers, members)
   });
   for guild in servers {
      prime_guild(session, guild).await;
   }
   let mut changed = HashSet::new();
   for chunk in members.chunks(200) {
      read_members(chunk, session, &mut changed).await;
   }
   if retry {
      // The member list has no use for old roles.
      let missing = STATE.with_borrow(|state| {
         pending
            .iter()
            .filter(|target| matches!(target, Target::Message(_)))
            .filter_map(|&target| state.cache.key(target))
            .filter(|&key| key.guild != 0 && !state.cache.has_member_record(key))
            .collect::<HashSet<_>>()
      });
      if !missing.is_empty() {
         read_snapshots(&missing, session, &mut changed).await;
      }
   }
   // Only fall back to the newest message when both live events and the
   // local member store lack a record. An empty role list is authoritative.
   STATE.with_borrow_mut(|state| {
      if state.session != session {
         return;
      }
      for (id, key, roles) in history {
         if state.cache.update(key, Membership::History(id, roles)) {
            changed.insert(key);
         }
      }
      state.redraw_members(changed);
      for target in unresolved {
         if let Target::Message(id) = target {
            state.redraw_answered(id);
         }
      }
      state.trim();
   });
}

pub(super) async fn load(session: u64) {
   // Keep new draws responsive while a single timer gathers late rows from
   // every render batch. Never leave a sleeping task behind for each user.
   while let Some(batch) = STATE.with_borrow_mut(|state| {
      if state.session != session {
         return None;
      }
      if state.pending.is_empty() {
         state.loading = false;
         return None;
      }
      Some(std::mem::take(&mut state.pending))
   }) {
      read_pending(session, &batch, false).await;
      STATE.with_borrow_mut(|state| {
         if state.session == session {
            for target in batch {
               if state.cache.needs_retry(target) {
                  state.retries.entry(target).or_insert(0);
               }
            }
         }
      });
   }
   let start = STATE.with_borrow_mut(|state| {
      if state.session != session || state.retrying || state.retries.is_empty() {
         return false;
      }
      state.retrying = true;
      true
   });
   if !start {
      return;
   }
   loop {
      sleep(750).await;
      let batch = STATE.with_borrow_mut(|state| {
         if state.session != session {
            return None;
         }
         let mut batch = HashSet::new();
         state.retries.retain(|&target, age| {
            if !state.cache.needs_retry(target) {
               return false;
            }
            *age += 1;
            if matches!(*age, 1 | 4 | 10) {
               batch.insert(target);
            }
            *age < 10
         });
         if batch.is_empty() && state.retries.is_empty() {
            state.retrying = false;
            return None;
         }
         Some(batch)
      });
      let Some(batch) = batch else {
         return;
      };
      if !batch.is_empty() {
         read_pending(session, &batch, true).await;
      }
   }
}

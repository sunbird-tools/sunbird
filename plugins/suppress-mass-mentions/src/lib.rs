use std::{
   cell::RefCell,
   collections::{
      BTreeMap,
      HashSet,
   },
};

use exports::sunbird::plugin::rewrite_handler;
use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   json::Value as Json,
   rewrite::intercept,
   settings::{
      Choice,
      Kind,
      Select,
      Spec,
      SwitchSpec,
      Value as SettingValue,
      define,
      get as get_setting,
   },
   stores::{
      Cell,
      sql,
   },
};
use sunbird_sdk::Event;

const KEY_EVERYONE: &str = "everyone";
const KEY_HERE: &str = "here";
const KEY_ROLES: &str = "roles";
const KEY_SCOPE: &str = "scope";
const KEY_EXEMPT_CHANNELS: &str = "exemptChannels";
const KEY_EXEMPT_ROLES: &str = "exemptRoles";
const SCOPE_ALL: &str = "all";
const SCOPE_EXCEPT: &str = "except";
const SERVER_PREFIX: &str = "server-";

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   MessageCreate,
   MessageUpdate,
   GuildCreate,
   GuildDelete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
   All,
   Except,
}

struct State {
   everyone:        bool,
   here:            bool,
   roles:           bool,
   scope:           Scope,
   guilds:          BTreeMap<u64, String>,
   exempt_guilds:   HashSet<u64>,
   exempt_channels: HashSet<u64>,
   exempt_roles:    HashSet<u64>,
   _subscriptions:  Vec<Subscription>,
}

thread_local! {
   static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn read_switch(key: &str, default: bool) -> bool {
   match get_setting(key) {
      SettingValue::Switch(value) => value,
      _ => default,
   }
}

fn read_text(key: &str) -> String {
   match get_setting(key) {
      SettingValue::Text(value) => value,
      _ => String::new(),
   }
}

fn parse_snowflake(raw: &str) -> Option<u64> {
   if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
      return None;
   }
   raw.parse::<u64>().ok().filter(|&id| id != 0)
}

fn parse_channel_token(token: &str) -> Option<u64> {
   if let Some(id) = parse_snowflake(token) {
      return Some(id);
   }
   if let Some(inner) = token.strip_prefix("<#").and_then(|s| s.strip_suffix('>')) {
      return parse_snowflake(inner);
   }
   let rest = token
      .strip_prefix("https://")
      .or_else(|| token.strip_prefix("http://"))?;
   let (host, path) = rest.split_once('/')?;
   if !(host == "discord.com"
      || host == "discordapp.com"
      || host.ends_with(".discord.com")
      || host.ends_with(".discordapp.com"))
   {
      return None;
   }
   let path = path.split(['?', '#']).next().unwrap_or(path);
   let mut segments = path.split('/').filter(|part| !part.is_empty());
   if segments.next()? != "channels" {
      return None;
   }
   let guild = segments.next()?;
   if guild != "@me" && parse_snowflake(guild).is_none() {
      return None;
   }
   parse_snowflake(segments.next()?)
}

fn parse_role_token(token: &str) -> Option<u64> {
   if let Some(id) = parse_snowflake(token) {
      return Some(id);
   }
   token
      .strip_prefix("<@&")
      .and_then(|s| s.strip_suffix('>'))
      .and_then(parse_snowflake)
}

fn parse_tokens(input: &str, parse: fn(&str) -> Option<u64>) -> HashSet<u64> {
   input
      .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';'))
      .filter_map(|part| {
         let token = part.trim();
         if token.is_empty() { None } else { parse(token) }
      })
      .collect()
}

fn cell_text(cell: Option<&Cell>) -> Option<String> {
   match cell? {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      _ => None,
   }
}

async fn load_guilds() -> BTreeMap<u64, String> {
   let Ok(rows) = sql(
      "SELECT k, json_extract(CAST(v AS TEXT), '$.properties.name') FROM guilds".to_owned(),
      Vec::new(),
   )
   .await
   else {
      return BTreeMap::new();
   };
   rows
      .rows
      .iter()
      .filter_map(|row| {
         let id = cell_text(row.first())?.trim().parse::<u64>().ok()?;
         if id == 0 {
            return None;
         }
         let name = cell_text(row.get(1))
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| format!("Server {id}"));
         Some((id, name))
      })
      .collect()
}

fn guild_name_from_event(json: &Json) -> Option<String> {
   json
      .get("properties")
      .and_then(|props| props.get("name"))
      .or_else(|| json.get("name"))
      .and_then(|name| name.text())
      .map(|name| name.trim().to_owned())
      .filter(|name| !name.is_empty())
}

const fn switch(key: String, title: String, description: Option<String>, default: bool) -> Spec {
   Spec {
      key,
      title,
      description,
      kind: Kind::Switch(SwitchSpec {
         default,
         holds: None,
      }),
   }
}

fn define_settings(scope: Scope, guilds: &BTreeMap<u64, String>) {
   let scope_desc = if guilds.is_empty() {
      "Your servers show up once Discord has loaded them.".to_owned()
   } else if scope == Scope::Except {
      "Turn a server on to let its mass mentions ping you.".to_owned()
   } else {
      "Switch to pick servers that should still ping you.".to_owned()
   };

   let mut specs = vec![
      switch(
         KEY_EVERYONE.to_owned(),
         "Suppress @everyone".to_owned(),
         Some("Stop @everyone mentions from pinging you".to_owned()),
         true,
      ),
      switch(
         KEY_HERE.to_owned(),
         "Suppress @here".to_owned(),
         Some("Stop @here mentions from pinging you".to_owned()),
         true,
      ),
      switch(
         KEY_ROLES.to_owned(),
         "Suppress @role mentions".to_owned(),
         Some("Stop role mentions from pinging you".to_owned()),
         true,
      ),
      Spec {
         key:         KEY_SCOPE.to_owned(),
         title:       "Servers".to_owned(),
         description: Some(scope_desc),
         kind:        Kind::Select(Select {
            options: vec![
               Choice {
                  value: SCOPE_ALL.to_owned(),
                  label: "Every server".to_owned(),
               },
               Choice {
                  value: SCOPE_EXCEPT.to_owned(),
                  label: "Every server except selected".to_owned(),
               },
            ],
            default: SCOPE_ALL.to_owned(),
         }),
      },
   ];

   if scope == Scope::Except {
      let mut sorted: Vec<(u64, &String)> = guilds.iter().map(|(&id, name)| (id, name)).collect();
      sorted.sort_by(|(id_a, name_a), (id_b, name_b)| {
         name_a
            .to_lowercase()
            .cmp(&name_b.to_lowercase())
            .then_with(|| id_a.cmp(id_b))
      });
      for (id, name) in sorted {
         specs.push(switch(
            format!("{SERVER_PREFIX}{id}"),
            name.clone(),
            None,
            false,
         ));
      }
   }

   specs.push(Spec {
      key:         KEY_EXEMPT_CHANNELS.to_owned(),
      title:       "Exempt channels".to_owned(),
      description: Some(
         "Channels that still ping (paste channel links, <#id> mentions, or IDs)".to_owned(),
      ),
      kind:        Kind::Multiline(String::new()),
   });
   specs.push(Spec {
      key:         KEY_EXEMPT_ROLES.to_owned(),
      title:       "Exempt roles".to_owned(),
      description: Some(
         "Roles that still ping when role mentions are suppressed (paste <@&id> mentions or IDs)"
            .to_owned(),
      ),
      kind:        Kind::Multiline(String::new()),
   });

   define(&specs);
}

fn rewrite_payload(state: &State, payload: &Payload) {
   if !state.everyone && !state.here && !state.roles {
      return;
   }
   if state.scope == Scope::Except
      && !state.exempt_guilds.is_empty()
      && payload
         .guild()
         .is_some_and(|id| state.exempt_guilds.contains(&id))
   {
      return;
   }
   if !state.exempt_channels.is_empty()
      && payload
         .channel()
         .is_some_and(|id| state.exempt_channels.contains(&id))
   {
      return;
   }

   let json = payload.json();
   let fields = json.fields(&["mention_everyone".to_owned(), "mention_roles".to_owned()]);
   let [mention_everyone, mention_roles] = fields.as_slice() else {
      return;
   };

   if (state.everyone || state.here)
      && mention_everyone.as_ref().and_then(Json::boolean) == Some(true)
   {
      let clear = match (state.everyone, state.here) {
         (true, true) => true,
         (true, false) => !payload.content().is_some_and(|text| text.contains("@here")),
         (false, true) => {
            payload
               .content()
               .is_some_and(|text| text.contains("@here") && !text.contains("@everyone"))
         },
         (false, false) => false,
      };
      if clear {
         let _ = json.set("mention_everyone", "false");
      }
   }

   if state.roles
      && let Some(roles_val) = mention_roles
   {
      let items = roles_val.items();
      if !items.is_empty() {
         if state.exempt_roles.is_empty() {
            let _ = json.set("mention_roles", "[]");
         } else {
            let kept: Vec<String> = items
               .iter()
               .filter_map(|item| {
                  let id = item.unsigned()?;
                  state
                     .exempt_roles
                     .contains(&id)
                     .then(|| format!("\"{id}\""))
               })
               .collect();
            if kept.len() != items.len() {
               let array = format!("[{}]", kept.join(","));
               let _ = json.set("mention_roles", &array);
            }
         }
      }
   }
}

struct SuppressMassMentions;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [rewrite],
   description: "Globally suppresses @everyone, @here, and role mentions across servers",
   version: "0.1.0",
   author: "arprge",
)]
impl Plugin for SuppressMassMentions {
   async fn init() -> Result<(), String> {
      let guilds = load_guilds().await;
      let scope = if read_text(KEY_SCOPE) == SCOPE_EXCEPT {
         Scope::Except
      } else {
         Scope::All
      };
      define_settings(scope, &guilds);

      let everyone = read_switch(KEY_EVERYONE, true);
      let here = read_switch(KEY_HERE, true);
      let roles = read_switch(KEY_ROLES, true);
      let exempt_guilds = guilds
         .keys()
         .copied()
         .filter(|id| read_switch(&format!("{SERVER_PREFIX}{id}"), false))
         .collect();
      let exempt_channels = parse_tokens(&read_text(KEY_EXEMPT_CHANNELS), parse_channel_token);
      let exempt_roles = parse_tokens(&read_text(KEY_EXEMPT_ROLES), parse_role_token);

      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut subscriptions = vec![
         intercept(Hook::MessageCreate.into(), Event::MessageCreate.name(), all)?,
         intercept(Hook::MessageUpdate.into(), Event::MessageUpdate.name(), all)?,
      ];
      subscriptions
         .extend(subscribe(Hook::GuildCreate.into(), Event::GuildCreate.name(), all).ok());
      subscriptions
         .extend(subscribe(Hook::GuildDelete.into(), Event::GuildDelete.name(), all).ok());

      STATE.set(Some(State {
         everyone,
         here,
         roles,
         scope,
         guilds,
         exempt_guilds,
         exempt_channels,
         exempt_roles,
         _subscriptions: subscriptions,
      }));
      Ok(())
   }

   fn rewrite(_tag: Hook, payload: &Payload) -> rewrite_handler::Verdict {
      STATE.with_borrow(|state| {
         if let Some(state) = state.as_ref() {
            rewrite_payload(state, payload);
         }
      });
      rewrite_handler::Verdict::Keep
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      if json.get("unavailable").and_then(|v| v.boolean()) == Some(true) {
         return;
      }
      let Some(id) = json
         .get("id")
         .and_then(|v| v.unsigned())
         .or_else(|| payload.guild())
         .filter(|&id| id != 0)
      else {
         return;
      };
      let redraw = STATE.with_borrow_mut(|state| {
         let state = state.as_mut()?;
         let changed = match tag {
            Hook::GuildCreate => {
               let name = guild_name_from_event(&json).unwrap_or_else(|| format!("Server {id}"));
               if read_switch(&format!("{SERVER_PREFIX}{id}"), false) {
                  state.exempt_guilds.insert(id);
               }
               state.guilds.insert(id, name.clone()).as_deref() != Some(name.as_str())
            },
            Hook::GuildDelete => {
               state.exempt_guilds.remove(&id);
               state.guilds.remove(&id).is_some()
            },
            Hook::MessageCreate | Hook::MessageUpdate => false,
         };
         (changed && state.scope == Scope::Except).then(|| state.guilds.clone())
      });
      if let Some(guilds) = redraw {
         define_settings(Scope::Except, &guilds);
      }
   }

   async fn setting_changed(key: String, value: SettingValue) {
      let redraw = STATE.with_borrow_mut(|state| {
         let state = state.as_mut()?;
         match (key.as_str(), value) {
            (KEY_EVERYONE, SettingValue::Switch(on)) => state.everyone = on,
            (KEY_HERE, SettingValue::Switch(on)) => state.here = on,
            (KEY_ROLES, SettingValue::Switch(on)) => state.roles = on,
            (KEY_SCOPE, SettingValue::Text(scope)) => {
               let next = if scope == SCOPE_EXCEPT {
                  Scope::Except
               } else {
                  Scope::All
               };
               if state.scope != next {
                  state.scope = next;
                  return Some((next, state.guilds.clone()));
               }
            },
            (KEY_EXEMPT_CHANNELS, SettingValue::Text(text)) => {
               state.exempt_channels = parse_tokens(&text, parse_channel_token);
            },
            (KEY_EXEMPT_ROLES, SettingValue::Text(text)) => {
               state.exempt_roles = parse_tokens(&text, parse_role_token);
            },
            (other, SettingValue::Switch(on)) => {
               if let Some(id) = other.strip_prefix(SERVER_PREFIX).and_then(parse_snowflake) {
                  if on {
                     state.exempt_guilds.insert(id);
                  } else {
                     state.exempt_guilds.remove(&id);
                  }
               }
            },
            _ => {},
         }
         None
      });
      if let Some((scope, guilds)) = redraw {
         define_settings(scope, &guilds);
      }
   }
}

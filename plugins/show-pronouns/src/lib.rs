use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use sunbird::plugin::{
   discord::{
      get,
      Interceptor,
      Method,
      Request,
      Response,
      Route,
   },
   discord_write::intercept_responses,
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   ui::{
      decorate,
      Decorator,
      Piece,
      Rendered,
   },
};
use sunbird_sdk::{
   Api,
   Decoration,
   Event,
};

const CACHE_PREFIX: &str = "show-pronouns-cache:";
const CACHE_LIMIT: usize = 5_000;
const MAX_QUEUE: usize = 1_000;
const MAX_RETRIES: u8 = 3;
const REQUEST_GAP_MS: u64 = 750;
const POSITIVE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const EMPTY_TTL_MS: u64 = 12 * 60 * 60 * 1_000;
const FAILURE_TTL_MS: u64 = 2 * 60 * 1_000;
const PRONOUN_COLOR: u32 = 0xFF949BA4;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum PronounFormat {
   #[choice(value = "written", label = "As written")]
   Written,
   #[choice(value = "lowercase", label = "lowercase")]
   Lowercase,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "format",
      title = "Pronoun format",
      description = "Preserve the capitalization entered by the user or display pronouns in lowercase.",
      default = PronounFormat::Written
   )]
   format: PronounFormat,
   #[setting(
      key = "showSelf",
      title = "Show my own pronouns",
      description = "Also display your pronouns next to your own name.",
      default = true
   )]
   show_self: bool,
   #[setting(
      key = "fetchProfiles",
      title = "Automatically load pronouns",
      description = "Fetch pronouns for message authors as their headers are displayed. Requests are queued and rate-limited.",
      default = false
   )]
   fetch_profiles: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Ready,
   Message,
   Profile,
   AuthorName,
   Fetch,
}

#[derive(Clone)]
struct Entry {
   text: String,
   fetched_at: u64,
   expires_at: u64,
}

#[derive(Clone, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct StoredEntry {
   user_id: String,
   text: String,
   fetched_at: u64,
   expires_at: u64,
}

#[derive(Clone, Copy)]
struct FetchTask {
   user_id: u64,
   retries: u8,
   generation: u64,
}

#[derive(Default)]
struct State {
   account_id: Option<u64>,
   generation: u64,
   cache: HashMap<u64, Entry>,
   queue: VecDeque<FetchTask>,
   queued: HashSet<u64>,
   fetching: bool,
   next_request_at: u64,
   decorator: Option<Decorator>,
   subscriptions: Vec<Subscription>,
   interceptors: Vec<Interceptor>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn log(level: Level, message: &str) {
   write(level, &format!("show-pronouns: {message}"));
}

fn invalidate(user_id: Option<u64>) {
   STATE.with_borrow(|state| {
      if let Some(decorator) = state.decorator.as_ref() {
         decorator.invalidate(user_id);
      }
   });
}

fn cache_key(account_id: u64) -> String {
   format!("{CACHE_PREFIX}{account_id}")
}

fn save_cache() {
   let Some((key, json)) = STATE.with_borrow(|state| {
      let account_id = state.account_id?;
      let time = now();
      let rows = state
         .cache
         .iter()
         .filter(|(_, entry)| entry.expires_at > time)
         .map(|(user_id, entry)| StoredEntry {
            user_id: user_id.to_string(),
            text: entry.text.clone(),
            fetched_at: entry.fetched_at,
            expires_at: entry.expires_at,
         })
         .collect::<Vec<_>>();
      Some((cache_key(account_id), rows.to_json()))
   }) else {
      return;
   };

   if let Err(error) = storage::set(&key, &json) {
      log(Level::Warn, &format!("could not save the pronoun cache: {}", error.name()));
   }
}

fn load_cache(account_id: u64) {
   let Some(json) = storage::get(&cache_key(account_id)) else {
      return;
   };
   let Some(rows) = Vec::<StoredEntry>::parse(&json) else {
      log(Level::Warn, "saved pronoun cache could not be parsed; starting with an empty cache");
      return;
   };

   let time = now();
   STATE.with_borrow_mut(|state| {
      for row in rows {
         let Ok(user_id) = row.user_id.parse::<u64>() else {
            continue;
         };
         if row.expires_at <= time {
            continue;
         }
         state.cache.insert(user_id, Entry {
            text: row.text,
            fetched_at: row.fetched_at,
            expires_at: row.expires_at,
         });
      }
      trim_cache(state);
   });
}

fn trim_cache(state: &mut State) {
   while state.cache.len() > CACHE_LIMIT {
      let Some(oldest_id) = state.cache.keys().next().copied() else {
         break;
      };
      state.cache.remove(&oldest_id);
   }
}

fn set_account(account_id: Option<u64>) {
   let Some(account_id) = account_id else {
      return;
   };
   if STATE.with_borrow(|state| state.account_id == Some(account_id)) {
      return;
   }

   // Keep profile responses received before READY, when the account ID may
   // not have been available yet.
   save_cache();
   let early_entries = STATE.with_borrow_mut(|state| {
      let early = if state.account_id.is_none() {
         std::mem::take(&mut state.cache)
      } else {
         HashMap::new()
      };
      state.generation = state.generation.wrapping_add(1);
      state.account_id = Some(account_id);
      state.cache.clear();
      state.queue.clear();
      state.queued.clear();
      early
   });
   load_cache(account_id);
   STATE.with_borrow_mut(|state| {
      for (user_id, entry) in early_entries {
         let replace = state.cache
            .get(&user_id)
            .is_none_or(|saved| saved.fetched_at < entry.fetched_at);
         if replace {
            state.cache.insert(user_id, entry);
         }
      }
      trim_cache(state);
   });
   invalidate(None);
   save_cache();
}

fn cached(user_id: u64) -> Option<Entry> {
   let time = now();
   STATE.with_borrow_mut(|state| {
      let expired = state.cache
         .get(&user_id)
         .is_some_and(|entry| entry.expires_at <= time);
      if expired {
         state.cache.remove(&user_id);
         return None;
      }
      state.cache.get(&user_id).cloned()
   })
}

fn normalize(text: &str) -> String {
   text.chars()
      .map(|ch| if ch.is_control() { ' ' } else { ch })
      .collect::<String>()
      .split_whitespace()
      .collect::<Vec<_>>()
      .join(" ")
      .chars()
      .take(80)
      .collect()
}

fn store_pronouns(user_id: u64, raw_text: &str, ttl_override: Option<u64>) {
   let text = normalize(raw_text);
   let time = now();
   let ttl = ttl_override.unwrap_or_else(|| {
      if text.is_empty() { EMPTY_TTL_MS } else { POSITIVE_TTL_MS }
   });

   let changed = STATE.with_borrow_mut(|state| {
      let previous = state.cache.get(&user_id).map(|entry| entry.text.as_str());
      let changed = previous != Some(text.as_str());
      if state.cache.len() >= CACHE_LIMIT && !state.cache.contains_key(&user_id) {
         if let Some(oldest_id) = state.cache.keys().next().copied() {
            state.cache.remove(&oldest_id);
         }
      }
      state.cache.insert(user_id, Entry {
         text,
         fetched_at: time,
         expires_at: time.saturating_add(ttl),
      });
      state.queued.remove(&user_id);
      state.queue.retain(|task| task.user_id != user_id);
      changed
   });

   if changed {
      invalidate(Some(user_id));
   }
   save_cache();
}

fn profile_id_from_path(path: &str) -> Option<u64> {
   let path = path.split('?').next().unwrap_or(path);
   let rest = path.strip_prefix("/users/")?;
   let (id, suffix) = rest.split_once('/')?;
   if suffix != "profile" {
      return None;
   }
   if id == "@me" {
      return STATE.with_borrow(|state| state.account_id);
   }
   id.parse::<u64>().ok()
}

fn pronouns_from_json(profile: &Value) -> String {
   profile
      .get("user_profile")
      .and_then(|user_profile| user_profile.get("pronouns"))
      .and_then(|pronouns| pronouns.text())
      .unwrap_or_default()
}

fn enqueue(user_id: u64) {
   let options = Options::load();
   if !options.fetch_profiles {
      return;
   }
   if !options.show_self && STATE.with_borrow(|state| state.account_id == Some(user_id)) {
      return;
   }
   if cached(user_id).is_some() {
      return;
   }

   let start_worker = STATE.with_borrow_mut(|state| {
      if state.queued.contains(&user_id) || state.queue.len() >= MAX_QUEUE {
         return false;
      }
      state.queued.insert(user_id);
      state.queue.push_back(FetchTask {
         user_id,
         retries: 0,
         generation: state.generation,
      });
      if state.fetching {
         false
      } else {
         state.fetching = true;
         true
      }
   });

   if start_worker {
      defer(Hook::Fetch.into(), 0);
   }
}

fn clear_queue() {
   STATE.with_borrow_mut(|state| {
      state.queue.clear();
      state.queued.clear();
   });
}

fn retry_delay(body: &str) -> u32 {
   let millis = Value::parse(body)
      .and_then(|json| json.get("retry_after"))
      .and_then(|value| value.number())
      .map(|seconds| (seconds * 1_000.0).clamp(1_000.0, 60_000.0) as u32)
      .unwrap_or(30_000);
   millis
}

fn requeue(task: FetchTask) -> bool {
   if task.retries >= MAX_RETRIES {
      return false;
   }
   STATE.with_borrow_mut(|state| {
      if state.generation != task.generation || !state.queued.contains(&task.user_id) {
         return false;
      }
      state.queue.push_front(FetchTask {
         retries: task.retries + 1,
         ..task
      });
      true
   })
}

async fn fetch_loop() {
   loop {
      if !Options::load().fetch_profiles {
         clear_queue();
         STATE.with_borrow_mut(|state| state.fetching = false);
         return;
      }

      let task = STATE.with_borrow_mut(|state| {
         loop {
            match state.queue.pop_front() {
               Some(task) if task.generation == state.generation => return Some(task),
               Some(task) => {
                  state.queued.remove(&task.user_id);
               },
               None => {
                  state.fetching = false;
                  return None;
               },
            }
         }
      });
      let Some(task) = task else {
         return;
      };

      if cached(task.user_id).is_some() {
         STATE.with_borrow_mut(|state| {
            if state.generation == task.generation {
               state.queued.remove(&task.user_id);
            }
         });
         continue;
      }

      let wait = STATE.with_borrow(|state| state.next_request_at.saturating_sub(now()));
      if wait > 0 {
         sleep(u32::try_from(wait.min(60_000)).unwrap_or(60_000)).await;
      }
      if !Options::load().fetch_profiles {
         clear_queue();
         STATE.with_borrow_mut(|state| state.fetching = false);
         return;
      }

      let generation_matches = STATE.with_borrow(|state| state.generation == task.generation);
      if !generation_matches {
         continue;
      }

      STATE.with_borrow_mut(|state| {
         if state.generation == task.generation {
            state.next_request_at = now().saturating_add(REQUEST_GAP_MS);
         }
      });

      let path = format!(
         "/users/{}/profile?with_mutual_guilds=false&with_mutual_friends=false&with_mutual_friends_count=false",
         task.user_id
      );

      let response = get(path).await;
      if STATE.with_borrow(|state| state.generation != task.generation) {
         continue;
      }
      // Discord may have loaded this same profile while the background request
      // was in flight. Prefer that response rather than replacing it with a
      // rate-limit or transient-failure cache entry.
      if cached(task.user_id).is_some() {
         STATE.with_borrow_mut(|state| {
            if state.generation == task.generation {
               state.queued.remove(&task.user_id);
            }
         });
         continue;
      }
      match response {
         Ok(response) if response.status == 429 => {
            let delay = retry_delay(&response.body);
            if requeue(task) {
               sleep(delay).await;
            } else {
               store_pronouns(task.user_id, "", Some(FAILURE_TTL_MS));
            }
         },
         Ok(response) if (200..300).contains(&response.status) => {
            if STATE.with_borrow(|state| state.generation != task.generation) {
               continue;
            }
            let pronouns = Value::parse(&response.body)
               .map(|profile| pronouns_from_json(&profile))
               .unwrap_or_default();
            store_pronouns(task.user_id, &pronouns, None);
         },
         Ok(response) if response.status >= 500 => {
            if requeue(task) {
               sleep(500 * u32::from(task.retries + 1)).await;
            } else {
               store_pronouns(task.user_id, "", Some(FAILURE_TTL_MS));
            }
         },
         Ok(response) => {
            if STATE.with_borrow(|state| state.generation == task.generation) {
               store_pronouns(task.user_id, "", None);
            }
            log(Level::Debug, &format!("profile request for {} returned HTTP {}", task.user_id, response.status));
         },
         Err(_) => {
            if requeue(task) {
               sleep(500 * u32::from(task.retries + 1)).await;
            } else {
               store_pronouns(task.user_id, "", Some(FAILURE_TTL_MS));
               log(Level::Debug, &format!("profile request failed for {}", task.user_id));
            }
         },
      }
   }
}

fn render_author(user_id: u64) -> Option<Rendered> {
   let options = Options::load();
   if !options.show_self && STATE.with_borrow(|state| state.account_id == Some(user_id)) {
      return None;
   }

   let Some(entry) = cached(user_id) else {
      if options.fetch_profiles {
         enqueue(user_id);
      }
      return None;
   };
   if entry.text.is_empty() {
      return None;
   }

   let pronouns = match options.format {
      PronounFormat::Written => entry.text,
      PronounFormat::Lowercase => entry.text.to_lowercase(),
   };

   Some(Rendered {
      pieces: vec![Piece {
         text: format!("• {pronouns}"),
         color: Some(PRONOUN_COLOR),
         icons: Vec::new(),
      }],
      tint: None,
   })
}

struct ShowPronouns;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_write],
   description: "Shows people's pronouns next to their names in message headers",
   version: "0.3.0",
   author: "Toxin.Zero",
)]
impl Plugin for ShowPronouns {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild: None,
         author: None,
      };

      let subscriptions = vec![
         subscribe(Hook::Ready.into(), Event::Ready.name(), all)?,
         subscribe(Hook::Message.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::Message.into(), Event::MessageUpdate.name(), all)?,
      ];

      let profile_interceptor = intercept_responses(Hook::Profile.into(), &Route {
         method: Some(Method::Get),
         endpoint: Api::Profile.into(),
      });

      let decorator = decorate(
         Hook::AuthorName.into(),
         Decoration::AuthorName.name(),
         0,
      )
      .map_err(|error| error.name().to_owned())?;

      STATE.with_borrow_mut(|state| {
         state.subscriptions = subscriptions;
         state.interceptors = vec![profile_interceptor];
         state.decorator = Some(decorator);
      });

      set_account(current_user());
      Ok(())
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      if tag != Hook::AuthorName {
         return None;
      }
      render_author(id)
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::Ready => {
            let id = json
               .get("user")
               .and_then(|user| user.get("id"))
               .and_then(|id| id.text())
               .and_then(|id| id.parse::<u64>().ok())
               .or_else(current_user);
            set_account(id);
         },
         Hook::Message => {
            if !Options::load().fetch_profiles {
               return;
            }
            let id = json
               .get("author")
               .and_then(|author| author.get("id"))
               .and_then(|id| id.text())
               .and_then(|id| id.parse::<u64>().ok());
            if let Some(id) = id {
               enqueue(id);
            }
         },
         _ => {},
      }
   }

   async fn discord_rewrite_response(
      tag: Hook,
      request: Request,
      status: u16,
      body: &Body,
   ) -> Option<Response> {
      if tag != Hook::Profile || !(200..300).contains(&status) {
         return None;
      }
      let Some(user_id) = profile_id_from_path(&request.path) else {
         return None;
      };
      let Some(profile) = body.json() else {
         return None;
      };
      let pronouns = pronouns_from_json(&profile);
      store_pronouns(user_id, &pronouns, None);
      None
   }

   async fn deferred(tag: Hook, _id: u64) {
      match tag {
         Hook::Fetch => fetch_loop().await,
         _ => {},
      }
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if !options.fetch_profiles {
         clear_queue();use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use sunbird::plugin::{
   discord::{
      observe,
      get,
      Interceptor,
      Method,
      Request,
      Route,
   },
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   ui::{
      decorate,
      Decorator,
      Piece,
      Rendered,
   },
};
use sunbird_sdk::{
   Api,
   Decoration,
   Event,
};

// v1 is deliberately account-independent. Pronouns are stored against the
// profile's explicit user ID, not whichever account is active when a response
// callback happens to run.
const CACHE_KEY: &str = "show-pronouns-cache:global-v1";
const COOLDOWN_KEY: &str = "show-pronouns-cooldown-until";
const CACHE_LIMIT: usize = 5_000;
const MAX_QUEUE: usize = 1_000;
const MAX_RETRIES: u8 = 3;
const REQUEST_GAP_MS: u64 = 750;
const POSITIVE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const EMPTY_TTL_MS: u64 = 12 * 60 * 60 * 1_000;
const PRONOUN_COLOR: u32 = 0xFF949BA4;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum PronounFormat {
   #[choice(value = "written", label = "As written")]
   Written,
   #[choice(value = "lowercase", label = "lowercase")]
   Lowercase,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "format",
      title = "Pronoun format",
      description = "Preserve the capitalization entered by the user or display pronouns in lowercase.",
      default = PronounFormat::Written
   )]
   format: PronounFormat,
   #[setting(
      key = "showSelf",
      title = "Show my own pronouns",
      description = "Also display your pronouns next to your own name.",
      default = true
   )]
   show_self: bool,
   #[setting(
      key = "fetchProfiles",
      title = "Automatically load pronouns",
      description = "Fetch pronouns for authors whose message headers are displayed. Requests are queued and rate-limited.",
      default = false
   )]
   fetch_profiles: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Ready,
   Profile,
   AuthorName,
   Fetch,
}

#[derive(Clone)]
struct Entry {
   text: String,
   fetched_at: u64,
   expires_at: u64,
}

#[derive(Clone, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct StoredEntry {
   user_id: String,
   text: String,
   fetched_at: u64,
   expires_at: u64,
}

#[derive(Clone, Copy)]
struct FetchTask {
   user_id: u64,
   retries: u8,
   generation: u64,
}

#[derive(Default)]
struct State {
   account_id: Option<u64>,
   generation: u64,
   cache: HashMap<u64, Entry>,
   queue: VecDeque<FetchTask>,
   queued: HashSet<u64>,
   // This is set only after the deferred callback actually starts. `defer`
   // does not report whether the host accepted a callback.
   fetching: bool,
   next_request_at: u64,
   decorator: Option<Decorator>,
   subscriptions: Vec<Subscription>,
   observers: Vec<Interceptor>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

fn log(level: Level, message: &str) {
   write(level, &format!("show-pronouns: {message}"));
}

fn invalidate(user_id: Option<u64>) {
   STATE.with_borrow(|state| {
      if let Some(decorator) = state.decorator.as_ref() {
         decorator.invalidate(user_id);
      }
   });
}

fn save_cache() {
   let json = STATE.with_borrow(|state| {
      let time = now();
      let rows = state
         .cache
         .iter()
         .filter(|(_, entry)| entry.expires_at > time)
         .map(|(user_id, entry)| StoredEntry {
            user_id: user_id.to_string(),
            text: entry.text.clone(),
            fetched_at: entry.fetched_at,
            expires_at: entry.expires_at,
         })
         .collect::<Vec<_>>();
      rows.to_json()
   });

   if let Err(error) = storage::set(CACHE_KEY, &json) {
      log(Level::Warn, &format!("could not save the pronoun cache: {}", error.name()));
   }
}

fn load_cache() {
   let Some(json) = storage::get(CACHE_KEY) else {
      return;
   };
   let Some(rows) = Vec::<StoredEntry>::parse(&json) else {
      log(Level::Warn, "saved pronoun cache could not be parsed; starting with an empty cache");
      return;
   };

   let time = now();
   STATE.with_borrow_mut(|state| {
      for row in rows {
         let Ok(user_id) = row.user_id.parse::<u64>() else {
            continue;
         };
         if row.expires_at <= time {
            continue;
         }
         state.cache.insert(user_id, Entry {
            text: row.text,
            fetched_at: row.fetched_at,
            expires_at: row.expires_at,
         });
      }
      trim_cache(state);
   });
}

fn load_cooldown() {
   let Some(value) = storage::get(COOLDOWN_KEY) else {
      return;
   };
   let Ok(until) = value.parse::<u64>() else {
      log(Level::Warn, "saved profile-request cooldown could not be parsed");
      return;
   };
   STATE.with_borrow_mut(|state| {
      state.next_request_at = state.next_request_at.max(until);
   });
}

fn trim_cache(state: &mut State) {
   while state.cache.len() > CACHE_LIMIT {
      let oldest_id = state
         .cache
         .iter()
         .min_by_key(|(_, entry)| entry.fetched_at)
         .map(|(user_id, _)| *user_id);
      let Some(oldest_id) = oldest_id else {
         break;
      };
      state.cache.remove(&oldest_id);
   }
}

fn set_account(account_id: Option<u64>) {
   let Some(account_id) = account_id else {
      return;
   };

   let changed = STATE.with_borrow_mut(|state| {
      if state.account_id == Some(account_id) {
         return false;
      }
      state.generation = state.generation.wrapping_add(1);
      state.account_id = Some(account_id);
      // Requests queued for the previous account must not be sent using the
      // newly active account's session. The shared profile cache is retained.
      state.queue.clear();
      state.queued.clear();
      true
   });

   if changed {
      invalidate(None);
   }
}

fn cached(user_id: u64) -> Option<Entry> {
   let time = now();
   STATE.with_borrow_mut(|state| {
      let expired = state
         .cache
         .get(&user_id)
         .is_some_and(|entry| entry.expires_at <= time);
      if expired {
         state.cache.remove(&user_id);
         return None;
      }
      state.cache.get(&user_id).cloned()
   })
}

fn normalize(text: &str) -> String {
   text.chars()
      .map(|ch| if ch.is_control() { ' ' } else { ch })
      .collect::<String>()
      .split_whitespace()
      .collect::<Vec<_>>()
      .join(" ")
      .chars()
      .take(80)
      .collect()
}

fn store_pronouns(user_id: u64, raw_text: &str) {
   let text = normalize(raw_text);
   let time = now();
   let ttl = if text.is_empty() {
      EMPTY_TTL_MS
   } else {
      POSITIVE_TTL_MS
   };

   let changed = STATE.with_borrow_mut(|state| {
      let changed = state
         .cache
         .get(&user_id)
         .is_none_or(|entry| entry.text != text);

      if state.cache.len() >= CACHE_LIMIT && !state.cache.contains_key(&user_id) {
         trim_cache(state);
         if state.cache.len() >= CACHE_LIMIT {
            let oldest_id = state
               .cache
               .iter()
               .min_by_key(|(_, entry)| entry.fetched_at)
               .map(|(id, _)| *id);
            if let Some(oldest_id) = oldest_id {
               state.cache.remove(&oldest_id);
            }
         }
      }

      state.cache.insert(user_id, Entry {
         text,
         fetched_at: time,
         expires_at: time.saturating_add(ttl),
      });
      state.queued.remove(&user_id);
      state.queue.retain(|task| task.user_id != user_id);
      trim_cache(state);
      changed
   });

   if changed {
      invalidate(Some(user_id));
   }
   save_cache();
}

// Only explicit numeric profile paths are accepted. `/users/@me/profile` is
// deliberately ignored because the read-only response observer is called
// after delivery and cannot reliably identify the account that initiated an
// in-flight request if the user switches accounts before it completes.
fn profile_id_from_path(path: &str) -> Option<u64> {
   let path = path.split(['?', '#']).next().unwrap_or(path);
   let rest = path.strip_prefix("/users/")?;
   let (id, suffix) = rest.split_once('/')?;
   if suffix != "profile" || id == "@me" {
      return None;
   }
   id.parse::<u64>().ok()
}

fn pronouns_from_json(profile: &Value) -> String {
   profile
      .get("user_profile")
      .and_then(|user_profile| user_profile.get("pronouns"))
      .and_then(|pronouns| pronouns.text())
      .unwrap_or_default()
      .to_owned()
}

fn schedule_worker_if_needed() {
   let should_schedule = STATE.with_borrow(|state| !state.fetching && !state.queue.is_empty());
   if should_schedule {
      // Do not set `fetching` here. The host can drop this deferred callback
      // when its queue is full and provides no acceptance result. A later
      // render/enqueue can therefore schedule another callback.
      defer(Hook::Fetch.into(), 0);
   }
}

fn enqueue(user_id: u64) {
   let options = Options::load();
   if !options.fetch_profiles {
      return;
   }
   if !options.show_self && STATE.with_borrow(|state| state.account_id == Some(user_id)) {
      return;
   }
   if cached(user_id).is_some() {
      return;
   }

   STATE.with_borrow_mut(|state| {
      if !state.queued.contains(&user_id) && state.queue.len() < MAX_QUEUE {
         state.queued.insert(user_id);
         state.queue.push_back(FetchTask {
            user_id,
            retries: 0,
            generation: state.generation,
         });
      }
   });

   // Also schedule when this user was already queued: the previous defer may
   // have been dropped before a worker ever started.
   schedule_worker_if_needed();
}

fn clear_queue() {
   STATE.with_borrow_mut(|state| {
      state.queue.clear();
      state.queued.clear();
   });
}

fn finish_task(task: FetchTask) {
   STATE.with_borrow_mut(|state| {
      if state.generation == task.generation {
         state.queued.remove(&task.user_id);
         state.queue.retain(|queued| queued.user_id != task.user_id);
      }
   });
}

fn retry_delay(body: &str) -> u64 {
   let seconds = Value::parse(body)
      .and_then(|json| json.get("retry_after"))
      .and_then(|value| {
         value.number().or_else(|| {
            value.text().and_then(|text| text.parse::<f64>().ok())
         })
      })
      .filter(|seconds| seconds.is_finite() && *seconds >= 0.0);

   // Do not cap the server's value. Sleep in short chunks later so the worker
   // can notice setting/account changes without reducing the actual cooldown.
   seconds
      .map(|seconds| (seconds * 1_000.0).ceil() as u64)
      .unwrap_or(30_000)
}

fn apply_server_cooldown(task: FetchTask, delay_ms: u64) {
   let until = now().saturating_add(delay_ms);
   let saved_until = STATE.with_borrow_mut(|state| {
      if state.generation != task.generation {
         return None;
      }
      state.next_request_at = state.next_request_at.max(until);
      Some(state.next_request_at)
   });

   if let Some(saved_until) = saved_until {
      if let Err(error) = storage::set(COOLDOWN_KEY, &saved_until.to_string()) {
         log(Level::Warn, &format!("could not save the profile-request cooldown: {}", error.name()));
      }
   }
}

fn requeue(task: FetchTask) -> bool {
   if task.retries >= MAX_RETRIES {
      return false;
   }
   STATE.with_borrow_mut(|state| {
      if state.generation != task.generation || !state.queued.contains(&task.user_id) {
         return false;
      }
      state.queue.push_front(FetchTask {
         retries: task.retries + 1,
         ..task
      });
      true
   })
}

async fn wait_for_request_slot(generation: u64) -> bool {
   loop {
      if !Options::load().fetch_profiles {
         return false;
      }
      if !STATE.with_borrow(|state| state.generation == generation) {
         return false;
      }

      let wait = STATE.with_borrow(|state| state.next_request_at.saturating_sub(now()));
      if wait == 0 {
         return true;
      }

      // Chunk long waits, but continue until the full server cooldown expires.
      sleep(u32::try_from(wait.min(60_000)).unwrap_or(60_000)).await;
   }
}

async fn fetch_loop() {
   loop {
      if !Options::load().fetch_profiles {
         clear_queue();
         STATE.with_borrow_mut(|state| state.fetching = false);
         return;
      }

      let task = STATE.with_borrow_mut(|state| {
         loop {
            match state.queue.pop_front() {
               Some(task) if task.generation == state.generation => return Some(task),
               Some(task) => {
                  state.queued.remove(&task.user_id);
               },
               None => {
                  // Change this in the same critical section used by enqueue.
                  // An enqueue after this point will see `false` and defer a
                  // fresh worker.
                  state.fetching = false;
                  return None;
               },
            }
         }
      });
      let Some(task) = task else {
         return;
      };

      if cached(task.user_id).is_some() {
         finish_task(task);
         continue;
      }

      if !wait_for_request_slot(task.generation).await {
         continue;
      }
      if !STATE.with_borrow(|state| state.generation == task.generation) {
         continue;
      }

      STATE.with_borrow_mut(|state| {
         if state.generation == task.generation {
            state.next_request_at = state.next_request_at.max(now().saturating_add(REQUEST_GAP_MS));
         }
      });

      let path = format!(
         "/users/{}/profile?with_mutual_guilds=false&with_mutual_friends=false&with_mutual_friends_count=false",
         task.user_id
      );

      let response = get(path).await;
      if STATE.with_borrow(|state| state.generation != task.generation) {
         continue;
      }
      if !Options::load().fetch_profiles {
         clear_queue();
         STATE.with_borrow_mut(|state| state.fetching = false);
         return;
      }

      // Discord may have loaded this profile while our background request was
      // in flight. Prefer the already observed response.
      if cached(task.user_id).is_some() {
         finish_task(task);
         continue;
      }

      match response {
         Ok(response) if response.status == 429 => {
            let delay = retry_delay(&response.body);
            // Store the server cooldown before checking retry exhaustion. It
            // remains in force for later users even when this task is dropped.
            apply_server_cooldown(task, delay);
            if !requeue(task) {
               finish_task(task);
               log(Level::Debug, &format!(
                  "profile request for {} exhausted retries; server cooldown retained",
                  task.user_id
               ));
            }
         },
         Ok(response) if (200..300).contains(&response.status) => {
            match Value::parse(&response.body) {
               Some(profile) => {
                  let pronouns = pronouns_from_json(&profile);
                  store_pronouns(task.user_id, &pronouns);
               },
               None => {
                  // A malformed/decode-failed response is not evidence that
                  // the user has no pronouns. Retry, then leave it uncached.
                  if requeue(task) {
                     sleep(500 * u32::from(task.retries + 1)).await;
                  } else {
                     finish_task(task);
                     log(Level::Debug, &format!(
                        "profile response for {} could not be decoded; not caching it",
                        task.user_id
                     ));
                  }
               },
            }
         },
         Ok(response) if response.status >= 500 => {
            if requeue(task) {
               sleep(500 * u32::from(task.retries + 1)).await;
            } else {
               finish_task(task);
               log(Level::Debug, &format!("profile request for {} returned HTTP {} after retries", task.user_id, response.status));
            }
         },
         Ok(response) => {
            finish_task(task);
            log(Level::Debug, &format!("profile request for {} returned HTTP {}", task.user_id, response.status));
         },
         Err(_) => {
            if requeue(task) {
               sleep(500 * u32::from(task.retries + 1)).await;
            } else {
               finish_task(task);
               log(Level::Debug, &format!("profile request failed for {} after retries", task.user_id));
            }
         },
      }
   }
}

fn render_author(user_id: u64) -> Option<Rendered> {
   let options = Options::load();
   if !options.show_self && STATE.with_borrow(|state| state.account_id == Some(user_id)) {
      return None;
   }

   let Some(entry) = cached(user_id) else {
      if options.fetch_profiles {
         enqueue(user_id);
      }
      return None;
   };
   if entry.text.is_empty() {
      return None;
   }

   let pronouns = match options.format {
      PronounFormat::Written => entry.text,
      PronounFormat::Lowercase => entry.text.to_lowercase(),
   };

   Some(Rendered {
      pieces: vec![Piece {
         text: format!("• {pronouns}"),
         color: Some(PRONOUN_COLOR),
         icons: Vec::new(),
      }],
      tint: None,
   })
}

struct ShowPronouns;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_read],
   description: "Shows people's pronouns next to their names in message headers",
   version: "0.3.1",
   author: "Toxin.Zero",
)]
impl Plugin for ShowPronouns {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild: None,
         author: None,
      };

      // Only READY is needed for account-generation tracking. Profile fetching
      // is initiated by visible author-name decorations, not message events.
      let subscriptions = vec![
         subscribe(Hook::Ready.into(), Event::Ready.name(), all)?,
      ];

      let profile_observer = observe(Hook::Profile.into(), &Route {
         method: Some(Method::Get),
         endpoint: Api::Profile.into(),
      });

      let decorator = decorate(
         Hook::AuthorName.into(),
         Decoration::AuthorName.name(),
         0,
      )
      .map_err(|error| error.name().to_owned())?;

      STATE.with_borrow_mut(|state| {
         state.subscriptions = subscriptions;
         state.observers = vec![profile_observer];
         state.decorator = Some(decorator);
      });

      load_cache();
      load_cooldown();
      set_account(current_user());
      Ok(())
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      if tag != Hook::AuthorName {
         return None;
      }
      render_author(id)
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      if tag != Hook::Ready {
         return;
      }

      let json = payload.json();
      let id = json
         .get("user")
         .and_then(|user| user.get("id"))
         .and_then(|id| id.text())
         .and_then(|id| id.parse::<u64>().ok())
         .or_else(current_user);
      set_account(id);
   }

   // This is the runtime's read-only observer. It does not replace the
   // response and does not make Discord wait for a write-interceptor callback.
   async fn discord_response(
      tag: Hook,
      request: Request,
      status: u16,
      body: &Body,
   ) {
      if tag != Hook::Profile || !(200..300).contains(&status) {
         return;
      }
      let Some(user_id) = profile_id_from_path(&request.path) else {
         return;
      };
      let Some(profile) = body.json() else {
         log(Level::Debug, &format!(
            "observed profile response for {user_id} could not be decoded; not caching it"
         ));
         return;
      };

      let pronouns = pronouns_from_json(&profile);
      store_pronouns(user_id, &pronouns);
   }

   async fn deferred(tag: Hook, _id: u64) {
      if tag != Hook::Fetch {
         return;
      }

      // Claim the worker only after the callback has actually begun. Multiple
      // accepted callbacks are harmless: all but the first return here.
      let start = STATE.with_borrow_mut(|state| {
         if state.fetching || state.queue.is_empty() {
            false
         } else {
            state.fetching = true;
            true
         }
      });
      if start {
         fetch_loop().await;
      }
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if !options.fetch_profiles {
         clear_queue();
      } else {
         // A previous defer may have been dropped while the queue was full.
         // Enabling the feature gives the pending queue another scheduling try.
         schedule_worker_if_needed();
      }
      invalidate(None);
   }
}
      }
      // Redrawing also makes visible headers enqueue missing profiles when
      // automatic loading has just been enabled.
      invalidate(None);
   }
}

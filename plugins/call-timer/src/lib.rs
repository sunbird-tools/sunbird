use std::{
   cell::RefCell,
   collections::HashMap,
};

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      now,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   ui::{
      VoiceStatus,
      add_voice_status,
   },
};
use sunbird_sdk::Event;

/// How far apart Discord's two answers to a join may come, in milliseconds: the
/// voice state and the voice server. Nothing in them ties one to the other but
/// the place, and a call that moves to another server names one too, so a mute
/// long before that must not pass for a join. A new server can take seconds.
const JOIN: u64 = 10_000;

struct Call {
   channel: u64,
   place:   u64,
   since:   u64,
   /// Whether it began at `since`. A call that was already running when the
   /// plugin started has no known start.
   joined:  bool,
}

#[derive(Default)]
struct State {
   hooks:    Vec<Subscription>,
   status:   Option<VoiceStatus>,
   me:       Option<u64>,
   /// Each signed-in account's READY session. A voice state for another
   /// session is another device's call.
   sessions: HashMap<u64, String>,
   /// Each logged-in account's call, `None` while it is known to be in none.
   calls:    HashMap<u64, Option<Call>>,
   /// When Discord last named a voice server for each place, no older than
   /// [`JOIN`] when the last one came.
   servers:  HashMap<u64, u64>,
   /// Generation of the running tick loop, incremented when the shown call changes.
   tick:     u64,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

/// `MM:SS`, or `H:MM:SS` past an hour.
fn format(ms: u64) -> String {
   let seconds = ms / 1000;
   let minutes = seconds / 60;
   if minutes >= 60 {
      format!("{}:{:02}:{:02}", minutes / 60, minutes % 60, seconds % 60)
   } else {
      format!("{minutes:02}:{:02}", seconds % 60)
   }
}

fn active_user(state: &State) -> Option<u64> {
   current_user().or(state.me)
}

fn sync_display(state: &mut State) -> Option<(u64, u64)> {
   state.tick += 1;
   let started = active_user(state)
      .and_then(|me| state.calls.get(&me)?.as_ref())
      .filter(|call| call.joined)
      .map(|call| call.since);
   if let Some(since) = started {
      Some((state.tick, since))
   } else {
      if let Some(status) = &state.status {
         status.update(None);
      }
      None
   }
}

fn id(json: &Value, key: &str) -> Option<u64> {
   json.get(key).and_then(|id| id.unsigned())
}

/// Updates one voice state entry of `payload` and returns `(tick, since)` if the
/// shown timer should start or restart.
fn update_voice(state: &mut State, payload: &Value, entry: &Value) -> Option<(u64, u64)> {
   let user = id(entry, "user_id")?;
   let front = active_user(state);
   if Some(user) != front && !state.sessions.contains_key(&user) {
      return None;
   }
   let channel = id(entry, "channel_id");
   let session = entry.get("session_id").and_then(|id| id.text());
   // You have one voice state, so a call another device took ends this one.
   let known = state.sessions.get(&user);
   let channel = if session.is_some()
      && known.is_some_and(|known| session.as_deref() != Some(known.as_str()))
   {
      None
   } else {
      channel
   };
   let before = state.calls.get(&user);
   if before.is_some_and(|call| channel == call.as_ref().map(|call| call.channel)) {
      return None;
   }
   let since = now();
   let call = channel.map(|channel| {
      let place = id(entry, "guild_id")
         .or_else(|| id(payload, "guild_id"))
         .unwrap_or(channel);
      let joined = before.is_some()
         || state
            .servers
            .get(&place)
            .is_some_and(|named| since.saturating_sub(*named) < JOIN);
      Call { channel, place, since, joined }
   });
   state.calls.insert(user, call);
   if Some(user) != front {
      return None;
   }
   sync_display(state)
}

/// Discord names a voice server when you join a call, not when you mute, so a
/// call first seen just before began then.
fn voice_server(state: &mut State, json: &Value) -> Option<(u64, u64)> {
   let place = id(json, "guild_id").or_else(|| id(json, "channel_id"))?;
   let named = now();
   state
      .servers
      .retain(|_, before| named.saturating_sub(*before) < JOIN);
   state.servers.insert(place, named);
   let mut found = false;
   for call in state.calls.values_mut().flatten() {
      if !call.joined && call.place == place && named.saturating_sub(call.since) < JOIN {
         call.joined = true;
         found = true;
      }
   }
   if found { sync_display(state) } else { None }
}

async fn run_timer(tick: u64, since: u64) {
   while STATE.with_borrow(|state| {
      let live = state.tick == tick;
      if live && let Some(status) = &state.status {
         status.update(Some(&format(now().saturating_sub(since))));
      }
      live
   }) {
      let wait = 1000 - now().saturating_sub(since) % 1000;
      sleep(u32::try_from(wait).unwrap_or(1000)).await;
   }
}

struct CallTimer;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   description: "Shows elapsed time under the voice channel name (Desktop)",
   version: "0.4.1",
   min_sunbird: "2026.12.24.1300",
   author: "pieter0101",
)]
impl Plugin for CallTimer {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let status = add_voice_status()?;
      let mut hooks = vec![
         subscribe(0, Event::Ready.name(), all)?,
         subscribe(0, Event::VoiceStateUpdate.name(), all)?,
      ];
      for event in [Event::VoiceStateUpdateBatch, Event::VoiceServerUpdate] {
         let event = event.name();
         match subscribe(0, event, all) {
            Ok(hook) => hooks.push(hook),
            Err(err) => write(Level::Warn, &format!("{event} is not tracked: {err:?}")),
         }
      }

      STATE.with_borrow_mut(|state| {
         state.hooks = hooks;
         state.status = Some(status);
         state.me = current_user();
      });
      Ok(())
   }

   async fn account_switched(user: u64) {
      let next = STATE.with_borrow_mut(|state| {
         state.me = Some(user);
         sync_display(state)
      });
      if let Some((tick, since)) = next {
         run_timer(tick, since).await;
      }
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let json = payload.json();
      if payload.event() == Event::Ready.name() {
         let me = json
            .get("user")
            .and_then(|user| user.get("id"))
            .and_then(|id| id.unsigned());
         let session = json.get("session_id").and_then(|id| id.text());
         STATE.with_borrow_mut(|state| {
            if let Some(me) = me {
               if state.me.is_none() {
                  state.me = Some(me);
               }
               if let Some(session) = session {
                  state.sessions.insert(me, session);
               }
            }
         });
         return;
      }

      let next = STATE.with_borrow_mut(|state| {
         if payload.event() == Event::VoiceServerUpdate.name() {
            voice_server(state, &json)
         } else if let Some(states) = json.get("voice_states") {
            let mut next = None;
            for entry in states.items() {
               if let Some(found) = update_voice(state, &json, &entry) {
                  next = Some(found);
               }
            }
            next
         } else {
            update_voice(state, &json, &json)
         }
      });
      if let Some((tick, since)) = next {
         run_timer(tick, since).await;
      }
   }
}

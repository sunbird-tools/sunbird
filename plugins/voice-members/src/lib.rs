//! Shows the avatars of the people in a server's voice channels under the
//! counts in its tooltip in the server list.

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
};

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::Decoration;

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Tooltip,
   Guild,
   Voice,
}

/// The most avatars one row draws; the rest become a `+N`.
const MOST: usize = 6;
/// Under the member counts, which member-count draws at priority 0.
const UNDER_COUNT: i32 = 10;
/// Drawn where an avatar cannot be loaded, so a broken link shows a dot.
const FALLBACK: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="7"/></svg>"#;

/// The people in voice, by server: user id to avatar image URL.
#[derive(Default)]
struct State {
   guilds:  HashMap<u64, HashMap<u64, String>>,
   tooltip: Option<Decorator>,
   events:  Vec<Subscription>,
   /// Servers whose row asked for a redraw once the host loaded its avatars.
   nudged:  HashSet<u64>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
}

/// A user's avatar on Discord's CDN, or the default one they get without it.
fn avatar_url(id: u64, hash: Option<&str>) -> String {
   match hash.filter(|hash| !hash.is_empty()) {
      Some(hash) => {
         let ext = if hash.starts_with("a_") { "gif" } else { "png" };
         format!("https://cdn.discordapp.com/avatars/{id}/{hash}.{ext}?size=64")
      },
      None => format!(
         "https://cdn.discordapp.com/embed/avatars/{}.png",
         (id >> 22) % 6
      ),
   }
}

fn id_of(value: Option<Value>) -> Option<u64> {
   value
      .and_then(|value| value.text())
      .and_then(|text| text.parse().ok())
}

/// Adds or removes one `VOICE_STATE_UPDATE`-shaped state in `people`.
fn learn_state(people: &mut HashMap<u64, String>, state: &Value) {
   let Some(user) = id_of(state.get("user_id")) else {
      return;
   };
   if state
      .get("channel_id")
      .and_then(|id| id.text())
      .is_some()
   {
      let hash = state
         .get("member")
         .and_then(|member| member.get("user"))
         .and_then(|user| user.get("avatar"))
         .and_then(|avatar| avatar.text());
      people.insert(user, avatar_url(user, hash.as_deref()));
   } else {
      people.remove(&user);
   }
}

fn learn_guild(json: &Value) {
   let Some(guild) = id_of(json.get("id")) else {
      return;
   };
   let mut people = HashMap::new();
   if let Some(states) = json.get("voice_states") {
      for state in states.items() {
         learn_state(&mut people, &state);
      }
   }
   STATE.with_borrow_mut(|state| {
      if people.is_empty() {
         state.guilds.remove(&guild);
      } else {
         state.guilds.insert(guild, people);
      }
      refresh(state);
   });
}

fn learn_update(json: &Value) {
   let Some(guild) = id_of(json.get("guild_id")) else {
      return;
   };
   STATE.with_borrow_mut(|state| {
      let people = state.guilds.entry(guild).or_default();
      learn_state(people, json);
      if people.is_empty() {
         state.guilds.remove(&guild);
      }
      refresh(state);
   });
}

/// Redraws the tooltip when it is open, so a voice change shows at once.
fn refresh(state: &mut State) {
   if let Some(tooltip) = &state.tooltip {
      tooltip.invalidate(None);
   }
}

fn tooltip_row(guild: u64) -> Option<Rendered> {
   let people = STATE.with_borrow(|state| {
      let mut people = state
         .guilds
         .get(&guild)
         .map(|people| {
            people
               .iter()
               .map(|(&user, url)| (user, url.clone()))
               .collect::<Vec<_>>()
         })
         .unwrap_or_default();
      people.sort_unstable_by_key(|&(user, _)| user);
      people
   });
   if people.is_empty() {
      return None;
   }
   let mut pieces = Vec::with_capacity(people.len().min(MOST) + 1);
   for (_, url) in people.iter().take(MOST) {
      pieces.push(Piece {
         text:  String::new(),
         color: None,
         icons: vec![Glyph {
            art:   GlyphArt::Svg(FALLBACK.to_owned()),
            color: None,
            uri:   Some(url.clone()),
         }],
      });
   }
   if people.len() > MOST {
      pieces.push(Piece {
         text:  format!("+{}", people.len() - MOST),
         color: None,
         icons: Vec::new(),
      });
   }
   Some(Rendered {
      pieces,
      tint: None,
   })
}

struct VoiceMembers;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway, http],
   description: "Shows the avatars of the people in a server's voice channels in its tooltip in the server list",
   version: "1.0.0",
   author: "acasamit",
   tags: Hook,
)]
impl Plugin for VoiceMembers {
   async fn init() -> Result<(), String> {
      let tooltip = decorate(Hook::Tooltip.into(), Decoration::ServerTooltip.name(), UNDER_COUNT)?;
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut events = Vec::new();
      for (tag, event) in [
         (Hook::Guild, "GUILD_CREATE"),
         (Hook::Voice, "VOICE_STATE_UPDATE"),
      ] {
         match subscribe(tag.into(), event, all) {
            Ok(subscription) => events.push(subscription),
            Err(err) => write(
               Level::Warn,
               &format!("voice-members: {event}: {err:?}"),
            ),
         }
      }
      STATE.with_borrow_mut(|state| {
         state.tooltip = Some(tooltip);
         state.events = events;
      });
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::Guild => learn_guild(&json),
         Hook::Voice => learn_update(&json),
         Hook::Tooltip => {},
      }
   }

   fn render(_tag: Hook, id: u64) -> Option<Rendered> {
      let row = tooltip_row(id)?;
      // The host fetches an avatar after the draw that asked for it, so the
      // first row shows the fallback shape; ask for one more draw once the
      // fetch has had time to land.
      let first = STATE.with_borrow_mut(|state| state.nudged.insert(id));
      if first {
         defer(Hook::Tooltip.into(), id);
      }
      Some(row)
   }

   async fn deferred(tag: Hook, id: u64) {
      if !matches!(tag, Hook::Tooltip) {
         return;
      }
      sleep(400).await;
      STATE.with_borrow_mut(|state| refresh(state));
   }
}

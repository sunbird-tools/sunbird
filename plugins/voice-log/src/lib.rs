use std::{
   cell::RefCell,
   collections::{
      HashMap,
      VecDeque,
   },
};

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      local_offset,
      now,
   },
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
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Align,
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      mount,
      open_page,
      toast,
   },
};
use sunbird_sdk::{
   Event,
   Slot,
};

const JOINED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#23a55a" d="M3 11h13l-5-5 1.4-1.4L19.8 12l-7.4 7.4L11 18l5-5H3z"/></svg>"##;
const LEFT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#f23f43" d="M21 11H8l5-5-1.4-1.4L4.2 12l7.4 7.4L13 18l-5-5h13z"/></svg>"##;
const MAX_LINES: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Voice,
   Passive,
   Seed,
   Ready,
   Reconnect,
   Ended,
   Button,
   Page,
}

#[derive(Clone, Copy)]
struct Call {
   channel: u64,
   guild:   Option<u64>,
}

struct Seen {
   user:    u64,
   call:    Option<Call>,
   session: Option<String>,
   name:    Option<String>,
}

struct Change {
   user:    u64,
   channel: u64,
   joined:  bool,
   name:    Option<String>,
}

struct Line {
   id:      u64,
   channel: u64,
   joined:  bool,
   time:    String,
   name:    String,
}

struct Row {
   line: u64,
   node: Node,
   text: Node,
}

struct Page {
   channel:  u64,
   root:     Node,
   rows:     VecDeque<Row>,
   _mounted: Mounted,
}

#[derive(Default)]
struct State {
   hooks:    Vec<Subscription>,
   sessions: HashMap<u64, String>,
   calls:    HashMap<u64, Call>,
   channel:  Option<u64>,
   lines:    VecDeque<Line>,
   next:     u64,
   button:   Option<Mounted>,
   page:     Option<Page>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn id(json: &Value, key: &str) -> Option<u64> {
   json.get(key)?.unsigned()
}

fn member_name(state: &Value) -> Option<String> {
   let member = state.get("member")?;
   let text = |json: &Value, key: &str| json.get(key)?.text();
   text(&member, "nick").or_else(|| {
      let user = member.get("user")?;
      text(&user, "global_name").or_else(|| text(&user, "username"))
   })
}

// voice states can be bare or in a list or nested under guilds
fn read(json: &Value, guild: Option<u64>, seen: &mut Vec<Seen>) {
   match json.kind() {
      Kind::Array => {
         for item in json.items() {
            read(&item, guild, seen);
         }
      },
      Kind::Object => {
         let guild = id(json, "guild_id").or_else(|| id(json, "id")).or(guild);
         if let Some(user) = id(json, "user_id") {
            seen.push(Seen {
               user,
               call: id(json, "channel_id").map(|channel| Call { channel, guild }),
               session: json.get("session_id").and_then(|id| id.text()),
               name: member_name(json),
            });
         }
         for key in ["voice_states", "updated_voice_states", "guilds"] {
            if let Some(inner) = json.get(key) {
               read(&inner, guild, seen);
            }
         }
      },
      _ => {},
   }
}

fn mount_button() -> Result<Mounted, UiError> {
   let node = Node::create(
      Hook::Button.into(),
      &Component::Button(Button {
         label:    "Voice log".to_owned(),
         icon:     Some(Icon::Mana("ClipboardList".to_owned())),
         style:    ButtonStyle::Icon,
         active:   false,
         disabled: false,
      }),
   )?;
   mount(Slot::AccountActions.name(), &node)
}

fn text(value: String, style: TextStyle) -> Component {
   Component::Text(Text {
      value,
      style,
      color: None,
   })
}

impl Line {
   fn text(&self) -> Component {
      let verb = if self.joined { "joined" } else { "left" };
      text(
         format!("{}  {} {verb}", self.time, self.name),
         TextStyle::Body,
      )
   }
}

impl Page {
   fn open(channel: u64, lines: &VecDeque<Line>) -> Result<Self, UiError> {
      let root = Node::create(
         Hook::Page.into(),
         &Component::Column(Stack {
            gap:   Space::Sm,
            align: Align::Stretch,
            wrap:  false,
         }),
      )?;
      let hint = Node::create(
         Hook::Page.into(),
         &text(
            "Joins and leaves while you're in this call, newest first".to_owned(),
            TextStyle::Muted,
         ),
      )?;
      root.insert(&hint, None);
      let mut page = Self {
         channel,
         _mounted: open_page("Voice log", &root)?,
         root,
         rows: VecDeque::new(),
      };
      for line in lines.iter().filter(|line| line.channel == channel) {
         page.add(line)?;
      }
      Ok(page)
   }

   fn add(&mut self, line: &Line) -> Result<(), UiError> {
      let row = Node::create(
         Hook::Page.into(),
         &Component::Row(Stack {
            gap:   Space::Sm,
            align: Align::Center,
            wrap:  false,
         }),
      )?;
      let arrow = if line.joined { JOINED } else { LEFT };
      let arrow = Node::create(
         Hook::Page.into(),
         &Component::Icon(Icon::Svg(arrow.to_owned())),
      )?;
      row.insert(&arrow, None);
      let text = Node::create(Hook::Page.into(), &line.text())?;
      row.insert(&text, None);
      self
         .root
         .insert(&row, self.rows.back().map(|newest| &newest.node));
      self.rows.push_back(Row {
         line: line.id,
         node: row,
         text,
      });
      Ok(())
   }

   fn forget(&mut self, line: u64) {
      if let Some(row) = self.rows.pop_front_if(|row| row.line == line) {
         self.root.remove(&row.node);
      }
   }
}

impl State {
   fn sync(&mut self) {
      self.channel = current_user()
         .and_then(|me| self.calls.get(&me))
         .map(|call| call.channel);
      if self.page.as_ref().map(|page| page.channel) != self.channel {
         self.page = None;
      }
      if self.channel.is_none() {
         self.button = None;
      } else if self.button.is_none() {
         match mount_button() {
            Ok(button) => self.button = Some(button),
            Err(err) => write(Level::Warn, &format!("no voice log button: {err:?}")),
         }
      }
   }

   fn track(&mut self, seen: Seen) -> Option<Change> {
      let Seen {
         user,
         call,
         session,
         name,
      } = seen;
      // another device can take the call over but never end it
      let elsewhere =
         session.is_some_and(|id| self.sessions.get(&user).is_some_and(|known| *known != id));
      if elsewhere && call.is_none() {
         return None;
      }
      let call = call.filter(|_| !elsewhere);
      let before = match call {
         Some(call) => self.calls.insert(user, call),
         None => self.calls.remove(&user),
      }
      .map(|call| call.channel);
      let after = call.map(|call| call.channel);
      if before == after {
         return None;
      }
      if current_user() == Some(user) {
         self.sync();
         return None;
      }
      let channel = self.channel?;
      (before == Some(channel) || after == Some(channel)).then(|| {
         Change {
            user,
            channel,
            joined: after == Some(channel),
            name,
         }
      })
   }

   // gives the line id back when the name still has to be looked up
   fn log(&mut self, change: Change, time: String) -> Option<u64> {
      let unnamed = change.name.is_none();
      let line = Line {
         id: self.next,
         channel: change.channel,
         joined: change.joined,
         time,
         name: change.name.unwrap_or_else(|| "Someone".to_owned()),
      };
      self.next += 1;
      let id = line.id;
      if let Some(page) = self
         .page
         .as_mut()
         .filter(|page| page.channel == line.channel)
         && let Err(err) = page.add(&line)
      {
         write(Level::Warn, &format!("voice log page is behind: {err:?}"));
      }
      self.lines.push_back(line);
      if self.lines.len() > MAX_LINES
         && let Some(oldest) = self.lines.pop_front()
         && let Some(page) = &mut self.page
      {
         page.forget(oldest.id);
      }
      unnamed.then_some(id)
   }

   fn rename(&mut self, id: u64, name: String) {
      let Some(line) = self.lines.iter_mut().find(|line| line.id == id) else {
         return;
      };
      line.name = name;
      if let Some(page) = &self.page
         && let Some(row) = page.rows.iter().find(|row| row.line == id)
         && let Err(err) = row.text.update(&line.text())
      {
         write(
            Level::Warn,
            &format!("voice log name is not shown: {err:?}"),
         );
      }
   }
}

// dm calls and passive updates come without a member so the name is looked up
async fn cached_name(user: u64) -> Option<String> {
   let found = sql(
      "SELECT coalesce(json_extract(CAST(v AS TEXT), '$.global_name'), json_extract(CAST(v AS \
       TEXT), '$.username')) FROM users WHERE k = ? LIMIT 1"
         .to_owned(),
      vec![format!("{user:020}")],
   )
   .await;
   let rows = match found {
      Ok(rows) => rows,
      Err(err) => {
         write(Level::Warn, &format!("reading a name: {err}"));
         return None;
      },
   };
   match rows.rows.first()?.first()? {
      Cell::Text(name) => Some(name.clone()),
      _ => None,
   }
}

fn clock(at: u64) -> String {
   let offset = i64::from(local_offset(at).unwrap_or(0));
   let seconds = ((at / 1000).cast_signed() + offset).rem_euclid(86_400);
   format!(
      "{:02}:{:02}:{:02}",
      seconds / 3600,
      seconds / 60 % 60,
      seconds % 60
   )
}

struct VoiceLog;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   description: "Logs who joins and leaves the call you're in, with a button next to Mute to read it (Desktop)",
   version: "0.1.0",
   author: "offxev",
   // discord only lists who is in a call while it starts
   restart: true,
   tags: Hook,
)]
impl Plugin for VoiceLog {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut hooks = vec![subscribe(
         Hook::Voice.into(),
         Event::VoiceStateUpdate.name(),
         all,
      )?];
      for (hook, event) in [
         (Hook::Voice, Event::VoiceStateUpdateBatch),
         (Hook::Passive, Event::PassiveUpdateV2),
         (Hook::Ready, Event::Ready),
         (Hook::Reconnect, Event::ReadySupplemental),
         (Hook::Seed, Event::GuildCreate),
         (Hook::Seed, Event::CallCreate),
         (Hook::Ended, Event::GuildDelete),
         (Hook::Ended, Event::CallDelete),
      ] {
         match subscribe(hook.into(), event.name(), all) {
            Ok(subscription) => hooks.push(subscription),
            Err(err) => {
               write(
                  Level::Warn,
                  &format!("{} is not tracked: {err:?}", event.name()),
               )
            },
         }
      }
      STATE.with_borrow_mut(|state| state.hooks = hooks);
      Ok(())
   }

   async fn account_switched(_user: u64) {
      STATE.with_borrow_mut(|state| {
         // every account stays connected so the calls are still right
         state.lines.clear();
         state.page = None;
         state.sync();
      });
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      if tag == Hook::Ready {
         if let Some(me) = json.get("user").and_then(|user| id(&user, "id"))
            && let Some(session) = json.get("session_id").and_then(|id| id.text())
         {
            STATE.with_borrow_mut(|state| state.sessions.insert(me, session));
         }
         return;
      }
      let time = clock(now());
      let mut seen = Vec::new();
      read(&json, None, &mut seen);

      let unnamed = STATE.with_borrow_mut(|state| {
         // nothing in an event names its account
         let alone = state.sessions.len() < 2;
         if tag == Hook::Reconnect && alone {
            // it lists every server call so anyone missing has left
            state.calls.retain(|_, call| call.guild.is_none());
         }
         // an outage sends these too but the call goes on
         if tag == Hook::Ended
            && json.get("unavailable").and_then(|flag| flag.boolean()) != Some(true)
         {
            let guild = id(&json, "id").filter(|_| alone);
            let channel = id(&json, "channel_id");
            state.calls.retain(|_, call| {
               (call.guild.is_none() || call.guild != guild) && Some(call.channel) != channel
            });
         }
         if tag == Hook::Passive
            && let Some(guild) = id(&json, "guild_id")
            && let Some(removed) = json.get("removed_voice_states")
         {
            // they may already be in a call on another server
            seen.extend(
               removed
                  .items()
                  .iter()
                  .filter_map(|user| user.unsigned())
                  .filter(|user| {
                     state
                        .calls
                        .get(user)
                        .is_some_and(|call| call.guild == Some(guild))
                  })
                  .map(|user| {
                     Seen {
                        user,
                        call: None,
                        session: None,
                        name: None,
                     }
                  }),
            );
         }
         let changes = seen
            .into_iter()
            .filter_map(|seen| state.track(seen))
            .collect::<Vec<_>>();
         // nobody joins or leaves in these
         if matches!(tag, Hook::Seed | Hook::Reconnect | Hook::Ended) {
            state.sync();
            return Vec::new();
         }
         changes
            .into_iter()
            .filter_map(|change| {
               let user = change.user;
               state.log(change, time.clone()).map(|line| (line, user))
            })
            .collect()
      });

      for (line, user) in unnamed {
         if let Some(name) = cached_name(user).await {
            STATE.with_borrow_mut(|state| state.rename(line, name));
         }
      }
   }

   async fn ui_event(tag: Hook, event: ui_handler::Event, _place: Place) {
      STATE.with_borrow_mut(|state| {
         match (tag, event) {
            (Hook::Button, ui_handler::Event::Press) => {
               let Some(channel) = state.channel else {
                  return;
               };
               match Page::open(channel, &state.lines) {
                  Ok(page) => state.page = Some(page),
                  Err(err) => toast(&format!("Could not open the voice log ({})", err.name())),
               }
            },
            (Hook::Page, ui_handler::Event::Dismissed) => state.page = None,
            _ => {},
         }
      });
   }
}

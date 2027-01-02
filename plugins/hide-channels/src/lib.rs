//! Hides channels by telling this client alone that they were deleted, and
//! shows them by telling it they were updated, since it marks a created one as
//! new. Discord's servers hear of neither.

use std::cell::RefCell;

use exports::sunbird::plugin::rewrite_handler::Verdict;
use sunbird::plugin::{
   discord::{
      get_as,
      signed_in,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   rewrite::{
      ApplyError,
      apply,
      enqueue,
      intercept,
   },
   storage,
   types::Icon,
   ui::{
      Action,
      Choice,
      MenuAction,
      MenuSide,
      MenuTarget,
      add_menu_action,
      choose,
      toast,
   },
};
use sunbird_sdk::{
   Event,
   MenuRow,
};

const HIDDEN_KEY: &str = "hidden";
const CATEGORY: u64 = 4;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Hide,
   Show,
   Listed,
   Changed,
}

/// What the plugin registered. Dropping it takes the hooks and rows down.
struct Held {
   _hooks: Vec<Subscription>,
   _rows:  Vec<Action>,
}

/// A hidden channel.
#[derive(Clone)]
struct Channel {
   id:     u64,
   server: u64,
   label:  String,
   /// As Discord last described it, which is what puts it back.
   json:   String,
   /// How often Discord updated it since it was hidden.
   edits:  u32,
   /// It is on its way back to Discord.
   shown:  bool,
}

impl Channel {
   /// `None` for what a server's channel list has no row of its own for (a DM
   /// or thread), and for a category, whose channels would stay.
   fn read(channel: &Value) -> Option<Self> {
      let kind = channel.get("type")?.unsigned()?;
      if matches!(kind, CATEGORY | 10..=12) {
         return None;
      }
      let name = channel.get("name")?.text()?;
      Some(Self {
         id:     channel.get("id")?.unsigned()?,
         server: channel.get("guild_id")?.unsigned()?,
         label:  match kind {
            2 | 13 => name,
            _ => format!("#{name}"),
         },
         json:   channel.to_text(),
         edits:  0,
         shown:  false,
      })
   }

   /// Without its topic, which may link where this plugin may not. Discord has
   /// it again once it next lists the channel.
   fn bare(&self) -> Option<String> {
      Value::parse(&self.json)
         .filter(|json| json.remove("topic"))
         .map(|json| json.to_text())
   }
}

thread_local! {
   static HIDDEN: RefCell<Vec<Channel>> = const { RefCell::new(Vec::new()) };
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

fn save(hidden: &[Channel]) {
   let channels = hidden
      .iter()
      .map(|channel| channel.json.as_str())
      .collect::<Vec<_>>()
      .join(",");
   if let Err(err) = storage::set(HIDDEN_KEY, &format!("[{channels}]")) {
      write(
         Level::Warn,
         &format!("hide-channels: saving: {}", err.name()),
      );
   }
}

fn warn(event: Event, why: &str) {
   write(
      Level::Warn,
      &format!("hide-channels: {}: {why}", event.name()),
   );
}

/// Feeds this client `event` for `channel`, and answers whether it was queued.
fn tell(event: Event, channel: &Channel) -> bool {
   let fed = enqueue(event.name(), &channel.json).or_else(|err| {
      channel
         .bare()
         .map_or(Err(err), |json| enqueue(event.name(), &json))
   });
   if let Err(err) = &fed {
      warn(event, err.name());
   }
   fed.is_ok()
}

/// Puts `channel` back, and answers whether Discord took it, which it can't
/// for as long as it is offline.
async fn restore(channel: &Channel) -> bool {
   let event = Event::ChannelUpdate;
   let feed = async |json| apply(event.name().to_owned(), vec![json]).await.pop();
   let mut fed = feed(channel.json.clone()).await;
   if matches!(fed, Some(Err(ApplyError::Refused)))
      && let Some(json) = channel.bare()
   {
      fed = feed(json).await;
   }
   if let Some(Err(err)) = &fed {
      warn(event, &format!("{err:?}"));
   }
   matches!(fed, Some(Ok(())))
}

fn hide_all() {
   HIDDEN.with_borrow(|hidden| {
      for channel in hidden.iter().filter(|channel| !channel.shown) {
         tell(Event::ChannelDelete, channel);
      }
   });
}

/// What Discord says of a channel.
enum Answer {
   Now(Value),
   /// No signed-in account can see it.
   Gone,
   Silent,
}

/// Asks as every signed-in account, since one that hid the channel may see it
/// where the one in front may not.
async fn ask(id: u64) -> Answer {
   let users = signed_in();
   let mut gone = !users.is_empty();
   for user in users {
      match get_as(user, format!("/channels/{id}")).await {
         Ok(answer) if answer.status == 200 => {
            if let Some(json) = Value::parse(&answer.body) {
               return Answer::Now(json);
            }
            gone = false;
         },
         Ok(answer) => gone &= matches!(answer.status, 403 | 404),
         Err(err) => {
            write(
               Level::Warn,
               &format!("hide-channels: reading a channel: {}", err.name()),
            );
            gone = false;
         },
      }
   }
   if gone { Answer::Gone } else { Answer::Silent }
}

async fn hide(id: u64) {
   let Answer::Now(json) = ask(id).await else {
      toast("Couldn't hide that channel. Try again in a moment");
      return;
   };
   let Some(channel) = Channel::read(&json) else {
      toast("Only a server's channels can be hidden, not categories, threads or DMs");
      return;
   };
   if !tell(Event::ChannelDelete, &channel) {
      toast(&format!("Couldn't hide {}", channel.label));
      return;
   }
   toast(&format!(
      "Hid {}. Right-click the server to show it again",
      channel.label
   ));
   HIDDEN.with_borrow_mut(|hidden| {
      hidden.retain(|known| known.id != id);
      hidden.push(channel);
      save(hidden);
   });
}

/// `channel` as Discord has it now, or as last known when Discord doesn't say.
/// `None` when no signed-in account can see it.
async fn latest(channel: &Channel) -> Option<Channel> {
   let saved = || {
      HIDDEN.with_borrow(|hidden| {
         hidden
            .iter()
            .find(|known| known.id == channel.id)
            .unwrap_or(channel)
            .clone()
      })
   };
   let edits = saved().edits;
   let answer = ask(channel.id).await;
   let known = saved();
   match answer {
      // An update that came while Discord answered is the newer one. What was
      // posted meanwhile makes the channel unread again.
      Answer::Now(json) if known.edits == edits => Some(Channel::read(&json).unwrap_or(known)),
      Answer::Gone => None,
      Answer::Now(_) | Answer::Silent => Some(known),
   }
}

fn forget(id: u64) {
   HIDDEN.with_borrow_mut(|hidden| {
      hidden.retain(|known| known.id != id);
      save(hidden);
   });
}

fn mark_shown(id: u64, shown: bool) {
   HIDDEN.with_borrow_mut(|hidden| {
      for known in hidden.iter_mut().filter(|known| known.id == id) {
         known.shown = shown;
      }
   });
}

/// Answers whether `channel` is off the list.
async fn show(channel: &Channel) -> bool {
   let label = &channel.label;
   let Some(now) = latest(channel).await else {
      forget(channel.id);
      toast(&format!(
         "{label} was deleted, or you can't see it any more"
      ));
      return true;
   };
   mark_shown(channel.id, true);
   let taken = restore(&now).await;
   if taken {
      forget(channel.id);
   } else {
      mark_shown(channel.id, false);
      toast(&format!("Couldn't show {label}. Try again in a moment"));
   }
   taken
}

/// Lets the user pick which of `server`'s hidden channels to show.
async fn list(server: u64) {
   let mut channels = HIDDEN.with_borrow(Vec::clone);
   channels.retain(|channel| channel.server == server);
   channels.sort_by(|a, b| a.label.cmp(&b.label));
   let mut rows = channels
      .iter()
      .map(|channel| choice(&channel.label, None))
      .collect::<Vec<_>>();
   if channels.len() > 1 {
      rows.push(choice("Show All", None));
   }
   let Some(picked) = choose(Some("Show a Hidden Channel".to_owned()), None, rows).await else {
      return;
   };
   let picked = picked as usize;
   if picked < channels.len() {
      show(&channels[picked]).await;
      return;
   }
   for channel in &channels {
      if !show(channel).await {
         return;
      }
   }
}

fn choice(label: &str, icon: Option<Icon>) -> Choice {
   Choice {
      label: label.to_owned(),
      icon,
      danger: false,
   }
}

fn row(tag: Hook, target: MenuTarget, label: &str, conditional: bool) -> Result<Action, String> {
   let row = add_menu_action(tag.into(), target, &MenuAction {
      row: choice(label, Some(Icon::Mana("EyeSlash".to_owned()))),
      priority: 0,
      conditional,
      children: Vec::new(),
   })?;
   // In a menu without Mute it stays at the end.
   let _ = row.place(MenuSide::After, MenuRow::Mute.name());
   Ok(row)
}

struct HideChannels;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [rewrite, discord_read],
   description: "Hides channels you pick from a server's channel list, on this device only",
   version: "0.1.0",
   // The first release that reads as a given account.
   min_sunbird: "2026.12.25.1603",
   author: "Plyxen",
   platform: "desktop",
)]
impl Plugin for HideChannels {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      // Discord lists every channel again when it connects and when a server
      // comes back.
      let hooks = vec![
         subscribe(Hook::Listed.into(), Event::Ready.name(), all)?,
         subscribe(Hook::Listed.into(), Event::GuildCreate.name(), all)?,
         intercept(Hook::Changed.into(), Event::ChannelUpdate.name(), all)?,
      ];
      let rows = vec![
         row(Hook::Hide, MenuTarget::Channel, "Hide Channel", false)?,
         row(Hook::Show, MenuTarget::Guild, "Hidden Channels", true)?,
      ];
      HELD.set(Some(Held {
         _hooks: hooks,
         _rows:  rows,
      }));
      if let Some(saved) = storage::get(HIDDEN_KEY).as_deref().and_then(Value::parse) {
         HIDDEN.set(saved.items().iter().filter_map(Channel::read).collect());
      }
      hide_all();
      Ok(())
   }

   async fn stopping() {
      // They stay saved, to be hidden again once the plugin is back on.
      let hidden = HIDDEN.with_borrow(Vec::clone);
      // All of them first, since Discord may not answer in the time left.
      for channel in &hidden {
         tell(Event::ChannelUpdate, channel);
      }
      for channel in hidden {
         match latest(&channel).await {
            Some(now) => tell(Event::ChannelUpdate, &now),
            None => tell(Event::ChannelDelete, &channel),
         };
      }
   }

   async fn gateway_event(_tag: Hook, _payload: &Payload) {
      hide_all();
   }

   /// An update to a hidden channel would bring it back, so it only changes
   /// the copy kept, unless the channel is on its way back.
   fn rewrite(_tag: Hook, payload: &Payload) -> Verdict {
      let Some(mut now) = Channel::read(&payload.json()) else {
         return Verdict::Keep;
      };
      HIDDEN.with_borrow_mut(|hidden| {
         let Some(known) = hidden
            .iter_mut()
            .find(|known| known.id == now.id && !known.shown)
         else {
            return Verdict::Keep;
         };
         now.edits = known.edits + 1;
         *known = now;
         save(hidden);
         Verdict::Drop
      })
   }

   fn menu_action_visible(_tag: Hook, _target: MenuTarget, id: u64) -> bool {
      HIDDEN.with_borrow(|hidden| hidden.iter().any(|channel| channel.server == id))
   }

   async fn menu_action(tag: Hook, _child: Option<u32>, _target: MenuTarget, id: u64) {
      match tag {
         Hook::Hide => hide(id).await,
         _ => list(id).await,
      }
   }
}

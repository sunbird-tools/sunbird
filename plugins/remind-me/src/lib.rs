use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   entities::Message,
   host::{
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
   types::Icon,
   ui::{
      Action,
      Choice,
      MessageAction,
      add_message_action,
      notify,
      toast,
   },
};

// "Remind Me" on a message, then a notification at the chosen time. Reminders
// stay on the device, one storage key each, so a restart keeps them.

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DELAYS: [(&str, u64); 5] = [
   ("In 10 minutes", 10 * MINUTE),
   ("In 30 minutes", 30 * MINUTE),
   ("In 1 hour", HOUR),
   ("In 3 hours", 3 * HOUR),
   ("Tomorrow", 24 * HOUR),
];
const PREFIX: &str = "reminder:";
const EXCERPT_CHARS: usize = 120;
/// The longest `sleep` the host allows is an hour; wake at least this often.
const MAX_SLEEP_MS: u64 = 30 * MINUTE;

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   /// Bumped by every new reminder, so the waiting loop wakes up early.
   static GENERATION: Cell<u64> = const { Cell::new(0) };
}

struct Reminder {
   key:     String,
   due:     u64,
   excerpt: String,
}

fn escape(text: &str) -> String {
   let mut out = String::with_capacity(text.len() + 2);
   out.push('"');
   for c in text.chars() {
      match c {
         '"' => out.push_str("\\\""),
         '\\' => out.push_str("\\\\"),
         c if c.is_control() => out.push(' '),
         c => out.push(c),
      }
   }
   out.push('"');
   out
}

fn excerpt(message: &Message) -> String {
   let text = message.content().unwrap_or_default();
   let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
   if text.is_empty() {
      return "(no text)".to_owned();
   }
   if text.chars().count() <= EXCERPT_CHARS {
      return text;
   }
   let mut short: String = text.chars().take(EXCERPT_CHARS - 1).collect();
   short.push('…');
   short
}

fn load() -> Vec<Reminder> {
   storage::keys()
      .into_iter()
      .filter(|key| key.starts_with(PREFIX))
      .filter_map(|key| {
         let value = Value::parse(&storage::get(&key)?)?;
         let due = value.get("due")?.unsigned()?;
         let excerpt = value.get("excerpt").and_then(|v| v.text()).unwrap_or_default();
         Some(Reminder { key, due, excerpt })
      })
      .collect()
}

fn save(message: &Message, due: u64) -> Result<(), String> {
   let id = message.id().ok_or("Unable to identify message")?;
   let key = format!("{PREFIX}{id}:{due}");
   let json = format!(
      "{{\"due\":{due},\"channel\":\"{}\",\"message\":\"{id}\",\"excerpt\":{}}}",
      message.channel().unwrap_or_default(),
      escape(&excerpt(message)),
   );
   storage::set(&key, &json).map_err(|err| format!("{err:?}"))
}

fn fire_due() {
   let time = now();
   for reminder in load().into_iter().filter(|r| r.due <= time) {
      notify("Reminder", Some(&reminder.excerpt), true);
      storage::delete(&reminder.key);
   }
}

async fn run() {
   loop {
      fire_due();
      let generation = GENERATION.get();
      let next = load().iter().map(|r| r.due).min();
      let wait = next.map_or(MAX_SLEEP_MS, |due| due.saturating_sub(now()).clamp(1_000, MAX_SLEEP_MS));
      // Sleep in short steps so a new, sooner reminder is picked up quickly.
      let mut slept = 0;
      while slept < wait && GENERATION.get() == generation {
         let step = (wait - slept).min(MINUTE);
         sleep(step as u32).await;
         slept += step;
      }
   }
}

struct RemindMe;

#[sunbird_sdk::plugin(
   grants: [],
   description: "Adds Remind Me to messages: pick a time and get a notification about the message then",
   version: "1.0.0",
   author: "Ozhx",
)]
impl Plugin for RemindMe {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row:         Choice {
            label:  "Remind Me".to_owned(),
            icon:   Some(Icon::Mana("Clock".to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    DELAYS
            .iter()
            .map(|(label, _)| Choice {
               label:  (*label).to_owned(),
               icon:   None,
               danger: false,
            })
            .collect(),
      })
      .map_err(|err| err.name())?;
      ACTION.set(Some(action));
      defer(0, 0);
      Ok(())
   }

   async fn deferred(_tag: u32, _id: u64) {
      run().await;
   }

   async fn message_action(_tag: u32, child: Option<u32>, message: &Message) {
      let Some((label, delay)) = child.and_then(|row| DELAYS.get(row as usize)) else {
         return;
      };
      match save(message, now() + delay) {
         Ok(()) => {
            GENERATION.set(GENERATION.get() + 1);
            toast(&format!("Reminder set: {}", label.to_lowercase()));
         },
         Err(reason) => {
            write(Level::Warn, &format!("remind-me: {reason}"));
            toast(&format!("Reminder not saved: {reason}"));
         },
      }
   }
}

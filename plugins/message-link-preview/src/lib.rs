//! Inspired by Valenced's Message Link Preview.

use std::cell::{
   Cell,
   RefCell,
};

use sunbird::plugin::{
   discord::get_as,
   entities::Message,
   gateway::{
      Filter,
      GatewayError,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      sleep,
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
      Cell as Column,
      drawn_message,
      sql,
   },
   ui::{
      Action,
      Choice,
      Decorator,
      MessageAction,
      Mounted,
      Piece,
      Rendered,
      add_message_action,
      add_message_click,
      clicked_decoration,
      decorate,
      toast,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

struct Preview {
   link:   Link,
   user:   u64,
   quote:  Option<(u64, String)>,
   _hooks: Vec<Subscription>,
}

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   static CLICK: RefCell<Option<Mounted>> = const { RefCell::new(None) };
   static DECORATOR: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   static PREVIEW: RefCell<Option<Preview>> = const { RefCell::new(None) };
   static GENERATION: Cell<u32> = const { Cell::new(0) };
}

fn invalidate(source: u64) {
   DECORATOR.with_borrow(|decorator| {
      if let Some(decorator) = decorator {
         decorator.invalidate(Some(source));
      }
   });
}

fn close() {
   GENERATION.set(GENERATION.get().wrapping_add(1));
   if let Some(preview) = PREVIEW.take() {
      invalidate(preview.link.source);
   }
}

fn snowflake(text: &str) -> Option<u64> {
   let id = text.parse::<u64>().ok()?;
   (id != 0 && text == id.to_string()).then_some(id)
}

fn ordinary(message: &Value) -> bool {
   // Only HAS_THREAD and SUPPRESS_NOTIFICATIONS may accompany plain text.
   const ALLOWED: u64 = (1 << 5) | (1 << 12);
   let Some(flags) = message.get("flags") else {
      return false;
   };
   flags.kind() == Kind::Number
      && flags.unsigned().is_some_and(|bits| bits & !ALLOWED == 0)
      && message
         .get("attachments")
         .is_none_or(|files| files.kind() == Kind::Array && files.items().is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Link {
   guild:   u64,
   channel: u64,
   source:  u64,
   author:  u64,
   target:  u64,
}

impl Link {
   fn parse(message: &Message) -> Option<Self> {
      let text = message.content()?;
      let path = text.trim().strip_prefix("https://discord.com/channels/")?;
      let (guild, rest) = path.split_once('/')?;
      let (channel, target) = rest.split_once('/')?;
      let guild = if guild == "@me" { 0 } else { snowflake(guild)? };
      let channel = snowflake(channel)?;
      let target = snowflake(target)?;
      let source = message.id()?;
      let author = message.author()?.id()?;
      if source == 0
         || author == 0
         || source == target
         || message.channel()? != channel
         || message.guild().is_some_and(|id| id != guild)
         || !ordinary(&message.json())
      {
         return None;
      }
      Some(Self {
         guild,
         channel,
         source,
         author,
         target,
      })
   }

   // History messages can omit guild_id. Phoenix keys channels by guild (zero
   // for DMs) and keeps ignored non-friends here even when Discord's
   // relationships endpoint doesn't.
   async fn visible(&self, user: u64, author: u64) -> bool {
      let query = "SELECT CAST(m.v AS TEXT), CAST(r.v AS TEXT) FROM meta m JOIN channels c ON c.k \
                   = ? LEFT JOIN relationships r ON r.k IN (?, ?) WHERE m.k = 'me'";
      let args = vec![
         format!("{:020}:{:020}", self.guild, self.channel),
         format!("{:020}", self.author),
         format!("{author:020}"),
      ];
      let Ok(rows) = sql(query.to_owned(), args).await else {
         // The SQLite error can include the account's cache path.
         write(Level::Warn, "Preview cache query failed");
         return false;
      };
      !rows.rows.is_empty()
         && rows.rows.iter().all(|row| {
            let [Column::Text(me), relation] = row.as_slice() else {
               return false;
            };
            if Value::parse(me).and_then(|v| v.get("id")?.unsigned()) != Some(user) {
               return false;
            }
            match relation {
               Column::Null => true,
               Column::Text(raw) => {
                  Value::parse(raw).is_some_and(|rel| {
                     matches!(
                        rel.get("type").and_then(|kind| kind.unsigned()),
                        Some(0 | 1 | 3 | 4)
                     ) && rel
                        .get("user_ignored")
                        .is_none_or(|flag| flag.boolean() == Some(false))
                  })
               },
               _ => false,
            }
         })
   }

   fn watch(self, tag: u32, user: u64) -> Result<Preview, GatewayError> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let here = Filter {
         channel: Some(self.channel),
         ..all
      };
      let hooks = vec![
         subscribe(tag, Event::MessageUpdate.name(), here)?,
         subscribe(tag, Event::MessageDelete.name(), here)?,
         subscribe(tag, Event::MessageDeleteBulk.name(), here)?,
         subscribe(tag, Event::RelationshipAdd.name(), all)?,
         subscribe(tag, Event::RelationshipUpdate.name(), all)?,
         subscribe(tag, Event::ChannelDelete.name(), all)?,
         subscribe(tag, Event::GuildDelete.name(), all)?,
      ];
      Ok(Preview {
         link: self,
         user,
         quote: None,
         _hooks: hooks,
      })
   }

   async fn fetch(&self, tag: u32, user: u64) -> Option<(u64, String)> {
      let current = || GENERATION.get() == tag && current_user() == Some(user);
      if !self.visible(user, self.author).await || !current() {
         return None;
      }
      let path = format!(
         "/channels/{}/messages?around={}&limit=1",
         self.channel, self.target
      );
      let response = get_as(user, path)
         .await
         .inspect_err(|err| write(Level::Warn, &format!("Preview request: {}", err.name())))
         .ok()?;
      if response.status != 200 || !current() {
         return None;
      }
      let messages = Value::parse(&response.body)?.items();
      let [message] = messages.as_slice() else {
         return None;
      };
      if message.get("id")?.text()? != self.target.to_string()
         || message.get("channel_id")?.text()? != self.channel.to_string()
         || message.get("guild_id").is_some_and(|id| {
            if id.kind() == Kind::Null {
               self.guild != 0
            } else {
               id.unsigned() != Some(self.guild)
            }
         })
         || !ordinary(message)
      {
         return None;
      }
      let author = message.get("author")?;
      let id = snowflake(&author.get("id")?.text()?)?;
      let name = author.get("username")?.text()?;
      let text = message.get("content")?.text()?;
      if name.trim().is_empty()
         || name.chars().count() > 32
         || name.contains(char::is_control)
         || text.trim().is_empty()
         || text.encode_utf16().count() > 4000
         || sensitive(&text)
         || !self.visible(user, id).await
      {
         return None;
      }
      let mut label = String::new();
      for ch in name.chars() {
         if ch.is_ascii_punctuation() {
            label.push('\\');
         }
         label.push(ch);
      }
      Some((id, format!(">>> **{label}**\n{text}")))
   }
}

fn sensitive(text: &str) -> bool {
   let lower = text.to_ascii_lowercase();
   ["||", "`", "e2e-key", "e2e-backup.", "private key-----"]
      .into_iter()
      .any(|marker| lower.contains(marker))
      || lower.split("e2e.").skip(1).any(|suffix| {
         suffix
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
      })
}

fn request(link: Link) {
   close();
   let Some(user) = current_user() else {
      return;
   };
   let tag = GENERATION.get();
   match link.watch(tag, user) {
      Ok(preview) => {
         PREVIEW.set(Some(preview));
         invalidate(link.source);
         defer(tag, user);
      },
      Err(err) => {
         write(
            Level::Warn,
            &format!("Preview subscription: {}", err.name()),
         );
         toast("Preview unavailable");
      },
   }
}

fn piece(text: String) -> Piece {
   Piece {
      text,
      color: None,
      icons: Vec::new(),
   }
}

struct MessageLinkPreview;

#[sunbird_sdk::plugin(
   platform: ["mobile", "linux"],
   grants: [gateway, discord_read],
   description: "Preview a linked message inline in the same channel on request",
   version: "1.0.0",
   min_sunbird: "2026.12.30.2220",
   author: "hawkff",
   enabled: false,
)]
impl Plugin for MessageLinkPreview {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row:         Choice {
            label:  "Preview linked message".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: true,
         children:    Vec::new(),
      })?;
      let decorator = decorate(0, Decoration::MessageContentMarkup.name(), 0)?;
      CLICK.set(Some(add_message_click(0)?));
      DECORATOR.set(Some(decorator));
      ACTION.set(Some(action));
      Ok(())
   }

   fn action_visible(_tag: u32, message: &Message) -> bool {
      Link::parse(message).is_some()
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      if let Some(link) = Link::parse(message) {
         request(link);
      }
   }

   fn render(_tag: u32, id: u64) -> Option<Rendered> {
      let drawn = drawn_message(id);
      PREVIEW.with_borrow(|preview| {
         let pieces = if let Some(active) = preview.as_ref().filter(|p| p.link.source == id) {
            if current_user() != Some(active.user)
               || drawn
                  .as_ref()
                  .is_some_and(|m| Link::parse(m) != Some(active.link))
            {
               return None;
            }
            // Empty pieces aren't drawn but keep stale quote clicks distinct
            // from the prompt.
            vec![
               piece(String::new()),
               piece(active.quote.as_ref().map_or_else(
                  || "-# Loading preview…".to_owned(),
                  |(_, text)| text.clone(),
               )),
               piece("__Hide preview__".to_owned()),
            ]
         } else {
            Link::parse(drawn.as_ref()?).filter(|link| link.source == id)?;
            vec![piece("__Preview message__".to_owned())]
         };
         Some(Rendered { pieces, tint: None })
      })
   }

   fn message_clicked(tag: u32, message: &Message) -> bool {
      let Some(hit) = clicked_decoration().filter(|hit| hit.decorator == tag) else {
         return false;
      };
      let Some(id) = message.id() else {
         return false;
      };
      let active = PREVIEW.with_borrow(|p| p.as_ref().is_some_and(|p| p.link.source == id));
      match hit.piece {
         0 if !active => {
            let Some(link) = Link::parse(message) else {
               return false;
            };
            if drawn_message(id).as_ref().and_then(Link::parse) != Some(link) {
               return false;
            }
            request(link);
         },
         2 if active => close(),
         _ => return false,
      }
      true
   }

   async fn gateway_event(tag: u32, payload: &Payload) {
      if GENERATION.get() != tag {
         return;
      }
      let Some((link, target_author)) = PREVIEW.with_borrow(|preview| {
         let p = preview.as_ref()?;
         Some((p.link, p.quote.as_ref().map(|(author, _)| *author)))
      }) else {
         return;
      };
      let invalidate = match payload.event().parse() {
         Ok(Event::MessageUpdate | Event::MessageDelete) => {
            payload
               .id()
               .is_none_or(|id| id == link.source || id == link.target)
         },
         Ok(Event::MessageDeleteBulk) => {
            payload.json().get("ids").is_none_or(|ids| {
               ids.kind() != Kind::Array
                  || ids.items().iter().any(|id| {
                     id.unsigned()
                        .is_none_or(|id| id == link.source || id == link.target)
                  })
            })
         },
         Ok(Event::RelationshipAdd | Event::RelationshipUpdate) => {
            payload.id().is_none_or(|id| {
               id == link.author || target_author.is_none_or(|author| author == id)
            })
         },
         Ok(Event::ChannelDelete) => payload.id() == Some(link.channel),
         Ok(Event::GuildDelete) => payload.id() == Some(link.guild),
         _ => true,
      };
      if invalidate {
         close();
      }
   }

   async fn account_switched(_user: u64) {
      close();
   }

   async fn deferred(tag: u32, user: u64) {
      if GENERATION.get() != tag {
         return;
      }
      let Some(link) = PREVIEW.with_borrow(|preview| preview.as_ref().map(|p| p.link)) else {
         return;
      };
      let quote = link.fetch(tag, user).await;
      if GENERATION.get() != tag {
         return;
      }
      if current_user() != Some(user) {
         close();
         return;
      }
      if quote.is_none() {
         close();
         toast("Preview unavailable");
         return;
      }
      PREVIEW.with_borrow_mut(|preview| {
         if let Some(preview) = preview {
            preview.quote = quote;
         }
      });
      invalidate(link.source);

      // Phones don't signal account switches.
      for _ in 0..60 {
         sleep(1000).await;
         if GENERATION.get() != tag {
            return;
         }
         if current_user() != Some(user) {
            break;
         }
      }
      close();
   }
}

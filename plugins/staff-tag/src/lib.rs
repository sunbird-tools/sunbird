mod cache;
mod marks;

use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
};

use cache::{
   Cache,
   Changed,
   Key,
   Rank,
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
      defer,
   },
   log::{
      Level,
      write,
   },
   settings::{
      FieldKind,
      define_page,
   },
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      MemberLabels,
      Piece,
      Rendered,
      decorate,
      render_member,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

const APP_BLUE: &str = "#5865f2";

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "iconMode",
      title = "Icon mode",
      description = "Replace APP-style tags with icons. Each mode has its own colors.",
      default = false
   )]
   icon_mode: bool,
   #[setting(key = "chat", title = "Show in message headers", default = true)]
   chat:      bool,
   #[setting(key = "members", title = "Show in the member list", default = true)]
   members:   bool,
   #[setting(key = "hideBots", title = "Hide tags on bots", default = true)]
   hide_bots: bool,
   #[setting(key = "hideSelf", title = "Hide my tag", default = false)]
   hide_self: bool,

   #[setting(key = "owner", title = "Show owner tag", default = true)]
   owner:     bool,
   #[setting(key = "admin", title = "Show admin tag", default = true)]
   admin:     bool,
   #[setting(
      key = "staff",
      title = "Show staff tag",
      description = "Can manage the server, channels or roles",
      default = true
   )]
   staff:     bool,
   #[setting(
      key = "mod",
      title = "Show moderator tag",
      description = "Can kick, ban or time out members, or manage messages",
      default = true
   )]
   moderator: bool,
   #[setting(
      key = "vcMod",
      title = "Show voice moderator tag",
      description = "Can mute, deafen or move members",
      default = true
   )]
   vc_mod:    bool,

   #[setting(key = "ownerTagColor", title = "Owner tag background", default = APP_BLUE, color)]
   owner_tag_color:  String,
   #[setting(key = "adminTagColor", title = "Admin tag background", default = APP_BLUE, color)]
   admin_tag_color:  String,
   #[setting(key = "staffTagColor", title = "Staff tag background", default = APP_BLUE, color)]
   staff_tag_color:  String,
   #[setting(key = "modTagColor", title = "Moderator tag background", default = APP_BLUE, color)]
   mod_tag_color:    String,
   #[setting(key = "vcModTagColor", title = "Voice moderator tag background", default = APP_BLUE, color)]
   vc_mod_tag_color: String,

   #[setting(key = "ownerColor", title = "Owner icon color", default = marks::CROWN.color, color)]
   owner_icon_color:  String,
   #[setting(key = "adminColor", title = "Admin icon color", default = marks::STAMP.color, color)]
   admin_icon_color:  String,
   #[setting(key = "staffColor", title = "Staff icon color", default = marks::ID_BADGE.color, color)]
   staff_icon_color:  String,
   #[setting(key = "modColor", title = "Moderator icon color", default = marks::GAVEL.color, color)]
   mod_icon_color:    String,
   #[setting(
      key = "vcModColor",
      title = "Voice moderator icon color",
      default = marks::HEADSET.color,
      color
   )]
   vc_mod_icon_color: String,

   #[setting(key = "ownerText", title = "Owner label", default = "OWNER")]
   owner_text:  String,
   #[setting(key = "adminText", title = "Admin label", default = "ADMIN")]
   admin_text:  String,
   #[setting(key = "staffText", title = "Staff label", default = "STAFF")]
   staff_text:  String,
   #[setting(key = "modText", title = "Moderator label", default = "MOD")]
   mod_text:    String,
   #[setting(key = "vcModText", title = "Voice moderator label", default = "VC MOD")]
   vc_mod_text: String,
}

impl Options {
   fn show_palette(&self) {
      let fields = Self::specs()
         .into_iter()
         .filter(|field| {
            match field.kind {
               FieldKind::Color(_) => field.key.ends_with("TagColor") != self.icon_mode,
               _ => true,
            }
         })
         .collect::<Vec<_>>();
      define_page(&fields);
   }

   fn label(&self, rank: Rank) -> Option<Rendered> {
      let (text, tag_color, icon_color, mark) = match rank {
         Rank::Owner if self.owner => {
            (
               &self.owner_text,
               &self.owner_tag_color,
               &self.owner_icon_color,
               marks::CROWN,
            )
         },
         Rank::Admin if self.admin => {
            (
               &self.admin_text,
               &self.admin_tag_color,
               &self.admin_icon_color,
               marks::STAMP,
            )
         },
         Rank::Staff if self.staff => {
            (
               &self.staff_text,
               &self.staff_tag_color,
               &self.staff_icon_color,
               marks::ID_BADGE,
            )
         },
         Rank::Mod if self.moderator => {
            (
               &self.mod_text,
               &self.mod_tag_color,
               &self.mod_icon_color,
               marks::GAVEL,
            )
         },
         Rank::Voice if self.vc_mod => {
            (
               &self.vc_mod_text,
               &self.vc_mod_tag_color,
               &self.vc_mod_icon_color,
               marks::HEADSET,
            )
         },
         _ => return None,
      };
      let text = text.trim();
      if text.is_empty() && !self.icon_mode {
         return None;
      }
      let hex = |color: &str| {
         let value = color.trim().trim_start_matches('#');
         u32::from_str_radix(value, 16)
            .ok()
            .filter(|_| value.len() == 6)
            .map(|rgb| 0xFF00_0000 | rgb)
      };
      let (color, default) = if self.icon_mode {
         (icon_color, mark.color)
      } else {
         (tag_color, APP_BLUE)
      };
      let tint = hex(color).or_else(|| hex(default))?;
      let icons = if self.icon_mode {
         vec![Glyph {
            art:   GlyphArt::Svg(mark.svg.to_owned()),
            color: Some(tint),
            uri:   None,
         }]
      } else {
         Vec::new()
      };
      // A glyph replaces the entire tag. Keep the text as a fallback on
      // clients where the icon loader couldn't start.
      Some(Rendered {
         pieces: vec![Piece {
            text: text.to_owned(),
            color: Some(0xFFFF_FFFF),
            icons,
         }],
         tint:   Some(tint),
      })
   }
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Chat,
   Members,
   Message,
   Edit,
   Member,
   MemberBatch,
   Remove,
   Role,
   Guild,
   Ready,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
   Message(u64),
   Member(Key),
}

#[derive(Default)]
struct State {
   subscriptions: Vec<Subscription>,
   chat:          Option<Decorator>,
   members:       Option<Decorator>,
   options:       Option<Options>,
   cache:         Cache,
   pending:       HashSet<Target>,
   loading:       bool,
   retries:       HashMap<Target, u8>,
   retrying:      bool,
   drawn:         HashSet<u64>,
   session:       u64,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

impl State {
   fn visible(&self, options: &Options, key: Key, me: Option<u64>) -> Option<Rank> {
      if (options.hide_self && me == Some(key.user))
         || (options.hide_bots && self.cache.is_bot(key.user))
      {
         return None;
      }
      self.cache.rank(key)
   }

   // Send each style just once per rank and guild, including explicit empty
   // answers for ordinary users and members whose permissions were revoked.
   fn publish(&self, keys: impl Iterator<Item = Key>) {
      let Some(options) = self.options.as_ref() else {
         return;
      };
      let me = options.hide_self.then(current_user).flatten();
      let mut groups = HashMap::<(u64, Option<Rank>), Vec<u64>>::new();
      for key in keys {
         if key.guild != 0 && self.cache.known(key) {
            let rank = self.visible(options, key, me);
            groups.entry((key.guild, rank)).or_default().push(key.user);
         }
      }
      if groups.is_empty() {
         return;
      }
      for (decorator, enabled, member_row) in [
         (&self.chat, options.chat, false),
         (&self.members, options.members, true),
      ] {
         let Some(decorator) = decorator else { continue };
         let labels = groups
            .iter()
            .map(|(&(guild, rank), users)| {
               MemberLabels {
                  guild,
                  users: users.clone(),
                  style: rank
                     .filter(|_| enabled)
                     .and_then(|rank| options.label(rank)),
                  skip_crown: member_row && options.icon_mode && rank == Some(Rank::Owner),
               }
            })
            .collect::<Vec<_>>();
         decorator.publish_members(&labels);
      }
   }

   fn trim(&mut self) {
      if self.cache.trim() || self.drawn.len() >= 8192 {
         self.redraw();
      }
   }

   fn redraw(&mut self) {
      self.drawn.clear();
      self.cache.new_bots.clear();
      for decorator in [&self.chat, &self.members].into_iter().flatten() {
         decorator.invalidate(None);
      }
      self.publish(self.cache.keys());
   }

   fn redraw_members(&mut self, mut keys: HashSet<Key>) {
      // Any server can be the one to say that someone is a bot.
      let bots = std::mem::take(&mut self.cache.new_bots);
      if !bots.is_empty() {
         keys.extend(self.cache.keys().filter(|key| bots.contains(&key.user)));
      }
      if keys.is_empty() {
         return;
      }
      self.publish(keys.iter().copied());
      // The host may not know a message's author, so a new label alone can
      // miss it. Only invalidate rows the host could have cached.
      self.drawn.retain(|&id| {
         if !self
            .cache
            .key(Target::Message(id))
            .is_some_and(|key| keys.contains(&key))
         {
            return true;
         }
         if let Some(chat) = &self.chat {
            chat.invalidate(Some(id));
         }
         false
      });
   }

   /// Draws message `id` again if it was drawn and has an answer by now.
   fn redraw_answered(&mut self, id: u64) {
      if self.cache.answers(Target::Message(id))
         && self.drawn.remove(&id)
         && let Some(chat) = &self.chat
      {
         chat.invalidate(Some(id));
      }
   }

   fn reset(&mut self) {
      self.session = self.session.wrapping_add(1);
      self.pending.clear();
      self.loading = false;
      self.retries.clear();
      self.retrying = false;
      self.cache = Cache::default();
      self.redraw();
   }

   fn render(&mut self, tag: Hook, id: u64) -> Option<Rendered> {
      let options = self.options.as_ref()?;
      let (target, owner_crown) = match tag {
         Hook::Chat if options.chat => (Target::Message(id), None),
         Hook::Members if options.members => {
            let member = render_member()?;
            let key = Key {
               guild: member.guild,
               user:  id,
            };
            (Target::Member(key), member.owner_crown)
         },
         _ => return None,
      };
      if let Target::Message(id) = target {
         self.drawn.insert(id);
      }
      if let Some(key) = self.cache.key(target) {
         if key.guild == 0 {
            return None;
         }
         if self.cache.answers(target) {
            let rank =
               self.visible(options, key, options.hide_self.then(current_user).flatten())?;
            if options.icon_mode && owner_crown == Some(true) && matches!(rank, Rank::Owner) {
               return None;
            }
            return options.label(rank);
         }
      }
      self.pending.insert(target);
      if !self.loading {
         self.loading = true;
         defer(tag.into(), self.session);
      }
      None
   }
}

struct StaffTag;

#[sunbird_sdk::plugin(
   settings: Options,
   tags: Hook,
   grants: [gateway],
   platform: "windows-x86_64",
   description: "Shows server owners, administrators and moderators in chat and the member list",
   version: "0.1.0",
   min_sunbird: "2026.12.31.0136",
   author: "NebulaRaven",
)]
impl Plugin for StaffTag {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut subscriptions = Vec::new();
      for (tag, event) in [
         (Hook::Ready, Event::Ready.name()),
         (Hook::Message, Event::MessageCreate.name()),
         (Hook::Edit, Event::MessageUpdate.name()),
         (Hook::Member, Event::GuildMemberUpdate.name()),
         (Hook::Member, "GUILD_MEMBER_ADD"),
         (Hook::Guild, "INITIAL_GUILD"),
         (Hook::Guild, Event::GuildCreate.name()),
         (Hook::MemberBatch, "GUILD_MEMBER_LIST_UPDATE"),
         (Hook::MemberBatch, "GUILD_MEMBERS_CHUNK"),
         (Hook::Remove, "GUILD_MEMBER_REMOVE"),
         (Hook::Role, "GUILD_ROLE_CREATE"),
         (Hook::Role, "GUILD_ROLE_UPDATE"),
         (Hook::Role, "GUILD_ROLE_DELETE"),
         (Hook::Guild, "GUILD_UPDATE"),
      ] {
         subscriptions.push(subscribe(tag.into(), event, all)?);
      }
      // A build can lack the hook of one place, which leaves the other.
      let show = |tag: Hook, place: Decoration| {
         decorate(tag.into(), place.name(), 0).inspect_err(|err| {
            write(
               Level::Warn,
               &format!("{} tags are off: {err:?}", place.name()),
            );
         })
      };
      let (chat, members) = match (
         show(Hook::Chat, Decoration::MessageAuthor),
         show(Hook::Members, Decoration::GuildMemberName),
      ) {
         (Err(err), Err(_)) => return Err(err.into()),
         (chat, members) => (chat.ok(), members.ok()),
      };
      let options = Options::load();
      options.show_palette();
      STATE.with_borrow_mut(|state| {
         state.subscriptions = subscriptions;
         state.chat = chat;
         state.members = members;
         state.options = Some(options);
      });
      cache::prime(STATE.with_borrow(|state| state.session)).await;
      Ok(())
   }

   async fn account_switched(_user: u64) {
      STATE.with_borrow_mut(State::reset);
      cache::prime(STATE.with_borrow(|state| state.session)).await;
   }

   async fn setting_changed(key: OptionsKey, mut options: Options) {
      if key == OptionsKey::IconMode {
         // The host returns saved colors only for fields on the current page.
         options.show_palette();
         options = Options::load();
      }
      STATE.with_borrow_mut(|state| {
         state.options = Some(options);
         state.redraw();
      });
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let session = STATE.with_borrow_mut(|state| {
         if matches!(tag, Hook::Ready) {
            state.reset();
         }
         // A message can be drawn before anything says who wrote it.
         let unsigned = payload.id().filter(|&id| {
            matches!(tag, Hook::Message | Hook::Edit)
               && state.cache.key(Target::Message(id)).is_none()
         });
         let change = state.cache.event(tag, payload);
         state.trim();
         match change {
            Some(Changed::Guild) => state.redraw(),
            Some(Changed::Members(keys)) => state.redraw_members(keys),
            None => state.redraw_members(HashSet::new()),
         }
         if let Some(id) = unsigned {
            state.redraw_answered(id);
         }
         state.session
      });
      match tag {
         Hook::Ready => cache::prime(session).await,
         Hook::Guild | Hook::MemberBatch => {
            if let Some(guild) = payload.guild().or_else(|| payload.id()) {
               cache::prime_guild(session, guild).await;
            }
         },
         _ => {},
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      STATE.with_borrow_mut(|state| state.render(tag, id))
   }

   async fn deferred(_tag: Hook, session: u64) {
      cache::load(session).await;
   }
}

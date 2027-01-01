//! Rows for copying a role's color, viewing its icon and listing its members in
//! the menu on a role, after Vencord's BetterRoleContext by Ven and goodbee.
//!
//! The menu asks for its rows at once while the cache answers later, so what
//! each role has is read ahead, kept current from the gateway, and read again
//! each time a role's menu opens.

use std::{
   cell::{
      Cell as Counter,
      RefCell,
   },
   collections::HashMap,
};

use sunbird::plugin::{
   discord::get,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::defer,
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
   types::Icon,
   ui::{
      Action,
      Align,
      Choice as Row,
      Component,
      Dialog,
      DialogSize,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      Scroll,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      add_role_action,
      copy,
      open_dialog,
      open_image,
      toast,
   },
};

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Format {
   #[choice(value = "png", label = "PNG")]
   Png,
   #[choice(value = "webp", label = "WebP")]
   Webp,
   #[choice(value = "jpg", label = "JPG")]
   Jpg,
}

impl Format {
   const fn extension(self) -> &'static str {
      match self {
         Self::Png => "png",
         Self::Webp => "webp",
         Self::Jpg => "jpg",
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "iconFormat",
      title = "Role icon format",
      description = "The kind of file View Role Icon opens",
      default = Format::Png
   )]
   icon_format: Format,
}

const COLOR: u32 = 0;
const ICON: u32 = 1;
const MEMBERS: u32 = 2;
/// As many as Discord's list of a role's members holds.
const MOST_MEMBERS: usize = 100;

/// Reads of the cache in a row while the gateway keeps changing roles.
const READS: usize = 3;
/// The events that bring a role as it is now, or the id of one that is gone.
const EVENTS: [&str; 3] = [
   "GUILD_ROLE_CREATE",
   "GUILD_ROLE_UPDATE",
   "GUILD_ROLE_DELETE",
];

/// Every server's roles that have a color or an icon, one text per server of
/// `id,color,icon;`.
const ROLES: &str = "SELECT group_concat(json_extract(r.value, '$.id') || ',' || \
                     json_extract(r.value, '$.color') || ',' || coalesce(json_extract(r.value, \
                     '$.icon'), ''), ';') FROM guilds, json_each(guilds.v, '$.roles') AS r WHERE \
                     json_extract(r.value, '$.color') != 0 OR json_extract(r.value, '$.icon') IS \
                     NOT NULL GROUP BY guilds.k";
/// The server and the name of role `?`.
const ROLE: &str = "SELECT CAST(guilds.k AS TEXT), json_extract(r.value, '$.name') FROM guilds, \
                    json_each(guilds.v, '$.roles') AS r WHERE json_extract(r.value, '$.id') = ? \
                    LIMIT 1";

struct Role {
   /// `0xRRGGBB`, 0 for none.
   color: u32,
   icon:  Option<String>,
}

thread_local! {
   static ROLES_READ: RefCell<HashMap<u64, Role>> = RefCell::new(HashMap::new());
   /// How many roles the gateway changed, so a slower read of the cache does not
   /// put back what they were.
   static CHANGES: Counter<u64> = const { Counter::new(0) };
   static HELD: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
   static HOOKS: RefCell<Vec<Subscription>> = const { RefCell::new(Vec::new()) };
   static SHOWN: RefCell<Option<Mounted>> = const { RefCell::new(None) };
}

fn role(text: &str) -> Option<(u64, Role)> {
   let mut parts = text.splitn(3, ',');
   let id = parts.next()?.parse().ok()?;
   let color = parts.next()?.parse().ok()?;
   let icon = parts
      .next()
      .filter(|icon| !icon.is_empty())
      .map(str::to_owned);
   Some((id, Role { color, icon }))
}

async fn read_roles() {
   for _ in 0..READS {
      let changes = CHANGES.get();
      let rows = match sql(ROLES.to_owned(), Vec::new()).await {
         Ok(rows) => rows,
         Err(err) => {
            write(Level::Warn, &format!("could not read the roles: {err}"));
            return;
         },
      };
      let roles = rows
         .rows
         .iter()
         .flatten()
         .filter_map(|cell| {
            match cell {
               Cell::Text(text) => Some(text),
               _ => None,
            }
         })
         .flat_map(|text| text.split(';').filter_map(role))
         .collect();
      if CHANGES.get() == changes {
         ROLES_READ.set(roles);
         return;
      }
   }
}

fn row(label: &str, icon: &str, conditional: bool) -> MenuAction {
   MenuAction {
      row: Row {
         label:  label.to_owned(),
         icon:   Some(Icon::Mana(icon.to_owned())),
         danger: false,
      },
      priority: 0,
      conditional,
      children: Vec::new(),
   }
}

/// Lists `members` in a dialog as mentions, which open a profile on a click.
fn show_members(role: &str, members: &[String]) -> Result<Mounted, UiError> {
   let root = Node::create(
      0,
      &Component::Scroll(Scroll {
         max_height: Some(480),
         columns:    1,
      }),
   )?;
   if members.is_empty() {
      let nobody = Component::Text(Text {
         value: "Nobody has this role".to_owned(),
         style: TextStyle::Body,
         color: None,
      });
      root.insert(&Node::create(0, &nobody)?, None);
   }
   for member in members {
      root.insert(&Node::create_markup(0, &format!("<@{member}>"))?, None);
   }
   let footer = Node::create(
      0,
      &Component::Row(Stack {
         gap:   Space::None,
         align: Align::Start,
         wrap:  false,
      }),
   )?;
   let subtitle = match members.len() {
      1 => "1 member".to_owned(),
      MOST_MEMBERS.. => format!("The first {MOST_MEMBERS} members"),
      count => format!("{count} members"),
   };
   open_dialog(
      &Dialog {
         title:    role.to_owned(),
         subtitle: Some(subtitle),
         size:     DialogSize::Small,
      },
      &root,
      Some(&footer),
   )
}

/// The server and the name of role `id`.
async fn role_named(id: u64) -> Result<(u64, String), String> {
   let rows = sql(ROLE.to_owned(), vec![id.to_string()]).await?;
   let mut cells = rows.rows.into_iter().flatten();
   let (Some(Cell::Text(guild)), Some(Cell::Text(name))) = (cells.next(), cells.next()) else {
      return Err("the role is in no server".to_owned());
   };
   let guild = guild.parse().map_err(|_| "the server has no id")?;
   Ok((guild, name))
}

async fn view_members(id: u64) -> Result<(), String> {
   let (guild, name) = role_named(id).await?;
   let response = get(format!("/guilds/{guild}/roles/{id}/member-ids"))
      .await
      .map_err(|err| err.name().to_owned())?;
   if response.status != 200 {
      return Err(format!("HTTP {}", response.status));
   }
   let mut members = Value::parse(&response.body)
      .filter(|list| list.kind() == Kind::Array)
      .and_then(|list| {
         list
            .items()
            .iter()
            .map(Value::text)
            .collect::<Option<Vec<_>>>()
      })
      .ok_or("the answer is no list of ids")?;
   members.truncate(MOST_MEMBERS);
   let shown = show_members(&name, &members).map_err(|err| err.name().to_owned())?;
   SHOWN.set(Some(shown));
   Ok(())
}

fn view_icon(id: u64, icon: &str) {
   let url = format!(
      "https://cdn.discordapp.com/role-icons/{id}/{icon}.{}?size=1024",
      Options::load().icon_format.extension()
   );
   if let Err(err) = open_image(&url) {
      write(
         Level::Warn,
         &format!("could not open the icon: {}", err.name()),
      );
   }
}

struct BetterRoleContext;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [discord_read, gateway],
   description: "Adds rows to the menu on a role: copy its color, view its icon and list its members",
   version: "1.0.0",
   // The first loader with ui.add_role_action.
   min_sunbird: "2027.01.01.1429",
   author: "komeniki",
   enabled: false,
)]
impl Plugin for BetterRoleContext {
   async fn init() -> Result<(), String> {
      let rows = [
         (COLOR, row("Copy Role Color", "PaintPalette", true)),
         (ICON, row("View Role Icon", "Image", true)),
         (MEMBERS, row("View Role Members", "Group", false)),
      ];
      let mut held = Vec::new();
      for (tag, row) in rows {
         held.push(add_role_action(tag, &row).map_err(|err| err.name())?);
      }
      HELD.set(held);
      let mut hooks = Vec::new();
      for event in EVENTS {
         let all = Filter {
            channel: None,
            guild:   None,
            author:  None,
         };
         match subscribe(0, event, all) {
            Ok(hook) => hooks.push(hook),
            Err(err) => write(Level::Warn, &format!("{event}: {}", err.name())),
         }
      }
      HOOKS.set(hooks);
      read_roles().await;
      Ok(())
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let change = payload.json();
      if let Some(id) = change.get("role_id").and_then(|id| id.unsigned()) {
         ROLES_READ.with_borrow_mut(|roles| roles.remove(&id));
         CHANGES.set(CHANGES.get() + 1);
         return;
      }
      let Some(role) = change.get("role") else {
         return;
      };
      if let Some(id) = role.get("id").and_then(|id| id.unsigned()) {
         let color = role.get("color").and_then(|color| color.unsigned());
         let role = Role {
            color: color.and_then(|color| color.try_into().ok()).unwrap_or(0),
            icon:  role.get("icon").and_then(|icon| icon.text()),
         };
         ROLES_READ.with_borrow_mut(|roles| roles.insert(id, role));
         CHANGES.set(CHANGES.get() + 1);
      }
   }

   fn menu_action_visible(tag: u32, _target: MenuTarget, id: u64) -> bool {
      if tag == COLOR {
         defer(0, id);
      }
      ROLES_READ.with_borrow(|roles| {
         roles.get(&id).is_some_and(|role| {
            match tag {
               COLOR => role.color != 0,
               _ => role.icon.is_some(),
            }
         })
      })
   }

   async fn menu_action(tag: u32, _child: Option<u32>, _target: MenuTarget, id: u64) {
      if tag == MEMBERS {
         if let Err(err) = view_members(id).await {
            write(
               Level::Warn,
               &format!("could not list the role's members: {err}"),
            );
            toast("Couldn't load this role's members");
         }
         return;
      }
      let Some((color, icon)) =
         ROLES_READ.with_borrow(|roles| roles.get(&id).map(|role| (role.color, role.icon.clone())))
      else {
         return;
      };
      if tag == COLOR {
         // It can lose its color while the menu is open.
         if color == 0 {
            return;
         }
         let color = format!("#{color:06X}");
         copy(&color);
         toast(&format!("Copied {color}"));
      } else if let Some(icon) = icon {
         view_icon(id, &icon);
      }
   }

   async fn deferred(_tag: u32, _id: u64) {
      read_roles().await;
   }
}

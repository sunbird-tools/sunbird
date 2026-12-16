//! Port of Vencord's ForceOwnerCrown by D3SOX and Nickyux.
//! https://github.com/Vendicated/Vencord/tree/main/src/plugins/forceOwnerCrown

use std::{
   cell::RefCell,
   collections::HashMap,
};

use sunbird::plugin::{
   host::defer,
   stores::{
      Cell,
      sql,
   },
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      current_place,
      decorate,
   },
};
use sunbird_sdk::Decoration;

/// Members past which Discord counts a server as large.
const LARGE: i64 = 250;
const GOLD: u32 = 0xFFF0_B232;
const CROWN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M5 18h14l1.5-9-4.5 3.5L12 6 8 12.5 3.5 9zM5 20h14v2H5z"/></svg>"#;

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Members,
}

#[derive(Clone, Copy)]
struct Guild {
   owner: u64,
   large: bool,
}

#[derive(Default)]
struct State {
   decorator: Option<Decorator>,
   /// The server of each channel seen on screen. `None` is one the cache has
   /// no row for, or that is not in a server.
   guilds:    HashMap<u64, Option<Guild>>,
   /// The channel the last draw was for, whose server is read again when
   /// another one comes on screen so a transfer of the server shows.
   shown:     Option<u64>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn text(cell: &Cell) -> Option<String> {
   match cell {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      _ => None,
   }
}

/// Reads the owner and size of the server `channel` is in from the client's
/// cache, whose keys are the id zero-padded to 20 digits. The place has no
/// server on Desktop, and the guild rows have no `large`, so a server is large
/// from Discord's threshold of 250 members.
async fn read(channel: u64) -> Option<Guild> {
   let rows = sql(
      "SELECT json_extract(CAST(v AS TEXT), '$.guild_id') FROM channels WHERE k LIKE ? LIMIT 1"
         .to_owned(),
      vec![format!("%:{channel:020}")],
   )
   .await
   .ok()?;
   let guild: u64 = text(rows.rows.first()?.first()?)?.parse().ok()?;
   let rows = sql(
      "SELECT json_extract(CAST(v AS TEXT), '$.properties.owner_id'), json_extract(CAST(v AS \
       TEXT), '$.member_count') FROM guilds WHERE k = ? LIMIT 1"
         .to_owned(),
      vec![format!("{guild:020}")],
   )
   .await
   .ok()?;
   let row = rows.rows.first()?;
   Some(Guild {
      owner: text(row.first()?)?.parse().ok()?,
      large: matches!(row.get(1), Some(Cell::Integer(count)) if *count > LARGE),
   })
}

struct ForceOwnerCrown;

#[sunbird_sdk::plugin(
   tags: Hook,
   platform: "desktop",
   grants: [gateway],
   description: "Shows the crown by a server's owner in the member list, even in large servers (Desktop)",
   version: "1.0.0",
   author: "D3SOX, Nickyux, talhakf",
)]
impl Plugin for ForceOwnerCrown {
   async fn init() -> Result<(), String> {
      let decorator = decorate(Hook::Members.into(), Decoration::MemberName.name(), 0)
         .map_err(|err| format!("no member list: {}", err.name()))?;
      STATE.with_borrow_mut(|state| state.decorator = Some(decorator));
      Ok(())
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      let channel = current_place().channel?;
      let known = STATE.with_borrow_mut(|state| {
         if state.shown.replace(channel) != Some(channel) {
            state.guilds.remove(&channel);
         }
         let known = state.guilds.get(&channel).copied();
         if known.is_none() {
            state.guilds.insert(channel, None);
            defer(tag.into(), channel);
         }
         known
      })??;
      (known.owner == id && known.large).then(|| {
         Rendered {
            pieces: vec![Piece {
               text:  String::new(),
               color: Some(GOLD),
               icons: vec![Glyph {
                  art:   GlyphArt::Svg(CROWN.to_owned()),
                  color: Some(GOLD),
                  uri:   None,
               }],
            }],
            tint:   None,
         }
      })
   }

   async fn deferred(_tag: Hook, channel: u64) {
      let found = read(channel).await;
      STATE.with_borrow_mut(|state| {
         state.guilds.insert(channel, found);
         if let Some(decorator) = &state.decorator {
            decorator.invalidate(None);
         }
      });
   }
}

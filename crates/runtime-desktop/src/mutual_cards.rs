//! Native mutual server row details. The host must supply both snowflakes
//! from a single rendered row. Never infer either from its label or position.
use std::{
   collections::BTreeMap,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::{
   js::granted,
   permissions::Permission,
};
use rquickjs::{
   Array,
   Ctx,
   Function,
   Object,
};

use crate::{
   gpui,
   members::MIN_SNOWFLAKE,
};

const MAX_ROWS: usize = 256;
const FRESH: Duration = Duration::from_secs(30);
static OWNER: Mutex<Option<String>> = Mutex::new(None);
static BOUND: AtomicBool = AtomicBool::new(false);

fn configure(owner: &str, enable: bool) -> bool {
   let mut current = OWNER.lock().unwrap_or_else(PoisonError::into_inner);
   if current.as_deref().is_some_and(|name| name != owner) {
      return false;
   }
   *current = enable.then(|| owner.to_owned());
   cards().clear();
   drop(current);
   redraw();
   true
}

pub fn unload(owner: &str) {
   if OWNER
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_deref()
      == Some(owner)
   {
      configure(owner, false);
   }
}

fn redraw() {
   #[cfg(x86_desktop)]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Profiles]);
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Details {
   joined: String,
   role:   String,
   color:  Option<u32>,
}

type Key = (u64, u64);
type Cards = BTreeMap<Key, (Instant, Option<Details>)>;
static CARDS: Mutex<Cards> = Mutex::new(BTreeMap::new());

fn cards() -> std::sync::MutexGuard<'static, Cards> {
   CARDS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clean(value: String, limit: usize) -> String {
   value
      .chars()
      .filter(|c| {
         !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
      })
      .take(limit)
      .collect()
}

fn permitted(ctx: &Ctx<'_>, owner: &str) -> bool {
   granted(ctx, owner).is_some_and(|p| p.allows(Permission::Gateway))
      && OWNER
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .as_deref()
         == Some(owner)
}

pub fn install_api<'js>(ctx: &Ctx<'js>, ui: &Object<'js>, plugin: &str) -> rquickjs::Result<()> {
   if !cfg!(all(windows, x86_desktop)) || !BOUND.load(Ordering::Acquire) {
      return Ok(());
   }
   let owner = plugin.to_owned();
   ui.set(
      "setMutualServerCardLayout",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, options: Object<'js>| {
         let mutual = options
            .get::<_, Option<bool>>("mutualServers")?
            .unwrap_or(false);
         let Some(permissions) = granted(&ctx, &owner) else {
            return Ok(false);
         };
         if mutual && !permissions.allows(Permission::Gateway) {
            return Ok(false);
         }
         Ok::<_, rquickjs::Error>(configure(&owner, mutual))
      })?,
   )?;
   let owner = plugin.to_owned();
   ui.set(
      "mutualServerCardTargets",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
         let out = Array::new(ctx.clone())?;
         if permitted(&ctx, &owner) {
            let targets = cards()
               .iter()
               .filter_map(|(&key, (seen, _))| (seen.elapsed() < FRESH).then_some(key))
               .collect::<Vec<_>>();
            for (i, (user, guild)) in targets.into_iter().enumerate() {
               let row = Object::new(ctx.clone())?;
               row.set("userId", user.to_string())?;
               row.set("guildId", guild.to_string())?;
               out.set(i, row)?;
            }
         }
         Ok::<_, rquickjs::Error>(out)
      })?,
   )?;
   let owner = plugin.to_owned();
   ui.set(
      "setMutualServerCards",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, input: Array<'js>| {
         if !permitted(&ctx, &owner) || input.len() > MAX_ROWS {
            return Ok(false);
         }
         let mut next = BTreeMap::new();
         for entry in input.iter::<Object<'js>>() {
            let entry = entry?;
            let user = entry.get::<_, String>("userId")?.parse::<u64>();
            let guild = entry.get::<_, String>("guildId")?.parse::<u64>();
            let (Ok(user), Ok(guild)) = (user, guild) else {
               return Ok(false);
            };
            next.insert((user, guild), Details {
               joined: clean(entry.get("joined")?, 28),
               role:   clean(entry.get("role")?, 32),
               color:  entry
                  .get::<_, Option<u32>>("color")?
                  .filter(|c| (1..=0xFFFFFF).contains(c)),
            });
         }
         if !permitted(&ctx, &owner) {
            return Ok(false);
         }
         let mut changed = false;
         {
            let mut rows = cards();
            for (key, (_, value)) in rows.iter_mut() {
               let details = next.remove(key);
               if *value != details {
                  *value = details;
                  changed = true;
               }
            }
         }
         if changed {
            redraw();
         }
         Ok::<_, rquickjs::Error>(true)
      })?,
   )
}

fn read_row(key: Key, now: Instant) -> Option<Details> {
   if key.0 < MIN_SNOWFLAKE || key.1 < MIN_SNOWFLAKE {
      return None;
   }

   let mut entries = cards();
   if entries.len() >= MAX_ROWS {
      entries.retain(|_, (seen, _)| now.saturating_duration_since(*seen) < FRESH);
      if entries.len() >= MAX_ROWS && !entries.contains_key(&key) {
         return None;
      }
   }

   let (seen, value) = entries.entry(key).or_insert((now, None));
   if now.saturating_duration_since(*seen) >= FRESH {
      *value = None;
   }
   *seen = now;
   value.clone()
}

fn detail(key: Key) -> Option<gpui::RawAnyElement> {
   let text = read_row(key, Instant::now())?;
   let muted =
      crate::mana_theme::color_to_hsla(crate::mana_theme::sunbird_palette().text_muted, None);
   let mut column = gpui::v_stack(2.0)?;
   gpui::style_div(&mut column, |s| {
      s.length(s.at.margin[3], gpui::zoomed(8.0));
      s.length(s.at.max_size[0], gpui::fraction(0.48));
   });
   if !text.joined.is_empty() {
      column = gpui::push_div(column, gpui::text_line(&text.joined, muted, 12.0, None)?);
   }
   if !text.role.is_empty() {
      let mut line = gpui::h_row(4.0, false)?;
      if let Some(rgb) = text.color {
         line = gpui::push_div(
            line,
            gpui::text_line("●", gpui::argb_to_hsla(0xFF00_0000 | rgb), 11.0, None)?,
         );
      }
      column = gpui::push_div(
         column,
         gpui::push_div(line, gpui::text_line(&text.role, muted, 12.0, Some(500.0))?),
      );
   }
   gpui::div_any(column)
}

/// Entry point for the typed row renderer. Keep the JS surface absent
/// until that renderer can be bound for this client. The layout ID stack
/// on Windows 2.0.101989 does not contain the two snowflakes.
///
/// # Safety
/// The caller owns a live mutual-server Div before its children are laid
/// out. Both IDs must come from this row's view model.
#[allow(dead_code)]
pub unsafe fn decorate(div: *mut u8, user: u64, guild: u64) {
   if div.is_null()
      || !BOUND.load(Ordering::Acquire)
      || OWNER
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .is_none()
   {
      return;
   }
   if let Some(row) = detail((user, guild)) {
      // SAFETY: the caller owns the row before child layout.
      unsafe { crate::views::fill(div, Vec::new(), vec![row], false) };
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn keyed_by_both_snowflakes_and_expires() {
      let now = Instant::now();
      let key = (MIN_SNOWFLAKE + 1, MIN_SNOWFLAKE + 2);
      assert_eq!(read_row((1, 2), now), None);
      assert!(cards().is_empty());
      assert_eq!(read_row(key, now), None);
      let value = Details {
         joined: "Joined yesterday".into(),
         role:   "Helper".into(),
         color:  Some(42),
      };
      cards().get_mut(&key).unwrap().1 = Some(value.clone());
      assert_eq!(read_row((key.0 + 1, key.1), now), None);
      assert_eq!(read_row((key.0, key.1 + 1), now), None);
      assert_eq!(read_row(key, now), Some(value));
      assert_eq!(read_row(key, now + FRESH), None);
      cards().clear();
   }

   #[test]
   fn limit_role_text() {
      assert_eq!(clean("A\nB\u{202e}C🎉".to_owned(), 3), "ABC");
   }
}

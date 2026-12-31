//! Read-only labels above or below an existing Windows channel element.
//! No channel model, permission, or navigation changes.

use std::{
   cell::Cell,
   collections::BTreeMap,
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use rquickjs::{
   Array,
   Ctx,
   Exception,
   Function,
   Object,
};

use crate::gpui::{
   self,
   RawAnyElement,
};

const LIMIT: usize = 512;
type Labels = Vec<&'static str>;

#[derive(Default, PartialEq)]
struct Rows {
   before: Labels,
   after:  Labels,
}

type Plan = BTreeMap<u64, Rows>;
type Plans = BTreeMap<String, Plan>;
static PLANS: Mutex<Plans> = Mutex::new(BTreeMap::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

fn replace(owner: &str, plan: Plan) {
   let mut plans = PLANS.lock().unwrap_or_else(PoisonError::into_inner);
   if plan.is_empty() {
      if plans.remove(owner).is_none() {
         return;
      }
   } else if plans.get(owner) == Some(&plan) {
      return;
   } else {
      plans.insert(owner.to_owned(), plan);
   }
   ACTIVE.store(!plans.is_empty(), Ordering::Release);
   drop(plans);
   crate::channels::redraw_soon();
}

pub fn unload(owner: &str) {
   replace(owner, Plan::new());
}

fn labels<'js>(
   ctx: &Ctx<'js>,
   entry: &Object<'js>,
   key: &str,
   left: &mut usize,
) -> rquickjs::Result<Labels> {
   let Some(rows) = entry.get::<_, Option<Array<'js>>>(key)? else {
      return Ok(Vec::new());
   };
   *left = left
      .checked_sub(rows.len())
      .ok_or_else(|| Exception::throw_range(ctx, "too many sidebar rows"))?;
   rows
      .iter::<Object<'js>>()
      .map(|row| {
         Ok(match row?.get::<_, String>("kind")?.as_str() {
            "text" => "🔒  Text channel",
            "voice" => "🔒  Voice channel",
            "stage" => "🔒  Stage channel",
            "announcement" => "🔒  Announcements",
            "forum" => "🔒  Forum",
            "media" => "🔒  Media",
            _ => return Err(Exception::throw_type(ctx, "unknown sidebar row kind")),
         })
      })
      .collect()
}

fn parse<'js>(ctx: &Ctx<'js>, input: &Array<'js>) -> rquickjs::Result<Plan> {
   if input.len() > LIMIT {
      return Err(Exception::throw_range(ctx, "too many sidebar anchors"));
   }
   let mut left = LIMIT;
   let mut plan = Plan::new();
   for entry in input.iter::<Object<'js>>() {
      let entry = entry?;
      let id = entry
         .get::<_, String>("channelId")?
         .parse::<u64>()
         .ok()
         .filter(|&id| id >= crate::members::MIN_SNOWFLAKE)
         .ok_or_else(|| Exception::throw_type(ctx, "invalid sidebar anchor"))?;
      let before = labels(ctx, &entry, "before", &mut left)?;
      let after = labels(ctx, &entry, "after", &mut left)?;
      if plan.insert(id, Rows { before, after }).is_some() {
         return Err(Exception::throw_type(ctx, "duplicate sidebar anchor"));
      }
   }
   plan.retain(|_, rows| !rows.before.is_empty() || !rows.after.is_empty());
   Ok(plan)
}

pub fn install_api<'js>(ctx: &Ctx<'js>, ui: &Object<'js>, owner: &str) -> rquickjs::Result<()> {
   if ORIGINAL.get().is_none() {
      return Ok(());
   }
   let owner = owner.to_owned();
   ui.set(
      "setChannelSidebarRows",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, input: Array<'js>| {
         let plan = parse(&ctx, &input)?;
         if phoenix_runtime::js::granted(&ctx, &owner).is_none() {
            return Ok(false);
         }
         replace(&owner, plan);
         Ok::<bool, rquickjs::Error>(true)
      })?,
   )
}

fn collect(plans: &Plans, id: u64) -> Rows {
   let mut rows = Rows::default();
   for group in plans.values().filter_map(|plan| plan.get(&id)) {
      let room = LIMIT - rows.before.len() - rows.after.len();
      rows.before.extend(group.before.iter().take(room));
      rows.after.extend(
         group
            .after
            .iter()
            .take(room.saturating_sub(group.before.len())),
      );
   }
   rows
}

thread_local! {
   static CHANNEL: Cell<u64> = const { Cell::new(0) };
}

pub fn record(id: u64) {
   CHANNEL.set(id);
}

type Render = unsafe extern "C" fn(
   *mut RawAnyElement,
   *mut c_void,
   *mut c_void,
   *mut c_void,
) -> *mut RawAnyElement;
static ORIGINAL: OnceLock<Render> = OnceLock::new();

/// Called during startup only after the channel label and return layout checks.
pub fn install(image: &Image<'static>, target: usize) {
   // SAFETY: sidebar_anchor verifies the Win64 renderer and its result slot.
   if let Some(orig) = unsafe {
      crate::hook_sret::<Render>(
         image,
         target,
         render as *const () as usize,
         "channel sidebar rows",
      )
   } {
      let _ = ORIGINAL.set(orig);
   }
}

unsafe extern "C" fn render(
   out: *mut RawAnyElement,
   model: *mut c_void,
   window: *mut c_void,
   app: *mut c_void,
) -> *mut RawAnyElement {
   let previous = CHANNEL.replace(0);
   // SAFETY: forward all four arguments unchanged to this renderer's
   // trampoline.
   let element = unsafe { ORIGINAL.wait()(out, model, window, app) };
   let id = CHANNEL.replace(previous);
   if id != 0 && element == out && !out.is_null() && out.is_aligned() {
      let rows = collect(&PLANS.lock().unwrap_or_else(PoisonError::into_inner), id);
      if !rows.before.is_empty() || !rows.after.is_empty() {
         // SAFETY: this is the renderer's live, exclusively owned result slot.
         unsafe { gpui::wrap_channel_rows(out, &rows.before, &rows.after) };
      }
   }
   element
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn validate_sidebar_rows() {
      let rt = rquickjs::Runtime::new().unwrap();
      let context = rquickjs::Context::full(&rt).unwrap();
      context.with(|ctx| {
         let read = |src: &str| {
            let value = ctx.eval::<Array<'_>, _>(src).unwrap();
            let result = parse(&ctx, &value);
            if result.is_err() {
               let _ = ctx.catch();
            }
            result
         };
         assert!(read("[]").unwrap().is_empty());
         assert!(read("[{channelId:'42'}]").is_err());
         assert!(read("Array(2).fill({channelId:'234567890123456789'})").is_err());
         assert!(read("[{channelId:'234567890123456789',after:[{kind:'other'}]}]").is_err());
         assert!(read("[{channelId:'234567890123456789',before:Array(513)}]").is_err());
         let plan = read(
            "[{channelId:'234567890123456789',before:[{kind:'text'}],after:[{kind:'voice'}]}]",
         )
         .unwrap();
         let mut owners = Plans::from([("one".to_owned(), plan)]);
         let id = 234_567_890_123_456_789;
         let rows = collect(&owners, id);
         assert_eq!(rows.before, ["🔒  Text channel"]);
         assert_eq!(rows.after, ["🔒  Voice channel"]);
         assert_eq!(collect(&owners, id + 1).after, [] as [&str; 0]);
         owners.clear();
         assert_eq!(collect(&owners, id).before, [] as [&str; 0]);
      });
   }
}

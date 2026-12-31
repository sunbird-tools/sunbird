//! Enable the existing optional owner child on guild member rows only.
//! Discord supplies the translated label, icon, theme, spacing and tooltip.

use std::{
   collections::HashMap,
   ffi::c_void,
   sync::{
      OnceLock,
      RwLock,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::UiRefusal;
use phoenix_sigs::locate::rows::owner::{
   OwnerRow,
   owner_rows,
};

use super::{
   MIN_SNOWFLAKE,
   Place,
};

struct Owners {
   mount: u64,
   users: HashMap<u64, u64>,
}

static OWNERS: RwLock<Option<Owners>> = RwLock::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static SELECTED_GUILD: AtomicU64 = AtomicU64::new(0);

pub fn select(guild: Option<u64>) {
   let guild = guild.unwrap_or_default();
   if SELECTED_GUILD.swap(guild, Ordering::Relaxed) != guild
      && OWNERS.read().is_ok_and(|owners| owners.is_some())
   {
      Place::Members.redraw();
   }
}

pub fn set(mount: u64, owners: Vec<(u64, u64)>) -> Result<(), UiRefusal> {
   if !READY.load(Ordering::Acquire) {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   let users = owners
      .into_iter()
      .filter(|&(g, u)| g >= MIN_SNOWFLAKE && u >= MIN_SNOWFLAKE)
      .collect();
   *OWNERS.write().map_err(|_| UiRefusal::Failed)? = Some(Owners { mount, users });
   Place::Members.redraw();
   Ok(())
}

pub fn remove(mount: u64) {
   if let Ok(mut owners) = OWNERS.write()
      && owners.as_ref().is_some_and(|o| o.mount == mount)
   {
      *owners = None;
      drop(owners);
      Place::Members.redraw();
   }
}

// Some rows pass a tagged guild and others a nonzero id. Never use a rail
// fallback for the group-owner variant (zero).
const fn server(kind: u64, selected: u64) -> Option<u64> {
   match kind {
      1 if selected >= MIN_SNOWFLAKE => Some(selected),
      id if id >= MIN_SNOWFLAKE => Some(id),
      _ => None,
   }
}

type Child = unsafe extern "C" fn(*mut c_void, *mut u8) -> *mut c_void;
type Label = unsafe extern "C" fn(*mut u8, u64, u64) -> *mut u8;
struct Site {
   row:   OwnerRow,
   child: Child,
   label: Label,
}

static SITES: [OnceLock<Site>; 4] = [const { OnceLock::new() }; 4];

pub(super) fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("rows::owner_rows", || owner_rows(ix));
   let Ok(found) = located else {
      log::warn!("member owners: native owner rows not found");
      return;
   };
   let detours = [
      owner_child::<0> as *const () as usize,
      owner_child::<1> as *const () as usize,
      owner_child::<2> as *const () as usize,
      owner_child::<3> as *const () as usize,
   ];
   if found.rows.is_empty()
      || found.rows.len() > detours.len()
      || found.rows.iter().any(|row| super::callee_at(image, row.site) != Some(row.child))
   {
      return;
   }
   let frame = found.frame.island(phoenix_hook::x86::Abi::of(image).arg(2));
   for ((row, site), detour) in found.rows.into_iter().zip(&SITES).zip(detours) {
      // SAFETY: owner_rows verifies the formatter returning the optional
      // label and the member child that consumes it along with its context.
      let (child, label) = unsafe {
         (
            std::mem::transmute::<usize, Child>(row.child),
            std::mem::transmute::<usize, Label>(found.label),
         )
      };
      if site.set(Site { row, child, label }).is_err() {
         return;
      }
      // SAFETY: during desktop preparation the original two arguments stay
      // intact. The unused third register carries the live member frame.
      if let Err(err) = unsafe { image.hook_call(row.site, &frame, detour) } {
         log::warn!("member owners: {err}");
         return;
      }
   }
   READY.store(true, Ordering::Release);
}

unsafe extern "C" fn owner_child<const N: usize>(
   row: *mut c_void,
   parts: *mut u8,
   frame: *const u8,
) -> *mut c_void {
   let Some(site) = SITES[N].get() else {
      return row;
   };
   if !parts.is_null()
      && !frame.is_null()
      // SAFETY: the row owns the child arguments and the island supplies
      // its live frame. Neither pointer survives this call.
      && let Some((kind, guild)) = unsafe { missing_owner(site, parts, frame) }
   {
      // SAFETY: the first 24 bytes are the empty optional label, followed
      // by the unchanged context. The native child consumes it below.
      unsafe { (site.label)(parts, kind, guild) };
   }
   // SAFETY: the original child consumes its arguments exactly once.
   unsafe { (site.child)(row, parts) }
}

unsafe fn missing_owner(site: &Site, parts: *const u8, frame: *const u8) -> Option<(u64, u64)> {
   let guard = OWNERS.read().ok()?;
   let owners = guard.as_ref()?;
   // SAFETY: the verified child tests this byte for an absent label first.
   if unsafe { parts.read() } != u8::MAX {
      return None;
   }
   // SAFETY: these are the two live word slots the member renderer used
   // to format the owner tooltip and the member-row id, respectively.
   let (kind, user) = unsafe {
      (
         frame.add(site.row.guild).cast::<u64>().read_unaligned(),
         frame.add(site.row.user).cast::<u64>().read_unaligned(),
      )
   };
   let guild = server(kind, SELECTED_GUILD.load(Ordering::Relaxed))?;
   let matches = owners.users.get(&guild) == Some(&user);
   drop(guard);
   matches.then_some((kind, guild))
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::AtomicUsize;

   use super::*;

   static LABELS: AtomicUsize = AtomicUsize::new(0);
   static CHILDREN: AtomicUsize = AtomicUsize::new(0);

   unsafe extern "C" fn label(parts: *mut u8, _: u64, _: u64) -> *mut u8 {
      LABELS.fetch_add(1, Ordering::Relaxed);
      // SAFETY: the test passes a writable label followed by its context.
      unsafe { parts.write(12) };
      parts
   }

   unsafe extern "C" fn child(row: *mut c_void, _: *mut u8) -> *mut c_void {
      CHILDREN.fetch_add(1, Ordering::Relaxed);
      row
   }

   #[test]
   fn respects_existing_crowns_and_always_calls_the_native_child_once() {
      let guild = MIN_SNOWFLAKE + 11;
      let user = MIN_SNOWFLAKE + 22;
      let row = OwnerRow {
         site:  0,
         child: 0,
         user:  8,
         guild: 0,
      };
      assert!(SITES[0].set(Site { row, child, label }).is_ok());
      *OWNERS.write().unwrap() = Some(Owners {
         mount: 1,
         users: HashMap::from([(guild, user)]),
      });
      let draw = |server: u64, member: u64, existing: u8| {
         let frame = [server, member];
         let mut input = [0u64; 4];
         input[0] = u64::from(existing);
         input[3] = 789;
         // SAFETY: the two frame slots and child argument are local, aligned
         // and live throughout the call to our stand-in label and child.
         unsafe {
            owner_child::<0>(
               std::ptr::null_mut(),
               input.as_mut_ptr().cast(),
               frame.as_ptr().cast(),
            );
         }
         assert_eq!(input[3], 789);
         input[0]
      };
      // Dropping the previous mount must leave the replacement active.
      remove(0);
      assert_eq!(draw(guild, user, 9), 9);
      assert_eq!(draw(guild, user + 1, 255), 255);
      assert_eq!(draw(guild + 1, user, 255), 255);
      assert_eq!(draw(0, user, 255), 255);
      assert_eq!(draw(guild, user, 255), 12);
      *OWNERS.write().unwrap() = None;
      assert_eq!(draw(guild, user, 255), 255);
      assert_eq!(LABELS.load(Ordering::Relaxed), 1);
      assert_eq!(CHILDREN.load(Ordering::Relaxed), 6);
   }

   #[test]
   fn group_rows_never_use_a_previously_selected_server() {
      let selected = MIN_SNOWFLAKE + 11;
      assert_eq!(server(0, selected), None);
      assert_eq!(server(1, 0), None);
      assert_eq!(server(1, selected), Some(selected));
      assert_eq!(server(selected + 1, selected), Some(selected + 1));
   }
}

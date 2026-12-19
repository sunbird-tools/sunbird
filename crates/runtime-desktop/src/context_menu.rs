//! Native GPUI context menus (`phoenix.ui.addMessageAction` and
//! `add-menu-action`) for Desktop Phoenix.
//!
//! Hooks Discord's `MessageContextMenu` item builder (called by both the
//! right-click context menu and the `...` message action popover), reads
//! `message_id` and `channel_id` from the input before Discord consumes it,
//! and appends a native `MenuItem::Separator` plus each visible plugin
//! `MenuItem::Action` with a native `Rc<dyn Fn>` click callback.
//!
//! The menus on a person, a channel and a server reuse those item
//! constructors: only their builders differ, and each takes its target's id
//! by value, so there is no input struct to read. Since 101056 the server
//! menu is built from items of another type, whose rows get their click
//! handlers by string id ([`ItemMenu`]).

use std::{
   collections::{
      HashMap,
      VecDeque,
   },
   ffi::c_void,
   ptr,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   ChoiceSpec,
   IconSpec,
   MenuTarget,
   WasmAction,
   WasmTab,
};
use phoenix_sigs::{
   layout,
   locate::menu::{
      ItemMenu,
      MenuLayout,
      SubmenuLayout,
      icon_names,
   },
};

use crate::{
   double_click,
   gpui::{
      self,
      RcFnVtbl,
      Scratch,
      SharedString,
      VecPusher,
   },
};

/// `Vec<MenuItem>` in Discord's Rust ABI (`[cap, ptr, len]`).
#[repr(C)]
pub struct RawMenuVec {
   cap: usize,
   ptr: *mut c_void,
   len: usize,
}

type RawMenuItem = Scratch<{ layout::SCRATCH_CAP }>;

type BuildMenuFn = unsafe extern "C" fn(
   sret: *mut RawMenuVec,
   input: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec;

/// The menu builders that take one id: `fn(sret, id, ..) -> Vec<MenuItem>`'s
/// own conversion. Eight arguments covers every one of them (the person menu
/// reads seven), and a detour that forwards fewer than its target reads hands
/// Discord stack garbage. On arm64 the sret thunks forward `x0` to `x6`, and
/// the person menu reads `x0` to `x5` on 100825.
type BuildTargetFn = unsafe extern "C" fn(
   sret: *mut c_void,
   id: u64,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void;

/// The step those builders end on, which reads the items they built.
type MenuRowsFn = unsafe extern "C" fn(
   sret: *mut c_void,
   items: *mut RawMenuVec,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void;

/// [`ItemMenu`]'s string type, `smol_str`'s 24 bytes.
type Text = [u64; 3];
type ItemNewFn =
   unsafe extern "C" fn(*mut RawMenuItem, *const u8, usize, *const Text) -> *mut RawMenuItem;
type TextFn = unsafe extern "C" fn(*mut Text, *const u8, usize) -> *mut Text;
/// `fn(out, handler, id) -> out`, with room for every argument it reads.
type ItemSelectFn = unsafe extern "C" fn(
   out: *mut [usize; 3],
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut [usize; 3];

type PropsNewFn = unsafe extern "C" fn(*mut u8, *const SharedString, u8, u8) -> *mut u8;
type WithIdFn =
   unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, *const u8, usize) -> *mut RawMenuItem;
type WithIconFn = unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, u16) -> *mut RawMenuItem;
type WithColorFn = unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, u8) -> *mut RawMenuItem;

struct MenuSymbols {
   /// x86's [`BuildMenuFn`]; arm64 keeps its own in `arm64::ORIG`.
   orig_build:        Option<BuildMenuFn>,
   msg_ptr_offset:    usize,
   msg_id_offset:     usize,
   channel_id_offset: usize,
   props_new:         PropsNewFn,
   with_id:           WithIdFn,
   with_icon:         WithIconFn,
   /// `None` on a build where it does not decode, where danger items keep the
   /// default color.
   with_color:        Option<WithColorFn>,
   vec_push:          VecPusher,
   /// The alignment `vec_push` grows its `Vec<MenuItem>` with.
   item_align:        usize,
   /// `MenuItem::Separator`'s tag, `None` when arm64's push doesn't decode.
   separator_tag:     Option<u64>,
   layout:            MenuLayout,
   /// Where `with_id` keeps a short id inline, its length byte first.
   id_offset:         Option<usize>,
   /// Without it, plugin submenus show their items inline.
   submenu:           Option<SubmenuLayout>,
}

// SAFETY: function pointers and plain struct offsets into `Discord.exe`.
unsafe impl Send for MenuSymbols {}
unsafe impl Sync for MenuSymbols {}

static MENU_SYMS: OnceLock<MenuSymbols> = OnceLock::new();

/// Each detour's own original, stored right after the hook that made it: a
/// detour without one has nowhere to send the call.
static ROWS_ORIG: [OnceLock<MenuRowsFn>; 4] = [const { OnceLock::new() }; 4];
static TARGET_ORIG: [OnceLock<BuildTargetFn>; 4] = [const { OnceLock::new() }; 4];
static TARGET_ROWS_SLOT: [OnceLock<usize>; 4] = [const { OnceLock::new() }; 4];
/// Which argument after the return slot each builder takes its id in.
static TARGET_ID_ARG: [OnceLock<usize>; 4] = [const { OnceLock::new() }; 4];
/// The item type each rows step walks, when it isn't the message menu's.
static ROWS_ITEMS: [OnceLock<(ItemMenu, usize)>; 4] = [const { OnceLock::new() }; 4];
static SELECT_ORIG: OnceLock<(ItemSelectFn, u64)> = OnceLock::new();
/// The hooked search result menu builder.
struct SearchMenuHook {
   original:          BuildMenuFn,
   /// `Message::id`, read off the message the builder is handed.
   message_id_offset: usize,
   /// `Message::channel_id`, which the locator matched to the serializer's.
   channel_id_offset: usize,
   /// The alignment its pusher grows the `Vec` with.
   item_align:        usize,
}

static SEARCH_MENU: OnceLock<SearchMenuHook> = OnceLock::new();
/// The id prefix of the rows [`append_item_rows`] adds, short enough that
/// `smol_str` keeps the whole id inline.
const ITEM_ID: &str = "sb-";

thread_local! {
   /// `(rows_slot, target)` of the menu currently being built. Only the
   /// matching rows step consumes it so another menu's step cannot steal it.
   static BUILDING: std::cell::Cell<Option<(usize, Target)>> = const { std::cell::Cell::new(None) };
}

/// Whether this build hooked the menu for `target`.
pub fn supports(target: MenuTarget) -> bool {
   match target {
      MenuTarget::Message => MENU_SYMS.get().is_some(),
      MenuTarget::User => TARGET_ORIG[0].get().is_some(),
      MenuTarget::Channel => TARGET_ORIG[1].get().is_some() || TARGET_ORIG[3].get().is_some(),
      MenuTarget::Guild => TARGET_ORIG[2].get().is_some(),
   }
}

/// Whether at least one of the non-message context menus was hooked.
pub fn supports_target_menus() -> bool {
   TARGET_ORIG.iter().any(|slot| slot.get().is_some())
}

/// What a menu is on, which is what its rows act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
   Message { id: u64, channel: u64 },
   User(u64),
   Channel(u64),
   Guild(u64),
}

impl Target {
   const fn kind(self) -> MenuTarget {
      match self {
         Self::Message { .. } => MenuTarget::Message,
         Self::User(_) => MenuTarget::User,
         Self::Channel(_) => MenuTarget::Channel,
         Self::Guild(_) => MenuTarget::Guild,
      }
   }

   const fn id(self) -> u64 {
      match self {
         Self::Message { id, .. } | Self::User(id) | Self::Channel(id) | Self::Guild(id) => id,
      }
   }
}

/// The message a menu is built on, read before its builder runs.
struct Captured {
   target: Target,
   /// Its JSON, which the menu's rows press with.
   json:   Option<MessageCopy>,
}

/// One slot per [`MenuTarget`].
const KINDS: usize = 4;

const fn slot(kind: MenuTarget) -> usize {
   match kind {
      MenuTarget::Message => 0,
      MenuTarget::User => 1,
      MenuTarget::Channel => 2,
      MenuTarget::Guild => 3,
   }
}

/// Snapshot of one registered `phoenix.ui.addMessageAction` item, read on the
/// GPUI thread when a message context menu opens.
#[derive(Clone, Debug)]
pub struct ActionMeta {
   pub id:          u64,
   pub label:       String,
   pub icon:        Option<String>,
   pub danger:      bool,
   pub priority:    i32,
   pub has_visible: bool,
   /// The action whose submenu this one sits in.
   pub parent:      Option<u64>,
   pub owner:       Owner,
   /// Which menu it belongs in.
   pub kind:        MenuTarget,
}

/// Which engine runs an action.
#[derive(Clone, Copy, Debug)]
pub enum Owner {
   Js,
   /// Wasm action `action`, or its submenu row `child`.
   Wasm { action: u64, child: Option<u32> },
   /// Wasm profile tab `tab`, opened for the message's author.
   Tab(u64),
}

static ACTIVE_COUNT: [AtomicUsize; KINDS] = [
   AtomicUsize::new(0),
   AtomicUsize::new(0),
   AtomicUsize::new(0),
   AtomicUsize::new(0),
];

/// How many rows a menu of this kind would draw.
fn active(kind: MenuTarget) -> usize {
   ACTIVE_COUNT[slot(kind)].load(Ordering::Acquire)
}
static ACTIONS: LazyLock<RwLock<Vec<ActionMeta>>> = LazyLock::new(|| RwLock::new(Vec::new()));
static JS_ACTIONS: RwLock<Vec<ActionMeta>> = RwLock::new(Vec::new());
static WASM_ACTIONS: RwLock<Vec<ActionMeta>> = RwLock::new(Vec::new());

/// Maps an opaque click token stored inside `RcInner::action_id` to the
/// `(action_id, message_id, channel_id)` to invoke when the user clicks it.
#[derive(Clone)]
struct PendingClick {
   action:  u64,
   target:  Target,
   /// The JSON of the message the row's own menu was built on. A press reads
   /// that, not the menu's cache, which a later menu can replace before the
   /// worker runs.
   message: Option<MessageCopy>,
}

const MAX_PENDING_CLICKS: usize = 512;

struct ClickTable<T = PendingClick> {
   order: VecDeque<u64>,
   map:   HashMap<u64, T>,
}

impl<T> ClickTable<T> {
   /// Keeps `value` under a fresh token, forgetting the oldest past
   /// [`MAX_PENDING_CLICKS`].
   fn insert(&mut self, value: T) -> u64 {
      let token = NEXT_CLICK_TOKEN.fetch_add(1, Ordering::Relaxed);
      while self.order.len() >= MAX_PENDING_CLICKS {
         if let Some(old) = self.order.pop_front() {
            self.map.remove(&old);
         }
      }
      self.order.push_back(token);
      self.map.insert(token, value);
      token
   }
}

static NEXT_CLICK_TOKEN: AtomicU64 = AtomicU64::new(1);
static CLICKS: LazyLock<Mutex<ClickTable>> = LazyLock::new(|| {
   Mutex::new(ClickTable {
      order: VecDeque::new(),
      map:   HashMap::new(),
   })
});
/// The action worker's queue, while one runs.
static WORKER_TX: Mutex<Option<mpsc::SyncSender<PendingClick>>> = Mutex::new(None);
/// Presses waiting behind a running action; more are dropped, never waited on.
const PRESS_QUEUE: usize = 64;

/// A plugin submenu's children, found again when its builder runs.
#[derive(Clone)]
struct PendingSubmenu {
   parent:  u64,
   target:  Target,
   message: Option<MessageCopy>,
}

static SUBMENUS: LazyLock<Mutex<ClickTable<PendingSubmenu>>> = LazyLock::new(|| {
   Mutex::new(ClickTable {
      order: VecDeque::new(),
      map:   HashMap::new(),
   })
});

/// Plugin submenus' builder vtable, entering [`build_submenu`] through an
/// `sret_callee` thunk on arm64.
static SUBMENU_VTBL: OnceLock<RcFnVtbl> = OnceLock::new();

static MENU_ACTION_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: ptr::null(),
   size:          size_of::<u64>(),
   align:         align_of::<u64>(),
   call_once:     menu_action_callback as *const c_void,
   call_mut:      menu_action_callback as *const c_void,
   call:          menu_action_callback as *const c_void,
   extra:         ptr::null(),
};

/// Updates the menu-thread snapshot of registered `addMessageAction` entries.
pub fn sync_actions(items: Vec<ActionMeta>) {
   if let Ok(mut guard) = JS_ACTIONS.write() {
      *guard = items;
   }
   merge();
}

/// Adds wasm action `action`'s row and submenu rows.
pub fn wasm_added(action: &WasmAction) {
   // Clear of JS actions' ids, which count up from 1.
   static NEXT: AtomicU64 = AtomicU64::new(1 << 48);
   let meta = |choice: &ChoiceSpec, parent: Option<u64>, child| {
      ActionMeta {
         id: NEXT.fetch_add(1, Ordering::Relaxed),
         label: choice.label.clone(),
         icon: match &choice.icon {
            Some(IconSpec::Mana(name)) => Some(name.clone()),
            Some(IconSpec::Svg(_) | IconSpec::Url(_)) | None => None,
         },
         danger: choice.danger,
         priority: action.priority,
         has_visible: action.conditional && parent.is_none(),
         parent,
         owner: Owner::Wasm {
            action: action.id,
            child,
         },
         kind: action.target,
      }
   };
   let row = meta(&action.row, None, None);
   let parent = row.id;
   let rows = std::iter::once(row).chain(
      action
         .children
         .iter()
         .zip(0..)
         .map(|(child, index)| meta(child, Some(parent), Some(index))),
   );
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.extend(rows);
   }
   merge();
}

/// Wasm profile tab `tab` as a row that opens it for the message's author.
pub fn tab_added(tab: &WasmTab) {
   static NEXT: AtomicU64 = AtomicU64::new(1 << 56);
   let row = ActionMeta {
      id:          NEXT.fetch_add(1, Ordering::Relaxed),
      label:       tab.title.clone(),
      icon:        None,
      danger:      false,
      priority:    tab.priority,
      has_visible: false,
      parent:      None,
      owner:       Owner::Tab(tab.id),
      kind:        MenuTarget::Message,
   };
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.push(row);
   }
   merge();
}

pub fn tab_removed(tab: u64) {
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.retain(|meta| !matches!(meta.owner, Owner::Tab(id) if id == tab));
   }
   merge();
}

/// The author of the message in `json`, as Phoenix serialized it.
fn author_of(json: &str) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Author {
      id: String,
   }

   #[derive(serde::Deserialize)]
   struct Message {
      author: Option<Author>,
   }

   serde_json::from_str::<Message>(json).ok()?.author?.id.parse().ok()
}

pub fn wasm_removed(action: u64) {
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.retain(|meta| !matches!(meta.owner, Owner::Wasm { action: id, .. } if id == action));
   }
   merge();
}

/// Rebuilds the menu's snapshot from both engines' actions.
fn merge() {
   let mut items = [&JS_ACTIONS, &WASM_ACTIONS]
      .iter()
      .filter_map(|list| list.read().ok().map(|list| list.clone()))
      .flatten()
      .collect::<Vec<_>>();
   items.sort_by_key(|item| (item.priority, item.id));
   let mut counts = [0_usize; KINDS];
   for item in &items {
      counts[slot(item.kind)] += 1;
   }
   let len = items.len();
   if let Ok(mut guard) = ACTIONS.write() {
      *guard = items;
   }
   for (count, held) in counts.into_iter().zip(&ACTIVE_COUNT) {
      held.store(count, Ordering::Release);
   }
   // A row that just came or went is answered for again rather than from the
   // list it was registered with.
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
   LABELS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
   if len > 0 {
      ensure_worker();
   }
}

/// Starts the action worker if none is running.
fn ensure_worker() {
   let mut tx = WORKER_TX.lock().unwrap_or_else(PoisonError::into_inner);
   if tx.is_none() {
      *tx = spawn_worker();
   }
}

/// Hands `press` to the action worker, and says so when none can take it.
fn send_press(press: PendingClick) {
   if !queue_press(press) {
      phoenix_ui_desktop::toast("A plugin's menu action is still busy, try again");
   }
}

/// Whether `press` reached an action worker, starting a new one when the
/// last failed to start or stopped.
fn queue_press(press: PendingClick) -> bool {
   let mut tx = WORKER_TX.lock().unwrap_or_else(PoisonError::into_inner);
   let press = match tx.as_ref() {
      Some(worker) => {
         match worker.try_send(press) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(_)) => {
               log::warn!("context menu: {PRESS_QUEUE} presses already queued, dropping this one");
               return false;
            },
            Err(mpsc::TrySendError::Disconnected(press)) => press,
         }
      },
      None => press,
   };
   *tx = spawn_worker();
   let sent = tx
      .as_ref()
      .is_some_and(|worker| worker.try_send(press).is_ok());
   if !sent {
      log::warn!("context menu: no action worker to run the press");
   }
   sent
}

fn spawn_worker() -> Option<mpsc::SyncSender<PendingClick>> {
   let (tx, rx) = mpsc::sync_channel::<PendingClick>(PRESS_QUEUE);
   match std::thread::Builder::new()
      .name("sunbird-msg-act".to_owned())
      .spawn(move || {
         while let Ok(press) = rx.recv() {
            let on = press.target.id();
            // One row's panic leaves the presses queued behind it to run.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_press(&press))).is_err()
            {
               log::error!("context menu: a menu row press panicked");
               forget_answers(on);
            }
         }
      }) {
      Ok(_) => Some(tx),
      Err(err) => {
         log::warn!("context menu: action worker: {err}");
         None
      },
   }
}

/// Runs one press of a plugin's menu row.
fn run_press(click: &PendingClick) {
   // A later menu may have cached another version of the message.
   let json = |id, channel| {
      click
         .message
         .as_deref()
         .map_or_else(|| stored_message_json(id, channel), str::to_owned)
   };
   let owner = ACTIONS
      .read()
      .ok()
      .and_then(|actions| Some(actions.iter().find(|meta| meta.id == click.action)?.owner));
   let message = match click.target {
      Target::Message { id, channel } => Some((id, channel)),
      Target::User(_) | Target::Channel(_) | Target::Guild(_) => None,
   };
   match (owner, message) {
      (Some(Owner::Wasm { action, child }), Some((id, channel))) => {
         phoenix_runtime::wasm_action_press(action, child, &json(id, channel));
      },
      (Some(Owner::Wasm { action, child }), None) => {
         phoenix_runtime::wasm_menu_press(action, child, click.target.kind(), click.target.id());
      },
      (Some(Owner::Tab(tab)), Some((id, channel))) => {
         match author_of(&json(id, channel)) {
            Some(user) => phoenix_runtime::wasm_tab_opened(tab, user),
            None => phoenix_ui_desktop::toast("This message has no author to show"),
         }
      },
      (Some(Owner::Js), Some((id, channel))) => {
         if let Some(engine) = phoenix_runtime::engine() {
            crate::js::ui::invoke_message_action(
               &engine,
               click.action,
               id,
               channel,
               click.message.as_deref().map(str::to_owned),
            );
         }
      },
      (Some(Owner::Js), None) => {
         if let Some(engine) = phoenix_runtime::engine() {
            crate::js::ui::invoke_menu_action(
               &engine,
               click.action,
               click.target.kind(),
               click.target.id(),
            );
         }
      },
      // A profile tab's row is registered for the message menu
      // alone, so its press arrives with a message or not at all.
      (Some(Owner::Tab(_)), None) | (None, _) => {},
   }
   // A press can change the state a row's label and visibility read
   // from, so drop cached answers for this target immediately.
   forget_answers(click.target.id());
}

/// Drops message `on`'s visibility answers read from the caches; those keyed
/// to a captured copy stay.
fn forget_reads(on: u64) {
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .invalidate_reads(on);
}

/// Drops the cached labels and visibility answers for target `on`.
fn forget_answers(on: u64) {
   LABELS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .invalidate_target(on);
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .invalidate_target(on);
}

fn register_click(click: PendingClick) -> u64 {
   CLICKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(click)
}

unsafe extern "C" fn menu_action_callback(
   data: *const u64,
   _event: *const c_void,
   _window: *mut c_void,
   _app: *mut c_void,
) {
   if data.is_null() {
      return;
   }
   // SAFETY: `data` points to `RcInner::action_id` allocated by `alloc_rc_u64`.
   let token = unsafe { ptr::read_unaligned(data) };
   let click = CLICKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .map
      .get(&token)
      .cloned();
   if let Some(click) = click {
      send_press(click);
   }
}

/// Message `message_id` as Phoenix's cache has it, or only its ids.
fn stored_message_json(message_id: u64, channel_id: u64) -> String {
   #[derive(serde::Serialize)]
   struct Ids {
      id:         String,
      channel_id: String,
   }
   // The menu's own lookup, so a miss isn't read again for every row.
   lookup_once(&STORED, message_id, std::time::Instant::now(), || {
      stored_message(message_id, channel_id).map(MessageCopy::new)
   })
   .map_or_else(
      || {
         serde_json::to_string(&Ids {
            id:         message_id.to_string(),
            channel_id: channel_id.to_string(),
         })
         .unwrap_or_default()
      },
      |copy| copy.json.to_string(),
   )
}

/// Message `message_id` as its row last rendered it, else as Phoenix's
/// message store holds it.
fn stored_message(message_id: u64, channel_id: u64) -> Option<String> {
   crate::rows::json(message_id)
      .map(|json| json.to_string())
      .or_else(|| crate::js::ui::stored_message(channel_id, message_id))
}

/// Mana's icon names in id order, from [`icon_names`].
static ICON_NAMES: OnceLock<Vec<String>> = OnceLock::new();

/// `icon`'s name in the running build's Mana set, as [`map_icon`] reads it.
pub fn mana_name(icon: &str) -> Option<&'static str> {
   let id = map_icon(Some(icon))?;
   ICON_NAMES.get()?.get(usize::from(id)).map(String::as_str)
}

/// A plugin's icon as a Mana icon id: `res://ic_mana_angle_brackets` is
/// `AngleBrackets`. Without an icon, the puzzle piece mobile shows too.
pub fn map_icon(icon: Option<&str>) -> Option<u16> {
   let Some(names) = ICON_NAMES.get() else {
      return legacy_icon(icon?);
   };
   let id = |name: &str| {
      names
         .binary_search_by(|probe| probe.as_str().cmp(name))
         .ok()
         .and_then(|at| u16::try_from(at).ok())
   };
   let Some(icon) = icon else {
      return id("PuzzlePiecePlus");
   };
   let snake = icon.rsplit('/').next().unwrap_or(icon);
   let snake = snake.strip_prefix("ic_mana_").unwrap_or(snake);
   let camel: String = snake
      .split('_')
      .map(|word| {
         let mut chars = word.chars();
         chars.next().map_or_else(String::new, |first| {
            first.to_ascii_uppercase().to_string() + chars.as_str()
         })
      })
      .collect();
   id(&camel)
      .or_else(|| id(alias(snake)?))
      .or_else(|| id("PuzzlePiecePlus"))
}

/// The icon Mana names differently from mobile's drawable.
fn alias(icon: &str) -> Option<&'static str> {
   if icon.contains("delete") || icon.contains("trash") {
      Some("Trash")
   } else if icon.contains("copy_id") {
      Some("Id")
   } else if icon.contains("link") {
      Some("Link")
   } else if icon.contains("copy") || icon.contains("code") {
      Some("Copy")
   } else {
      None
   }
}

/// Mana icon ids seen on 2026-11 Windows builds, for a build whose icon table
/// isn't found.
fn legacy_icon(icon: &str) -> Option<u16> {
   if icon.contains("delete") || icon.contains("trash") {
      Some(0x280)
   } else if icon.contains("copy_id") || icon.contains("id") {
      Some(0x15B)
   } else if icon.contains("link") {
      Some(0x177)
   } else if icon.contains("copy") || icon.contains("angle_brackets") || icon.contains("code") {
      Some(0x099)
   } else {
      None
   }
}

/// Locates and hooks `MessageContextMenu` from `DllMain`.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("menu::icon_names", || icon_names(image)) {
      Ok(names) => {
         let _ = ICON_NAMES.set(names);
      },
      Err(err) => log::warn!("desktop context menu: {err}, menu icons from the built-in list"),
   }
   if !crate::X86_CODE {
      #[cfg(arm64_desktop)]
      arm64::install(image, ix);
      return;
   }
   let menu = match crate::located::MESSAGE_CONTEXT_MENU.get(ix) {
      Ok(menu) => menu,
      Err(err) => {
         log::warn!("desktop context menu: {err}, skipping");
         return;
      },
   };
   let align = match crate::located::MESSAGE_ITEM_ALIGN.get(ix) {
      Ok(align) => align,
      Err(err) => {
         log::warn!("desktop context menu: {err}, skipping");
         return;
      },
   };

   // SAFETY: runs from `prepare` before Discord threads execute;
   // `build_context_menu_detour` matches `MessageContextMenu`'s 8-arg sret ABI.
   let Some(orig_build) = (unsafe {
      crate::hook::<BuildMenuFn>(
         image,
         menu.build_fn,
         build_context_menu_detour as *const () as usize,
         "desktop context menu: hook failed",
      )
   }) else {
      return;
   };

   // SAFETY: every address was validated by `menu::message_context_menu`.
   let syms = unsafe {
      MenuSymbols {
         orig_build:        Some(orig_build),
         msg_ptr_offset:    menu.message,
         msg_id_offset:     menu.message_id_offset,
         channel_id_offset: menu.message_channel_offset,
         props_new:         std::mem::transmute::<usize, PropsNewFn>(menu.props_new),
         with_id:           std::mem::transmute::<usize, WithIdFn>(menu.with_id),
         with_icon:         std::mem::transmute::<usize, WithIconFn>(menu.with_icon),
         with_color:        menu
            .with_color
            .map(|func| std::mem::transmute::<usize, WithColorFn>(func)),
         vec_push:          VecPusher::new(menu.vec_push),
         item_align:        align,
         separator_tag:     Some(layout::MENU_ITEM_SEPARATOR_TAG),
         layout:            menu.layout,
         id_offset:         None,
         submenu:           submenu(ix),
      }
   };
   let syms = MenuSymbols {
      id_offset: inline_id_offset(&syms),
      ..syms
   };
   let _ = MENU_SYMS.set(syms);
   log::info!(
      "desktop context menu: hooked MessageContextMenu @ {:#x} (msg +{:#x}, id +{:#x}, ch +{:#x}) \
       {:x?}",
      menu.build_fn,
      menu.message,
      menu.message_id_offset,
      menu.message_channel_offset,
      menu.layout,
   );
   install_target_menus(image, ix);
}

/// Hooks the message menu of search results. It builds rows with the chat
/// menu's constructors, so it installs after [`install`].
pub fn install_search_menu(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if MENU_SYMS.get().is_none() {
      log::warn!("desktop context menu: the message menu isn't hooked, no rows on search results");
      return;
   }
   let menu = match crate::located::SEARCH_RESULT_MENU.get(ix) {
      Ok(menu) => menu,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows on search results");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute; the builder
   // returns `Vec<MenuItem>` through its return slot and takes at most eight
   // arguments, which `menu::search_result_menu` checked, and the detour
   // forwards all eight.
   if let Some(orig) = unsafe {
      crate::hook::<BuildMenuFn>(
         image,
         menu.build,
         search_menu_detour as *const () as usize,
         "desktop context menu: search result menu hook failed",
      )
   } {
      let _ = SEARCH_MENU.set(SearchMenuHook {
         original:          orig,
         message_id_offset: menu.message_id_offset,
         channel_id_offset: menu.channel_id_offset,
         item_align:        menu.item_align,
      });
   }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn search_menu_detour(
   sret: *mut RawMenuVec,
   message: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec {
   let Some(hook) = SEARCH_MENU.get() else {
      return sret;
   };
   let syms = MENU_SYMS.get();
   // Read before the builder runs, which may drop the message.
   let captured = syms
      .filter(|_| active(MenuTarget::Message) > 0 && !message.is_null())
      .and_then(|_| {
         let message = message.cast::<u8>();
         // SAFETY: `message` is the live `Message` the result is for; both
         // offsets come from Discord's `Message` serializer, and the builder
         // reads both off it.
         let (id, channel) = unsafe {
            (
               message
                  .add(hook.message_id_offset)
                  .cast::<u64>()
                  .read_unaligned(),
               message
                  .add(hook.channel_id_offset)
                  .cast::<u64>()
                  .read_unaligned(),
            )
         };
         // No message predates its channel; only timestamp bits order ids.
         (id != 0 && channel != 0 && id >> 22 >= channel >> 22).then(|| {
            // SAFETY: as above.
            let json = unsafe { remember_message(message, id, MessageMenu::Search) };
            Captured {
               target: Target::Message { id, channel },
               json,
            }
         })
      });
   // SAFETY: forwards all arguments verbatim to the original menu builder.
   let out = unsafe { (hook.original)(sret, message, a2, a3, s0, s1, s2, s3) };
   if let (Some(syms), Some(captured)) = (syms, captured)
      && std::panic::catch_unwind(|| {
         append_plugin_actions(
            syms,
            sret,
            hook.item_align,
            captured.target,
            captured.json.as_ref(),
         );
      })
      .is_err()
   {
      log::warn!("desktop context menu: adding rows to a search result menu panicked");
   }
   out
}

/// Whether `vec` reads as a `Vec` of `item_size`-byte items aligned to
/// `item_align`, so `vec_push` is never handed garbage. An empty one is.
///
/// # Safety
/// `vec` must be non-null and point at readable memory of `RawMenuVec`'s size.
unsafe fn menu_vec_sane(vec: *const RawMenuVec, item_size: usize, item_align: usize) -> bool {
   if !vec.is_aligned() {
      return false;
   }
   // SAFETY: aligned, and readable per the caller.
   let RawMenuVec { cap, ptr, len } = unsafe { vec.read() };
   len <= cap
      && !ptr.is_null()
      && ptr.addr().is_multiple_of(item_align.max(align_of::<u64>()))
      && cap
         .checked_mul(item_size)
         .is_some_and(|bytes| isize::try_from(bytes).is_ok())
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn build_context_menu_detour(
   sret: *mut RawMenuVec,
   input: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec {
   let Some(syms) = MENU_SYMS.get() else {
      return sret;
   };

   // Read `message_id` and `channel_id` BEFORE calling `orig_build`, because
   // `MessageContextMenu` takes `input` by value and drops it before returning.
   let wanted = active(MenuTarget::Message) > 0 || double_click::pending();
   let captured = (wanted && !input.is_null()).then(|| {
      // SAFETY: `input` is a live `MessageContextMenuInput`; offsets were
      // decoded from `MessageContextMenu` and its permission check callee.
      unsafe {
         let bytes = input.cast::<u8>();
         let id = bytes.add(syms.msg_id_offset).cast::<u64>().read_unaligned();
         let msg_ptr = bytes
            .add(syms.msg_ptr_offset)
            .cast::<*const u8>()
            .read_unaligned();
         if msg_ptr.is_null() {
            lose_message(MessageMenu::Chat);
            Captured {
               target: Target::Message { id, channel: 0 },
               json:   None,
            }
         } else {
            let json = remember_message(msg_ptr, id, MessageMenu::Chat);
            let channel = msg_ptr
               .add(syms.channel_id_offset)
               .cast::<u64>()
               .read_unaligned();
            Captured {
               target: Target::Message { id, channel },
               json,
            }
         }
      }
   });
   let message_id = captured.as_ref().map_or(0, |captured| captured.target.id());

   let Some(orig_build) = syms.orig_build else {
      return sret;
   };
   // SAFETY: forwards all arguments verbatim to the original menu builder.
   let out = unsafe { orig_build(sret, input, a2, a3, s0, s1, s2, s3) };

   if !sret.is_null()
      && let Some(press) = double_click::take_press(message_id)
      && std::panic::catch_unwind(|| press_item(syms, sret, &press.item, press.window, press.app))
         .unwrap_or(false)
   {
      double_click::pressed(message_id);
      return out;
   }
   if !sret.is_null() && double_click::hidden(message_id) {
      // SAFETY: `sret` is the builder's `Vec<MenuItem>`; see `press_item`.
      unsafe { (*sret).len = 0 };
      return out;
   }

   let Some(captured) = captured.filter(|_| message_id != 0) else {
      return out;
   };
   if sret.is_null() || active(MenuTarget::Message) == 0 {
      return out;
   }

   let _ = std::panic::catch_unwind(|| {
      append_plugin_actions(
         syms,
         sret,
         syms.item_align,
         captured.target,
         captured.json.as_ref(),
      );
   });
   out
}

/// Hooks the menus on a person, a channel and a server, which need the
/// message menu's item constructors, so this runs after them.
fn install_target_menus(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let menus = match crate::located::TARGET_MENUS.get(ix) {
      Ok(menus) => menus,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows on people or channels");
         return;
      },
   };
   // A menu on items of its own adds rows only where their alignment decodes.
   let [user, channel, guild, group_dm] = crate::located::TARGET_ALIGNS
      .get(ix)
      .inspect_err(|err| log::warn!("desktop context menu: {err}"))
      .map_or([None; 4], |aligns| {
         [aligns.user, aligns.channel, aligns.guild, aligns.group_dm]
      });
   let menus = [
      ("person", &menus.user, user),
      ("channel", &menus.channel, channel),
      ("server", &menus.guild, guild),
      ("group dm", &menus.group_dm, group_dm),
   ]
   .map(|(what, menu, align)| {
      menu
         .as_ref()
         .inspect_err(|err| log::warn!("desktop context menu: no rows on the {what} menu: {err}"))
         .ok()
         .map(|menu| (what, *menu, align))
   });
   // The rows steps come first: without one a builder's detour has nothing to
   // append to. Windows shares one or two steps across the three menus while
   // Linux can compile one per menu, and ShadowHook refuses a second hook on
   // one address, so each distinct step is hooked once.
   let mut unique = menus
      .iter()
      .flatten()
      .map(|(_, menu, _)| menu.rows)
      .collect::<Vec<_>>();
   unique.sort_unstable();
   unique.dedup();
   let row_detours = [
      rows_detour::<0> as *const () as usize,
      rows_detour::<1> as *const () as usize,
      rows_detour::<2> as *const () as usize,
      rows_detour::<3> as *const () as usize,
   ];
   let mut hooked_rows = Vec::with_capacity(unique.len());
   let items_of = |step: usize| {
      menus
         .iter()
         .flatten()
         .find(|(_, menu, _)| menu.rows == step)
         .and_then(|(_, menu, align)| Some((menu.items?, *align)))
   };
   for (slot, &step) in unique.iter().enumerate() {
      if let Some((items, align)) = items_of(step) {
         let Some(align) = align else {
            continue;
         };
         let (Ok(new), Ok(text)) = (crate::sret_wrap(items.new), crate::sret_wrap(items.text))
         else {
            continue;
         };
         if !hook_select(image, &items) {
            continue;
         }
         let _ = ROWS_ITEMS[slot].set((ItemMenu { new, text, ..items }, align));
      }
      // SAFETY: runs from `prepare` before Discord threads execute; the detour
      // matches the step's sret ABI and forwards every argument.
      if let Some(rows) = unsafe {
         crate::hook_sret::<MenuRowsFn>(
            image,
            step,
            row_detours[slot],
            "desktop context menu: menu rows hook failed",
         )
      } {
         let _ = ROWS_ORIG[slot].set(rows);
         hooked_rows.push((step, slot));
      }
   }
   let builder_detours = [
      target_detour::<0> as *const () as usize,
      target_detour::<1> as *const () as usize,
      target_detour::<2> as *const () as usize,
      target_detour::<3> as *const () as usize,
   ];
   for (kind_idx, menu) in menus.into_iter().enumerate() {
      let Some((what, menu, _)) = menu else {
         continue;
      };
      let Some(&(_, rows_slot)) = hooked_rows.iter().find(|&&(addr, _)| addr == menu.rows) else {
         continue;
      };
      // SAFETY: as above; each builder takes its target's id by value in the
      // first argument after the return slot, which `menu::target_menus`
      // checked, and the detour forwards all eight.
      if let Some(build_fn) = unsafe {
         crate::hook_sret::<BuildTargetFn>(
            image,
            menu.build,
            builder_detours[kind_idx],
            &format!("desktop context menu: {what} menu hook failed"),
         )
      } {
         let _ = TARGET_ROWS_SLOT[kind_idx].set(rows_slot);
         let _ = TARGET_ID_ARG[kind_idx].set(menu.id_arg);
         let _ = TARGET_ORIG[kind_idx].set(build_fn);
         log::info!("desktop context menu: hooked the {what} menu @ {:#x}", menu.build);
      }
   }
}

/// Hooks the handler [`ItemMenu`] rows get their clicks from, once.
fn hook_select(image: &Image<'static>, items: &ItemMenu) -> bool {
   if SELECT_ORIG.get().is_some() {
      return true;
   }
   // SAFETY: runs from `prepare` before Discord threads execute; the detour
   // forwards every argument the handler reads.
   let Some(select) = (unsafe {
      crate::hook_sret::<ItemSelectFn>(
         image,
         items.select,
         select_detour as *const () as usize,
         "desktop context menu: server menu click hook failed",
      )
   }) else {
      return false;
   };
   SELECT_ORIG.set((select, items.action_tag)).is_ok()
}

unsafe extern "C" fn target_detour<const KIND: usize>(
   sret: *mut c_void,
   a1: u64,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void {
   let (Some(&build), Some(&rows_slot)) = (TARGET_ORIG[KIND].get(), TARGET_ROWS_SLOT[KIND].get())
   else {
      return sret;
   };
   let id = match TARGET_ID_ARG[KIND].get() {
      Some(1) => a2 as u64,
      Some(2) => a3 as u64,
      _ => a1,
   };
   let target = match KIND {
      0 => Target::User(id),
      1 | 3 => Target::Channel(id),
      _ => Target::Guild(id),
   };
   let held = BUILDING.replace((active(target.kind()) > 0).then_some((rows_slot, target)));
   // SAFETY: forwards all arguments verbatim to the original builder.
   let out = unsafe { build(sret, a1, a2, a3, s0, s1, s2, s3) };
   BUILDING.set(held);
   out
}

/// Appends the plugin rows to the items a builder just finished, which is the
/// last moment they are still a `Vec<MenuItem>`.
unsafe extern "C" fn rows_detour<const SLOT: usize>(
   sret: *mut c_void,
   items: *mut RawMenuVec,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void {
   let Some(&rows) = ROWS_ORIG[SLOT].get() else {
      return sret;
   };
   if !items.is_null()
      && let Some((expected, target)) = BUILDING.get()
      && expected == SLOT
   {
      BUILDING.set(None);
      if let Some((layout, align)) = ROWS_ITEMS[SLOT].get() {
         let _ = std::panic::catch_unwind(|| {
            append_item_rows(layout, *align, items, target);
         });
      } else if let Some(menu) = MENU_SYMS.get() {
         let _ = std::panic::catch_unwind(|| {
            append_plugin_actions(menu, items, menu.item_align, target, None);
         });
      }
   }
   // SAFETY: forwards all arguments verbatim to the original rows step.
   unsafe { rows(sret, items, a2, a3, s0, s1, s2, s3) }
}

/// The JSON of the message each kind of menu last opened on, read from
/// Discord's memory while the menu's input still holds it.
static MENU_MESSAGE: Mutex<HeldMessages> = Mutex::new(HeldMessages {
   chat:   None,
   search: None,
   last:   MessageMenu::Chat,
});
/// GPUI rebuilds an open menu every frame, so each kind of menu serializes its
/// message again only past this age, which still catches an edit before the
/// next menu.
const MENU_MESSAGE_FRESH: std::time::Duration = std::time::Duration::from_millis(500);

/// Which menu a message's JSON was read for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MessageMenu {
   Chat,
   Search,
}

/// A message's JSON as a menu read it, with its [`snapshot`] taken once so
/// rows asked on every frame don't hash it again.
#[derive(Clone)]
struct MessageCopy {
   json:     Arc<str>,
   snapshot: u64,
}

impl MessageCopy {
   fn new(json: String) -> Self {
      Self {
         snapshot: snapshot(&json),
         json:     json.into(),
      }
   }
}

impl std::ops::Deref for MessageCopy {
   type Target = str;

   fn deref(&self) -> &str {
      &self.json
   }
}

/// A message's JSON as the last menu opened on it read it.
struct HeldMessage {
   id:   u64,
   at:   std::time::Instant,
   json: MessageCopy,
}

/// One copy per kind of menu, so a search menu keeps the chat menu's copy
/// for double tap.
struct HeldMessages {
   chat:   Option<HeldMessage>,
   search: Option<HeldMessage>,
   /// The kind of menu built last.
   last:   MessageMenu,
}

impl HeldMessages {
   const fn slot(&mut self, menu: MessageMenu) -> &mut Option<HeldMessage> {
      match menu {
         MessageMenu::Chat => &mut self.chat,
         MessageMenu::Search => &mut self.search,
      }
   }

   /// Makes `menu`'s copy, `json` of message `id`, the one rows press with,
   /// and the messages that changes what they read as: `id` unless it read
   /// the same, and the last copy's message, which now reads from the caches.
   fn activate(&mut self, menu: MessageMenu, id: u64, json: &str) -> [Option<u64>; 2] {
      let last = std::mem::replace(&mut self.last, menu);
      let held = self.slot(last).as_ref();
      let changed = held.is_none_or(|held| held.id != id || *held.json != *json);
      let left = held.map(|held| held.id).filter(|&was| was != id);
      [changed.then_some(id), left]
   }

   /// Drops `menu`'s copy after it failed to read a message, so no older
   /// copy passes as the one rows press with. The other menu's copy stays.
   /// Returns the message that read from a copy before, whose rows now read
   /// from the caches instead; a repeat failure changes nothing.
   fn fail(&mut self, menu: MessageMenu) -> Option<u64> {
      let last = std::mem::replace(&mut self.last, menu);
      let was_live = self.slot(last).as_ref().map(|held| held.id);
      *self.slot(menu) = None;
      was_live
   }

   /// The last menu's copy of message `id`.
   #[cfg(test)]
   fn live(&mut self, id: u64) -> Option<String> {
      let last = self.last;
      self
         .slot(last)
         .as_ref()
         .filter(|held| held.id == id)
         .map(|held| held.json.to_string())
   }
}

/// Drops `menu`'s copy so visibility and presses both fall back to the
/// caches. Rows answered from the caches keep their answers while the menu
/// rebuilds on the same fallback, so a busy plugin can't blink them out.
fn lose_message(menu: MessageMenu) {
   let was_live = MENU_MESSAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .fail(menu);
   if let Some(id) = was_live {
      forget_reads(id);
   }
}

/// Serializes the message at `message` for the `menu` built for it, and
/// returns the JSON this menu's rows press with.
///
/// # Safety
///
/// `message` points to the live `Message` the menu is built for.
unsafe fn remember_message(message: *const u8, id: u64, menu: MessageMenu) -> Option<MessageCopy> {
   let now = std::time::Instant::now();
   if let Some(json) = reuse_fresh(&MENU_MESSAGE, menu, id, now) {
      return Some(json);
   }
   // SAFETY: the caller's `message` is live for this call.
   let Some(json) = (unsafe { crate::message::json(message, id) }) else {
      lose_message(menu);
      return None;
   };
   let json = MessageCopy::new(json);
   let mut held = MENU_MESSAGE.lock().unwrap_or_else(PoisonError::into_inner);
   let changed = held.activate(menu, id, &json);
   *held.slot(menu) = Some(HeldMessage {
      id,
      at: now,
      json: json.clone(),
   });
   drop(held);
   // Rows' labels and visibility were answered for the message as it was, so
   // a new copy asks them again.
   changed.into_iter().flatten().for_each(forget_reads);
   Some(json)
}

/// `menu`'s copy of message `id` in `held` while it is fresh at `now`, made
/// the one rows press with.
fn reuse_fresh(
   held: &Mutex<HeldMessages>,
   menu: MessageMenu,
   id: u64,
   now: std::time::Instant,
) -> Option<MessageCopy> {
   let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
   let json = held
      .slot(menu)
      .as_ref()
      .filter(|held| held.id == id && now.duration_since(held.at) < MENU_MESSAGE_FRESH)
      .map(|held| held.json.clone())?;
   // Answers given for the other menu's copy don't hold for this one.
   let changed = held.activate(menu, id, &json);
   drop(held);
   changed.into_iter().flatten().for_each(forget_reads);
   Some(json)
}

/// The JSON of message `id`, when the last chat message menu was opened on it,
/// and with `fresh_only` less than [`MENU_MESSAGE_FRESH`] ago.
pub fn chat_menu_message(id: u64, fresh_only: bool) -> Option<String> {
   MENU_MESSAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .chat
      .as_ref()
      .filter(|held| held.id == id && (!fresh_only || held.at.elapsed() < MENU_MESSAGE_FRESH))
      .map(|held| held.json.to_string())
}

/// GPUI rebuilds an open menu every frame, so cached visibility and submenu
/// labels are reused across frames for this window without re-querying the
/// guest on every frame.
const ASKED_FRESH: std::time::Duration = std::time::Duration::from_millis(500);

/// Hard cap on cached entries.
const ASKED_MAX: usize = 256;

/// What a cached answer is for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MenuKey {
   action:   u64,
   target:   u64,
   /// [`snapshot`] of the message copy the answer read, or 0 when it read
   /// Phoenix's caches.
   snapshot: u64,
}

/// Short-lived cache keyed by [`MenuKey`] with an invalidation epoch so an
/// unlocked guest call that raced with a click or action change cannot write
/// stale state back.
struct MenuCache<V> {
   epoch: u64,
   map:   HashMap<MenuKey, (V, std::time::Instant)>,
}

impl<V> MenuCache<V> {
   fn new() -> Self {
      Self {
         epoch: 0,
         map:   HashMap::new(),
      }
   }

   fn clear(&mut self) {
      self.epoch = self.epoch.wrapping_add(1);
      self.map.clear();
   }

   fn invalidate_target(&mut self, target_id: u64) {
      self.epoch = self.epoch.wrapping_add(1);
      self.map.retain(|key, _| key.target != target_id);
   }

   /// Drops the answers for `target_id` that read Phoenix's caches. One read
   /// from a copy is keyed by that copy, so it still holds for it.
   fn invalidate_reads(&mut self, target_id: u64) {
      self.epoch = self.epoch.wrapping_add(1);
      self
         .map
         .retain(|key, _| key.target != target_id || key.snapshot != 0);
   }

   fn fresh(&self, key: &MenuKey, now: std::time::Instant) -> Option<&V> {
      self
         .map
         .get(key)
         .filter(|(_, at)| now.duration_since(*at) < ASKED_FRESH)
         .map(|(val, _)| val)
   }

   fn insert_if_current(&mut self, epoch: u64, key: MenuKey, value: V, now: std::time::Instant) {
      if self.epoch != epoch {
         return;
      }
      if self.map.len() >= ASKED_MAX {
         self
            .map
            .retain(|_, (_, at)| now.duration_since(*at) < ASKED_FRESH);
         if self.map.len() >= ASKED_MAX
            && let Some(oldest) = self
               .map
               .iter()
               .min_by_key(|(_, (_, at))| *at)
               .map(|(key, _)| *key)
         {
            self.map.remove(&oldest);
         }
      }
      self.map.insert(key, (value, now));
   }
}

/// What a conditional row last answered for the thing a menu is on.
static ASKED: LazyLock<Mutex<MenuCache<bool>>> = LazyLock::new(|| Mutex::new(MenuCache::new()));

/// Whether `action`'s row shows, caching the answer across frame rebuilds.
///
/// If the guest engine is busy or trapped (`None`), an already-cached answer
/// for this target stands so an open menu row does not flicker, while an
/// uncached conditional row stays hidden until its predicate approves it.
fn shown(
   action: u64,
   target: Target,
   message: Option<&MessageCopy>,
   ask: impl FnOnce() -> Option<bool>,
) -> bool {
   let key = MenuKey {
      action,
      target: target.id(),
      snapshot: message.map_or(0, |copy| copy.snapshot),
   };
   let now = std::time::Instant::now();
   let epoch = {
      let held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(&answer) = held.fresh(&key, now) {
         return answer;
      }
      held.epoch
   };
   // The guest call runs without the lock so another menu or worker click does
   // not wait on it.
   let fresh = ask();
   let mut held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(answer) = fresh else {
      return held.map.get(&key).is_some_and(|(answer, _)| *answer);
   };
   held.insert_if_current(epoch, key, answer, now);
   answer
}

/// Tells message copies apart, so an answer one gave isn't reused for another.
/// Never 0, which stands for the caches.
fn snapshot(json: &str) -> u64 {
   use std::hash::{
      Hash,
      Hasher,
   };
   let mut hasher = std::hash::DefaultHasher::new();
   json.hash(&mut hasher);
   hasher.finish() | 1
}

/// Whether `action`, a row or a submenu row, shows on `target`'s menu.
/// `message` is the copy of the message its rows press with. Without one, the
/// predicate reads the caches, as the press does.
fn is_action_visible(action: &ActionMeta, target: Target, message: Option<&MessageCopy>) -> bool {
   if !action.has_visible {
      return true;
   }
   let kind = target.kind();
   match (action.owner, target) {
      (Owner::Wasm { action: id, .. }, Target::Message { id: msg, channel }) => {
         shown(action.id, target, message, || {
            let json = message.map_or_else(
               || stored_message_json(msg, channel),
               |copy| copy.json.to_string(),
            );
            phoenix_runtime::wasm_action_asked(id, &json)
         })
      },
      (Owner::Wasm { action: id, .. }, _) => {
         shown(action.id, target, None, || {
            phoenix_runtime::wasm_menu_asked(id, kind, target.id())
         })
      },
      (Owner::Tab(_), _) => true,
      (Owner::Js, Target::Message { id, channel }) => shown(action.id, target, message, || {
         phoenix_runtime::try_engine().map(|engine| {
            let held = message.map(|copy| copy.json.to_string());
            crate::js::ui::check_action_visible(&engine, action.id, id, channel, held)
         })
      }),
      (Owner::Js, _) => shown(action.id, target, None, || {
         phoenix_runtime::try_engine().map(|engine| {
            crate::js::ui::check_menu_visible(&engine, action.id, kind, target.id())
         })
      }),
   }
}

/// The actions registered for `target`'s menu, and the top-level ones it
/// shows. `message` is the copy this menu captured, which rows also press with.
fn menu_actions(
   target: Target,
   message: Option<&MessageCopy>,
) -> (Vec<ActionMeta>, Vec<ActionMeta>) {
   let kind = target.kind();
   let actions: Vec<ActionMeta> = ACTIONS.read().map_or_else(
      |_| Vec::new(),
      |guard| {
         guard
            .iter()
            .filter(|action| action.kind == kind)
            .cloned()
            .collect()
      },
   );
   if actions.is_empty() {
      return (actions, Vec::new());
   }

   let visible = actions
      .iter()
      .filter(|action| action.parent.is_none())
      .filter(|action| is_action_visible(action, target, message))
      .cloned()
      .collect();
   (actions, visible)
}

/// Without a live copy of `target`'s message, the one Phoenix has stored, so
/// rows show for it and press with that same copy, not whatever is stored by
/// the time they are pressed. With none stored either, there is no copy, and
/// each row reads the caches itself.
fn stored_copy(target: Target, message: Option<&MessageCopy>) -> Option<MessageCopy> {
   match (message, target) {
      (None, Target::Message { id, channel }) => {
         lookup_once(&STORED, id, std::time::Instant::now(), || {
            stored_message(id, channel).map(MessageCopy::new)
         })
      },
      _ => None,
   }
}

/// A stored copy a menu looked up, or that it found none.
struct StoredLookup {
   id:   u64,
   at:   std::time::Instant,
   copy: Option<MessageCopy>,
}

/// The last [`StoredLookup`], so a menu GPUI rebuilds every frame reads the
/// store at most every [`MENU_MESSAGE_FRESH`], misses included.
static STORED: Mutex<Option<StoredLookup>> = Mutex::new(None);

/// Message `id`'s copy in `held` if it was looked up less than
/// [`MENU_MESSAGE_FRESH`] before `now`, else `lookup`'s, kept for the next
/// frames. A copy is never renewed without a lookup, so an edit stored while
/// the menu stays open reaches it.
fn lookup_once(
   held: &Mutex<Option<StoredLookup>>,
   id: u64,
   now: std::time::Instant,
   lookup: impl FnOnce() -> Option<MessageCopy>,
) -> Option<MessageCopy> {
   if let Some(last) = held
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|last| last.id == id && now.duration_since(last.at) < MENU_MESSAGE_FRESH)
   {
      return last.copy.clone();
   }
   let copy = lookup();
   let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
   // A lookup that started later has already stored a newer copy.
   if held.as_ref().is_none_or(|last| last.at <= now) {
      *held = Some(StoredLookup {
         id,
         at: now,
         copy: copy.clone(),
      });
   }
   copy
}

/// `message` is the JSON of the message this menu was built on, which its rows
/// press with.
fn append_plugin_actions(
   syms: &MenuSymbols,
   vec: *mut RawMenuVec,
   item_align: usize,
   target: Target,
   message: Option<&MessageCopy>,
) {
   let stored = stored_copy(target, message);
   let message = message.or(stored.as_ref());
   let (actions, visible) = menu_actions(target, message);
   if visible.is_empty() {
      return;
   }
   // SAFETY: each caller passes the `Vec` its builder just returned, or null.
   if vec.is_null() || !unsafe { menu_vec_sane(vec, syms.layout.size, item_align) } {
      log::warn!("desktop context menu: the menu returned a bad Vec, no plugin rows");
      return;
   }

   // Push a native separator first if the menu already has Discord's own items.
   // SAFETY: `vec` is the live `Vec<MenuItem>` just returned by `orig_build`.
   let has_existing = unsafe { (*vec).len > 0 };
   if has_existing && let Some(tag) = syms.separator_tag {
      let mut sep = RawMenuItem::zeroed();
      sep.put(0, tag);
      // SAFETY: `vec_push` copies one `MenuItem`, which fits `sep`.
      unsafe { syms.vec_push.push(vec.cast(), sep.as_mut_ptr()) };
   }

   for action in &visible {
      let mut children = actions
         .iter()
         .filter(|child| child.parent == Some(action.id))
         .peekable();
      if children.peek().is_none() {
         if let Some(mut item) = action_item(syms, action, target, message) {
            // SAFETY: `vec_push` copies one `MenuItem`, which fits `item`.
            unsafe { syms.vec_push.push(vec.cast(), item.as_mut_ptr()) };
         }
      } else if let Some(mut item) = syms
         .submenu
         .and_then(|submenu| submenu_item(syms, &submenu, action, target, message))
      {
         // SAFETY: `vec_push` copies one `MenuItem`, which fits `item`.
         unsafe { syms.vec_push.push(vec.cast(), item.as_mut_ptr()) };
      } else {
         // Without one of Discord's submenus to copy, the children go flat.
         let mut inline: Vec<ActionMeta> = children.cloned().collect();
         submenu_rows(&mut inline, action.id, target, message);
         for child in &inline {
            if let Some(mut item) = action_item(syms, child, target, message) {
               // SAFETY: `vec_push` copies one `MenuItem`, which fits `item`.
               unsafe { syms.vec_push.push(vec.cast(), item.as_mut_ptr()) };
            }
         }
      }
   }
}

/// Appends `target`'s plugin rows as [`ItemMenu`] items. Their ids carry a
/// click token, which [`select_detour`] turns into the row's handler. These
/// items have no submenus to copy, so children go flat.
fn append_item_rows(layout: &ItemMenu, item_align: usize, vec: *mut RawMenuVec, target: Target) {
   let (actions, visible) = menu_actions(target, None);
   if visible.is_empty() {
      return;
   }
   // SAFETY: the rows step was handed this `Vec`, or null.
   if vec.is_null() || !unsafe { menu_vec_sane(vec, layout.size, item_align) } {
      log::warn!("desktop context menu: the rows step got a bad Vec, no plugin rows");
      return;
   }
   // SAFETY: `sigs` found each as the function of this shape.
   let (push, new, text) = unsafe {
      (
         VecPusher::new(layout.push),
         std::mem::transmute::<usize, ItemNewFn>(layout.new),
         std::mem::transmute::<usize, TextFn>(layout.text),
      )
   };
   let mut rows = Vec::new();
   for action in &visible {
      let mut children = actions
         .iter()
         .filter(|child| child.parent == Some(action.id))
         .cloned()
         .collect::<Vec<_>>();
      if children.is_empty() {
         rows.push(action.clone());
      } else {
         submenu_rows(&mut children, action.id, target, None);
         rows.extend(children);
      }
   }
   for action in rows {
      let token = register_click(PendingClick {
         action: action.id,
         target,
         message: None,
      });
      let id = format!("{ITEM_ID}{token}");
      let mut label: Text = [0; 3];
      let mut item = RawMenuItem::zeroed();
      // SAFETY: `text` fills the 24-byte `label` from the string; `new` builds
      // a `layout.size`-byte item in `item`, which `SCRATCH_CAP` fits, taking
      // the label; `push` moves the item into the live `Vec` the rows step was
      // handed.
      unsafe {
         text(&raw mut label, action.label.as_ptr(), action.label.len());
         new(&raw mut item, id.as_ptr(), id.len(), &raw const label);
         push.push(vec.cast(), item.as_mut_ptr());
      }
   }
}

/// Answers a row [`append_item_rows`] added with its own click handler, and
/// every other row with Discord's.
unsafe extern "C" fn select_detour(
   out: *mut [usize; 3],
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut [usize; 3] {
   let Some(&(select, tag)) = SELECT_ORIG.get() else {
      return out;
   };
   // SAFETY: `id` points to the row's 24-byte id, whose first byte is its
   // length when `smol_str` keeps it inline, as every id `append_item_rows`
   // makes is.
   let token = unsafe {
      let len = usize::from(*id);
      (len < size_of::<Text>())
         .then(|| std::slice::from_raw_parts(id.add(1), len))
         .and_then(|bytes| std::str::from_utf8(bytes).ok())
         .and_then(|id| id.strip_prefix(ITEM_ID))
         .and_then(|token| token.parse::<u64>().ok())
   };
   let ours = token.filter(|token| {
      CLICKS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .map
         .contains_key(token)
   });
   if let Some(token) = ours
      && let Some(rc) = gpui::alloc_rc_u64(token)
   {
      // SAFETY: `out` is the handler's return slot, which holds the tag and an
      // `Rc<dyn Fn>`.
      unsafe {
         out.write([
            usize::try_from(tag).unwrap_or_default(),
            rc as usize,
            (&raw const MENU_ACTION_VTBL) as usize,
         ]);
      }
      return out;
   }
   // SAFETY: forwards all arguments verbatim to Discord's handler.
   unsafe { select(out, handler, id, a3, s0, s1, s2, s3) }
}

/// Fills in the props, id, icon and danger color of `item`, whose variant
/// fields are set.
fn finish_item(
   syms: &MenuSymbols,
   mut item: RawMenuItem,
   props: usize,
   action: &ActionMeta,
) -> RawMenuItem {
   let label_ss = SharedString::from_str(&action.label);
   let id_str = gpui::intern_str(&format!("sunbird-msg-action-{}", action.id));
   // SAFETY: `props_new` fills `props_size` bytes at `props`, inside the item;
   // the builders take the item by value and return it through buffers that
   // fit it.
   unsafe {
      (syms.props_new)(item.as_mut_ptr().add(props), &raw const label_ss, 0, 0);

      let mut next = RawMenuItem::zeroed();
      (syms.with_id)(&raw mut next, &raw mut item, id_str.as_ptr(), id_str.len());
      let mut item = next;

      // Discord's own submenu rows carry no icon, so a child without one gets
      // none rather than the puzzle piece top-level rows fall back to.
      let icon = match (&action.icon, action.parent) {
         (None, Some(_)) => None,
         (icon, _) => map_icon(icon.as_deref()),
      };
      if let Some(icon_id) = icon {
         let mut next = RawMenuItem::zeroed();
         (syms.with_icon)(&raw mut next, &raw mut item, icon_id);
         item = next;
      }

      if action.danger
         && let Some(with_color) = syms.with_color
      {
         let mut next = RawMenuItem::zeroed();
         with_color(&raw mut next, &raw mut item, 2);
         item = next;
      }
      item
   }
}

/// A native `MenuItem::Action` with our `Rc<dyn Fn>` click handler, at the
/// offsets `sigs` decoded.
fn action_item(
   syms: &MenuSymbols,
   action: &ActionMeta,
   target: Target,
   message: Option<&MessageCopy>,
) -> Option<RawMenuItem> {
   let token = register_click(PendingClick {
      action: action.id,
      target,
      message: message.cloned(),
   });
   let rc_ptr = gpui::alloc_rc_u64(token)
      .or_else(|| (!crate::X86_CODE).then(|| gpui::pinned_rc_u64(token)))?;
   let at = &syms.layout;
   let mut item = RawMenuItem::zeroed();
   item.put(0, at.action_tag);
   item.put(at.on_click_tag, 0u64);
   item.put(at.on_click, rc_ptr);
   item.put(at.on_click + 8, &raw const MENU_ACTION_VTBL);
   Some(finish_item(syms, item, at.props, action))
}

/// The layout plugin submenus copy, with [`SUBMENU_VTBL`] set up for it.
fn submenu(ix: &crate::located::LazyIndex<'_>) -> Option<SubmenuLayout> {
   let layout = crate::located::SUBMENU
      .get(ix)
      .inspect_err(|err| log::warn!("desktop context menu: {err}, submenus show inline"))
      .ok()?;
   let build = build_submenu as *const () as usize;
   let Some(call) = (if crate::X86_CODE {
      Some(build)
   } else {
      phoenix_hook::image::sret_callee(build)
   }) else {
      log::warn!("desktop context menu: no memory for the submenu thunk, submenus show inline");
      return None;
   };
   let call = ptr::with_exposed_provenance::<c_void>(call);
   SUBMENU_VTBL.get_or_init(|| {
      RcFnVtbl {
         drop_in_place: ptr::null(),
         size: size_of::<u64>(),
         align: align_of::<u64>(),
         call_once: call,
         call_mut: call,
         call,
         extra: ptr::null(),
      }
   });
   Some(layout)
}

/// A native submenu whose builder lists `action`'s children when it opens.
fn submenu_item(
   syms: &MenuSymbols,
   submenu: &SubmenuLayout,
   action: &ActionMeta,
   target: Target,
   message: Option<&MessageCopy>,
) -> Option<RawMenuItem> {
   let vtbl = SUBMENU_VTBL.get()?;
   if submenu.props_size != syms.layout.props_size {
      return None;
   }
   let token = SUBMENUS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(PendingSubmenu {
         parent: action.id,
         target,
         message: message.cloned(),
      });
   let rc_ptr = gpui::alloc_rc_u64(token)
      .or_else(|| (!crate::X86_CODE).then(|| gpui::pinned_rc_u64(token)))?;
   let mut item = RawMenuItem::zeroed();
   item.put(0, submenu.tag);
   item.put(submenu.builder, rc_ptr);
   item.put(submenu.builder + 8, ptr::from_ref(vtbl));
   item.put(submenu.kind, submenu.kind_value);
   Some(finish_item(syms, item, submenu.props, action))
}

/// A submenu's rows as the plugin labels them now, by parent row and the id
/// of the thing the menu is on.
static LABELS: LazyLock<Mutex<MenuCache<Vec<ChoiceSpec>>>> =
   LazyLock::new(|| Mutex::new(MenuCache::new()));

/// A submenu's rows as they show: relabeled, then without those whose
/// `visible` says no, so a relabel answer still lines up with every row.
fn submenu_rows(
   children: &mut Vec<ActionMeta>,
   parent: u64,
   target: Target,
   message: Option<&MessageCopy>,
) {
   relabel(children, parent, target);
   children.retain(|child| is_action_visible(child, target, message));
}

/// Gives `children` the labels the plugin would write for the thing this menu
/// is on, so a row can read "Unfavorite" rather than "Favorite".
///
/// Discord rebuilds an open submenu as often as an open menu, so the answer
/// is kept briefly the way [`shown`] keeps its own, and the rows the plugin
/// registered stand whenever it answers nothing, answers an empty list, or
/// answers a list of another length.
fn relabel(children: &mut [ActionMeta], parent: u64, target: Target) {
   let key = MenuKey {
      action:   parent,
      target:   target.id(),
      snapshot: 0,
   };
   if matches!(target, Target::Message { .. }) {
      return;
   }
   let Some(owner) = children.first().map(|child| child.owner) else {
      return;
   };
   let now = std::time::Instant::now();
   let epoch = {
      let held = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(rows) = held.fresh(&key, now) {
         apply_relabel(children, rows);
         return;
      }
      held.epoch
   };
   // The guest call runs without the lock so another menu or worker click does
   // not wait on it.
   let fresh = ask_children(owner, parent, target);
   let rows = {
      let mut held = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(rows) = fresh {
         held.insert_if_current(epoch, key, rows.clone(), now);
         rows
      } else if let Some((cached, _)) = held.map.get(&key) {
         cached.clone()
      } else {
         return;
      }
   };
   apply_relabel(children, &rows);
}

fn apply_relabel(children: &mut [ActionMeta], rows: &[ChoiceSpec]) {
   if rows.len() != children.len() {
      return;
   }
   for (child, row) in children.iter_mut().zip(rows) {
      child.label.clone_from(&row.label);
      child.icon = match &row.icon {
         Some(IconSpec::Mana(name)) => Some(name.clone()),
         Some(IconSpec::Svg(_) | IconSpec::Url(_)) | None => None,
      };
      child.danger = row.danger;
   }
}

/// Asks whichever engine registered a submenu's rows what they should say.
/// `parent` is the row the submenu hangs off, which is how the JS registry
/// knows it, while a wasm row carries its own plugin side id.
fn ask_children(owner: Owner, parent: u64, target: Target) -> Option<Vec<ChoiceSpec>> {
   match owner {
      Owner::Wasm { action, .. } => {
         phoenix_runtime::wasm_menu_children(action, target.kind(), target.id())
      },
      Owner::Js => {
         let engine = phoenix_runtime::try_engine()?;
         crate::js::ui::menu_children(&engine, parent, target.kind(), target.id())
      },
      Owner::Tab(_) => None,
   }
}

/// A plugin submenu's builder, `fn(&self) -> Vec<MenuItem>`, which Discord
/// runs when the submenu opens.
unsafe extern "C" fn build_submenu(out: *mut RawMenuVec, data: *const u64) -> *mut RawMenuVec {
   if out.is_null() {
      return out;
   }
   // An empty `Vec<MenuItem>`'s pointer is the items' alignment. The hook
   // that registers submenus only installs once that alignment decodes.
   let align = MENU_SYMS
      .get()
      .map_or(align_of::<u64>(), |syms| syms.item_align);
   // SAFETY: Discord passes the return slot, written before anything else.
   unsafe {
      out.write(RawMenuVec {
         cap: 0,
         ptr: ptr::without_provenance_mut(align),
         len: 0,
      });
   }
   let _ = std::panic::catch_unwind(|| {
      let (Some(syms), false) = (MENU_SYMS.get(), data.is_null()) else {
         return;
      };
      // SAFETY: `data` points to the token `alloc_rc_u64` stored.
      let token = unsafe { ptr::read_unaligned(data) };
      let Some(pending) = SUBMENUS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .map
         .get(&token)
         .cloned()
      else {
         return;
      };
      let mut children: Vec<ActionMeta> = ACTIONS.read().map_or_else(
         |_| Vec::new(),
         |guard| {
            guard
               .iter()
               .filter(|child| child.parent == Some(pending.parent))
               .cloned()
               .collect()
         },
      );
      submenu_rows(
         &mut children,
         pending.parent,
         pending.target,
         pending.message.as_ref(),
      );
      for child in &children {
         if let Some(mut item) = action_item(syms, child, pending.target, pending.message.as_ref())
         {
            // SAFETY: `out` is the empty `Vec<MenuItem>` written above, grown
            // by Discord's own push.
            unsafe { syms.vec_push.push(out.cast(), item.as_mut_ptr()) };
         }
      }
   });
   out
}

/// `MessageContextMenu` on macOS, arm64
/// ([`phoenix_sigs::locate::menu::message_context_menu`]).
///
/// The builder takes `x0` input, `x1` the context the item constructors take,
/// `x2`..`x5` and `d0`, and returns `Vec<MenuItem>` through `x8`, which a
/// Rust `extern "C"` function returning a 24-byte struct does too, so the
/// detour is native. The item constructors take their result slot in `x8`
/// and are called through `image::sret_caller` thunks, so
/// [`append_plugin_actions`] calls them the x86 way.
#[cfg(arm64_desktop)]
mod arm64 {
   use std::{
      ffi::c_void,
      sync::OnceLock,
   };

   use phoenix_hook::image::{
      Image,
      sret_caller,
   };
   use phoenix_runtime::MenuTarget;

   use super::{
      MENU_SYMS,
      MenuSymbols,
      RawMenuVec,
      Target,
      VecPusher,
      active,
      append_plugin_actions,
   };

   type BuildFn = unsafe extern "C" fn(
      input: *const c_void,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
      a5: usize,
      a6: usize,
      a7: usize,
      f0: f64,
      f1: f64,
      f2: f64,
      f3: f64,
   ) -> RawMenuVec;

   static ORIG: OnceLock<BuildFn> = OnceLock::new();
   static IDS: OnceLock<(usize, usize, usize)> = OnceLock::new();

   /// Discord ids are snowflakes: a millisecond timestamp past 2015 in the top
   /// 42 bits, so anything far smaller or in the future isn't one.
   fn snowflake(value: u64) -> bool {
      (1 << 32..1 << 63).contains(&value)
   }

   pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let menu = match crate::located::MESSAGE_CONTEXT_MENU.get(ix) {
         Ok(menu) => menu,
         Err(err) => {
            log::warn!("desktop context menu: {err}, skipping");
            return;
         },
      };
      let align = match crate::located::MESSAGE_ITEM_ALIGN.get(ix) {
         Ok(align) => align,
         Err(err) => {
            log::warn!("desktop context menu: {err}, skipping");
            return;
         },
      };
      let thunks = (
         sret_caller(menu.props_new),
         sret_caller(menu.with_id),
         sret_caller(menu.with_icon),
      );
      let (Some(props_new), Some(with_id), Some(with_icon)) = thunks else {
         log::warn!("desktop context menu: no memory for the constructor thunks");
         return;
      };
      // SAFETY: runs from `prepare` before Discord's threads; `detour` has the
      // builder's arm64 signature.
      let Some(orig) = (unsafe {
         crate::hook::<BuildFn>(
            image,
            menu.build_fn,
            detour as *const () as usize,
            "desktop context menu: hook failed",
         )
      }) else {
         return;
      };
      let _ = ORIG.set(orig);
      // SAFETY: the thunks take the constructors' arguments the x86 way, result
      // slot first, and `vec_push` is plain.
      let mut syms = unsafe {
         MenuSymbols {
            orig_build:        None,
            msg_ptr_offset:    0,
            msg_id_offset:     menu.message_id_offset,
            channel_id_offset: menu.channel_id_offset,
            props_new:         std::mem::transmute::<usize, super::PropsNewFn>(props_new),
            with_id:           std::mem::transmute::<usize, super::WithIdFn>(with_id),
            with_icon:         std::mem::transmute::<usize, super::WithIconFn>(with_icon),
            with_color:        menu
               .with_color
               .and_then(sret_caller)
               .map(|func| std::mem::transmute::<usize, super::WithColorFn>(func)),
            vec_push:          VecPusher::new(menu.vec_push),
            item_align:        align,
            separator_tag:     menu.separator_tag,
            layout:            menu.layout,
            id_offset:         None,
            submenu:           super::submenu(ix),
         }
      };
      syms.id_offset = super::inline_id_offset(&syms);
      let _ = MENU_SYMS.set(syms);
      let _ = IDS.set((menu.message_id_offset, menu.channel_id_offset, menu.message));
      log::info!("desktop context menu: hooked MessageContextMenu {menu:x?}");
      super::install_target_menus(image, ix);
   }

   unsafe extern "C" fn detour(
      input: *const c_void,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
      a5: usize,
      a6: usize,
      a7: usize,
      f0: f64,
      f1: f64,
      f2: f64,
      f3: f64,
   ) -> RawMenuVec {
      let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
      let active = active(MenuTarget::Message) > 0;
      let wanted = active || crate::double_click::pending();
      // The input is consumed by the builder, so its ids are read first.
      let captured = match (IDS.get(), input.is_null(), wanted) {
         (Some(&(id_at, channel_at, message_at)), false, true) => {
            // SAFETY: `input` is the live `MessageContextMenu` input, whose
            // ids and `&Message` the builder loads from these offsets.
            let (id, channel, message) = unsafe {
               (
                  input.byte_add(id_at).cast::<u64>().read_unaligned(),
                  input.byte_add(channel_at).cast::<u64>().read_unaligned(),
                  input
                     .byte_add(message_at)
                     .cast::<*const u8>()
                     .read_unaligned(),
               )
            };
            if active && snowflake(id) && message.is_null() {
               super::lose_message(super::MessageMenu::Chat);
            }
            let json = (active && snowflake(id) && !message.is_null())
               // SAFETY: the input holds the live `&Message` the menu is for.
               .then(|| unsafe { super::remember_message(message, id, super::MessageMenu::Chat) })
               .flatten();
            (snowflake(id) && snowflake(channel)).then_some(super::Captured {
               target: Target::Message { id, channel },
               json,
            })
         },
         _ => None,
      };
      // SAFETY: forwards every register to the original builder.
      let mut out = unsafe { orig(input, a1, a2, a3, a4, a5, a6, a7, f0, f1, f2, f3) };
      if let (Some(captured), Some(syms)) = (captured, MENU_SYMS.get()) {
         let message = captured.target.id();
         if let Some(press) = crate::double_click::take_press(message)
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
               super::press_item(syms, &raw mut out, &press.item, press.window, press.app)
            }))
            .unwrap_or(false)
         {
            crate::double_click::pressed(message);
            return out;
         }
         if crate::double_click::hidden(message) {
            out.len = 0;
            return out;
         }
         if active {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
               append_plugin_actions(
                  syms,
                  &raw mut out,
                  syms.item_align,
                  captured.target,
                  captured.json.as_ref(),
               );
            }));
         }
      }
      out
   }
}

/// Finds where `with_id` stores a short id by giving one to a blank action
/// item. The id moves with the item's variant.
fn inline_id_offset(syms: &MenuSymbols) -> Option<usize> {
   const PROBE: &[u8] = b"zq";
   let mut blank = RawMenuItem::zeroed();
   blank.put(0, syms.layout.action_tag);
   let mut named = RawMenuItem::zeroed();
   // SAFETY: `with_id` reads one item and writes one into buffers that fit
   // it. A two-byte id stays inline, so `named` owns nothing to free.
   unsafe { (syms.with_id)(&raw mut named, &raw mut blank, PROBE.as_ptr(), PROBE.len()) };
   // SAFETY: `named` is `SCRATCH_CAP` bytes, which `layout.size` fits.
   let bytes = unsafe { std::slice::from_raw_parts(named.as_mut_ptr(), syms.layout.size) };
   bytes
      .windows(PROBE.len() + 1)
      .position(|window| window[0] as usize == PROBE.len() && &window[1..] == PROBE)
}

/// Runs the click handler of the item with id `id` in the menu `vec`, with
/// the click's window and app, and empties the menu so it never shows.
/// Whether it pressed.
fn press_item(
   syms: &MenuSymbols,
   vec: *mut RawMenuVec,
   id: &str,
   window: *mut c_void,
   app: *mut c_void,
) -> bool {
   type CallFn = unsafe extern "C" fn(*const u8, *const u8, *mut c_void, *mut c_void);

   let (Some(id_at), Ok(len)) = (syms.id_offset, u8::try_from(id.len())) else {
      return false;
   };
   let at = &syms.layout;
   // SAFETY: `vec` is the `Vec<MenuItem>` the builder just returned, items
   // `at.size` bytes apart.
   let items = unsafe { std::slice::from_raw_parts((*vec).ptr.cast::<u8>(), (*vec).len * at.size) };
   let Some(item) = items.chunks_exact(at.size).find(|item| {
      item.get(id_at) == Some(&len)
         && item.get(id_at + 1..id_at + 1 + id.len()) == Some(id.as_bytes())
   }) else {
      log::warn!("double click: the menu has no {id:?}");
      return false;
   };
   let word = |offset: usize| {
      item.get(offset..offset + 8).map_or(0, |bytes| {
         usize::from_le_bytes(bytes.try_into().unwrap_or_default())
      })
   };
   let (rc, vtbl) = (word(at.on_click), word(at.on_click + 8) as *const RcFnVtbl);
   if word(0) as u64 != at.action_tag || word(at.on_click_tag) != 0 || rc == 0 || vtbl.is_null() {
      return false;
   }
   // The handler takes the app behind one more pointer than the builder gets
   // it, and no event. Passing the builder's app directly segfaults.
   let mut app = app;
   // SAFETY: an `Rc<dyn Fn>` Discord built, whose value follows the two counts
   // at the vtable's alignment.
   unsafe {
      let align = (*vtbl).align.max(1);
      let value = (rc + 16usize.div_ceil(align) * align) as *const u8;
      let call = std::mem::transmute::<*const c_void, CallFn>((*vtbl).call);
      call(value, ptr::null(), window, (&raw mut app).cast());
   }
   // Discord already draws the menu it is building, so a press alone left it
   // open for a moment. An empty menu draws nothing.
   // ponytail: leaks the items (their handlers and labels), a few hundred
   // bytes per double click; drop them through Discord's `Vec<MenuItem>` drop
   // if that ever matters.
   // SAFETY: `vec` is the builder's `Vec<MenuItem>`, whose items stay allocated.
   unsafe { (*vec).len = 0 };
   true
}

#[cfg(test)]
mod tests {
   use std::time::Instant;

   use super::{
      ASKED,
      ASKED_FRESH,
      HeldMessage,
      HeldMessages,
      MENU_MESSAGE,
      MENU_MESSAGE_FRESH,
      MenuCache,
      MenuKey,
      MessageCopy,
      MessageMenu,
      Mutex,
      PoisonError,
      RawMenuVec,
      Target,
      chat_menu_message,
      lookup_once,
      menu_vec_sane,
      reuse_fresh,
      snapshot,
      stored_copy,
      stored_message_json,
   };

   fn held(id: u64, json: &str, at: Instant) -> HeldMessage {
      HeldMessage {
         id,
         at,
         json: MessageCopy::new(json.to_owned()),
      }
   }

   fn key(action: u64, target: u64, snapshot: u64) -> MenuKey {
      MenuKey {
         action,
         target,
         snapshot,
      }
   }

   fn answered(action: u64, id: u64, now: Instant) -> bool {
      let held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      held.fresh(&key(action, id, 0), now).is_some()
   }

   fn answer(action: u64, id: u64, now: Instant) {
      let mut held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      let epoch = held.epoch;
      held.insert_if_current(epoch, key(action, id, 0), true, now);
   }

   #[test]
   fn an_old_chat_copy_is_only_a_fallback() {
      // An id no other test holds.
      let id = 0x5EED_0000_0011;
      let old = Instant::now()
         .checked_sub(MENU_MESSAGE_FRESH * 2)
         .expect("the clock is past two freshness windows");
      MENU_MESSAGE
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .chat = Some(held(id, "old", old));
      assert!(chat_menu_message(id, true).is_none());
      assert_eq!(chat_menu_message(id, false).as_deref(), Some("old"));
   }

   #[test]
   fn switching_to_another_copy_of_a_message_asks_its_rows_again() {
      // An id no other test answers for.
      let (action, id) = (0x00C0_FFEE, 0x5EED_0000_0007);
      let now = Instant::now();
      let messages = Mutex::new(HeldMessages {
         chat:   Some(held(id, "before", now)),
         search: Some(held(id, "after", now)),
         last:   MessageMenu::Search,
      });
      answer(action, id, now);
      assert_eq!(
         reuse_fresh(&messages, MessageMenu::Chat, id, now).as_deref(),
         Some("before")
      );
      assert!(!answered(action, id, now));
      answer(action, id, now);
      assert!(reuse_fresh(&messages, MessageMenu::Chat, id, now).is_some());
      assert!(answered(action, id, now));
      messages
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .search = Some(held(id, "before", now));
      assert!(reuse_fresh(&messages, MessageMenu::Search, id, now).is_some());
      assert!(answered(action, id, now));
      assert!(reuse_fresh(&messages, MessageMenu::Chat, id + 1, now).is_none());
      assert!(answered(action, id, now));
   }

   #[test]
   fn an_answer_holds_for_the_copy_it_read() {
      let (action, id, now) = (0x00C0_FFF0, 0x5EED_0000_0012, Instant::now());
      let [before, after] = [snapshot("before"), snapshot("after")];
      assert!(before != after && before != 0 && after != 0);
      let mut cache = MenuCache::new();
      cache.insert_if_current(cache.epoch, key(action, id, before), true, now);
      assert_eq!(cache.fresh(&key(action, id, before), now), Some(&true));
      assert_eq!(cache.fresh(&key(action, id, after), now), None);
      assert_eq!(cache.fresh(&key(action, id, 0), now), None);
      cache.invalidate_target(id);
      assert_eq!(cache.fresh(&key(action, id, before), now), None);
   }

   #[test]
   fn a_search_menu_between_keeps_answers_for_the_chat_copy() {
      // Ids no other test answers for.
      let (action, a, b) = (0x00C0_FFF1, 0x5EED_0000_0013, 0x5EED_0000_0014);
      let now = Instant::now();
      let messages = Mutex::new(HeldMessages {
         chat:   Some(held(a, "a", now)),
         search: Some(held(b, "b", now)),
         last:   MessageMenu::Chat,
      });
      let copied = snapshot("a");
      let answered_for = |snapshot| {
         ASKED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fresh(&key(action, a, snapshot), now)
            .is_some()
      };
      {
         let mut held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
         let epoch = held.epoch;
         held.insert_if_current(epoch, key(action, a, copied), true, now);
      }
      answer(action, a, now);
      // Search on b, then chat on a again: what a's copy answered still holds,
      // what read the caches while a's copy was live doesn't.
      assert!(reuse_fresh(&messages, MessageMenu::Search, b, now).is_some());
      assert!(answered_for(copied));
      assert!(!answered_for(0));
      assert!(reuse_fresh(&messages, MessageMenu::Chat, a, now).is_some());
      assert!(answered_for(copied));
   }

   #[test]
   fn copies_and_answers_expire() {
      let (action, id) = (0x00C0_FFEF, 0x5EED_0000_0008);
      let now = Instant::now();
      let messages = Mutex::new(HeldMessages {
         chat:   Some(held(id, "json", now)),
         search: None,
         last:   MessageMenu::Chat,
      });
      answer(action, id, now);
      let half = now + MENU_MESSAGE_FRESH / 2;
      assert!(reuse_fresh(&messages, MessageMenu::Chat, id, half).is_some());
      assert!(answered(action, id, now + ASKED_FRESH / 2));
      assert!(reuse_fresh(&messages, MessageMenu::Chat, id, now + MENU_MESSAGE_FRESH).is_none());
      assert!(!answered(action, id, now + ASKED_FRESH));
   }

   #[test]
   fn failed_search_capture_keeps_the_chat_copy() {
      let (a, now) = (0x5EED_0000_0009, Instant::now());
      let mut messages = HeldMessages {
         chat:   Some(held(a, "a", now)),
         search: None,
         last:   MessageMenu::Chat,
      };
      assert_eq!(messages.fail(MessageMenu::Search), Some(a));
      assert_eq!(messages.chat.as_ref().map(|held| &*held.json), Some("a"));
      assert!(messages.live(a).is_none());
      // Failing again on the same fallback keeps the answers.
      assert_eq!(messages.fail(MessageMenu::Search), None);
      assert_eq!(messages.fail(MessageMenu::Chat), None);
   }

   #[test]
   fn another_message_s_copy_retires_the_last_one_s_answers() {
      let (a, b, now) = (0x5EED_0000_000D, 0x5EED_0000_000E, Instant::now());
      let mut messages = HeldMessages {
         chat:   Some(held(a, "a", now)),
         search: None,
         last:   MessageMenu::Chat,
      };
      // A now reads from the caches, so its answers from its copy go.
      assert_eq!(messages.activate(MessageMenu::Search, b, "b"), [
         Some(b),
         Some(a)
      ]);
      messages.search = Some(held(b, "b", now));
      // The same copy again changes nothing.
      assert_eq!(messages.activate(MessageMenu::Search, b, "b"), [None, None]);
      // A copy of the same message for the other menu retires nothing else.
      assert_eq!(messages.activate(MessageMenu::Chat, b, "b2"), [
         Some(b),
         None
      ]);
   }

   #[test]
   fn failed_capture_does_not_revive_an_older_copy() {
      let (a, b, now) = (0x5EED_0000_000A, 0x5EED_0000_000B, Instant::now());
      let mut messages = HeldMessages {
         chat:   Some(held(a, "a", now)),
         search: Some(held(b, "b", now)),
         last:   MessageMenu::Search,
      };
      // A chat capture for another message, C, fails, so B's rows lose the
      // copy they read.
      assert_eq!(messages.fail(MessageMenu::Chat), Some(b));
      assert!(messages.chat.is_none());
      assert_eq!(messages.search.as_ref().map(|held| &*held.json), Some("b"));
      assert!(messages.live(a).is_none());
      assert!(messages.live(b).is_none());
   }

   #[test]
   fn an_open_menu_looks_its_stored_message_up_at_most_twice_a_second() {
      let held = Mutex::new(None);
      let start = Instant::now();
      let frame = |id, ms, found: Option<&str>| {
         let mut looked = false;
         let at = start + std::time::Duration::from_millis(ms);
         let copy = lookup_once(&held, id, at, || {
            looked = true;
            found.map(|json| MessageCopy::new(json.to_owned()))
         });
         (looked, copy.map(|copy| copy.to_string()))
      };
      // A miss stands for the frames right after it, even once the message
      // is stored.
      assert_eq!(frame(1, 0, None), (true, None));
      assert_eq!(frame(1, 400, Some("a")), (false, None));
      // Frames don't renew it: the next one past the window reads again.
      assert_eq!(frame(1, 600, Some("a")), (true, Some("a".to_owned())));
      assert_eq!(frame(1, 1000, Some("b")), (false, Some("a".to_owned())));
      // So an edit stored while the menu stays open reaches it.
      assert_eq!(frame(1, 1100, Some("b")), (true, Some("b".to_owned())));
      // Another message is read at once.
      assert_eq!(frame(2, 1200, Some("c")), (true, Some("c".to_owned())));
   }

   #[test]
   fn a_menu_vec_is_checked_against_its_items_alignment() {
      let vec = |addr: usize, len| {
         RawMenuVec {
            cap: 4,
            ptr: std::ptr::without_provenance_mut(addr),
            len,
         }
      };
      // SAFETY: each `RawMenuVec` is a live local; only its header is read.
      let sane = |raw: RawMenuVec, align| unsafe { menu_vec_sane(&raw const raw, 0x30, align) };
      assert!(sane(vec(0x1008, 2), 8));
      // 8-aligned items take any 8-aligned buffer, 16-aligned ones don't.
      assert!(!sane(vec(0x1008, 2), 16));
      assert!(sane(vec(0x1010, 2), 16));
      // Never below a word, whatever the decoded alignment says.
      assert!(!sane(vec(0x1004, 2), 4));
      assert!(!sane(vec(0x1010, 5), 16));
      assert!(!sane(vec(0, 0), 16));
   }

   #[test]
   fn a_slow_lookup_does_not_replace_a_newer_one() {
      let held = Mutex::new(None);
      let start = Instant::now();
      let ms = |ms| start + std::time::Duration::from_millis(ms);
      // A frame reads the edited message while an older lookup still runs.
      let old = lookup_once(&held, 1, ms(0), || {
         lookup_once(&held, 1, ms(600), || {
            Some(MessageCopy::new("new".to_owned()))
         });
         Some(MessageCopy::new("old".to_owned()))
      });
      assert_eq!(old.map(|copy| copy.to_string()).as_deref(), Some("old"));
      let next = lookup_once(&held, 1, ms(700), || unreachable!());
      assert_eq!(next.map(|copy| copy.to_string()).as_deref(), Some("new"));
   }

   #[test]
   fn a_menu_without_a_stored_message_takes_no_copy() {
      let target = Target::Message {
         id:      0x7000_0000_0000_0001,
         channel: 0x7000_0000_0000_0002,
      };
      // Nothing stored: each row reads the caches itself, as a press does.
      assert!(stored_copy(target, None).is_none());
      assert_eq!(
         stored_message_json(0x7000_0000_0000_0001, 0x7000_0000_0000_0002),
         r#"{"id":"8070450532247928833","channel_id":"8070450532247928834"}"#
      );
      // A live copy, or a target that isn't a message, needs none.
      let copy = MessageCopy::new(r#"{"id":"1"}"#.to_owned());
      assert_eq!(copy.snapshot, snapshot(&copy));
      assert!(stored_copy(target, Some(&copy)).is_none());
      assert!(stored_copy(Target::User(1), None).is_none());
   }
}

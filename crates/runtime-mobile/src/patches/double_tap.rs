//! Taps on message rows for wasm plugins. A double tap's gesture runs as its
//! row in the long-press sheet, which opens hidden. A single tap is a click
//! on the message, which Discord gets when no plugin takes it.

use std::{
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

use phoenix_runtime::Gesture;
use phoenix_ui_mobile::{
   Prop,
   prop,
};
use phoenix_wire::{
   Key,
   Value,
};

use crate::patches::{
   ACTIVE,
   events,
   nodes::{
      self,
      NodeInfo,
      NodeMatch,
   },
   props::{
      self,
      PatchTarget,
   },
   targets::Target,
   worker::{
      Job,
      queue,
   },
};

/// The event hook and node watcher id, past any the JS side hands out.
pub const ID: u64 = u64::MAX;
const OWNER: &str = "wasm";
const SHEET: &str = "message.actions.root";
/// How long the hidden sheet waits for its row to be pressed.
const WINDOW: Duration = Duration::from_secs(2);

/// A tap on a row of a list, which the chat's list tells of already.
const ROW_PRESS: Key = prop!("rowPress").key();

static ON: AtomicBool = AtomicBool::new(false);
static CLICKS: AtomicBool = AtomicBool::new(false);
static LIST_PATCH: Mutex<Option<u64>> = Mutex::new(None);
static PENDING: Mutex<Option<(Gesture, Instant)>> = Mutex::new(None);

/// Turns clicks on messages on or off.
pub fn set_clicks(on: bool) {
   if on {
      ACTIVE.store(true, Ordering::Release);
   }
   CLICKS.store(on, Ordering::Release);
   queue(Job::Refresh(Target::Mark));
   queue(Job::Refresh(Target::Content));
}

/// Whether `event` may be a click on a message that a wasm plugin takes.
pub fn clicks(event: Key) -> bool {
   event == ROW_PRESS && CLICKS.load(Ordering::Acquire)
}

/// Whether a wasm plugin took the tap `event` on the row of `message`.
pub fn clicked(event: Key, message: &str) -> bool {
   clicks(event) && phoenix_runtime::wasm_message_click(message, None)
}

pub fn set(on: bool) {
   ON.store(on, Ordering::Release);
   let old = LIST_PATCH.lock().unwrap_or_else(PoisonError::into_inner).take();
   if let Some(old) = old {
      props::remove_prop_patch(old);
      events::remove_event_hook(ID);
      nodes::remove_node_watcher(ID);
   }
   if !on {
      return;
   }
   let patch = props::add_prop_patch(
      OWNER.to_owned(),
      NodeMatch::Prefix("message.content:".to_owned()),
      PatchTarget::List,
      Vec::new(),
      vec!["rowDoubleTap".to_owned()],
      false,
      false,
      None,
   );
   *LIST_PATCH.lock().unwrap_or_else(PoisonError::into_inner) = Some(patch);
   events::add_event_hook(ID, OWNER.to_owned(), prop!("rowDoubleTap").key(), true);
   nodes::add_node_watcher(ID, OWNER.to_owned(), NodeMatch::Exact(SHEET.to_owned()));
}

/// Whether a wasm plugin took a double tap on row list `node`, opening the
/// row's sheet hidden for [`sheet_opened`] to press.
pub fn tapped(node: i32, event: Key, payload: &Value, message: &str) -> bool {
   if !ON.load(Ordering::Acquire) || event != prop!("rowDoubleTap").key() {
      return false;
   }
   let Some(gesture) = phoenix_runtime::wasm_double_tap(message, None) else {
      return false;
   };
   *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Some((gesture, Instant::now()));
   props::add_prop_patch(
      OWNER.to_owned(),
      NodeMatch::Exact(SHEET.to_owned()),
      PatchTarget::Sheet,
      vec![
         (prop!("hidden"), Value::Bool(true)),
         (prop!("opacity"), Value::F64(0.0)),
         (prop!("scrimOpacity"), Value::F64(0.0)),
      ],
      Vec::new(),
      true,
      false,
      Some(WINDOW),
   );
   events::dispatch_event(node, prop!("rowLongPress").key(), payload)
}

/// Presses the pending gesture's row in the sheet that just opened, or
/// dismisses the sheet when it has no such row.
pub fn sheet_opened(info: &NodeInfo) {
   let pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner).take();
   let Some((gesture, _)) = pending.filter(|(_, at)| at.elapsed() < WINDOW) else {
      return;
   };
   let row = match gesture {
      Gesture::Reply => "message.actions.reply",
      Gesture::Edit => "message.actions.edit",
   };
   let empty = Value::Obj(Vec::new());
   if let Some(button) = nodes::find_down(info.id, &NodeMatch::Exact(row.to_owned()), 8) {
      events::dispatch_event(button, Prop::PRESS.key(), &empty);
   } else if let Some(sheet) = info.sheet {
      events::dispatch_event(sheet, prop!("dismiss").key(), &empty);
   }
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::{
      Op,
      ViewKind,
   };
   use phoenix_wire::encode_view_event;

   use super::*;
   use crate::{
      bridge::Action,
      patches::{
         Patches,
         Place,
         aids,
         worker::queued,
      },
   };

   #[test]
   fn a_tap_on_a_row_without_an_id_is_on_the_message_counted_to() {
      const MESSAGE: &str = "100000000000000001";
      let view = |id, aid: &str| {
         Op::Create {
            id,
            kind: ViewKind::View,
            props: vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))],
         }
      };
      let kids = |id, ids: &[i32]| {
         Op::Children {
            id,
            ids: ids.to_vec(),
         }
      };
      let mut patches = Patches::default();
      patches.mirror.apply(
         &[
            Op::Root { id: 1 },
            view(1, ""),
            Op::Create {
               id:    2,
               kind:  ViewKind::List,
               props: vec![(prop!("first"), Value::I32(5))],
            },
            // The second row is grouped under the first one's author and has no
            // text, so nothing in it holds an id.
            view(10, aids::MESSAGE_ROW),
            view(11, &format!("message.author:{MESSAGE}")),
            view(20, aids::MESSAGE_ROW),
            view(21, ""),
            view(30, ""),
            kids(10, &[11]),
            kids(20, &[21]),
            kids(2, &[10, 20, 30]),
            kids(1, &[2]),
         ],
         true,
      );
      CLICKS.store(true, Ordering::Release);
      let mut tap = |index| {
         let payload = Value::Obj(vec![(Prop::INDEX.key(), Value::I32(index))]);
         let action = patches.filter(&encode_view_event(2, ROW_PRESS, &payload));
         (action, queued().pop())
      };
      let mut held = |index| {
         match tap(index) {
            (Action::Drop, Some(Job::ViewEvent { place, .. })) => place,
            _ => panic!("not held for a plugin"),
         }
      };

      assert_eq!(held(5), Some(Place::Message(MESSAGE.to_owned())));
      assert_eq!(
         held(6),
         Some(Place::MessageNear {
            anchor: MESSAGE.to_owned(),
            offset: 1,
         })
      );
      assert!(
         matches!(tap(7), (Action::Pass, None)),
         "a row that is no message stays Discord's"
      );
   }
}

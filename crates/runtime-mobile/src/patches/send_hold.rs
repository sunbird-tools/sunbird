//! Holding Discord's Send, for the `send-hold` slot.
//!
//! The host times a long press only on a node that reports it, which Send does
//! while a button is in the slot. It ends the touch with the long press it
//! reports, so letting go presses nothing, whatever became of the plugin or of
//! Send by then.

use std::{
   collections::HashSet,
   mem,
   sync::atomic::Ordering,
};

use phoenix_ui_mobile::{
   Op,
   Prop,
   Props,
   get_prop,
};
use phoenix_wire::{
   Value,
   encode_view_event,
};

use crate::patches::{
   ACTIVE,
   Patches,
   patches,
   props::apply_prop_patch,
   worker::{
      Job,
      queue,
   },
};

const LONG_PRESS: &str = "longPress";

/// Puts wasm button `id` in the slot, behind the ones already there.
pub fn mount(id: u64) {
   ACTIVE.store(true, Ordering::Release);
   patches().send_holds.push(id);
   queue(Job::RefreshSendHold);
}

/// Takes wasm button `id` out of the slot, if it is there.
pub fn unmount(id: u64) {
   let mut state = patches();
   let Some(at) = state.send_holds.iter().position(|held| *held == id) else {
      return;
   };
   state.send_holds.remove(at);
   drop(state);
   queue(Job::RefreshSendHold);
}

/// Presses wasm button `id`, which took a hold on Send.
pub fn press(id: u64) -> Vec<Op> {
   phoenix_runtime::wasm_button_pressed(id);
   Vec::new()
}

fn reports(on: &[Value], event: &str) -> bool {
   on.iter()
      .any(|value| matches!(value, Value::Str(name) if name == event))
}

/// Adds the long press to `on`, or to what `props` sets it to.
fn ask(props: &mut Props, on: Option<&[Value]>) {
   apply_prop_patch(props, &Props::new(), &[LONG_PRESS.to_owned()], on);
}

impl Patches {
   /// Has each Send that can be pressed report long presses while a button is
   /// in the slot, and gives it back what Discord had it report after.
   pub(super) fn reconcile_send_hold(&mut self) -> Vec<Op> {
      let held = if self.send_holds.is_empty() {
         HashSet::new()
      } else {
         self
            .mirror
            .sends()
            .filter(|(_, on)| reports(on, "press"))
            .map(|(id, _)| id)
            .collect()
      };
      let was = mem::replace(&mut self.send_held, held);
      self
         .send_held
         .symmetric_difference(&was)
         .filter_map(|&id| {
            let on = self.mirror.send_on(id)?;
            let mut props = vec![(Prop::ON, Value::Arr(on.to_vec()))];
            if self.send_held.contains(&id) {
               ask(&mut props, Some(on));
            }
            Some(Op::Update { id, props })
         })
         .collect()
   }

   /// Whether `op` sets anew what a held Send reports.
   pub(super) fn resets_send_hold(&self, op: &Op) -> bool {
      matches!(op, Op::Update { id, props }
         if self.send_held.contains(id) && get_prop(props, Prop::ON).is_some())
   }

   /// Keeps the long press in an update that [`Self::resets_send_hold`].
   pub(super) fn keep_send_hold(&self, op: &mut Op) {
      if self.resets_send_hold(op)
         && let Op::Update { props, .. } = op
      {
         ask(props, None);
      }
   }

   /// Presses the slot's first button for a long press on `node`, when that is
   /// Send. `false` leaves the long press to Discord.
   pub(super) fn hold_send(&mut self, node: i32, frames: &mut Vec<Vec<u8>>) -> bool {
      let Some(on) = self
         .mirror
         .send_on(node)
         .filter(|_| self.mirror.is_send(node))
      else {
         return false;
      };
      if let Some(&button) = self.send_holds.first() {
         queue(Job::HoldSend(button));
         return true;
      }
      if reports(on, LONG_PRESS) {
         return false;
      }
      // The slot emptied under the touch, which was a plain press of Send to
      // Discord. The host ended it, so Discord gets that press here.
      let press = Prop::PRESS.key();
      let nothing = Value::Obj(Vec::new());
      let frame = encode_view_event(node, press, &nothing);
      self.take_view(node, press, &nothing, frame, frames);
      true
   }
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::{
      ViewKind,
      prop,
   };

   use super::*;
   use crate::{
      bridge::Action,
      patches::{
         events,
         worker::queued,
      },
   };

   const SEND: i32 = 40;

   fn on(events: &[&str]) -> (Prop, Value) {
      let events = events.iter().map(|event| Value::Str((*event).to_owned()));
      (Prop::ON, Value::Arr(events.collect()))
   }

   /// Send as Discord 359.11 creates it, or the button in its place.
   fn button(id: i32, aid: &str, events: &[&str]) -> Op {
      Op::Create {
         id,
         kind: ViewKind::View,
         props: vec![
            (Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned())),
            on(events),
            (prop!("opacity"), Value::F64(1.0)),
         ],
      }
   }

   fn update(id: i32, props: Props) -> Op {
      Op::Update { id, props }
   }

   /// What the host shows of `ops` once the slot holds `holds`.
   fn drawn(holds: &[u64], ops: Vec<Op>) -> (Patches, Option<Vec<Op>>) {
      let mut state = Patches {
         send_holds: holds.to_vec(),
         ..Patches::default()
      };
      let shown = state.rewrite(ops, false);
      (state, shown)
   }

   fn frame(event: phoenix_wire::Key) -> Vec<u8> {
      encode_view_event(SEND, event, &Value::Obj(Vec::new()))
   }

   /// The wasm buttons pressed since the last call.
   fn pressed() -> Vec<u64> {
      queued()
         .into_iter()
         .filter_map(|job| {
            match job {
               Job::HoldSend(button) => Some(button),
               _ => None,
            }
         })
         .collect()
   }

   #[test]
   fn send_reports_a_long_press_too_and_nothing_else_changes() {
      let send = button(SEND, "send", &["press"]);
      let other = button(41, "composer.gift", &["press"]);
      let (mut state, shown) = drawn(&[7], vec![send.clone(), other.clone()]);
      assert_eq!(
         shown,
         Some(vec![
            send,
            other,
            update(SEND, vec![on(&["press", "longPress"])])
         ])
      );
      assert!(state.reconcile_send_hold().is_empty(), "asked once");

      state.send_holds.clear();
      assert_eq!(state.reconcile_send_hold(), [update(SEND, vec![on(&[
         "press"
      ])])]);
      assert!(state.reconcile_send_hold().is_empty());
   }

   #[test]
   fn without_a_plugin_the_batch_stays_as_sent() {
      let (mut state, shown) = drawn(&[], vec![button(SEND, "send", &["press"])]);
      assert_eq!(shown, None);

      // A plugin turned on while Send is on screen gets it all the same.
      state.send_holds.push(7);
      assert_eq!(state.reconcile_send_hold(), [update(SEND, vec![on(&[
         "press",
         "longPress"
      ])])]);
   }

   #[test]
   fn updates_from_discord_keep_the_long_press() {
      let (mut state, _) = drawn(&[7], vec![button(SEND, "send", &["press"])]);
      let faded = (prop!("opacity"), Value::F64(0.5));
      assert_eq!(
         state.rewrite(vec![update(SEND, vec![faded.clone()])], false),
         None
      );
      assert_eq!(
         state.rewrite(
            vec![update(SEND, vec![on(&["press"]), faded.clone()])],
            false
         ),
         Some(vec![update(SEND, vec![on(&["press", "longPress"]), faded])])
      );

      // A Send turned off takes no holds either, until it is on again.
      let off = state.rewrite(vec![update(SEND, vec![on(&[])])], false);
      assert_eq!(
         off.and_then(|ops| ops.last().cloned()),
         Some(update(SEND, vec![on(&[])]))
      );
      let back = state.rewrite(vec![update(SEND, vec![on(&["press"])])], false);
      assert_eq!(
         back.and_then(|ops| ops.last().cloned()),
         Some(update(SEND, vec![on(&["press", "longPress"])]))
      );
   }

   #[test]
   fn a_send_turned_into_another_button_reports_what_discord_asked() {
      let (mut state, _) = drawn(&[7], vec![button(SEND, "send", &["press"])]);
      let renamed = update(SEND, vec![(
         Prop::ACCESSIBILITY_ID,
         Value::Str("Record Voice Message".to_owned()),
      )]);
      assert_eq!(
         state.rewrite(vec![renamed.clone()], false),
         Some(vec![renamed, update(SEND, vec![on(&["press"])])])
      );
   }

   #[test]
   fn a_new_send_with_an_old_ones_id_is_asked_again() {
      let (mut state, _) = drawn(&[7], vec![button(SEND, "send", &["press"])]);
      let again = vec![
         Op::Delete { ids: vec![SEND] },
         button(SEND, "send", &["press"]),
      ];
      let shown = state.rewrite(again, false).expect("Send is asked");
      assert_eq!(
         shown.last(),
         Some(&update(SEND, vec![on(&["press", "longPress"])]))
      );
   }

   #[test]
   fn a_hold_presses_the_button_mounted_first_and_never_sends() {
      let (mut state, _) = drawn(&[7, 9], vec![button(SEND, "send", &["press"])]);
      assert!(matches!(
         state.filter(&frame(events::LONG_PRESS)),
         Action::Drop
      ));
      assert_eq!(pressed(), [7]);

      state.send_holds.remove(0);
      assert!(matches!(
         state.filter(&frame(events::LONG_PRESS)),
         Action::Drop
      ));
      assert_eq!(pressed(), [9]);
   }

   #[test]
   fn a_press_sends_as_before() {
      let (mut state, _) = drawn(&[7], vec![button(SEND, "send", &["press"])]);
      assert!(matches!(
         state.filter(&frame(Prop::PRESS.key())),
         Action::Pass
      ));
      assert!(pressed().is_empty());
   }

   #[test]
   fn a_hold_whose_plugin_just_left_sends_once() {
      let (mut state, _) = drawn(&[7], vec![button(SEND, "send", &["press"])]);
      state.send_holds.clear();
      let Action::Replace(sent) = state.filter(&frame(events::LONG_PRESS)) else {
         panic!("Discord gets the press");
      };
      assert_eq!(sent, frame(Prop::PRESS.key()));
      assert!(pressed().is_empty());
   }

   #[test]
   fn long_presses_discord_asked_for_stay_its_own() {
      let own = button(SEND, "send", &["press", "longPress"]);
      let (mut state, _) = drawn(&[], vec![own]);
      assert!(matches!(
         state.filter(&frame(events::LONG_PRESS)),
         Action::Pass
      ));

      let voice = button(SEND, "Record Voice Message", &["press", "longPress"]);
      let (mut state, _) = drawn(&[7], vec![voice]);
      assert!(matches!(
         state.filter(&frame(events::LONG_PRESS)),
         Action::Pass
      ));
      assert!(pressed().is_empty());
   }
}

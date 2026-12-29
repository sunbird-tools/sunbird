//! `READY`, which Phoenix's gateway session applies itself and never passes
//! through the registry, and `READY_SUPPLEMENTAL`. Both are read off the
//! host's `@ws` events, where Java hands Rust each inflated gateway message.
//! [`deliver`] adds messages of our own there.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
};

use memchr::memmem;
use phoenix_runtime::gateway;
use phoenix_sigs::registry::EventId;
use phoenix_wire::{
   DispatchEvent,
   Value as Wire,
   decode_dispatch,
   edit_frames,
   encode_host_event,
};
use serde::{
   Deserialize,
   Serialize,
};
use serde_json::{
   Map,
   Value,
   value::RawValue,
};

use crate::{
   bridge::{
      self,
      Action,
      Sink,
   },
   host::Event,
};

/// Discord's gateway JSON is compact, so `READY` and `READY_SUPPLEMENTAL` hold
/// this prefix and other frames are skipped with one scan.
const READY_PREFIX: &[u8] = br#""t":"READY"#;
const SUPPLEMENTAL_TAG: &[u8] = br#""t":"READY_SUPPLEMENTAL""#;
/// What the gateway says once it goes on with a session on a new socket.
const RESUMED_TAG: &[u8] = br#""t":"RESUMED""#;

/// The arguments messages on the gateway's socket come with, which name the
/// socket.
static SOCKET: Mutex<Option<Wire>> = Mutex::new(None);

/// Keeps `args` of a gateway message without the times measured for that one.
fn note_socket(args: &Wire) {
   let Wire::Obj(fields) = args else {
      return;
   };
   let named = fields
      .iter()
      .filter(|(_, value)| matches!(value, Wire::I32(_) | Wire::Str(_)))
      .cloned()
      .collect();
   *SOCKET.lock().unwrap_or_else(PoisonError::into_inner) = Some(Wire::Obj(named));
}

/// Has Phoenix read a gateway dispatch of `event` with `data` next. It carries
/// no sequence number, so heartbeats and resumes keep Discord's.
pub fn deliver(event: &str, data: &str) {
   #[derive(Serialize)]
   struct Dispatch<'a> {
      op: u8,
      s:  Option<u64>,
      t:  &'a str,
      d:  &'a RawValue,
   }
   let socket = SOCKET
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   let number = crate::host::table().and_then(|host| host.event(Event::Ws));
   let (Some((number, socket)), Ok(data)) = (number.zip(socket), serde_json::from_str(data)) else {
      return;
   };
   let message = Dispatch {
      op: 0,
      s:  None,
      t:  event,
      d:  data,
   };
   if let Ok(body) = serde_json::to_vec(&message) {
      bridge::dispatch_deferred(encode_host_event(number, &socket, &body));
   }
}

#[derive(Deserialize)]
struct Message<'a> {
   #[serde(borrow)]
   t: Option<&'a str>,
   #[serde(borrow)]
   d: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Ready<'a> {
   #[serde(borrow)]
   user: &'a RawValue,
}

#[derive(Deserialize, Serialize)]
struct User {
   #[serde(default)]
   flags:        u64,
   #[serde(default)]
   public_flags: u64,
   #[serde(flatten)]
   rest:         Map<String, Value>,
}

fn with_staff(data: &str) -> Option<String> {
   const STAFF: u64 = 1;

   let user = serde_json::from_str::<Ready<'_>>(data).ok()?.user.get();
   let mut parsed = serde_json::from_str::<User>(user).ok()?;
   parsed.flags |= STAFF;
   parsed.public_flags |= STAFF;
   let marked = serde_json::to_string(&parsed).ok()?;

   let start = user.as_ptr().addr() - data.as_ptr().addr();
   Some([&data[..start], &marked, &data[start + user.len()..]].concat())
}

pub struct Socket;

impl Sink for Socket {
   fn ops(&self, _batch: &[u8]) -> Action {
      Action::Pass
   }

   fn dispatch(&self, frame: &[u8]) -> Action {
      static READY: OnceLock<Option<EventId>> = OnceLock::new();
      static READY_SUPPLEMENTAL: OnceLock<Option<EventId>> = OnceLock::new();

      let ready = *READY.get_or_init(|| gateway::event("READY"));
      let supplemental = *READY_SUPPLEMENTAL.get_or_init(|| gateway::event("READY_SUPPLEMENTAL"));
      // iOS has no native staff hook, so the flag rides in on READY instead.
      let staff = cfg!(target_os = "ios") && phoenix_runtime::staff_enabled();
      let want_ready = staff || ready.is_some_and(gateway::listened);
      let want_supplemental = supplemental.is_some_and(gateway::listened);
      let resumed = memmem::find(frame, RESUMED_TAG).is_some();
      if !resumed && memmem::find(frame, READY_PREFIX).is_none() {
         return Action::Pass;
      }
      let Ok(items) = decode_dispatch(frame) else {
         return Action::Pass;
      };
      // Before the host names load, the body alone tells a gateway message.
      let ws = crate::host::table().and_then(|host| host.event(Event::Ws));
      let edits = items
         .iter()
         .filter_map(|item| {
            let DispatchEvent::Host {
               event,
               ref args,
               body,
            } = item.event
            else {
               return None;
            };
            if ws.is_some_and(|number| event != number) {
               return None;
            }
            let goes_on = resumed && memmem::find(body, RESUMED_TAG).is_some();
            if goes_on || memmem::find(body, READY_PREFIX).is_some() {
               note_socket(args);
            }
            if goes_on {
               return None;
            }
            // Either one runs to megabytes, so only the one wanted is parsed.
            let is_supplemental = memmem::find(body, SUPPLEMENTAL_TAG).is_some();
            let wanted = if is_supplemental {
               want_supplemental
            } else {
               want_ready
            };
            if !wanted {
               return None;
            }
            let message = serde_json::from_slice::<Message<'_>>(body).ok()?;
            let (event, is_ready) = match message.t {
               Some("READY") => (ready?, true),
               Some("READY_SUPPLEMENTAL") => (supplemental?, false),
               _ => return None,
            };
            let data = message.d?.get();
            let intercepted = gateway::intercept_ahead(event, data);
            let marked = (is_ready && staff)
               .then(|| with_staff(intercepted.as_deref().unwrap_or(data)))
               .flatten();
            let json = marked.or(intercepted)?;
            let start = data.as_ptr().addr() - body.as_ptr().addr();
            let head = &frame[item.offset..item.offset + item.len - body.len()];
            let mut out = Vec::with_capacity(head.len() + body.len() - data.len() + json.len());
            out.extend_from_slice(head);
            out.extend_from_slice(&body[..start]);
            out.extend_from_slice(json.as_bytes());
            out.extend_from_slice(&body[start + data.len()..]);
            Some((item.offset, Some(out)))
         })
         .collect::<Vec<_>>();
      if edits.is_empty() {
         return Action::Pass;
      }
      Action::Replace(edit_frames(frame, &edits))
   }
}

#[cfg(test)]
mod tests {
   use phoenix_wire::{
      DispatchEvent,
      Key,
      Value as Wire,
      decode_dispatch,
      encode_host_event,
   };

   use super::{
      Event,
      Sink,
      Socket,
      deliver,
   };

   #[test]
   fn our_messages_come_on_the_gateways_own_socket() {
      const ID: Key = Key::new(900);
      const EVENT: Key = Key::new(901);
      const TOOK: Key = Key::new(902);
      crate::host::number_for_tests();
      let ws = crate::host::table()
         .and_then(|host| host.event(Event::Ws))
         .expect("every name has a number");
      let message = |socket, body: &str| {
         let args = Wire::Obj(vec![
            (ID, Wire::I32(socket)),
            (EVENT, Wire::Str("message".to_owned())),
            (TOOK, Wire::I64(12)),
         ]);
         encode_host_event(ws, &args, body.as_bytes())
      };
      // What `deliver` gives the guest, as the socket's id and the message.
      let delivered = || {
         deliver("MESSAGE_CREATE", r#"{"id":"5"}"#);
         let ours = |frame: &[u8]| {
            let items = decode_dispatch(frame).expect("a frame the guest can read");
            matches!(&items[0].event, DispatchEvent::Host { event, .. } if *event == ws)
         };
         crate::bridge::take_deferred_for_tests(ours)
            .iter()
            .filter_map(|frame| {
               let items = decode_dispatch(frame).expect("a frame the guest can read");
               let DispatchEvent::Host { event, args, body } = &items[0].event else {
                  panic!("a host event");
               };
               (*event == ws).then(|| (args.clone(), String::from_utf8_lossy(body).into_owned()))
            })
            .collect::<Vec<_>>()
      };
      let on = |socket| {
         Wire::Obj(vec![
            (ID, Wire::I32(socket)),
            (EVENT, Wire::Str("message".to_owned())),
         ])
      };
      let said = r#"{"op":0,"s":null,"t":"MESSAGE_CREATE","d":{"id":"5"}}"#;

      let _ = Socket.dispatch(&message(3, r#"{"t":"TYPING_START","s":2,"op":0,"d":{}}"#));
      assert!(delivered().is_empty(), "no session is known yet");
      let _ = Socket.dispatch(&message(3, r#"{"t":"READY","s":1,"op":0,"d":{}}"#));
      assert_eq!(delivered(), [(on(3), said.to_owned())]);
      let _ = Socket.dispatch(&message(8, r#"{"t":"RESUMED","s":9,"op":0,"d":{}}"#));
      assert_eq!(delivered(), [(on(8), said.to_owned())]);
   }
}

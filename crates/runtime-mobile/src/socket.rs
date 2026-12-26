//! `READY`, which Phoenix's gateway session applies itself and never passes
//! through the registry, and `READY_SUPPLEMENTAL`. Both are read off the
//! host's `@ws` events, where Java hands Rust each inflated gateway message.
//!
//! The other way, Rust hands Java each gateway message as the body of a
//! `WebSocket.sendText` call, where [`sending`] has an Identify present the
//! platform its token signed in as.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
};

use memchr::memmem;
use phoenix_runtime::gateway;
use phoenix_sigs::registry::EventId;
use phoenix_wire::{
   Dispatch,
   DispatchEvent,
   HostCall,
   Key,
   decode_dispatch,
   edit_frames,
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
   host::{
      Event,
      Field,
      Method,
   },
};

/// Discord's gateway JSON is compact, so `READY` and `READY_SUPPLEMENTAL` hold
/// this prefix and other frames are skipped with one scan.
const READY_PREFIX: &[u8] = br#""t":"READY"#;
const SUPPLEMENTAL_TAG: &[u8] = br#""t":"READY_SUPPLEMENTAL""#;
/// The message with which a socket takes up its session again.
const RESUMED_TAG: &[u8] = br#""t":"RESUMED""#;
/// What an `@ws` event is named in its frame once its socket closed or failed.
/// The frame of any other holds no such text ahead of its message.
const ENDS: [&[u8]; 2] = [b"\x06\x05\0\0\0close", b"\x06\x05\0\0\0error"];

/// Each open gateway socket which started or resumed a session: the start of
/// an `@ws` frame of it, up to the message, which [`socket_of`] reads its id
/// from. The start alone tells no socket, as it holds when its message came.
type Sockets = Vec<Vec<u8>>;

static SOCKETS: Mutex<Sockets> = Mutex::new(Vec::new());

/// A dispatch as Discord sends one, without a sequence number.
#[derive(Serialize)]
struct Delivered<'a> {
   op: u8,
   s:  Option<u64>,
   t:  &'a str,
   d:  &'a RawValue,
}

/// Hands each gateway socket a dispatch of `event` with `data` as its `d`,
/// as one more message from Discord, so a queued event runs now instead of
/// before the next one Discord sends. It carries no sequence number, so
/// heartbeats and resumes keep Discord's.
pub fn deliver(event: &str, data: &str) {
   let sockets = SOCKETS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   if sockets.is_empty() {
      return;
   }
   let Ok(data) = RawValue::from_string(data.to_owned()) else {
      return;
   };
   let Ok(message) = serde_json::to_vec(&Delivered {
      op: 0,
      s:  None,
      t:  event,
      d:  &data,
   }) else {
      return;
   };
   for mut frame in sockets {
      frame.extend_from_slice(&message);
      bridge::dispatch_deferred(frame);
   }
}

/// The host's id of the socket whose `@ws` frame starts with `head`, read
/// when it is asked for: the host's names may load after the frame came.
/// Until they do it is the first number, which the host writes ahead of all
/// others.
fn socket_of(head: &[u8], id: Option<Key>) -> Option<i32> {
   let items = decode_dispatch(head).ok()?;
   let DispatchEvent::Host {
      args: phoenix_wire::Value::Obj(fields),
      ..
   } = &items.first()?.event
   else {
      return None;
   };
   fields
      .iter()
      .filter(|(key, _)| id.is_none_or(|id| *key == id))
      .find_map(|(_, value)| value.as_i32())
}

/// Keeps `sockets` to the ones open now: one whose message among `items`
/// starts or resumes a session is, until it closes or fails.
fn note_sockets(
   sockets: &mut Sockets,
   frame: &[u8],
   items: &[Dispatch<'_>],
   ws: Option<u16>,
   id: Option<Key>,
) {
   for item in items {
      let DispatchEvent::Host { event, body, .. } = &item.event else {
         continue;
      };
      if ws.is_some_and(|number| *event != number) {
         continue;
      }
      let head = &frame[item.offset..item.offset + item.len - body.len()];
      let opens = memmem::find(body, READY_PREFIX).is_some()
         || memmem::find(body, RESUMED_TAG).is_some();
      if !opens && !ENDS.iter().any(|end| memmem::find(head, end).is_some()) {
         continue;
      }
      let socket = socket_of(head, id);
      sockets.retain(|known| socket_of(known, id) != socket);
      if opens {
         sockets.push(head.to_vec());
      }
   }
}

/// The socket which `frame`, a call to the host's sockets without a message,
/// opens or closes. No session runs on it either way, and the host tells of
/// no socket that the client closed on a dead connection.
fn ended(frame: &[u8], id: Option<Key>) -> Option<i32> {
   let call = HostCall::decode(frame).ok()?;
   call
      .body
      .is_empty()
      .then(|| call.args.field(id?)?.as_i32())?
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

/// Whether an `invoke` frame starting with `head` is a call to the host's
/// sockets.
pub fn wants(head: &[u8]) -> bool {
   crate::host::table()
      .and_then(|host| host.call(Method::WebSocketSendText))
      .zip(HostCall::target(head))
      .is_some_and(|((sockets, _), (module, _))| module == sockets)
}

/// A call to the host's sockets starting with `head`, which goes on: the ones
/// that end a socket drop it here, and a message may present a platform.
pub fn called(head: &[u8], frame: impl FnOnce() -> Vec<u8>) -> Action {
   let host = crate::host::table();
   if HostCall::target(head) == host.and_then(|host| host.call(Method::WebSocketSendText)) {
      return if crate::PRESENTS_PLATFORMS {
         sending(&frame())
      } else {
         Action::Pass
      };
   }
   let id = host.and_then(|host| host.key(Field::Id));
   if let Some(socket) = ended(&frame(), id) {
      forget(
         &mut SOCKETS.lock().unwrap_or_else(PoisonError::into_inner),
         socket,
         id,
      );
   }
   Action::Pass
}

/// Takes the socket with the host's id `socket` off `sockets`.
fn forget(sockets: &mut Sockets, socket: i32, id: Option<Key>) {
   sockets.retain(|known| socket_of(known, id) != Some(socket));
}

/// Has the Identify in `frame`, a `WebSocket.sendText` call, present the
/// platform its token signed in as: Discord ends a token which speaks as
/// another platform than its sign-in did. Every other message goes out as
/// it is, and so does an Identify of the real platform. The Identify holds
/// the token, so nothing of it is ever logged.
fn sending(frame: &[u8]) -> Action {
   // Every gateway message passes here, and only an Identify has these.
   if memmem::find(frame, br#""properties""#).is_none() {
      return Action::Pass;
   }
   let Ok(mut call) = HostCall::decode(frame) else {
      return Action::Pass;
   };
   let Ok(message) = std::str::from_utf8(&call.body) else {
      return Action::Pass;
   };
   // The client identifies an account as it brings that one to the front.
   if let Some(user) = phoenix_runtime::spoof::identifies(message) {
      crate::front::is(user);
   }
   let Some(identify) = phoenix_runtime::spoof::frame(message) else {
      return Action::Pass;
   };
   call.body = identify.into_bytes();
   Action::Replace(bridge::reencoded(frame, &call))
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
      let has_ready = memmem::find(frame, READY_PREFIX).is_some();
      let holds = |text: &[u8]| memmem::find(frame, text).is_some();
      if !has_ready && !holds(RESUMED_TAG) && !ENDS.into_iter().any(holds) {
         return Action::Pass;
      }
      let Ok(items) = decode_dispatch(frame) else {
         return Action::Pass;
      };
      // Before the host names load, the body alone tells a gateway message.
      let host = crate::host::table();
      let ws = host.and_then(|host| host.event(Event::Ws));
      note_sockets(
         &mut SOCKETS.lock().unwrap_or_else(PoisonError::into_inner),
         frame,
         &items,
         ws,
         host.and_then(|host| host.key(Field::Id)),
      );
      if !(want_ready || want_supplemental) || !has_ready {
         return Action::Pass;
      }
      let edits = items
         .iter()
         .filter_map(|item| {
            let DispatchEvent::Host { event, body, .. } = item.event else {
               return None;
            };
            if ws.is_some_and(|number| event != number) {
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
   use phoenix_wire::Value;

   use super::*;

   // As Discord 356.7 numbers them.
   const WS: u16 = 378;
   const ID: Key = Key::new(417);
   const EVENT: Key = Key::new(443);
   const DELIVERED_AT: Key = Key::new(446);

   /// A call to the host about `socket`.
   fn call(method: u16, socket: i32, rest: Vec<(Key, Value)>, body: &str) -> Vec<u8> {
      let mut args = vec![(ID, Value::I32(socket))];
      args.extend(rest);
      HostCall {
         module: 63,
         method,
         args: Value::Obj(args),
         body: body.as_bytes().to_vec(),
      }
      .encode()
   }

   /// The host's `@ws` event `name` of `socket`, which came `at`.
   fn event(socket: i32, name: &str, at: i64, body: &str) -> Vec<u8> {
      let mut frame = call(
         WS,
         socket,
         vec![
            (EVENT, Value::Str(name.to_owned())),
            (DELIVERED_AT, Value::I64(at)),
         ],
         body,
      );
      // An event is laid out like a call, as another kind.
      frame[0] = 3;
      frame
   }

   fn hear(sockets: &mut Sockets, frame: &[u8]) {
      let items = decode_dispatch(frame).unwrap();
      note_sockets(sockets, frame, &items, Some(WS), Some(ID));
   }

   fn ids(sockets: &Sockets) -> Vec<Option<i32>> {
      sockets
         .iter()
         .map(|head| socket_of(head, Some(ID)))
         .collect()
   }

   #[test]
   fn an_open_socket_stays_however_often_another_one_reconnects() {
      let mut sockets = Sockets::new();
      hear(
         &mut sockets,
         &event(1, "binary", 1, r#"{"t":"READY","s":1,"op":0,"d":{}}"#),
      );
      let supplemental = r#"{"t":"READY_SUPPLEMENTAL","s":2,"op":0,"d":{}}"#;
      hear(&mut sockets, &event(1, "binary", 2, supplemental));
      assert_eq!(ids(&sockets), [Some(1)], "one place for both messages");
      let resumed = r#"{"t":"RESUMED","s":3,"op":0,"d":{}}"#;
      for (socket, end) in (2..20).zip(["close", "error"].into_iter().cycle()) {
         hear(&mut sockets, &event(socket, "binary", 3, resumed));
         hear(
            &mut sockets,
            &event(socket, "binary", 4, r#"{"op":11,"d":"close"}"#),
         );
         assert_eq!(ids(&sockets), [Some(1), Some(socket)]);
         hear(&mut sockets, &event(socket, end, 5, ""));
         assert_eq!(ids(&sockets), [Some(1)], "{end}");
      }
   }

   #[test]
   fn a_socket_heard_before_the_names_load_is_known_after() {
      let ready = r#"{"t":"READY","s":1,"op":0,"d":{}}"#;
      let mut sockets = Sockets::new();
      let hear_unnamed = |sockets: &mut Sockets, frame: &[u8]| {
         note_sockets(sockets, frame, &decode_dispatch(frame).unwrap(), None, None);
      };
      for socket in 1..=3 {
         hear_unnamed(&mut sockets, &event(socket, "binary", 1, ready));
      }
      hear_unnamed(&mut sockets, &event(2, "close", 2, ""));
      assert_eq!(ids(&sockets), [Some(1), Some(3)]);

      let supplemental = r#"{"t":"READY_SUPPLEMENTAL","s":2,"op":0,"d":{}}"#;
      hear(&mut sockets, &event(1, "binary", 3, supplemental));
      assert_eq!(ids(&sockets), [Some(3), Some(1)], "still one place each");
      hear(&mut sockets, &event(3, "error", 4, ""));
      hear(&mut sockets, &event(1, "close", 5, ""));
      assert_eq!(ids(&sockets), []);
   }

   #[test]
   fn a_socket_the_client_closes_leaves_the_others() {
      let ready = r#"{"t":"READY","s":1,"op":0,"d":{}}"#;
      let mut sockets = Sockets::new();
      hear(&mut sockets, &event(1, "binary", 1, ready));
      for socket in 2..50 {
         hear(&mut sockets, &event(socket, "binary", 2, ready));
         let closed = ended(&call(289, socket, Vec::new(), ""), Some(ID)).unwrap();
         forget(&mut sockets, closed, Some(ID));
         assert_eq!(ids(&sockets), [Some(1)]);
      }
   }

   #[test]
   fn a_call_without_a_message_ends_a_session() {
      assert_eq!(ended(&call(289, 7, Vec::new(), ""), Some(ID)), Some(7));
      assert_eq!(ended(&call(292, 7, Vec::new(), "message"), Some(ID)), None);
      assert_eq!(ended(&call(290, 7, Vec::new(), ""), None), None);
   }
}

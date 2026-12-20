//! Gateway WebSocket frames on mobile: incoming `READY` and
//! `READY_SUPPLEMENTAL` off `@ws` events (which Phoenix's session applies
//! outside the registry), and outgoing `WebSocket.sendText` calls for
//! `phoenix.gateway.onSend`.

use std::sync::OnceLock;

use memchr::memmem;
use phoenix_runtime::gateway::{
   self,
   SendAction,
};
use phoenix_sigs::registry::EventId;
use phoenix_wire::{
   DispatchEvent,
   HostCall,
   Value as WireValue,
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

/// Whether an outgoing `invoke` frame starting with `head` is a
/// `WebSocket.sendText` call that `phoenix.gateway.onSend` hooks want to see.
pub fn wants_send(head: &[u8]) -> bool {
   gateway::has_send_hooks()
      && crate::host::table()
         .and_then(|host| host.call(Method::WebSocketSendText))
         .is_some_and(|target| HostCall::target(head) == Some(target))
}

/// Hands an outgoing `WebSocket.sendText` frame to `phoenix.gateway.onSend`
/// hooks on Android and iOS.
pub fn intercept_send(frame: &[u8]) -> Action {
   let Ok(mut call) = HostCall::decode(frame) else {
      return Action::Pass;
   };
   let (text_key, text) = if let Ok(text) = std::str::from_utf8(&call.body)
      && text.trim_start().starts_with('{')
   {
      (None, text)
   } else {
      let Some(key) = crate::host::table().and_then(|host| host.key(Field::Text)) else {
         return Action::Pass;
      };
      let Some(text) = call.args.field(key).and_then(WireValue::as_str) else {
         return Action::Pass;
      };
      if !text.trim_start().starts_with('{') {
         return Action::Pass;
      }
      (Some(key), text)
   };
   match gateway::observe_send(text) {
      SendAction::Pass => Action::Pass,
      SendAction::Drop => Action::Drop,
      SendAction::Replace(rewritten) => {
         match text_key {
            Some(text_key) => {
               if let WireValue::Obj(fields) = &mut call.args
                  && let Some((_, value)) = fields.iter_mut().find(|(key, _)| *key == text_key)
               {
                  *value = WireValue::Str(rewritten);
               }
            },
            None => call.body = rewritten.into_bytes(),
         }
         let mut encoded = call.encode();
         // Preserve the original header's reserved/call-id bytes (6..12) that
         // `HostCall::encode` zeroes.
         if let (Some(dst), Some(src)) = (encoded.get_mut(6..12), frame.get(6..12)) {
            dst.copy_from_slice(src);
         }
         Action::Replace(encoded)
      },
   }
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
      if !(want_ready || want_supplemental) || memmem::find(frame, READY_PREFIX).is_none() {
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

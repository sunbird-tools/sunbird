//! Lets a plugin put a whole message in place of the one Phoenix holds
//! ([`gateway::replace`]).
//!
//! Phoenix takes the `Message` in a `MESSAGE_UPDATE` only where the update
//! carries an edit time. Of a message never edited it takes a few fields
//! instead, which leaves its stickers. So the parse of a message to replace one
//! with reads a made-up edit time, which leaves the `Message` before Phoenix's
//! handler, or anything after it, sees one.

use std::{
   borrow::Cow,
   collections::BTreeMap,
   sync::OnceLock,
};

use phoenix_hook::{
   image::Image,
   x86,
};
use phoenix_runtime::gateway;
use phoenix_sigs::{
   GatewayEvent,
   RawStr,
   locate::message::{
      self,
      UpdateParse,
   },
};
use serde::de::IgnoredAny;
use serde_json::value::RawValue;

/// The return slot first on every platform, as [`crate::hook_sret`] takes it.
type ParseFn = unsafe extern "C" fn(*mut u8, *const GatewayEvent) -> *mut u8;

static PARSE: OnceLock<(ParseFn, UpdateParse)> = OnceLock::new();

/// The edit time a message never edited is parsed with.
const MADE_UP: &str = r#""2001-02-03T04:05:06.070809+00:00""#;
/// [`MADE_UP`] in a `Message`: microseconds since 1970 with the sign bit
/// flipped, which leaves zero for none.
const HELD: u64 = 981_173_106_070_809 + (1 << 63);

/// How far into what the parse gives the `Message` may start. It sits at 0x1b0
/// on build 101652, after the fields the update names.
const REACH: usize = 0x400;

/// Hooks the parse from [`crate::prepare`], once the registry is read and
/// before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   // The parse takes its return slot as an argument of its own there, where
   // the detour's thunk expects it in `x8`.
   if cfg!(not(x86_desktop)) {
      log::info!(
         "message replace: arm64 not supported yet, plugins can't take stickers off drawn messages"
      );
      return;
   }
   let found = crate::located::get("message::update_parse", || {
      let handler =
         gateway::original_handler("MESSAGE_UPDATE").ok_or("no MESSAGE_UPDATE handler")?;
      message::update_parse(ix, handler)
   });
   let found = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("message replace: {err}, plugins can't take stickers off drawn messages");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour has the parse's ABI
   // with its return slot first.
   if let Some(original) = unsafe {
      crate::hook_sret::<ParseFn>(
         image,
         found.func,
         parse as *const () as usize,
         "message replace",
      )
   } {
      let _ = PARSE.set((original, found));
      log::info!("message replace: {found:x?}");
   }
}

/// Whether the parse is hooked.
pub fn available() -> bool {
   PARSE.get().is_some()
}

extern "C" fn parse(out: *mut u8, event: *const GatewayEvent) -> *mut u8 {
   // The jump is written just before `PARSE` is set, all before Discord runs.
   let (original, at) = PARSE.wait();
   // SAFETY: the trampoline runs the original parse, whose arguments these are
   // or, for the made-up time, a copy of the event that outlives the call.
   let run = |event: *const GatewayEvent| unsafe { original(out, event) };
   if !gateway::replacing() {
      return run(event);
   }
   // SAFETY: the handler's event is live while the handler parses it.
   let given = unsafe { &*event };
   // SAFETY: its data is borrowed text that outlives the call.
   let data = unsafe { std::slice::from_raw_parts(given.data.ptr, given.data.len) };
   let Some((sent, text)) = std::str::from_utf8(data)
      .ok()
      .and_then(|data| Some((Sent::read(data)?, data)))
   else {
      return run(event);
   };
   // An edited message is replaced as it is.
   let Some(dated) = sent.dated(text) else {
      let parsed = run(event);
      if at.whole(out, &sent, |edited| edited != 0).is_some() {
         gateway::replaced(String::new());
      }
      return parsed;
   };
   let event_dated = GatewayEvent {
      data: RawStr {
         ptr: dated.as_ptr(),
         len: dated.len(),
      },
      ..*given
   };
   let parsed = run(&raw const event_dated);
   let Some(edited) = at.whole(out, &sent, |edited| edited == HELD) else {
      // The fields alone still name the made-up time, so they are read again
      // without. What was parsed before leaks, once: the runtime asks no more.
      return run(event);
   };
   // SAFETY: `whole` found the `Message` the parse just wrote there, which its
   // caller alone holds.
   unsafe { out.add(edited).cast::<u64>().write_unaligned(0) };
   gateway::replaced(dated);
   parsed
}

/// What tells a message in the JSON of an update.
#[derive(serde::Deserialize)]
struct Sent<'a> {
   #[serde(borrow)]
   id:               Cow<'a, str>,
   #[serde(borrow)]
   channel_id:       Cow<'a, str>,
   #[serde(default)]
   edited_timestamp: Option<IgnoredAny>,
}

impl<'a> Sent<'a> {
   fn read(data: &'a str) -> Option<Self> {
      serde_json::from_str(data).ok()
   }

   /// `data`, this message, with [`MADE_UP`] for its edit time, or `None` when
   /// it has one.
   fn dated(&self, data: &str) -> Option<String> {
      if self.edited_timestamp.is_some() {
         return None;
      }
      let mut fields = serde_json::from_str::<BTreeMap<Cow<'_, str>, &RawValue>>(data).ok()?;
      let made_up = serde_json::from_str::<&RawValue>(MADE_UP).ok()?;
      fields.insert("edited_timestamp".into(), made_up);
      serde_json::to_string(&fields).ok()
   }
}

trait Whole {
   fn whole(&self, out: *const u8, sent: &Sent<'_>, edited: impl Fn(u64) -> bool) -> Option<usize>;
   fn whole_in(
      &self,
      out: &[u8],
      id: u64,
      channel: u64,
      edited: impl Fn(u64) -> bool,
   ) -> Option<usize>;
}

impl Whole for UpdateParse {
   /// Where in what the parse gave at `out` the edit time of `sent` is, if it
   /// gave the message whole.
   fn whole(&self, out: *const u8, sent: &Sent<'_>, edited: impl Fn(u64) -> bool) -> Option<usize> {
      let end = self.id.max(self.channel_id).max(self.edited) + 8;
      // `out` is on the handler's stack, which may end before `REACH` does.
      let held = x86::read_memory(out.addr(), REACH + end)?;
      self.whole_in(
         &held,
         sent.id.parse().ok()?,
         sent.channel_id.parse().ok()?,
         edited,
      )
   }

   fn whole_in(
      &self,
      out: &[u8],
      id: u64,
      channel: u64,
      edited: impl Fn(u64) -> bool,
   ) -> Option<usize> {
      let word = |at: usize| Some(u64::from_ne_bytes(out.get(at..at + 8)?.try_into().ok()?));
      (0..=REACH).step_by(8).find_map(|start| {
         let found = word(start + self.id)? == id
            && word(start + self.channel_id)? == channel
            && edited(word(start + self.edited)?);
         found.then_some(start + self.edited)
      })
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   const AT: UpdateParse = UpdateParse {
      func:       0,
      id:         0x1E8,
      channel_id: 0x1F0,
      edited:     0x208,
   };

   #[test]
   fn only_a_message_never_edited_is_dated() {
      let dated = |edited: &str| {
         let data = format!(
            r#"{{"id":"900","channel_id":"500",{edited}"sticker_items":[{{"id":"1","n":1.50}}]}}"#
         );
         Sent::read(&data).unwrap().dated(&data)
      };
      for never in ["", r#""edited_timestamp":null,"#] {
         assert_eq!(
            dated(never).as_deref(),
            Some(
               r#"{"channel_id":"500","edited_timestamp":"2001-02-03T04:05:06.070809+00:00","id":"900","sticker_items":[{"id":"1","n":1.50}]}"#
            )
         );
      }
      assert_eq!(dated(r#""edited_timestamp":"2026-12-24T01:00:00+00:00","#), None);
   }

   #[test]
   fn finds_the_whole_message_past_the_fields_of_the_update() {
      let mut out = vec![0_u8; 0x500];
      let mut put = |at: usize, word: u64| out[at..at + 8].copy_from_slice(&word.to_ne_bytes());
      // The update names the message, its channel and its edit time too.
      for (at, word) in [(0x170, 900), (0x178, 500), (0x180, HELD)] {
         put(at, word);
      }
      for (at, word) in [(AT.id, 900), (AT.channel_id, 500), (AT.edited, HELD)] {
         put(0x1B0 + at, word);
      }
      let found = |out: &[u8], id, channel| AT.whole_in(out, id, channel, |edited| edited == HELD);
      assert_eq!(found(&out, 900, 500), Some(0x1B0 + AT.edited));
      assert_eq!(found(&out, 901, 500), None);
      assert_eq!(found(&out, 900, 501), None);
      assert_eq!(found(&out[..0x1B0 + AT.edited], 900, 500), None);
      out[0x1B0 + AT.edited] ^= 1;
      assert_eq!(found(&out, 900, 500), None);
   }
}

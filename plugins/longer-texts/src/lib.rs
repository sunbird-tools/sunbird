mod split;

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
};

use exports::sunbird::plugin::{
   discord_write_handler,
   messages_handler,
   ui_handler,
};
use split::{
   DISCORD_CHAR_LIMIT,
   MessageMeta,
   Mode,
   RateDecision,
   RateLimiter,
   SplitPart,
   build_message_body,
   char_count,
   make_nonce,
   should_retry_status,
   split_message_with_offsets,
};
use sunbird::plugin::{
   discord::{
      Interceptor,
      Method,
      Request,
      Route,
   },
   discord_write::{
      Write,
      WriteMethod,
      intercept_requests,
      send,
   },
   entities::Body,
   host::{
      current_user,
      defer,
      now,
      running_on,
      sleep,
   },
   json::{
      Kind,
      Value,
   },
   log::{
      Level,
      write,
   },
   messages::{
      SendHook,
      composer_text,
      hook_send,
      is_preview,
   },
   types::{
      Icon,
      Place,
      Platform,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      current_place,
      insert_composer,
      mount,
      toast,
   },
};
use sunbird_sdk::{
   Api,
   Slot,
};

const DEFER_SEND: u32 = 0;
const DEFER_WATCH_COMPOSER: u32 = 1;
const COMPOSER_POLL_MS: u32 = 250;
const NETWORK_RETRY_MS: u32 = 1_000;
const LONG_WAIT_TOAST_MS: u32 = 2_000;
const MAX_PACING_PASSES: usize = 5;

// Paper plane icon with split lines behind it, sized for the composer action slot.
const SEND_SPLIT_SVG: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">"##,
   r##"<path fill="#000" d="M2 5.5h8.5v2H2zm0 5h6.5v2H2zm0 5h5v2H2z "##,
   r##"M22 4 9.5 11.2l3.8 1.9L15.1 17 22 4zm-3.6 3.7-3.9 6.7-.9-2.2-1.8-.9 6.6-3.6z"/>"##,
   r##"</svg>"##,
);

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum SplitMode {
   #[choice(value = "smart", label = "Smart (paragraphs, lines, words, code blocks)")]
   Smart,
   #[choice(value = "line", label = "Lines (newlines, then words)")]
   Line,
   #[choice(value = "exact", label = "Exact (strict character slices)")]
   Exact,
}

impl SplitMode {
   const fn to_mode(self) -> Mode {
      match self {
         Self::Smart => Mode::Smart,
         Self::Line => Mode::Line,
         Self::Exact => Mode::Exact,
      }
   }
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "enabled",
      title = "Split long messages automatically",
      description = "Split outgoing messages over the character limit into consecutive parts",
      default = true
   )]
   enabled:    bool,
   #[setting(
      key = "mode",
      title = "Split mode",
      description = "How long messages are broken into parts",
      default = SplitMode::Smart
   )]
   mode:       SplitMode,
   #[setting(
      key = "maxLength",
      title = "Characters per part",
      description = "Maximum characters per message (Discord allows 2000 without Nitro)",
      min = 50.0,
      max = 2000.0,
      step = 50.0,
      default = 2000.0
   )]
   max_length: f64,
   #[setting(
      key = "delayMs",
      title = "Delay between parts (ms)",
      description = "Base pause between consecutive messages to respect Discord rate limits",
      min = 250.0,
      max = 5000.0,
      step = 50.0,
      default = 600.0
   )]
   delay_ms:   f64,
   #[setting(
      key = "maxParts",
      title = "Maximum parts",
      description = "Refuse to send a message that would split into more than this many parts",
      min = 1.0,
      max = 25.0,
      step = 1.0,
      default = 10.0
   )]
   max_parts:  f64,
   #[setting(
      key = "numbering",
      title = "Number parts",
      description = "Append (1/3), (2/3), ... to split messages",
      default = false
   )]
   numbering:  bool,
   #[setting(
      key = "showToast",
      title = "Notify on send",
      description = "Show a notice when a split message is sent",
      default = false
   )]
   show_toast: bool,
}

impl Options {
   fn max_chars(&self) -> usize {
      let value = if self.max_length.is_finite() {
         self.max_length
      } else {
         2000.0
      };
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "clamped positive integer range"
      )]
      let n = value.round().clamp(50.0, 2000.0) as usize;
      n.min(DISCORD_CHAR_LIMIT)
   }

   const fn delay(&self) -> u64 {
      let value = if self.delay_ms.is_finite() {
         self.delay_ms
      } else {
         600.0
      };
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "clamped positive integer range"
      )]
      let ms = value.round().clamp(250.0, 5000.0) as u64;
      ms
   }

   const fn part_limit(&self) -> usize {
      let value = if self.max_parts.is_finite() {
         self.max_parts
      } else {
         10.0
      };
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "clamped positive integer range"
      )]
      let n = value.round().clamp(1.0, 25.0) as usize;
      n
   }
}

struct SendJob {
   channel:            u64,
   sender:             Option<u64>,
   original_text:      String,
   parts:              Vec<SplitPart>,
   meta:               Option<MessageMeta>,
   delay_ms:           u64,
   show_toast:         bool,
   restore_on_failure: bool,
   from_button:        bool,
}

struct Hooks {
   _send:            SendHook,
   _interceptor:     Interceptor,
   button_node:      Option<Node>,
   button_mounted:   Option<Mounted>,
   last_mount_error: Option<&'static str>,
}

type DraftKey = (Option<u64>, u64);

thread_local! {
   static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
   static LIMITER: RefCell<RateLimiter> = RefCell::new(RateLimiter::new());
   static BUSY: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
   static PENDING: RefCell<HashMap<u64, SendJob>> = RefCell::new(HashMap::new());
   static SAVED_REMAINDERS: RefCell<HashMap<DraftKey, VecDeque<String>>> = RefCell::new(HashMap::new());
   static LAST_BUTTON_SENT: RefCell<HashMap<DraftKey, String>> = RefCell::new(HashMap::new());
   static MOBILE_REFUSED: RefCell<Option<(Option<u64>, String)>> = const { RefCell::new(None) };
   static NEXT_JOB: Cell<u64> = const { Cell::new(0) };
   static NEXT_NONCE: Cell<u64> = const { Cell::new(0) };
}

fn is_desktop() -> bool {
   matches!(
      running_on(),
      Platform::Windows | Platform::Linux | Platform::Macos
   )
}

fn next_nonce() -> String {
   let seq = NEXT_NONCE.get().wrapping_add(1);
   NEXT_NONCE.set(seq);
   make_nonce(now(), seq)
}

fn extract_meta(root: &Value) -> MessageMeta {
   let non_null = |key: &str| {
      root
         .get(key)
         .filter(|value| value.kind() != Kind::Null)
         .map(|value| value.to_text())
   };
   let non_empty_array = |key: &str| {
      root
         .get(key)
         .filter(|value| !value.items().is_empty())
         .map(|value| value.to_text())
   };
   let allowed_mentions = non_null("allowed_mentions");
   let allowed_mentions_follow = allowed_mentions.as_deref().and_then(|raw| {
      let copy = Value::parse(raw)?;
      let _ = copy.remove("replied_user");
      (!copy.entries().is_empty()).then(|| copy.to_text())
   });
   MessageMeta {
      flags: root.get("flags").and_then(|value| value.unsigned()),
      tts: root
         .get("tts")
         .and_then(|value| value.boolean())
         .unwrap_or(false),
      message_reference: non_null("message_reference"),
      allowed_mentions,
      allowed_mentions_follow,
      attachments: non_empty_array("attachments"),
      sticker_ids: non_empty_array("sticker_ids"),
   }
}

/// Validates and queues a split send job. Returns `true` when the job was
/// accepted and scheduled, so the caller should drop the original send.
fn queue_split(
   text: &str,
   channel: Option<u64>,
   meta: Option<MessageMeta>,
   options: &Options,
   restore_on_failure: bool,
   from_button: bool,
) -> bool {
   let Some(channel) = channel.or_else(|| current_place().channel) else {
      toast("No open channel to send split message");
      return false;
   };
   let mode = options.mode.to_mode();
   let parts = split_message_with_offsets(text, options.max_chars(), mode, options.numbering);
   if parts.is_empty() {
      return false;
   }
   let part_limit = options.part_limit();
   if parts.len() > part_limit {
      toast(&format!(
         "Message needs {} parts (max is {part_limit}). Nothing sent.",
         parts.len()
      ));
      write(
         Level::Warn,
         &format!(
            "refused message needing {} parts (maxParts={part_limit})",
            parts.len()
         ),
      );
      return false;
   }
   if !BUSY.with_borrow_mut(|busy| busy.insert(channel)) {
      toast("Still sending a split message in this channel");
      return false;
   }
   let id = NEXT_JOB.get().wrapping_add(1);
   NEXT_JOB.set(id);
   let job = SendJob {
      channel,
      sender: current_user(),
      original_text: text.to_owned(),
      parts,
      meta,
      delay_ms: options.delay(),
      show_toast: options.show_toast,
      restore_on_failure,
      from_button,
   };
   PENDING.with_borrow_mut(|pending| pending.insert(id, job));
   defer(DEFER_SEND, id);
   true
}

async fn wait_for_slot(channel: u64, base_delay_ms: u64, is_first_in_batch: bool) {
   for _ in 0..MAX_PACING_PASSES {
      let wait_ms = LIMITER.with_borrow_mut(|limiter| {
         limiter.wait_before_send(channel, now(), base_delay_ms, is_first_in_batch)
      });
      if wait_ms == 0 {
         break;
      }
      sleep(wait_ms).await;
   }
}

fn error_message(status: u16, body: &str) -> String {
   Value::parse(body)
      .and_then(|json| json.get("message")?.text())
      .unwrap_or_else(|| format!("HTTP {status}"))
}

async fn send_chunk(
   channel: u64,
   sender: Option<u64>,
   body: String,
   part_num: usize,
   total: usize,
) -> Result<(), String> {
   let path = format!("/channels/{channel}/messages");
   let mut network_retried = false;
   let mut server_retried = false;
   let mut rate_attempt = 0u32;

   loop {
      if sender.is_some() && current_user() != sender {
         return Err("Account switched while sending".to_owned());
      }
      let global_wait = LIMITER.with_borrow(|limiter| limiter.global_wait_ms(now()));
      if global_wait > 0 {
         sleep(global_wait).await;
         continue;
      }
      let request = Write {
         method: WriteMethod::Post,
         path:   path.clone(),
         body:   Some(body.clone()),
      };
      let response = match send(request).await {
         Ok(response) => response,
         Err(err) => {
            if !network_retried && matches!(err, sunbird::plugin::discord::RequestError::Network) {
               network_retried = true;
               sleep(NETWORK_RETRY_MS).await;
               continue;
            }
            return Err(format!("network error ({})", err.name()));
         },
      };

      if (200..300).contains(&response.status) {
         LIMITER.with_borrow_mut(|limiter| limiter.record_sent(channel, now()));
         return Ok(());
      }

      if response.status == 429 {
         let parsed = Value::parse(&response.body);
         let retry_after = parsed
            .as_ref()
            .and_then(|json| json.get("retry_after")?.number());
         let global = parsed
            .as_ref()
            .and_then(|json| json.get("global")?.boolean())
            .unwrap_or(false);
         let code = parsed
            .as_ref()
            .and_then(|json| json.get("code")?.unsigned());
         let decision = LIMITER.with_borrow_mut(|limiter| {
            limiter.on_rate_limited(channel, now(), retry_after, global, code, rate_attempt)
         });
         rate_attempt = rate_attempt.saturating_add(1);
         match decision {
            RateDecision::Wait(wait_ms) => {
               if wait_ms >= LONG_WAIT_TOAST_MS {
                  let secs = wait_ms.div_ceil(1_000);
                  toast(&format!(
                     "Rate limited, waiting {secs}s (part {part_num}/{total})"
                  ));
               }
               sleep(wait_ms).await;
               continue;
            },
            RateDecision::Abort(reason) => return Err(reason),
         }
      }

      if should_retry_status(response.status) && !server_retried {
         server_retried = true;
         sleep(NETWORK_RETRY_MS).await;
         continue;
      }

      return Err(error_message(response.status, &response.body));
   }
}

async fn run_job(job: SendJob) {
   let total = job.parts.len();
   let mut sent_count = 0usize;
   let mut outcome = Ok(());

   for (index, part) in job.parts.iter().enumerate() {
      if job.sender.is_some() && current_user() != job.sender {
         outcome = Err("Account switched while sending".to_owned());
         break;
      }
      wait_for_slot(job.channel, job.delay_ms, index == 0).await;
      if job.sender.is_some() && current_user() != job.sender {
         outcome = Err("Account switched while sending".to_owned());
         break;
      }
      let nonce = next_nonce();
      let payload = build_message_body(&part.text, &nonce, job.meta.as_ref(), index == 0);
      if let Err(err) = send_chunk(job.channel, job.sender, payload, index + 1, total).await {
         outcome = Err(format!("Stopped at part {} of {total}: {err}", index + 1));
         break;
      }
      sent_count = index + 1;
   }

   BUSY.with_borrow_mut(|busy| busy.remove(&job.channel));

   match outcome {
      Ok(()) => {
         if job.from_button {
            LAST_BUTTON_SENT.with_borrow_mut(|sent| {
               sent.insert((job.sender, job.channel), job.original_text);
            });
         }
         if job.show_toast {
            if total == 1 {
               toast("Sent message");
            } else {
               toast(&format!("Sent {total} parts"));
            }
         }
      },
      Err(err) => {
         let mut note = "";
         if job.restore_on_failure
            && let Some(first_unsent) = job.parts.get(sent_count)
         {
            let remainder = &job.original_text[first_unsent.start..];
            let same_account = job.sender.is_none() || current_user() == job.sender;
            let same_channel = current_place().channel == Some(job.channel);
            let empty_composer = composer_text().is_some_and(|t| t.is_empty());
            let restored = same_account
               && same_channel
               && empty_composer
               && insert_composer(remainder).is_ok();
            if restored {
               note = " (unsent text restored)";
            } else {
               SAVED_REMAINDERS.with_borrow_mut(|saved| {
                  saved
                     .entry((job.sender, job.channel))
                     .or_default()
                     .push_back(remainder.to_owned());
               });
               note = " (unsent text saved)";
            }
         }
         let message = format!("{err}{note}");
         write(Level::Warn, &message);
         toast(&message);
      },
   }
}

fn update_button_visibility() {
   let mut draft = composer_text();
   if let Some(channel) = current_place().channel {
      let key = (current_user(), channel);
      if draft.as_deref() == Some("") {
         let saved = SAVED_REMAINDERS.with_borrow(|map| map.get(&key)?.front().cloned());
         if let Some(text) = saved
            && insert_composer(&text).is_ok()
         {
            SAVED_REMAINDERS.with_borrow_mut(|map| {
               if let Some(queue) = map.get_mut(&key) {
                  queue.pop_front();
                  if queue.is_empty() {
                     map.remove(&key);
                  }
               }
            });
            toast("Restored unsent text");
            draft = Some(text);
         }
      }
      LAST_BUTTON_SENT.with_borrow_mut(|sent| {
         if let Some(previous) = sent.get(&key)
            && draft.as_deref().is_some_and(|text| text != previous.as_str())
         {
            sent.remove(&key);
         }
      });
   }
   let should_show = draft.is_some_and(|text| char_count(&text) > DISCORD_CHAR_LIMIT);
   HOOKS.with_borrow_mut(|hooks| {
      let Some(hooks) = hooks.as_mut() else {
         return;
      };
      if should_show && hooks.button_mounted.is_none() {
         if let Some(node) = &hooks.button_node {
            match mount(Slot::ComposerActions.name(), node) {
               Ok(mounted) => {
                  hooks.button_mounted = Some(mounted);
                  hooks.last_mount_error = None;
               },
               Err(err) => {
                  let name = err.name();
                  if hooks.last_mount_error != Some(name) {
                     hooks.last_mount_error = Some(name);
                     write(Level::Warn, &format!("no composer button: {name}"));
                  }
               },
            }
         }
      } else if !should_show && hooks.button_mounted.is_some() {
         hooks.button_mounted = None;
      }
   });
}

async fn watch_composer() {
   loop {
      update_button_visibility();
      sleep(COMPOSER_POLL_MS).await;
   }
}

struct LongerTexts;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [discord_write, messages],
   description: "Splits messages longer than 2000 characters into consecutive parts with rate-limit protection",
   version: "0.1.0",
   min_sunbird: "2026.12.21.2048",
   author: "suwupnil",
)]
impl Plugin for LongerTexts {
   async fn init() -> Result<(), String> {
      let button_node = match Node::create(
         0,
         &Component::Button(Button {
            label:    "Send split message".to_owned(),
            icon:     Some(Icon::Svg(SEND_SPLIT_SVG.to_owned())),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      ) {
         Ok(node) => Some(node),
         Err(err) => {
            write(Level::Warn, &format!("no composer button: {}", err.name()));
            None
         },
      };

      HOOKS.set(Some(Hooks {
         _send:            hook_send(0),
         _interceptor:     intercept_requests(0, &Route {
            method:   Some(Method::Post),
            endpoint: Api::Messages.into(),
         }),
         button_node,
         button_mounted:   None,
         last_mount_error: None,
      }));
      update_button_visibility();
      defer(DEFER_WATCH_COMPOSER, 0);
      Ok(())
   }

   fn send(_tag: u32, text: String, place: Place) -> messages_handler::Verdict {
      // On desktop, on_send runs inside the HTTP POST path where discord_request
      // also sees reply metadata, flags, and attachments. Handle directly on mobile
      // because the mobile composer blocks >2000 chars before any HTTP POST.
      if is_desktop() || is_preview() {
         return messages_handler::Verdict::Keep;
      }
      MOBILE_REFUSED.set(None);
      let options = Options::load();
      if !options.enabled || char_count(&text) <= options.max_chars() {
         return messages_handler::Verdict::Keep;
      }
      // WIT `on-send` does not yet carry reply/attachment/sticker/allowed_mentions
      // metadata, so `meta` is unavailable on mobile until the host API exposes it.
      if queue_split(&text, place.channel, None, &options, true, false) {
         messages_handler::Verdict::Drop
      } else {
         MOBILE_REFUSED.set(Some((place.channel, text)));
         messages_handler::Verdict::Keep
      }
   }

   fn discord_request(
      _tag: u32,
      request: Request,
      body: &Body,
   ) -> discord_write_handler::RequestVerdict {
      if is_preview() {
         return discord_write_handler::RequestVerdict::Keep;
      }
      let options = Options::load();
      if !options.enabled {
         return discord_write_handler::RequestVerdict::Keep;
      }
      let Some(root) = body.json() else {
         return discord_write_handler::RequestVerdict::Keep;
      };
      let Some(content) = root.get("content").and_then(|value| value.text()) else {
         return discord_write_handler::RequestVerdict::Keep;
      };
      let skipped = MOBILE_REFUSED.with_borrow_mut(|slot| {
         if slot
            .as_ref()
            .is_some_and(|(ch, text)| *ch == request.channel && *text == content)
         {
            *slot = None;
            true
         } else {
            false
         }
      });
      if skipped {
         return discord_write_handler::RequestVerdict::Keep;
      }
      if char_count(&content) <= options.max_chars() {
         return discord_write_handler::RequestVerdict::Keep;
      }
      let meta = extract_meta(&root);
      if queue_split(&content, request.channel, Some(meta), &options, true, false) {
         discord_write_handler::RequestVerdict::Drop
      } else {
         discord_write_handler::RequestVerdict::Keep
      }
   }

   async fn deferred(tag: u32, id: u64) {
      if tag == DEFER_WATCH_COMPOSER {
         watch_composer().await;
         return;
      }
      let Some(job) = PENDING.with_borrow_mut(|pending| pending.remove(&id)) else {
         return;
      };
      run_job(job).await;
   }

   async fn ui_event(_tag: u32, event: ui_handler::Event, place: Place) {
      if !matches!(event, ui_handler::Event::Press) {
         return;
      }
      let Some(target) = place.channel else {
         toast("No open channel to send split message");
         return;
      };
      // WIT `ui-handler.on-event` does not yet bundle the composer text with the
      // press event, so bracket the read with channel checks to narrow the race.
      let before = current_place().channel;
      let text = composer_text();
      let after = current_place().channel;
      if before != Some(target) || after != Some(target) {
         toast("Channel changed; nothing sent");
         return;
      }
      let Some(text) = text else {
         toast("No message box found");
         return;
      };
      if char_count(&text) <= DISCORD_CHAR_LIMIT {
         toast("Message is not over 2000 characters");
         return;
      }
      let key = (current_user(), target);
      if LAST_BUTTON_SENT.with_borrow(|sent| sent.get(&key).is_some_and(|prev| prev == &text)) {
         toast("Already sent this draft. Edit or clear the message box to send again.");
         return;
      }
      // WIT has no composer metadata API or draft-clear API yet; `meta` is None
      // and `LAST_BUTTON_SENT` prevents accidental duplicate sends of the same draft.
      let options = Options::load();
      let _ = queue_split(&text, Some(target), None, &options, false, true);
   }
}

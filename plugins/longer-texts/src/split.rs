//! Pure message splitting, JSON body encoding, and rate-limit planning.
//!
//! Kept free of SDK imports so the chunking and pacing logic compiles and runs
//! under host unit tests without a wasm target.

use std::{
   collections::{
      HashMap,
      VecDeque,
   },
   fmt::Write as _,
};

/// Discord's message length limit without Nitro, in Unicode characters.
pub const DISCORD_CHAR_LIMIT: usize = 2000;
/// Discord's per-channel send bucket window (5 requests per 5 seconds).
const WINDOW_MS: u64 = 5_000;
/// Stay one request below the 5/5s burst limit to avoid unnecessary 429s.
const WINDOW_SAFE_COUNT: usize = 4;
const WINDOW_PAD_MS: u64 = 100;
/// Extra buffer added to Discord's `retry_after` to account for clock skew.
const RETRY_PAD_MS: u64 = 150;
/// Discord error code for channel slowmode rate limits.
pub const SLOWMODE_CODE: u64 = 20_016;
const SLOWMODE_TTL_MS: u64 = 60_000;
const DEFAULT_RETRY_BASE_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;
/// Maximum sleep duration `host::sleep` accepts (1 hour).
const MAX_HOST_SLEEP_MS: u64 = 3_600_000;
pub const MAX_RETRIES: u32 = 3;
const PRUNE_THRESHOLD: usize = 64;

/// How oversized messages are split into consecutive chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
   /// Prefers paragraph, line, and word breaks and closes/reopens fenced code
   /// blocks across splits.
   Smart,
   /// Prefers line and word breaks without rewriting code block fences.
   Line,
   /// Cuts strictly on Unicode character count without trimming.
   Exact,
}

/// Optional metadata carried over from an intercepted `POST /messages` body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageMeta {
   pub flags:                   Option<u64>,
   pub tts:                     bool,
   pub message_reference:       Option<String>,
   pub allowed_mentions:        Option<String>,
   /// `allowed_mentions` without `replied_user`, kept on parts 2..N so ping
   /// suppressions (`parse`/`users`/`roles`) stay intact.
   pub allowed_mentions_follow: Option<String>,
   pub attachments:             Option<String>,
   pub sticker_ids:             Option<String>,
}

/// Outcome of handling a rate-limit response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RateDecision {
   Wait(u32),
   Abort(String),
}

#[derive(Clone, Debug)]
struct Fence {
   marker: char,
   len:    usize,
   header: String,
}

impl Fence {
   fn close(&self) -> String {
      let mut out = String::with_capacity(self.len);
      for _ in 0..self.len {
         out.push(self.marker);
      }
      out
   }

   fn reopen(&self) -> String {
      format!("{}\n", self.header)
   }
}

/// Number of Unicode scalar values, which is how Discord measures message length.
#[must_use]
pub fn char_count(text: &str) -> usize {
   text.chars().count()
}

/// A rendered message chunk paired with its starting byte offset in the source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitPart {
   pub text:  String,
   pub start: usize,
}

/// Splits `text` into consecutive messages, each at most `max_chars` Unicode
/// characters long, preserving each chunk's starting byte offset in `text`.
#[must_use]
pub fn split_message_with_offsets(
   text: &str,
   max_chars: usize,
   mode: Mode,
   number_parts: bool,
) -> Vec<SplitPart> {
   if text.is_empty() {
      return Vec::new();
   }
   let limit = max_chars.max(1);
   if char_count(text) <= limit {
      return vec![SplitPart {
         text:  text.to_owned(),
         start: 0,
      }];
   }
   if !number_parts {
      return split_raw(text, limit, mode);
   }

   // Fixed-point loop so the ` (k/N)` suffix budget matches the digit width of N.
   let mut est_total = char_count(text).div_ceil(limit).max(2);
   for _ in 0..6 {
      let suffix_width = part_suffix(est_total, est_total).chars().count();
      let Some(effective) = limit.checked_sub(suffix_width).filter(|&n| n >= 1) else {
         return split_raw(text, limit, mode);
      };
      let parts = split_raw(text, effective, mode);
      if parts.len() <= 1 {
         return parts;
      }
      let actual_width = part_suffix(parts.len(), parts.len()).chars().count();
      if actual_width <= suffix_width {
         let total = parts.len();
         return parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| {
               // Keep a closing code fence alone on its line so Discord still renders it.
               let sep = if mode == Mode::Smart && ends_with_closing_fence(&part.text) {
                  '\n'
               } else {
                  ' '
               };
               SplitPart {
                  text:  format!("{}{sep}({}/{total})", part.text, i + 1),
                  start: part.start,
               }
            })
            .collect();
      }
      est_total = parts.len();
   }
   split_raw(text, limit, mode)
}

/// Splits `text` into consecutive messages, each at most `max_chars` Unicode
/// characters long.
#[cfg(test)]
#[must_use]
pub fn split_message(text: &str, max_chars: usize, mode: Mode, number_parts: bool) -> Vec<String> {
   split_message_with_offsets(text, max_chars, mode, number_parts)
      .into_iter()
      .map(|part| part.text)
      .collect()
}

fn part_suffix(index: usize, total: usize) -> String {
   format!(" ({index}/{total})")
}

fn split_raw(text: &str, limit: usize, mode: Mode) -> Vec<SplitPart> {
   match mode {
      Mode::Exact => split_exact(text, limit),
      Mode::Line => split_boundaries(text, limit, false),
      Mode::Smart => split_boundaries(text, limit, true),
   }
}

fn split_exact(text: &str, limit: usize) -> Vec<SplitPart> {
   let mut parts = Vec::new();
   let mut rest = text;
   while !rest.is_empty() {
      let start = text.len() - rest.len();
      let cut = byte_index_at_char(rest, limit);
      parts.push(SplitPart {
         text: rest[..cut].to_owned(),
         start,
      });
      rest = &rest[cut..];
   }
   parts
}

fn byte_index_at_char(text: &str, max_chars: usize) -> usize {
   if max_chars == 0 {
      return 0;
   }
   text
      .char_indices()
      .nth(max_chars)
      .map_or(text.len(), |(idx, _)| idx)
}

/// Parses a CommonMark-style opening fence (up to 3 leading spaces, 3+ `` ` ``
/// or `~` characters). Backtick info strings may not contain backticks.
fn parse_opening_fence(line: &str) -> Option<Fence> {
   let trimmed = strip_up_to_three_spaces(line);
   let first = trimmed.chars().next()?;
   if first != '`' && first != '~' {
      return None;
   }
   let len = trimmed.bytes().take_while(|&b| b == first as u8).count();
   if len < 3 {
      return None;
   }
   let info = &trimmed[len..];
   if first == '`' && info.contains('`') {
      return None;
   }
   Some(Fence {
      marker: first,
      len,
      header: line.to_owned(),
   })
}

fn is_closing_fence(line: &str, open: &Fence) -> bool {
   let trimmed = strip_up_to_three_spaces(line);
   let count = trimmed
      .bytes()
      .take_while(|&b| b == open.marker as u8)
      .count();
   count >= open.len && trimmed[count..].trim().is_empty()
}

fn strip_up_to_three_spaces(line: &str) -> &str {
   let spaces = line.bytes().take(3).take_while(|&b| b == b' ').count();
   &line[spaces..]
}

fn ends_with_closing_fence(part: &str) -> bool {
   let last_line = part.rsplit('\n').next().unwrap_or(part);
   let last_line = last_line.strip_suffix('\r').unwrap_or(last_line);
   let trimmed = strip_up_to_three_spaces(last_line);
   let Some(first) = trimmed.chars().next() else {
      return false;
   };
   if first != '`' && first != '~' {
      return false;
   }
   let count = trimmed.bytes().take_while(|&b| b == first as u8).count();
   count >= 3 && trimmed[count..].trim().is_empty()
}

/// Walks complete lines in `slice` to update the active fenced code block.
/// If `partial_last_line` is true, an opening fence on the final line is
/// ignored so a hard cut inside `` ```python `` does not fabricate `` ```py ``.
fn advance_fence(slice: &str, fence: Option<Fence>, partial_last_line: bool) -> Option<Fence> {
   let mut state = fence;
   let mut lines = slice.split('\n').peekable();
   while let Some(raw) = lines.next() {
      let is_last = lines.peek().is_none();
      let line = raw.strip_suffix('\r').unwrap_or(raw);
      match &state {
         None if !(is_last && partial_last_line) => state = parse_opening_fence(line),
         Some(open) if is_closing_fence(line, open) => state = None,
         None | Some(_) => {},
      }
   }
   state
}

fn preserve_crlf_boundary(text: &str, cut: usize) -> usize {
   if cut > 1 && text[..cut].ends_with('\r') && text[cut..].starts_with('\n') {
      cut - 1
   } else {
      cut
   }
}

fn find_word_cut(text: &str, max_bytes: usize) -> Option<(usize, usize)> {
   let window = &text[..max_bytes];
   let (pos, ch) = window
      .char_indices()
      .rev()
      .find(|&(_, c)| c.is_whitespace() && c != '\n' && c != '\r')?;
   if pos == 0 {
      return None;
   }
   let mut skip = pos + ch.len_utf8();
   while let Some(next) = text[skip..].chars().next() {
      if next == '\n' || next == '\r' || !next.is_whitespace() {
         break;
      }
      skip += next.len_utf8();
   }
   Some((pos, skip))
}

/// Chooses the byte offset in `text` (at most `max_bytes` UTF-8 boundary) to
/// end the next chunk and the byte offset where the following chunk begins.
fn choose_cut(text: &str, max_bytes: usize, prefer_paragraphs: bool) -> (usize, usize) {
   let window = &text[..max_bytes];
   if prefer_paragraphs {
      let lf = window.rfind("\n\n").map(|pos| (pos, pos + 2));
      let crlf = window.rfind("\r\n\r\n").map(|pos| (pos, pos + 4));
      let para = match (lf, crlf) {
         (Some(a), Some(b)) => Some(if b.0 >= a.0 { b } else { a }),
         (a, b) => a.or(b),
      };
      if let Some((pos, mut skip)) = para
         && pos > 0
      {
         loop {
            if text[skip..].starts_with("\r\n") {
               skip += 2;
            } else if text[skip..].starts_with('\n') {
               skip += 1;
            } else {
               break;
            }
         }
         return (pos, skip);
      }
   }
   if let Some(pos) = window.rfind('\n')
      && pos > 0
   {
      let end = if window[..pos].ends_with('\r') {
         pos - 1
      } else {
         pos
      };
      if end > 0 {
         return (end, pos + 1);
      }
   }
   if let Some(cut) = find_word_cut(text, max_bytes) {
      return cut;
   }
   // Single unbroken token longer than the limit: hard-split at a char edge
   // without tearing a CRLF pair apart.
   let hard = preserve_crlf_boundary(text, max_bytes);
   (hard, hard)
}

/// If `text` begins with optional blank/whitespace lines followed immediately
/// by the closing fence matching `open`, returns the remainder after that
/// closing fence line.
fn strip_leading_closing_fence<'a>(text: &'a str, open: &Fence) -> Option<&'a str> {
   let mut rest = text;
   loop {
      let (first_line, after) = rest
         .find('\n')
         .map_or((rest, ""), |nl| (&rest[..nl], &rest[nl + 1..]));
      let line = first_line.strip_suffix('\r').unwrap_or(first_line);
      if is_closing_fence(line, open) {
         return Some(after);
      }
      if !line.trim().is_empty() || !rest.contains('\n') {
         return None;
      }
      rest = after;
   }
}

/// If `slice` ends on an opening fence line (with no body lines yet), returns
/// the `(end, next)` cut just before that opening fence line, or `None` when
/// the opening fence begins `slice`.
fn cut_before_trailing_opening_fence(slice: &str, prior: Option<&Fence>) -> Option<(usize, usize)> {
   if !ends_with_opening_fence(slice, prior) {
      return None;
   }
   let (head, _) = slice.rsplit_once('\n')?;
   let end = head.strip_suffix('\r').map_or(head.len(), str::len);
   (end > 0).then_some((end, head.len() + 1))
}

fn ends_with_opening_fence(slice: &str, prior: Option<&Fence>) -> bool {
   if prior.is_some() {
      return false;
   }
   let last_line = slice.rsplit('\n').next().unwrap_or(slice);
   let last_line = last_line.strip_suffix('\r').unwrap_or(last_line);
   let before_last = slice.rsplit_once('\n').map_or("", |(head, _)| head);
   advance_fence(before_last, None, false).is_none() && parse_opening_fence(last_line).is_some()
}

fn choose_word_or_hard_cut(text: &str, max_bytes: usize) -> (usize, usize) {
   if let Some(cut) = find_word_cut(text, max_bytes) {
      return cut;
   }
   let hard = preserve_crlf_boundary(text, max_bytes);
   (hard, hard)
}

fn close_fence_for(slice: &str, fence: &Fence) -> String {
   let suffix = fence.close();
   if slice.ends_with('\n') {
      suffix
   } else {
      format!("\n{suffix}")
   }
}

fn adjust_opening_fence_cut(
   rest: &str,
   limit_bytes: usize,
   prior: Option<&Fence>,
   cut: &mut usize,
   next: &mut usize,
) {
   if !ends_with_opening_fence(&rest[..*cut], prior) {
      return;
   }
   if let Some((bc, bn)) = cut_before_trailing_opening_fence(&rest[..*cut], prior) {
      *cut = bc;
      *next = bn;
   } else {
      let (wc, wn) = choose_word_or_hard_cut(rest, limit_bytes);
      if wc > *cut {
         *cut = wc;
         *next = wn;
      }
   }
}

struct SliceCut<'a> {
   cut:        usize,
   next:       usize,
   next_fence: Option<Fence>,
   rest:       &'a str,
}

fn closing_for_cut(
   state: &mut SliceCut<'_>,
   limit: usize,
   prefix_chars: usize,
   usable_prefix: &str,
   fence: Option<&Fence>,
) -> Option<String> {
   let rest = state.rest;
   if !usable_prefix.is_empty() {
      return state
         .next_fence
         .as_ref()
         .map(|f| close_fence_for(&rest[..state.cut], f));
   }
   let closing_chars = state
      .next_fence
      .as_ref()
      .map(|f| char_count(&close_fence_for(&rest[..state.cut], f)))?;
   if closing_chars >= limit {
      return None;
   }
   if prefix_chars + char_count(&rest[..state.cut]) + closing_chars > limit {
      let tighter_bytes = byte_index_at_char(rest, limit - prefix_chars - closing_chars);
      let (mut c, mut n) = choose_cut(rest, tighter_bytes, true);
      if c > 0 {
         adjust_opening_fence_cut(rest, tighter_bytes, fence, &mut c, &mut n);
         state.cut = c;
         state.next = n;
         let ends_line = rest[state.cut..].is_empty() || rest[state.cut..].starts_with(['\n', '\r']);
         state.next_fence = advance_fence(&rest[..state.cut], fence.cloned(), !ends_line);
      }
   }
   state
      .next_fence
      .as_ref()
      .map(|nf| close_fence_for(&rest[..state.cut], nf))
}

fn split_boundaries(text: &str, limit: usize, smart: bool) -> Vec<SplitPart> {
   let mut parts = Vec::new();
   let mut rest = text;
   let mut fence: Option<Fence> = None;

   while !rest.is_empty() {
      if smart
         && let Some(open) = &fence
         && let Some(after_close) = strip_leading_closing_fence(rest, open)
      {
         fence = None;
         rest = after_close;
         continue;
      }

      let start = text.len() - rest.len();
      let reopen = if smart {
         fence.as_ref().map_or_default(Fence::reopen)
      } else {
         String::new()
      };
      let close_reserve = if smart {
         fence.as_ref().map_or(0, |f| f.len + 1)
      } else {
         0
      };
      let usable_prefix = if char_count(&reopen) + close_reserve < limit {
         reopen.as_str()
      } else {
         ""
      };
      let prefix_chars = char_count(usable_prefix);

      if prefix_chars + char_count(rest) <= limit {
         let chunk = if usable_prefix.is_empty() {
            rest.to_owned()
         } else {
            format!("{usable_prefix}{rest}")
         };
         parts.push(SplitPart { text: chunk, start });
         break;
      }

      let max_bytes =
         byte_index_at_char(rest, limit.saturating_sub(prefix_chars + close_reserve).max(1));
      let (mut cut, mut next) = choose_cut(rest, max_bytes, smart);
      if cut == 0 {
         cut = max_bytes.max(rest.chars().next().map_or(0, char::len_utf8));
         next = cut;
      }
      if smart {
         adjust_opening_fence_cut(rest, max_bytes, fence.as_ref(), &mut cut, &mut next);
      }

      let cut_ends_line = rest[cut..].is_empty() || rest[cut..].starts_with(['\n', '\r']);
      let mut state = SliceCut {
         cut,
         next,
         next_fence: smart.then(|| advance_fence(&rest[..cut], fence.clone(), !cut_ends_line)).flatten(),
         rest,
      };
      let close_text = smart.then(|| {
         closing_for_cut(&mut state, limit, prefix_chars, usable_prefix, fence.as_ref())
      }).flatten();

      let slice = &rest[..state.cut];
      let close_chars = close_text.as_deref().map_or(0, char_count);
      // Avoid emitting an empty opening fence when limit cannot hold body + close fence.
      let bare_opening = smart
         && close_text.is_some()
         && ends_with_opening_fence(slice.trim_end(), fence.as_ref());
      if bare_opening || prefix_chars + char_count(slice) + close_chars > limit {
         let exact_cut = preserve_crlf_boundary(
            rest,
            byte_index_at_char(rest, limit).max(rest.chars().next().map_or(0, char::len_utf8)),
         );
         let exact_ends_line =
            rest[exact_cut..].is_empty() || rest[exact_cut..].starts_with(['\n', '\r']);
         parts.push(SplitPart {
            text: rest[..exact_cut].to_owned(),
            start,
         });
         fence = smart.then(|| advance_fence(&rest[..exact_cut], fence, !exact_ends_line)).flatten();
         rest = &rest[exact_cut..];
         continue;
      }

      let after_fence = smart.then(|| advance_fence(&rest[state.cut..state.next], state.next_fence, false)).flatten();
      if smart && !usable_prefix.is_empty() && close_text.is_some() && slice.trim().is_empty() {
         fence = after_fence;
         rest = &rest[state.next..];
         continue;
      }

      let mut chunk = String::with_capacity(usable_prefix.len() + slice.len() + close_chars);
      chunk.push_str(usable_prefix);
      chunk.push_str(slice);
      if let Some(closing) = close_text {
         chunk.push_str(&closing);
      }
      fence = after_fence;
      if !chunk.is_empty() {
         parts.push(SplitPart { text: chunk, start });
      }
      rest = &rest[state.next..];
   }

   parts
}

/// Escapes `text` as an RFC 8259 JSON string literal including quotes.
#[must_use]
pub fn json_string(text: &str) -> String {
   let mut out = String::with_capacity(text.len() + 2);
   out.push('"');
   for ch in text.chars() {
      match ch {
         '"' => out.push_str("\\\""),
         '\\' => out.push_str("\\\\"),
         '\x08' => out.push_str("\\b"),
         '\x0c' => out.push_str("\\f"),
         '\n' => out.push_str("\\n"),
         '\r' => out.push_str("\\r"),
         '\t' => out.push_str("\\t"),
         c if (c as u32) < 0x20 => {
            let _ = write!(out, "\\u{:04x}", c as u32);
         },
         c => out.push(c),
      }
   }
   out.push('"');
   out
}

/// Generates a unique numeric nonce (<= 25 chars) for `enforce_nonce`.
#[must_use]
pub fn make_nonce(now_ms: u64, seq: u64) -> String {
   let now_part = now_ms % 10_000_000_000_000_000_000;
   let suffix = seq % 1_000_000;
   format!("{now_part}{suffix:06}")
}

/// Builds the JSON payload for `POST /channels/{channel}/messages`.
#[must_use]
pub fn build_message_body(
   content: &str,
   nonce: &str,
   meta: Option<&MessageMeta>,
   first: bool,
) -> String {
   let mut out = String::with_capacity(content.len() + 96);
   out.push_str("{\"content\":");
   out.push_str(&json_string(content));
   out.push_str(",\"nonce\":");
   out.push_str(&json_string(nonce));
   out.push_str(",\"enforce_nonce\":true");
   if let Some(meta) = meta {
      if let Some(flags) = meta.flags
         && flags != 0
      {
         out.push_str(",\"flags\":");
         out.push_str(&flags.to_string());
      }
      if meta.tts {
         out.push_str(",\"tts\":true");
      }
      if first {
         if let Some(reference) = &meta.message_reference {
            out.push_str(",\"message_reference\":");
            out.push_str(reference);
         }
         if let Some(mentions) = &meta.allowed_mentions {
            out.push_str(",\"allowed_mentions\":");
            out.push_str(mentions);
         }
         if let Some(attachments) = &meta.attachments {
            out.push_str(",\"attachments\":");
            out.push_str(attachments);
         }
         if let Some(stickers) = &meta.sticker_ids {
            out.push_str(",\"sticker_ids\":");
            out.push_str(stickers);
         }
      } else if let Some(mentions) = &meta.allowed_mentions_follow {
         out.push_str(",\"allowed_mentions\":");
         out.push_str(mentions);
      }
   }
   out.push('}');
   out
}

/// Returns whether a non-429 HTTP status is safe to retry once (with
/// `enforce_nonce` preventing duplicates).
#[must_use]
pub const fn should_retry_status(status: u16) -> bool {
   matches!(status, 500 | 502 | 503 | 504)
}

#[derive(Default)]
struct ChannelBucket {
   sent_at:        VecDeque<u64>,
   /// Latest successful send time, kept outside `sent_at` so slowmode still
   /// sees it after the 5s burst window expires.
   last_sent_at:   Option<u64>,
   cooldown_until: u64,
   /// Learned slowmode spacing `(gap_ms, expires_at_ms)`.
   slowmode:       Option<(u64, u64)>,
}

impl ChannelBucket {
   fn prune(&mut self, now_ms: u64) {
      while let Some(&front) = self.sent_at.front() {
         if now_ms.saturating_sub(front) >= WINDOW_MS {
            self.sent_at.pop_front();
         } else {
            break;
         }
      }
      if let Some((_, expires_at)) = self.slowmode
         && now_ms >= expires_at
      {
         self.slowmode = None;
      }
   }

   fn is_idle(&self, now_ms: u64) -> bool {
      self.sent_at.is_empty() && self.cooldown_until <= now_ms && self.slowmode.is_none()
   }
}

/// Per-channel sliding-window and cooldown rate limiter for message sends.
#[derive(Default)]
pub struct RateLimiter {
   channels:              HashMap<u64, ChannelBucket>,
   global_cooldown_until: u64,
}

impl RateLimiter {
   #[must_use]
   pub fn new() -> Self {
      Self::default()
   }

   /// Returns how many milliseconds remain on a global 429 cooldown.
   #[must_use]
   pub const fn global_wait_ms(&self, now_ms: u64) -> u32 {
      clamp_sleep_ms(self.global_cooldown_until.saturating_sub(now_ms))
   }

   /// Computes how many milliseconds to wait before sending the next chunk in
   /// `channel`. Returns `0` when it is safe to send immediately.
   pub fn wait_before_send(
      &mut self,
      channel: u64,
      now_ms: u64,
      base_delay_ms: u64,
      is_first_in_batch: bool,
   ) -> u32 {
      let mut target = now_ms.max(self.global_cooldown_until);
      if let Some(bucket) = self.channels.get_mut(&channel) {
         bucket.prune(now_ms);
         target = target.max(bucket.cooldown_until);
         if let Some(last_sent) = bucket.last_sent_at {
            if !is_first_in_batch {
               target = target.max(last_sent.saturating_add(base_delay_ms));
            }
            if let Some((gap_ms, _)) = bucket.slowmode {
               target = target.max(last_sent.saturating_add(gap_ms));
            }
         }
         if bucket.sent_at.len() >= WINDOW_SAFE_COUNT {
            let idx = bucket.sent_at.len() - WINDOW_SAFE_COUNT;
            let oldest = bucket.sent_at[idx];
            target = target.max(oldest.saturating_add(WINDOW_MS + WINDOW_PAD_MS));
         }
      }
      clamp_sleep_ms(target.saturating_sub(now_ms))
   }

   /// Records a successful send in `channel` at `now_ms`.
   pub fn record_sent(&mut self, channel: u64, now_ms: u64) {
      let bucket = self.channels.entry(channel).or_default();
      bucket.prune(now_ms);
      bucket.sent_at.push_back(now_ms);
      bucket.last_sent_at = Some(bucket.last_sent_at.map_or(now_ms, |prev| prev.max(now_ms)));
      if self.channels.len() > PRUNE_THRESHOLD {
         self.channels.retain(|_, b| {
            b.prune(now_ms);
            !b.is_idle(now_ms)
         });
      }
   }

   /// Updates cooldowns after an HTTP 429 and returns whether to wait or abort.
   pub fn on_rate_limited(
      &mut self,
      channel: u64,
      now_ms: u64,
      retry_after_secs: Option<f64>,
      global: bool,
      code: Option<u64>,
      attempt: u32,
   ) -> RateDecision {
      const MAX_SLOWMODE_WAIT_SECS: f64 = 15.0;
      const MAX_RETRY_WAIT_SECS: f64 = 60.0;
      const MAX_DISPLAY_SECS: f64 = 1e18;

      let valid_secs = retry_after_secs.filter(|s| s.is_finite() && *s >= 0.0);
      let wait_ms = if let Some(secs) = valid_secs {
         let raw_ms = (secs * 1000.0).ceil();
         #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped non-negative finite float"
         )]
         {
            raw_ms.min(f64::from(u32::MAX)) as u64 + RETRY_PAD_MS
         }
      } else {
         let shift = attempt.min(5);
         DEFAULT_RETRY_BASE_MS
            .saturating_mul(1u64 << shift)
            .min(MAX_BACKOFF_MS)
      };

      // Always record cooldowns before deciding whether this job aborts so later
      // jobs in the same channel or across channels still respect the 429.
      let cooldown_ms = wait_ms.min(MAX_HOST_SLEEP_MS);
      let until = now_ms.saturating_add(cooldown_ms);
      let bucket = self.channels.entry(channel).or_default();
      bucket.cooldown_until = bucket.cooldown_until.max(until);
      if code == Some(SLOWMODE_CODE) && valid_secs.is_some() {
         bucket.slowmode = Some((cooldown_ms, now_ms.saturating_add(SLOWMODE_TTL_MS)));
      }
      if global {
         self.global_cooldown_until = self.global_cooldown_until.max(until);
      }

      if attempt >= MAX_RETRIES {
         return RateDecision::Abort("HTTP 429".to_owned());
      }
      if let Some(secs) = valid_secs {
         if code == Some(SLOWMODE_CODE) && secs > MAX_SLOWMODE_WAIT_SECS {
            return RateDecision::Abort(if secs > MAX_DISPLAY_SECS {
               "Slowmode active".to_owned()
            } else {
               #[expect(
                  clippy::cast_possible_truncation,
                  clippy::cast_sign_loss,
                  reason = "bounded to MAX_DISPLAY_SECS"
               )]
               let display = secs.ceil() as u64;
               format!("Slowmode active ({display}s wait)")
            });
         }
         if code != Some(SLOWMODE_CODE) && secs > MAX_RETRY_WAIT_SECS {
            return RateDecision::Abort(if secs > MAX_DISPLAY_SECS {
               "Rate limited for too long".to_owned()
            } else {
               #[expect(
                  clippy::cast_possible_truncation,
                  clippy::cast_sign_loss,
                  reason = "bounded to MAX_DISPLAY_SECS"
               )]
               let display = secs.ceil() as u64;
               format!("Rate limited for {display}s")
            });
         }
      }
      RateDecision::Wait(clamp_sleep_ms(wait_ms))
   }
}

const fn clamp_sleep_ms(ms: u64) -> u32 {
   let capped = if ms > MAX_HOST_SLEEP_MS {
      MAX_HOST_SLEEP_MS
   } else {
      ms
   };
   #[expect(
      clippy::cast_possible_truncation,
      reason = "capped at MAX_HOST_SLEEP_MS (3_600_000), fits in u32"
   )]
   {
      capped as u32
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn short_and_empty_messages() {
      assert_eq!(split_message("", 2000, Mode::Smart, false), Vec::<String>::new());
      assert_eq!(split_message("hello", 2000, Mode::Smart, true), vec!["hello"]);
      let exact = "a".repeat(2000);
      assert_eq!(split_message(&exact, 2000, Mode::Smart, false), vec![exact]);
   }

   #[test]
   fn exact_mode_preserves_every_char_and_unicode() {
      let text = "é🙂中".repeat(5); // 15 chars, many more bytes
      let parts = split_message(&text, 6, Mode::Exact, false);
      assert_eq!(parts.len(), 3);
      assert_eq!(char_count(&parts[0]), 6);
      assert_eq!(char_count(&parts[1]), 6);
      assert_eq!(char_count(&parts[2]), 3);
      assert_eq!(parts.concat(), text);
   }

   #[test]
   fn smart_prefers_paragraphs_then_lines_then_words() {
      let text = "alpha beta\n\ngamma delta\nepsilon zeta";
      let parts = split_message(text, 15, Mode::Smart, false);
      assert_eq!(parts, vec!["alpha beta", "gamma delta", "epsilon zeta"]);
   }

   #[test]
   fn line_mode_splits_on_newlines_before_words() {
      let text = "first line\nsecond line\nthird";
      let parts = split_message(text, 12, Mode::Line, false);
      assert_eq!(parts, vec!["first line", "second line", "third"]);
   }

   #[test]
   fn hard_splits_unbroken_token() {
      let text = "x".repeat(55);
      let parts = split_message(&text, 20, Mode::Smart, false);
      assert_eq!(parts.iter().map(|p| char_count(p)).collect::<Vec<_>>(), vec![20, 20, 15]);
      assert_eq!(parts.concat(), text);
   }

   #[test]
   fn closes_and_reopens_fenced_code_blocks() {
      let code = "```rust\nfn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n```";
      let parts = split_message(code, 28, Mode::Smart, false);
      assert!(parts.len() >= 2);
      for part in &parts {
         assert!(
            char_count(part) <= 28,
            "chunk exceeded limit: {} chars in {part:?}",
            char_count(part)
         );
         assert!(part.starts_with("```rust\n"), "missing opening fence: {part:?}");
         assert!(part.ends_with("```"), "missing closing fence: {part:?}");
      }
   }

   #[test]
   fn numbering_fits_within_limit_and_converges() {
      let text = (0..12).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
      let parts = split_message(&text, 20, Mode::Smart, true);
      let total = parts.len();
      assert!(total > 2);
      for (i, part) in parts.iter().enumerate() {
         assert!(
            char_count(part) <= 20,
            "numbered chunk over limit: {} in {part:?}",
            char_count(part)
         );
         assert!(part.ends_with(&format!(" ({}/{total})", i + 1)));
      }
   }

   #[test]
   fn numbering_handles_tiny_limit_without_panic() {
      let parts = split_message("abcdef", 3, Mode::Exact, true);
      assert_eq!(parts, vec!["abc", "def"]);
   }

   #[test]
   fn tilde_code_fence_and_tiny_limit_terminate() {
      let text = "~~~~python\nprint('hello world')\nprint('goodbye world')\n~~~~";
      let parts = split_message(text, 24, Mode::Smart, false);
      assert_ne!(parts, Vec::<String>::new());
      for part in &parts {
         assert!(char_count(part) <= 24);
      }
      let tiny = split_message("```rust\nhello\n```", 6, Mode::Smart, false);
      assert_ne!(tiny, Vec::<String>::new());
      for part in &tiny {
         assert!(char_count(part) <= 6);
      }
   }

   #[test]
   fn json_body_escapes_and_places_metadata_correctly() {
      let meta = MessageMeta {
         flags:                   Some(4096),
         tts:                     true,
         message_reference:       Some("{\"message_id\":\"42\"}".to_owned()),
         allowed_mentions:        Some("{\"replied_user\":false,\"parse\":[]}".to_owned()),
         allowed_mentions_follow: Some("{\"parse\":[]}".to_owned()),
         attachments:             Some("[{\"id\":\"0\"}]".to_owned()),
         sticker_ids:             None,
      };
      let first = build_message_body("a\"b\\c\n\t\x01", "123", Some(&meta), true);
      assert!(first.contains("\"content\":\"a\\\"b\\\\c\\n\\t\\u0001\""));
      assert!(first.contains("\"nonce\":\"123\",\"enforce_nonce\":true"));
      assert!(first.contains("\"flags\":4096"));
      assert!(first.contains("\"tts\":true"));
      assert!(first.contains("\"message_reference\":{\"message_id\":\"42\"}"));
      assert!(first.contains("\"allowed_mentions\":{\"replied_user\":false,\"parse\":[]}"));
      assert!(first.contains("\"attachments\":[{\"id\":\"0\"}]"));

      let second = build_message_body("part2", "124", Some(&meta), false);
      assert!(second.contains("\"flags\":4096"));
      assert!(second.contains("\"tts\":true"));
      assert!(!second.contains("message_reference"));
      assert!(second.contains("\"allowed_mentions\":{\"parse\":[]}"));
      assert!(!second.contains("replied_user"));
      assert!(!second.contains("attachments"));
   }

   #[test]
   fn nonce_stays_under_discord_limit() {
      let nonce = make_nonce(1_766_473_859_999, 42);
      assert!(nonce.len() <= 25);
      assert!(nonce.bytes().all(|b| b.is_ascii_digit()));
   }

   #[test]
   fn rate_limiter_paces_window_and_delay() {
      let mut rl = RateLimiter::new();
      // First chunk sends immediately.
      assert_eq!(rl.wait_before_send(1, 0, 600, true), 0);
      rl.record_sent(1, 0);
      // Second waits for base delay.
      assert_eq!(rl.wait_before_send(1, 200, 600, false), 400);
      rl.record_sent(1, 600);
      rl.record_sent(1, 1200);
      rl.record_sent(1, 1800);
      // Window now holds 4 sends (0, 600, 1200, 1800). Wait until 0 + 5100.
      assert_eq!(rl.wait_before_send(1, 2400, 600, false), 2700);
      // Different channel is unaffected by channel 1's window.
      assert_eq!(rl.wait_before_send(2, 2400, 600, true), 0);
   }

   #[test]
   fn rate_limiter_handles_429_global_backoff_and_slowmode() {
      let mut rl = RateLimiter::new();
      assert_eq!(
         rl.on_rate_limited(1, 1000, Some(1.5), true, None, 0),
         RateDecision::Wait(1650)
      );
      // Global cooldown blocks another channel too.
      assert_eq!(rl.wait_before_send(2, 1500, 600, true), 1150);

      // Missing retry_after uses exponential backoff.
      assert_eq!(
         rl.on_rate_limited(3, 0, None, false, None, 0),
         RateDecision::Wait(1000)
      );
      assert_eq!(
         rl.on_rate_limited(3, 1000, None, false, None, 1),
         RateDecision::Wait(2000)
      );
      assert_eq!(
         rl.on_rate_limited(3, 3000, None, false, None, 2),
         RateDecision::Wait(4000)
      );
      assert!(matches!(
         rl.on_rate_limited(3, 7000, None, false, None, MAX_RETRIES),
         RateDecision::Abort(_)
      ));

      // Short slowmode is retried and remembered as spacing.
      assert_eq!(
         rl.on_rate_limited(4, 0, Some(5.0), false, Some(SLOWMODE_CODE), 0),
         RateDecision::Wait(5150)
      );
      rl.record_sent(4, 5150);
      assert_eq!(rl.wait_before_send(4, 6000, 600, false), 4300);

      // Long slowmode aborts immediately.
      assert!(matches!(
         rl.on_rate_limited(5, 0, Some(60.0), false, Some(SLOWMODE_CODE), 0),
         RateDecision::Abort(_)
      ));
   }

   #[test]
   fn numbered_code_blocks_keep_closing_fence_alone_on_line() {
      let code = "```rust\nfn one() {}\nfn two() {}\nfn three() {}\nfn four() {}\n```";
      let parts = split_message(code, 34, Mode::Smart, true);
      let total = parts.len();
      assert!(total >= 2);
      for (i, part) in parts.iter().enumerate() {
         assert!(
            char_count(part) <= 34,
            "numbered code chunk exceeded limit: {} in {part:?}",
            char_count(part)
         );
         assert!(
            part.ends_with(&format!("\n```\n({}/{total})", i + 1)),
            "closing fence should stay on its own line: {part:?}"
         );
      }
   }

   #[test]
   fn hard_cut_inside_opening_fence_does_not_fabricate_language() {
      let text = "```verylonglanguagename\nhello\n```";
      let parts = split_message(text, 10, Mode::Smart, false);
      assert_ne!(parts, Vec::<String>::new());
      for part in &parts {
         assert!(char_count(part) <= 10);
      }
      assert!(parts[0].starts_with("```verylon"));
      assert!(!parts[1].starts_with("```verylon"));
   }

   #[test]
   fn does_not_emit_empty_trailing_code_block_on_closing_fence() {
      let code = "```rust\nfn main() {}\n```";
      let parts = split_message(code, 21, Mode::Smart, false);
      assert_eq!(parts, vec!["```rust\nfn\n```", "```rust\nmain() {}\n```"]);
      for part in &parts {
         assert!(char_count(part) <= 21);
         assert_ne!(part, "```rust\n```");
      }
   }

   #[test]
   fn closes_and_skips_lone_closing_fence_in_next_chunk() {
      let code = "```rust\nalpha()\nbeta()\n```\nafter text";
      let parts = split_message(code, 24, Mode::Smart, false);
      assert!(parts.len() >= 2);
      for part in &parts {
         assert!(
            char_count(part) <= 24,
            "chunk over limit: {} in {part:?}",
            char_count(part)
         );
         assert_ne!(part, "```rust\n```", "emitted empty reopened block");
      }
      assert!(parts.last().unwrap().contains("after text"));
   }

   #[test]
   fn handles_crlf_line_endings_cleanly() {
      let text = "line one\r\nline two\r\nline three";
      let parts = split_message(text, 12, Mode::Line, false);
      assert_eq!(parts, vec!["line one", "line two", "line three"]);
   }

   #[test]
   fn rate_limiter_aborts_excessive_429_wait() {
      let mut rl = RateLimiter::new();
      assert!(matches!(
         rl.on_rate_limited(1, 0, Some(120.0), false, None, 0),
         RateDecision::Abort(_)
      ));
      assert_eq!(
         rl.on_rate_limited(2, 0, Some(1e100), false, None, 0),
         RateDecision::Abort("Rate limited for too long".to_owned())
      );
      // Exact cap boundaries include skew padding without aborting.
      assert_eq!(
         rl.on_rate_limited(3, 0, Some(15.0), false, Some(SLOWMODE_CODE), 0),
         RateDecision::Wait(15_150)
      );
      assert_eq!(
         rl.on_rate_limited(4, 0, Some(60.0), false, None, 0),
         RateDecision::Wait(60_150)
      );
   }

   #[test]
   fn rate_limiter_records_cooldown_before_aborting() {
      let mut rl = RateLimiter::new();
      assert_eq!(
         rl.on_rate_limited(1, 1000, Some(120.0), true, None, 0),
         RateDecision::Abort("Rate limited for 120s".to_owned())
      );
      // Global cooldown still applies to a new job in another channel.
      assert_eq!(rl.global_wait_ms(1000), 120_150);
      assert_eq!(rl.wait_before_send(2, 1000, 600, true), 120_150);

      let mut rl = RateLimiter::new();
      assert_eq!(
         rl.on_rate_limited(1, 500, Some(10.0), true, None, MAX_RETRIES),
         RateDecision::Abort("HTTP 429".to_owned())
      );
      assert_eq!(rl.global_wait_ms(500), 10_150);
      assert_eq!(rl.wait_before_send(2, 500, 600, true), 10_150);

      let mut rl = RateLimiter::new();
      assert_eq!(
         rl.on_rate_limited(1, 0, Some(120.0), false, None, 0),
         RateDecision::Abort("Rate limited for 120s".to_owned())
      );
      assert_eq!(rl.wait_before_send(1, 0, 600, true), 120_150);
      assert_eq!(rl.wait_before_send(2, 0, 600, true), 0);
   }

   #[test]
   fn slowmode_keeps_last_sent_time_past_burst_window() {
      let mut rl = RateLimiter::new();
      assert_eq!(
         rl.on_rate_limited(1, 0, Some(10.0), false, Some(SLOWMODE_CODE), 0),
         RateDecision::Wait(10_150)
      );
      rl.record_sent(1, 0);
      // Six seconds later, the 5s burst deque is empty, but slowmode still waits 4,150 ms.
      assert_eq!(rl.wait_before_send(1, 6_000, 600, true), 4_150);
   }

   #[test]
   fn nonce_stays_under_limit_for_u64_max() {
      let nonce = make_nonce(u64::MAX, 123_456);
      assert!(nonce.len() <= 25, "nonce too long: {nonce}");
      assert!(nonce.bytes().all(|b| b.is_ascii_digit()));
   }

   #[test]
   fn smart_avoids_empty_code_blocks_at_opening_fence() {
      let parts = split_message("```rust\nhello world\n```", 15, Mode::Smart, false);
      assert_ne!(parts, Vec::<String>::new());
      for part in &parts {
         assert!(char_count(part) <= 15);
         assert_ne!(part, "```rust\n```", "emitted empty opening block: {parts:?}");
      }

      let after_prose = split_message("a\n\n```rust\nfoo bar baz\n```", 14, Mode::Smart, false);
      assert_eq!(after_prose[0], "a");
      assert!(!after_prose.iter().any(|p| p == "```rust\n```"));

      // Realistic 2000-char limit: prose ending right before an opening fence.
      let prose = "p".repeat(1985);
      let input = format!("{prose}\n```rust\nfn main() {{ println!(\"hi\"); }}\n```");
      let realistic = split_message(&input, 2000, Mode::Smart, false);
      assert_eq!(realistic.len(), 2);
      assert_eq!(realistic[0], prose);
      assert!(realistic[1].starts_with("```rust\n"));
      assert!(realistic[1].ends_with("```"));
   }

   #[test]
   fn handles_crlf_paragraphs_and_leading_crlf_cleanly() {
      let para = "first paragraph\r\n\r\nsecond paragraph";
      let parts = split_message(para, 22, Mode::Smart, false);
      assert_eq!(parts, vec!["first paragraph", "second paragraph"]);

      let leading = split_message("\r\nhello", 3, Mode::Smart, false);
      assert!(!leading.iter().any(|p| p == "\r"));
      for part in &leading {
         assert!(char_count(part) <= 3);
      }
   }

   #[test]
   fn skips_blank_only_reopened_code_blocks() {
      let code = "```rust\n// line 1\n\n// line 2\n\n// line 3\n```";
      for limit in 11..=18 {
         let parts = split_message(code, limit, Mode::Smart, false);
         for part in &parts {
            assert!(char_count(part) <= limit);
            let lines: Vec<&str> = part.lines().collect();
            let empty_or_ws = lines.len() >= 2
               && lines[0].starts_with("```")
               && lines.last() == Some(&"```")
               && lines[1..lines.len() - 1]
                  .iter()
                  .all(|l| l.trim().is_empty());
            assert!(!empty_or_ws, "limit={limit} emitted blank block: {part:?}");
         }
      }
   }

   #[test]
   fn opening_fence_word_cut_preserves_crlf() {
      let single_space = "```rust\nalpha \r\nbeta\n```";
      // Space immediately before `\r\n` must stop before `\r`, not consume it.
      let (cut, next) = choose_word_or_hard_cut(single_space, 14);
      assert_eq!(cut, 13);
      assert_eq!(next, 14);
      assert!(single_space[next..].starts_with("\r\nbeta"));

      // Window ending on `\r` must still backtrack to the preceding space.
      let (cut, next) = choose_word_or_hard_cut(single_space, 15);
      assert_eq!(cut, 13);
      assert_eq!(next, 14);
      assert!(single_space[next..].starts_with("\r\nbeta"));

      // End-to-end through adjust_opening_fence_cut inside closing_for_cut:
      // limit=19 triggers tightening to 15 bytes inside trailing spaces before `\r\n`.
      let multi_space = "```rust\nalpha   \r\nbeta\n```";
      let parts = split_message(multi_space, 19, Mode::Smart, false);
      assert_eq!(parts, vec!["```rust\nalpha \n```", "```rust\n\r\nbeta\n```"]);
      for part in &parts {
         assert!(char_count(part) <= 19);
         assert!(
            !part.starts_with("```rust\n\nbeta"),
            "consumed \\r and left leading \\n: {part:?}"
         );
      }
   }

   #[test]
   fn hard_cut_preserves_crlf_boundary() {
      let line = format!("{}\r\nhello", "x".repeat(1999));
      for mode in [Mode::Smart, Mode::Line] {
         let parts = split_message(&line, 2000, mode, false);
         assert_eq!(parts.len(), 2);
         assert_eq!(char_count(&parts[0]), 1999);
         assert!(!parts[0].ends_with('\r'));
         assert!(parts[1].starts_with("\r\nhello"));
      }

      assert_eq!(choose_cut("a\r\nb", 2, true), (1, 1));
      assert_eq!(choose_word_or_hard_cut("a\r\nb", 2), (1, 1));
      assert_eq!(choose_cut("\r\nb", 1, true), (1, 1));
      assert_eq!(split_message("a\r\nb", 2, Mode::Smart, false), vec!["a", "\r\n", "b"]);
      assert_eq!(split_message("\r\nb", 1, Mode::Smart, false), vec!["\r", "\n", "b"]);
   }

   #[test]
   fn opening_fence_whitespace_only_body_not_emitted_empty() {
      let parts = split_message("```rust\n     \r\nALPHA\r\n```", 16, Mode::Smart, false);
      assert_ne!(parts, Vec::<String>::new());
      for part in &parts {
         assert!(char_count(part) <= 16);
         let lines: Vec<&str> = part.lines().collect();
         let empty_or_ws = lines.len() >= 2
            && lines[0].starts_with("```")
            && lines.last() == Some(&"```")
            && lines[1..lines.len() - 1]
               .iter()
               .all(|l| l.trim().is_empty());
         assert!(!empty_or_ws, "emitted whitespace-only code block: {part:?} in {parts:?}");
      }
   }

   #[test]
   fn split_with_offsets_restores_exact_source_text() {
      let code = "```rust\nfn one() {}\nfn two() {}\nfn three() {}\n```";
      let parts = split_message_with_offsets(code, 30, Mode::Smart, true);
      assert!(parts.len() >= 2);
      assert_eq!(parts[0].start, 0);
      for pair in parts.windows(2) {
         assert!(pair[0].start <= pair[1].start);
         assert!(pair[1].start < code.len());
         assert!(code.is_char_boundary(pair[1].start));
      }
      assert_eq!(&code[parts[0].start..], code);
      let rest = &code[parts[1].start..];
      assert!(!rest.contains("(1/"), "unexpected numbering marker: {rest:?}");
      assert!(!rest.contains("(2/"), "unexpected numbering marker: {rest:?}");
      assert!(code.ends_with(rest));
   }
}

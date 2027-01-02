//! The voice message that plays or is recorded, drawn as it sounds: each of its
//! bars as tall as its pitch is loud, the wave as a line over them, or both.
//!
//! Discord's decoder hands on a block every 20 ms, a third of a second before
//! it is heard, and every second one has the player drawn again. The player's
//! bars are its only narrow quads and come one after another. While one plays,
//! they are held back until the next wider quad, when all of them are known. So
//! are the recorder's, which Discord paints anew all the time.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   f32::consts::TAU,
   ffi::c_void,
   ptr,
   slice,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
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

use phoenix_hook::image::Image;

use super::{
   HOOKS,
   QUAD,
   Quad,
};
use crate::{
   elements::{
      Call,
      FOUND,
      supported,
   },
   mana_theme::request_apply,
   redraw::{
      self,
      Target,
   },
   voice_recorder,
};

/// What `sigs` finds, which also tells what `out` holds.
type ReadFn = unsafe extern "C" fn(*mut u8, *mut c_void, *mut f32, usize) -> usize;

const OK: u8 = 0xFF;
const FRAMES: usize = 8;
/// The samples kept of a second, one of every two frames of 48 kHz stereo.
const RATE: f32 = 24_000.0;
/// How many Discord has decoded ahead of what is heard, and how many are drawn.
const QUEUED: usize = 8192;
const SPAN: usize = 2048;
/// The first burst can be followed by the whole queue's playback time.
const STARTUP: Duration = Duration::from_millis(400);
const PAUSE: Duration = Duration::from_millis(150);

/// Wider than a bar and narrower than any other quad of the player.
const NARROW: f32 = 8.0;
/// The first bar is more opaque than this only in the message that plays.
const PLAYS: f32 = 0.5;
/// The opacity the bars keep under the line.
const UNDER: f32 = 0.5;
/// How many times as tall as wide a full bar is, and how much of that it falls
/// at most from one drawing to the next.
const FULL: f32 = 14.0;
const FALL: f32 = 0.1;
/// How much of the recorder fades out at its left end.
const FADED: f32 = 0.12;

/// The pitches of the first and the last bar in hertz, and how many periods of
/// its pitch each listens to at once.
const LOWEST: f32 = 80.0;
const HIGHEST: f32 = 8000.0;
const PERIODS: f32 = 6.0;
/// How far below a full-scale tone an empty and a full bar are, in decibels.
const QUIET: f32 = -54.0;
const LOUD: f32 = -12.0;

static READ: OnceLock<ReadFn> = OnceLock::new();
/// What plugins want drawn.
static SPECTRUM: AtomicBool = AtomicBool::new(false);
static WAVE: AtomicBool = AtomicBool::new(false);
static PLAYED: Mutex<Sound> = Mutex::new(Sound::new(QUEUED));
static RECORDED: Mutex<Sound> = Mutex::new(Sound::new(SPAN / 2));

#[derive(Clone, Copy)]
enum Run {
   Idle,
   Drawing(&'static Mutex<Sound>),
}

thread_local! {
   // Only the first bar identifies a playing message, before theme rules apply.
   static PLAYING: Cell<Option<Run>> = const { Cell::new(None) };
   static BARS: RefCell<Vec<Quad>> = const { RefCell::new(Vec::new()) };
}

/// Hooks the decoder from [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let located = || phoenix_sigs::locate::sounds::voice_read(ix);
   match crate::located::get("sounds::voice_read", located) {
      Ok(target) => {
         let detour = read as *const () as usize;
         // SAFETY: runs before Discord's threads, and `sigs` found the
         // function, whose signature `ReadFn` spells.
         if let Some(original) =
            unsafe { crate::hook::<ReadFn>(image, target, detour, "voice messages") }
         {
            let _ = READ.set(original);
         }
      },
      Err(err) => log::warn!("voice messages: {err}"),
   }
}

pub fn ready() -> bool {
   READ.get().is_some() && redraw::available() && supported()
}

pub fn wanted() -> bool {
   SPECTRUM.load(Ordering::Relaxed) || WAVE.load(Ordering::Relaxed)
}

pub fn show(spectrum: bool, wave: bool) {
   let before = (
      SPECTRUM.swap(spectrum, Ordering::Relaxed),
      WAVE.swap(wave, Ordering::Relaxed),
   );
   if spectrum || wave {
      voice_recorder::tap();
   }
   if before != (spectrum, wave) {
      if !spectrum && !wave {
         *lock(&PLAYED) = Sound::new(QUEUED);
         *lock(&RECORDED) = Sound::new(SPAN / 2);
      }
      request_apply();
   }
}

/// Reads the next block of a voice message, and keeps a copy to draw.
unsafe extern "C" fn read(
   out: *mut u8,
   source: *mut c_void,
   samples: *mut f32,
   len: usize,
) -> usize {
   // SAFETY: Discord's own arguments.
   let result = unsafe { READ.wait()(out, source, samples, len) };
   // SAFETY: `out` was just written.
   if wanted() && unsafe { *out } == OK {
      // SAFETY: `out` is `Ok` with the frames now in `samples`, two channels
      // each, which has room for `len`.
      let block = unsafe {
         let frames = out.add(FRAMES).cast::<usize>().read_unaligned();
         if frames == 0 || frames > len / 2 {
            return result;
         }
         slice::from_raw_parts(samples, 2 * frames)
      };
      if keep(&PLAYED, block, 4) && redraw::has_target(Target::VoiceMessage) {
         redraw::invalidate_or_fallback(&[Target::VoiceMessage]);
      }
   }
   result
}

/// Keeps a block of what is recorded, 48 kHz mono, to draw.
pub fn record(block: &[f32]) {
   keep(&RECORDED, block, 2);
}

/// [`Sound::keep`] unless nothing is drawn any more, which is only sure under
/// the lock: [`show`] empties both sounds after it turned both looks off.
fn keep(sound: &Mutex<Sound>, block: &[f32], few: u8) -> bool {
   let mut sound = lock(sound);
   wanted() && sound.keep(block, few)
}

fn lock(sound: &Mutex<Sound>) -> MutexGuard<'_, Sound> {
   sound.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The samples that came last, those heard now first, when the last came, and
/// whether that was drawn.
struct Sound {
   /// How many come ahead of what is heard.
   queued:  usize,
   samples: Vec<f32>,
   last:    Option<Instant>,
   drawn:   bool,
   /// How loud each bar was drawn last.
   levels:  Vec<f32>,
}

impl Sound {
   const fn new(queued: usize) -> Self {
      Self {
         queued,
         samples: Vec::new(),
         last: None,
         drawn: false,
         levels: Vec::new(),
      }
   }

   /// Makes one sample of every `few`. Whether to draw it: every second block
   /// is enough, and a redraw costs far more than all of this.
   fn keep(&mut self, block: &[f32], few: u8) -> bool {
      // After a pause, what was queued is decoded again, or another recording
      // starts.
      if !self.recent() {
         *self = Self::new(self.queued);
      }
      let mono = block.chunks_exact(few.into());
      let mono = mono.map(|part| part.iter().sum::<f32>() / f32::from(few));
      self.samples.extend(mono);
      // Discord's queue is full while it plays, so what is before it was heard.
      let heard = self.samples.len().saturating_sub(self.queued + SPAN / 2);
      self.samples.drain(..heard);
      self.last = Some(Instant::now());
      self.drawn = !self.drawn;
      self.drawn
   }

   /// Whether to hold the bars back. The player's are, to have it drawn again.
   /// The recorder's would lose Discord's fade, so only for a drawing.
   fn held(&self) -> bool {
      self.recent() && (self.queued == QUEUED || self.samples.len() >= SPAN)
   }

   /// Whether blocks still come.
   fn recent(&self) -> bool {
      let gap = if self.queued == QUEUED && self.samples.len() <= QUEUED {
         STARTUP
      } else {
         PAUSE
      };
      self.last.is_some_and(|last| last.elapsed() < gap)
   }

   /// The samples around the one heard now. `None` while nothing plays, and
   /// until a full queue was kept: the first blocks come at once, a quarter of
   /// a second before the sound.
   fn heard(&self) -> Option<[f32; SPAN]> {
      if !self.recent() || self.samples.len() < self.queued {
         return None;
      }
      self.samples.first_chunk().copied()
   }
}

/// What a quad this `wide` under these `names` shows, if it is a bar of a voice
/// message, as the `bars` before it are.
fn sound<'a>(
   names: impl Iterator<Item = &'a [u8]>,
   wide: f32,
   bars: &[Quad],
) -> Option<&'static Mutex<Sound>> {
   let (mut played, mut last) = (false, &b""[..]);
   for name in names {
      played |= name == b"voice-message-cover";
      last = name;
   }
   // The recorder's divider has a name of its own after this one.
   if last != b"voice-message-recording" {
      return played.then_some(&PLAYED);
   }
   // Its red dot, which comes after the bars, is wider.
   let alike = |bar: &Quad| bar.get(bar.shape.bounds)[2] >= wide;
   bars.last().is_none_or(alike).then_some(&RECORDED)
}

/// Holds back `call`'s quad if it is a bar of a voice message, and otherwise
/// paints the bars held back before it. Whether it held it back.
///
/// # Safety
/// `call` is Discord's, of `paint_quad`.
pub(super) unsafe fn hold(mut call: Call) -> bool {
   if !wanted() && PLAYING.get().is_none() {
      return false;
   }
   let Some(found) = FOUND.get() else {
      return false;
   };
   let subject = found.paints.subject[QUAD];
   // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
   let quad = unsafe { Quad::read(call.x[subject] as *const u8, &found.paints.shape) };
   let [left, _, wide, _] = quad.get(quad.shape.bounds);
   if wide > 0.0 && wide < NARROW
      // SAFETY: the window being painted.
      && let Some(stack) = unsafe { found.stack(call.x[0]) }
      && let Some(source) = BARS.with_borrow(|bars| sound(stack.names(0), wide, bars))
      && (PLAYING.get().is_some() || lock(source).held())
   {
      let run = PLAYING.get().unwrap_or_else(|| {
         if quad.get(quad.shape.solid())[3] > PLAYS {
            Run::Drawing(source)
         } else {
            Run::Idle
         }
      });
      PLAYING.set(Some(run));
      if matches!(run, Run::Idle) {
         return false;
      }
      BARS.with_borrow_mut(|bars| bars.push(quad));
      return true;
   }
   let Some(Run::Drawing(source)) = PLAYING.take() else {
      return false;
   };
   let mut bars = BARS.take();
   let recorded = ptr::eq(source, &raw const RECORDED);
   if !recorded {
      // SAFETY: the window being painted, on its thread.
      unsafe { redraw::capture(Target::VoiceMessage, call.x[0] as *mut c_void) };
   }
   let mut shown = lock(source);
   if let Some(heard) = shown.heard() {
      draw(
         &mut bars,
         &heard,
         &mut shown.levels,
         SPECTRUM.load(Ordering::Relaxed),
         WAVE.load(Ordering::Relaxed),
      );
   }
   drop(shown);
   if recorded && bars.len() > 1 {
      settle(&mut bars, left);
   }
   for bar in &bars {
      call.x[subject] = bar.bytes.as_ptr() as usize;
      // SAFETY: Discord's call, but for a whole quad of ours.
      unsafe { HOOKS[QUAD].pass(&call) };
   }
   bars.clear();
   BARS.set(bars);
   false
}

/// Has the recorder's `bars`, which Discord moves to the left, stay a fixed way
/// before its red dot, whose left edge is `dot`, and fades their left end, as
/// Discord does only until it paints the dot.
fn settle(bars: &mut [Quad], dot: f32) {
   let (bounds, solid) = (bars[0].shape.bounds, bars[0].shape.solid());
   let [start, _, wide, _] = bars[0].get(bounds);
   let end = bars[bars.len() - 1].get(bounds)[0];
   let by = 9.0_f32.mul_add(-wide, dot) - end;
   for bar in bars {
      let [left, top, _, tall] = bar.get(bounds);
      let [hue, saturation, lightness, alpha] = bar.get(solid);
      let shown = ((left - start) / (FADED * (end - start))).min(1.0);
      bar.set(solid, [hue, saturation, lightness, alpha * shown]);
      bar.set(bounds, [left + by, top, wide, tall]);
   }
}

/// Turns the `bars` of a message, one at least, into what is `heard`.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   reason = "a number of bars or columns"
)]
fn draw(
   bars: &mut Vec<Quad>,
   heard: &[f32; SPAN],
   levels: &mut Vec<f32>,
   spectrum: bool,
   wave: bool,
) {
   let bounds = bars[0].shape.bounds;
   // Discord paints up to two at each place, of which the upper shows.
   bars.sort_by(|a, b| a.get(bounds)[0].total_cmp(&b.get(bounds)[0]));
   bars.dedup_by(|upper, lower| {
      let covers = upper.get(bounds)[0] <= lower.get(bounds)[0];
      if covers {
         *lower = *upper;
      }
      covers
   });
   let first = bars[0];
   let count = bars.len();

   if spectrum {
      levels.resize(count, 0.0);
      for (index, (bar, level)) in bars.iter_mut().zip(levels).enumerate() {
         *level = loudness(heard, index as f32 / count as f32).max(*level - FALL);
         let [left, top, wide, tall] = bar.get(bounds);
         let grown = wide * (FULL - 1.0).mul_add(*level, 1.0);
         bar.set(bounds, [left, top + (tall - grown) / 2.0, wide, grown]);
      }
   }

   if wave {
      let solid = first.shape.solid();
      for bar in &mut *bars {
         let [hue, saturation, lightness, alpha] = bar.get(solid);
         bar.set(solid, [hue, saturation, lightness, alpha * UNDER]);
      }
      // The line is made of dots as wide as a bar, one at every half of that.
      let mut dot = first;
      dot.set(solid, [0.0, 0.0, 1.0, 1.0]);
      let [left, top, wide, tall] = first.get(bounds);
      let (middle, step) = (top + tall / 2.0, wide / 2.0);
      let reach = (FULL - 1.0) * step;
      let columns = (bars[count - 1].get(bounds)[0] - left) / step + 1.0;
      for (column, [low, high]) in trace(heard, (columns as usize).clamp(1, SPAN / 2)).enumerate() {
         let left = (column as f32).mul_add(step, left);
         let top = high.mul_add(-reach, middle) - step;
         dot.set(bounds, [left, top, wide, (high - low).mul_add(reach, wide)]);
         bars.push(dot);
      }
   }
}

/// How loud the pitch at `place`, from 0 to 1, is where it is loudest in
/// `heard`, also from 0 to 1. This is Goertzel's algorithm.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   clippy::suboptimal_flops,
   reason = "a few thousand samples, and mul_add is a call into libm on x86-64"
)]
fn loudness(heard: &[f32], place: f32) -> f32 {
   let turn = TAU * LOWEST * (HIGHEST / LOWEST).powf(place) / RATE;
   let (twice, span) = (2.0 * turn.cos(), PERIODS * TAU / turn);
   let power = |part: &[f32]| {
      let (mut last, mut before) = (0.0, 0.0);
      for (index, sample) in part.iter().enumerate() {
         // Fades in and out, or a tone would leak into every bar.
         let at = index as f32 / span;
         (last, before) = (sample * at * (1.0 - at) + twice * last - before, last);
      }
      last * last + before * before - twice * last * before
   };
   let loudest = heard
      .chunks_exact(span as usize)
      .map(power)
      .fold(0.0, f32::max);
   // The fade leaves a twelfth of the span of a full-scale tone.
   let decibels = 20.0 * (loudest.sqrt() * 12.0 / span).log10();
   ((decibels - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0)
}

/// The lowest and the highest point of the wave in each of `count` columns,
/// from -1 to 1. It starts where the wave rises through zero, so that a steady
/// tone stands still.
fn trace(heard: &[f32; SPAN], count: usize) -> impl Iterator<Item = [f32; 2]> {
   let step = (SPAN / 4 / count).max(1);
   let spare = &heard[..SPAN - count * step];
   let start = spare
      .windows(2)
      .position(|two| two[0] < 0.0 && two[1] >= 0.0)
      .unwrap_or(0);
   // A quiet wave is not blown up to the full height.
   let loudest = heard
      .iter()
      .fold(0.25, |loudest: f32, sample| loudest.max(sample.abs()));
   (0..count).map(move |column| {
      // One sample more than its own, so that it meets the next.
      let part = heard[start + column * step..].iter().take(step + 1);
      let part = part.map(|sample| sample / loudest);
      part.fold([1.0_f32, -1.0], |[low, high], sample| {
         [low.min(sample), high.max(sample)]
      })
   })
}

#[cfg(test)]
mod tests {
   use std::array;

   use phoenix_sigs::locate::paint::QuadShape;

   use super::*;

   const SHAPE: QuadShape = QuadShape {
      background:    0x4,
      bounds:        0x4C,
      corner_radii:  0x5C,
      border_widths: 0x6C,
      border_color:  0x7C,
      bytes:         0x8C,
   };

   fn quad(left: f32, tall: f32) -> Quad {
      let mut quad = Quad::empty(&SHAPE);
      quad.set(SHAPE.bounds, [left, 20.0 - tall / 2.0, 2.0, tall]);
      quad.set(SHAPE.solid(), [0.0, 0.0, 1.0, 1.0]);
      quad
   }

   #[test]
   fn a_tone_lifts_its_own_bar() {
      const BARS: u16 = 29;
      let place = |bar| f32::from(bar) / f32::from(BARS);
      for bar in 0..BARS {
         let turn = TAU * LOWEST * (HIGHEST / LOWEST).powf(place(bar)) / RATE;
         let mut phase = 0.0_f32;
         let tone = array::from_fn::<_, SPAN, _>(|_| {
            phase += turn;
            phase.sin() * 0.1
         });
         let level = |bar| loudness(&tone, place(bar));
         let tallest = (0..BARS).max_by(|&a, &b| level(a).total_cmp(&level(b)));
         assert!(tallest.unwrap().abs_diff(bar) <= 1, "{bar}: {tallest:?}");
      }
   }

   /// Up to 2.0.101652 Discord paints one layer of bars after the other, later
   /// both of a bar before the next.
   #[test]
   fn both_orders_of_bars_are_drawn_alike() {
      let quad = |bar: u8, tall| quad(6.0 * f32::from(bar), tall);
      let layers = [15.0, 12.0].map(|tall| (0..9).map(|bar| quad(bar, tall)).collect::<Vec<_>>());
      let pairs = (0..9).flat_map(|bar| [quad(bar, 15.0), quad(bar, 12.0)]);
      let [layers, pairs] = [layers.concat(), pairs.collect()].map(|mut bars| {
         draw(&mut bars, &[0.5; SPAN], &mut Vec::new(), true, true);
         let bounds = bars.iter().map(|bar| bar.get(SHAPE.bounds));
         bounds.collect::<Vec<_>>()
      });
      assert_eq!(layers.len(), 9 + 49, "a bar at each place, and the line");
      assert_eq!(layers, pairs);
   }

   #[test]
   fn holds_only_the_bars_of_the_recorder() {
      let recorder = [b"composer-area", &b"voice-message-recording"[..]];
      let bars = [quad(0.0, 2.0)];
      let held = |names: [&'static [u8]; 2], wide| sound(names.into_iter(), wide, &bars);
      assert!(held(recorder, 2.0).is_some_and(|sound| ptr::eq(sound, &raw const RECORDED)));
      assert!(held(recorder, 4.0).is_none(), "the red dot");
      assert!(held([recorder[1], b"Divider"], 1.0).is_none());
   }

   #[test]
   fn the_recorder_stands_still_while_discord_scrolls_it() {
      let settled = |scrolled: f32| {
         let mut bars = [0.0, 6.0, 12.0].map(|left| quad(left - scrolled, 9.0));
         settle(&mut bars, 30.0);
         bars.map(|bar| (bar.get(SHAPE.bounds)[0], bar.get(SHAPE.solid())[3]))
      };
      assert_eq!(settled(0.0), [(0.0, 0.0), (6.0, 1.0), (12.0, 1.0)]);
      assert_eq!(settled(5.0), settled(0.0));
   }

   #[test]
   fn the_recorder_is_left_alone_until_there_is_a_drawing() {
      let mut sound = Sound::new(SPAN / 2);
      while sound.heard().is_none() {
         assert!(!sound.held());
         sound.keep(&[0.5; 960], 2);
      }
      assert!(sound.held());
   }

   #[test]
   fn a_late_block_is_not_kept_once_nothing_is_drawn() {
      assert!(!wanted());
      record(&[0.5; 960]);
      assert_eq!(lock(&RECORDED).samples, [0.0; 0]);
   }

   #[test]
   fn a_recording_starts_without_the_last_one() {
      let mut sound = Sound::new(SPAN / 2);
      sound.keep(&[0.5; SPAN + 2], 2);
      sound.levels.push(1.0);
      sound.last = Instant::now().checked_sub(PAUSE);
      sound.keep(&[0.0; SPAN], 2);
      assert!(sound.heard().is_none() && sound.levels.is_empty());
   }

   #[test]
   fn draws_what_is_heard_and_nothing_in_a_pause() {
      let mut decoded = Sound::new(QUEUED);
      assert!(decoded.heard().is_none());
      decoded.keep(&vec![0.5; 4 * SPAN], 4);
      assert!(decoded.heard().is_none(), "the sound is not out yet");
      // A pause during startup must discard even a partially filled queue.
      decoded.last = Instant::now().checked_sub(STARTUP);
      decoded.keep(&vec![0.5; 4 * (QUEUED - SPAN)], 4);
      assert!(decoded.heard().is_none());
      // A normal startup gap must keep that first burst.
      decoded.last = Instant::now().checked_sub(PAUSE);
      decoded.keep(&vec![0.0; 4 * QUEUED], 4);
      let edge = [[0.5; SPAN / 2], [0.0; SPAN / 2]].concat();
      assert_eq!(decoded.heard().unwrap().to_vec(), edge);
      decoded.last = Instant::now().checked_sub(PAUSE);
      assert!(decoded.heard().is_none());

      decoded.keep(&vec![0.25; 4 * SPAN], 4);
      assert!(decoded.heard().is_none(), "the queue fills again");
      decoded.keep(&vec![0.25; 4 * QUEUED], 4);
      assert_eq!(decoded.heard(), Some([0.25; SPAN]));
   }
}

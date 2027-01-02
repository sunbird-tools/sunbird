//! The voice message that plays, drawn as it sounds on Discord's own bars: each
//! as tall as its pitch is loud, moved with the wave, or both.
//!
//! Discord decodes a message into a WAV file before it plays it, and says every
//! 200 ms where it is. As long as it plays, a thread reads from that file what
//! is heard. Discord names none of the views and colors the bars it has played
//! where no op tells, so the picture in the button beside them says which
//! message plays. The bars keep Discord's look, or get it back, wherever it is
//! not certain which file or which row of bars is the message's.

use std::{
   array,
   collections::HashMap,
   fs::{
      self,
      File,
   },
   iter,
   mem,
   os::unix::fs::{
      FileExt,
      MetadataExt,
   },
   path::Path,
   sync::{
      Mutex,
      PoisonError,
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::waveform::{
   SPAN,
   loudness,
   trace,
};
use phoenix_ui_mobile::{
   Op,
   Prop,
   ViewKind,
   get_prop,
   mirror::{
      Created,
      Mirror,
   },
   prop,
};
use phoenix_wire::Value;

use crate::{
   bridge,
   host::{
      self,
      Event,
      Field,
   },
   patches::{
      Patches,
      patches,
      tweak::Holds,
   },
};

/// Plugins holding each tweak.
pub static SPECTRUM: Holds = Holds::new();
pub static WAVE: Holds = Holds::new();

/// From one drawing to the next, fifteen in a second.
const FRAME: Duration = Duration::from_millis(67);
/// Longer than Discord ever says nothing while a message plays.
const SILENT: Duration = Duration::from_millis(600);
/// How many batches in a row may fail to arrive before a message is given up.
const TRIES: u32 = 15;

/// How tall Discord's lowest and highest bar are.
const LOW: f32 = 2.0;
const HIGH: f32 = 26.0;
/// How far the wave moves a bar up and down, and how far one that is as tall as
/// its pitch is loud, so that it stays on the player.
const SWING: f32 = 12.0;
const SWAY: f32 = 7.0;
/// How much of its height a bar falls at most from one drawing to the next.
const FALL: f32 = 0.17;

/// The bytes before the sound in Discord's WAV files.
const HEADER: usize = 44;

/// The voice messages on screen, and the one that plays.
#[derive(Default)]
pub struct Player {
   /// By the node that holds the bars.
   rows:    HashMap<i32, Row>,
   playing: Option<Playing>,
   /// Distinguishes two plays of the same message, even when the file changed.
   turn:    u64,
   running: bool,
   /// Failed to match this play to a file or to draw it. Wait for another play,
   /// not another frame.
   refused: bool,
   /// How many batches in a row did not arrive.
   missed:  u32,
   /// Whether the app is in the background.
   away:    bool,
}

/// What became of the drawing sent last.
#[derive(Clone, Copy)]
enum Batch {
   /// There was nothing to send.
   Empty,
   Arrived,
   Lost,
}

struct Row {
   bars:     Vec<Bar>,
   /// Whether the button beside the bars pauses.
   plays:    bool,
   /// Whether the bars have a look of ours, or may have.
   ours:     bool,
   /// Whether they certainly have the height of ours.
   laid_out: bool,
}

/// A bar's node, and the height Discord gave it.
struct Bar {
   id:     i32,
   height: Value,
}

/// Where Discord last said a message is, and how fast it plays.
struct Playing {
   turn:     u64,
   id:       String,
   length:   Duration,
   position: Duration,
   at:       Instant,
   speed:    f32,
   /// Whether a row has shown it. One that goes on from later needs none, since
   /// it also plays with its chat closed.
   shown:    bool,
}

impl Row {
   /// What gives the bars Discord's look back, if they are ours.
   fn give_back(&mut self) -> Vec<Op> {
      self.laid_out = false;
      if !mem::take(&mut self.ours) {
         return Vec::new();
      }
      let ops = self.bars.iter().map(|bar| {
         Op::Update {
            id:    bar.id,
            props: vec![
               (Prop::HEIGHT, bar.height.clone()),
               (prop!("scaleY"), Value::F64(1.0)),
               (prop!("translateY"), Value::F64(0.0)),
            ],
         }
      });
      ops.collect()
   }
}

impl Player {
   /// Takes where message `id` is. Returns its turn when it only now starts.
   fn report(
      &mut self,
      id: &str,
      length: Duration,
      position: Duration,
      at: Instant,
   ) -> Option<u64> {
      if let Some(last) = self.playing.as_mut().filter(|last| last.id == id) {
         let passed = position.saturating_sub(last.position);
         let speed = passed.div_duration_f32(at - last.at);
         // Anything else is a seek.
         if (0.4..4.0).contains(&speed) {
            last.speed = speed;
         }
         last.length = length;
         last.position = position;
         last.at = at;
         return None;
      }
      self.turn += 1;
      self.refused = false;
      self.missed = 0;
      self.playing = Some(Playing {
         turn: self.turn,
         id: id.to_owned(),
         length,
         position,
         at,
         speed: 1.0,
         shown: position >= SILENT,
      });
      Some(self.turn)
   }

   /// The row of the message that plays, the only one with a pause button. No
   /// id links the two, but Discord turns the button of a message back a tenth
   /// of a second before it reports the next.
   fn row(&self) -> Option<i32> {
      let mut rows = self.rows.iter().filter(|(_, row)| row.plays);
      let row = rows.next().map(|(&id, _)| id);
      if rows.next().is_some() {
         keep("two players show it");
         return None;
      }
      row
   }

   /// Whether a message has played from its start for a while without a row to
   /// show it. Discord reports it a moment before the button changes.
   fn lost(&mut self) -> bool {
      let shown = self.row().is_some();
      self.playing.as_mut().is_some_and(|last| {
         last.shown |= shown;
         !last.shown && last.position >= SILENT
      })
   }

   /// How long the message of `turn` is, where it is `now`, and how many bars
   /// show it. `None` once it stopped.
   fn now(&self, turn: u64, now: Instant) -> Option<(Duration, Duration, usize)> {
      let last = self.playing.as_ref().filter(|last| last.turn == turn)?;
      let passed = now.saturating_duration_since(last.at);
      let bars = self.row().map_or(0, |row| self.rows[&row].bars.len());
      (passed < SILENT).then(|| {
         let position = last.position + passed.mul_f32(last.speed);
         (last.length, position, bars)
      })
   }

   /// What gives the bars of the message that plays their `looks`, how tall
   /// each is and how far up, and every other row its own look.
   fn draw(&mut self, looks: &[[f32; 2]]) -> Vec<Op> {
      let playing = self
         .row()
         .filter(|id| self.rows[id].bars.len() == looks.len());
      let others = self.rows.iter_mut().filter(|(id, _)| Some(**id) != playing);
      let mut ops = others
         .flat_map(|(_, row)| row.give_back())
         .collect::<Vec<_>>();
      let row = playing.and_then(|id| self.rows.get_mut(&id));
      if let Some(row) = row {
         row.ours = true;
         let laid_out = mem::replace(&mut row.laid_out, true);
         for (bar, [tall, up]) in row.bars.iter().zip(looks) {
            let mut props = vec![
               (prop!("scaleY"), Value::F64((tall / HIGH).into())),
               (prop!("translateY"), Value::F64((-up).into())),
            ];
            if !laid_out {
               // Set the layout height once. Scaling needs no layout.
               props.push((Prop::HEIGHT, Value::F64(HIGH.into())));
            }
            ops.push(Op::Update { id: bar.id, props });
         }
      }
      ops
   }

   /// The first report can arrive before the button changes.
   fn wake(&mut self) {
      if !self.running
         && !self.refused
         && self.playing.is_some()
         && wanted()
         && self.row().is_some()
         && phoenix_runtime::state().is_some()
      {
         self.running = thread::Builder::new()
            .name("voice-bars".to_owned())
            .spawn(play)
            .is_ok();
         if !self.running {
            keep("could not start the drawing thread");
         }
      }
   }

   /// What to send once `drawn` was made of what was known at `start`, when
   /// `row` showed `turn`. Nothing drawn ends the turn, for good if it
   /// `failed`.
   fn answer(
      &mut self,
      turn: u64,
      row: Option<i32>,
      start: Instant,
      drawn: &[[f32; 2]],
      failed: bool,
   ) -> Vec<Op> {
      // Another message, a seek or a newer report may have overtaken the read.
      if self.turn != turn || self.playing.as_ref().is_some_and(|last| last.at > start) {
         return Vec::new();
      }
      if drawn.is_empty() || self.playing.is_none() || !wanted() {
         self.refused = failed;
         return self.stop();
      }
      // So may have a recycled row.
      if self.row() != row {
         return Vec::new();
      }
      self.draw(drawn)
   }

   /// Ends what plays. Returns what gives the bars their own look back.
   fn stop(&mut self) -> Vec<Op> {
      if !self.refused {
         self.playing = None;
      }
      self.rows.values_mut().flat_map(Row::give_back).collect()
   }

   /// Hears what became of the last `batch`. Returns whether the thread is
   /// done: nothing plays and all bars have their own look, or nothing arrives.
   fn settle(&mut self, batch: Batch) -> bool {
      match batch {
         Batch::Arrived => self.missed = 0,
         // Some of it may have, so the next one says everything again.
         Batch::Lost => {
            self.missed += 1;
            for row in self.rows.values_mut() {
               row.ours = true;
               row.laid_out = false;
            }
         },
         Batch::Empty => {},
      }
      let lost = self.missed >= TRIES;
      if lost {
         keep("no drawing arrives");
      }
      let plays = self.playing.is_some() && !self.refused;
      if !lost && (plays || self.rows.values().any(|row| row.ours)) {
         return false;
      }
      self.refused |= lost;
      self.running = false;
      true
   }
}

impl Patches {
   /// Hears where a voice message is, and whether the app is on screen.
   pub(super) fn hear(&mut self, event: u16, args: &Value) {
      let Some(host) = host::table() else {
         return;
      };
      let text = |field| host::field(args, field).and_then(Value::as_str);
      let time = |field| {
         let millis = host::field(args, field).and_then(Value::as_i32)?;
         Some(Duration::from_millis(millis.try_into().ok()?))
      };
      let player = &mut self.player;
      if host.event(Event::App) == Some(event) {
         if let Some(state) = text(Field::State) {
            player.away = !matches!(state, "active" | "foreground");
            if player.away {
               player.playing = None;
            }
         }
         return;
      }
      if host.event(Event::Voice) != Some(event) || text(Field::Event) != Some("playback") {
         return;
      }
      let id = text(Field::Id).filter(|id| !id.is_empty());
      if player.away || !wanted() {
         player.playing = None;
      } else if text(Field::State) != Some("playing") {
         if player
            .playing
            .as_ref()
            .is_some_and(|last| id.is_none_or(|id| id == last.id))
         {
            player.playing = None;
         }
      } else if let Some(id) = id
         && let Some(length) = time(Field::DurationMs).filter(|length| !length.is_zero())
         && let Some(position) = time(Field::PositionMs).filter(|position| *position <= length)
      {
         player.report(id, length, position, Instant::now());
         if player.lost() {
            keep("no row of bars has a pause button");
         }
         player.wake();
      } else {
         player.playing = None;
         keep("incomplete playback report");
      }
   }

   /// What holds the button and the `bars` of a voice message. A list can
   /// detach a row before deleting it, so only a live descendant counts.
   fn player_of(mirror: &Mirror, bars: i32) -> Option<i32> {
      (0..3).try_fold(bars, |child, _| {
         mirror
            .parent(child)
            .filter(|&parent| mirror.kids(parent).contains(&child))
      })
   }

   /// Whether the button beside `bars` pauses, in a row that nothing took out
   /// of the tree.
   fn pauses(mirror: &Mirror, bars: i32) -> bool {
      Self::player_of(mirror, bars).is_some_and(|player| {
         let pauses = mirror.search(player, 3, &|node| {
            match mirror.uri(node)? {
               "res://ic_mana_pause" => Some(true),
               "res://ic_mana_play" => Some(false),
               _ => None,
            }
         });
         // Bounded, should reused ids ever close a circle.
         let up = iter::successors(Some(player), |&id| mirror.parent(id)).take(256);
         let mut held = up.clone().zip(up.skip(1));
         pauses == Some(true) && held.all(|(kid, parent)| mirror.kids(parent).contains(&kid))
      })
   }

   /// Keeps the heights `ops` give the bars of voice messages. Returns what
   /// gives a row that shows another message now its look back.
   pub(super) fn follow_bars(
      &mut self,
      ops: &[Op],
      created: &Created<'_>,
      deleted: &[i32],
   ) -> Vec<Op> {
      let rows = &mut self.player.rows;
      let mut out = Vec::new();
      let mirror = &self.mirror;
      // What gives bars back is sent after the whole batch, so the last height
      // in it counts.
      let mut heights = HashMap::new();
      for op in ops {
         if let Op::Create { id, props, .. } | Op::Update { id, props } = op
            && let Some(height) = get_prop(props, Prop::HEIGHT)
         {
            heights.insert(*id, height);
         }
      }
      rows.retain(|&id, row| {
         let count = row.bars.len();
         row.bars
            .retain(|bar| !deleted.contains(&bar.id) && !created.contains_key(&bar.id));
         let whole = row.bars.len() == count
            && !created.contains_key(&id)
            && Self::player_of(mirror, id).is_some();
         let mut other = !whole;
         for bar in &mut row.bars {
            if let Some(&height) = heights.get(&bar.id) {
               bar.height = height.clone();
               other = true;
            }
         }
         if other {
            out.extend(row.give_back());
         }
         whole
      });
      for op in ops {
         let (Op::Children { id, .. } | Op::ChildEdits { id, .. }) = op else {
            continue;
         };
         let mut old = rows.remove(id);
         if let Some(row) = &mut old {
            out.extend(row.give_back());
         }
         let kids = mirror.kids(*id);
         if !(5..=SPAN / 3).contains(&kids.len()) || Self::player_of(mirror, *id).is_none() {
            continue;
         }
         // Nothing else is as narrow and as tall.
         let bars = kids.iter().map(|&id| {
            let Some((kind, props)) = created.get(&id) else {
               let old = &mut old.as_mut()?.bars;
               let at = old.iter().position(|bar| bar.id == id)?;
               return Some(old.swap_remove(at));
            };
            let height = *heights.get(&id)?;
            if **kind != ViewKind::View
               || get_prop(props, prop!("width")).and_then(super::number) != Some(2.0)
               || !super::number(height).is_some_and(|h| (2.0..=26.0).contains(&h))
               || get_prop(props, prop!("scaleY")).is_some()
               || get_prop(props, prop!("translateY")).is_some()
            {
               return None;
            }
            Some(Bar {
               id,
               height: height.clone(),
            })
         });
         if let Some(bars) = bars.collect::<Option<Vec<_>>>() {
            let row = Row {
               bars,
               plays: false,
               ours: false,
               laid_out: false,
            };
            rows.insert(*id, row);
         }
      }
      for (&id, row) in rows {
         row.plays = Self::pauses(mirror, id);
      }
      let player = &mut self.player;
      player.wake();
      // Drawing was given up while the bars still had our look.
      if player.refused && !player.running {
         out.extend(player.rows.values_mut().flat_map(Row::give_back));
      }
      out
   }
}

fn wanted() -> bool {
   SPECTRUM.any() || WAVE.any()
}

/// Says once why a message that plays keeps Discord's look.
fn keep(why: &'static str) {
   static SAID: Mutex<Vec<&str>> = Mutex::new(Vec::new());
   let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
   if !said.contains(&why) {
      said.push(why);
      drop(said);
      log::warn!("audio-spectrum: keeping Discord's bars: {why}");
   }
}

/// Follow the latest report. File reads and the spectrum run outside the UI
/// lock.
fn play() {
   let mut sound = None;
   let mut levels = Vec::new();
   let mut serving = 0;
   let mut previous = Duration::ZERO;
   loop {
      let start = Instant::now();
      let (turn, row, now) = {
         let player = &patches().player;
         (player.turn, player.row(), player.now(player.turn, start))
      };
      if turn != serving {
         sound = None;
         serving = turn;
         levels.clear();
      }
      let (spectrum, wave) = (SPECTRUM.any(), WAVE.any());
      let mut failed = false;
      let mut drawn = Vec::new();
      if let Some((length, position, bars)) = now.filter(|_| row.is_some() && (spectrum || wave)) {
         if sound.is_none() {
            sound = Sound::playing(length).map_err(keep).ok();
         }
         if let Some(heard) = sound.as_ref().and_then(|sound| sound.around(position)) {
            // A seek must not leave the old pitches ringing over the new ones.
            if position < previous || position.abs_diff(previous) > SILENT / 2 {
               levels.fill(0.0);
            }
            previous = position;
            levels.resize(bars, 0.0);
            drawn = looks(&heard, &mut levels, spectrum, wave);
         } else {
            failed = true;
         }
      }
      let mut batch = Batch::Empty;
      let arrived = bridge::apply_ops_with(|| {
         let ops = patches().player.answer(turn, row, start, &drawn, failed);
         if !ops.is_empty() {
            batch = Batch::Arrived;
         }
         ops
      });
      if !arrived {
         batch = Batch::Lost;
      }
      if patches().player.settle(batch) {
         break;
      }
      thread::sleep(FRAME.saturating_sub(start.elapsed()));
   }
}

/// A message as Discord decoded it: 48 kHz, 16 bits, one channel or two.
struct Sound {
   file:     File,
   channels: u16,
}

impl Sound {
   /// The decoder and bar layout are known only on these Android builds.
   fn playing(length: Duration) -> Result<Self, &'static str> {
      #[cfg(target_os = "android")]
      if !crate::discord_update::installed()
         .is_ok_and(|info| matches!(info.version_code, 359_211 | 360_112 | 360_208 | 361_204))
      {
         return Err("unrecognized Discord build");
      }
      let state = phoenix_runtime::state().ok_or("no app directory")?;
      Self::open(
         &state.files_dir().with_file_name("cache/voice-messages"),
         length,
      )
   }

   /// The only file in `folder`, if it is as long as the message that plays.
   fn open(folder: &Path, length: Duration) -> Result<Self, &'static str> {
      let files = fs::read_dir(folder).map_err(|_| "Discord decoded none")?;
      let mut files = files.filter(|entry| {
         entry.as_ref().ok().is_none_or(|file| {
            let name = file.file_name();
            let name = name.as_encoded_bytes();
            name.starts_with(b"play-") && name.ends_with(b".wav")
         })
      });
      let entry = files
         .next()
         .and_then(Result::ok)
         .ok_or("Discord decoded none")?;
      if files.next().is_some() {
         return Err("Discord decoded several");
      }
      if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
         return Err("no regular WAV file");
      }
      let file = File::open(entry.path()).map_err(|_| "could not open the WAV file")?;
      let mut header = [0; HEADER];
      let read = file.read_exact_at(&mut header, 0);
      let word = |at| u16::from_le_bytes([header[at], header[at + 1]]);
      let channels = word(22);
      if read.is_err()
         || !header.starts_with(b"RIFF")
         || header[8..16] != *b"WAVEfmt "
         || word(26) != 0
         || header[36..40] != *b"data"
         || [word(20), word(24), word(34)] != [1, 48_000, 16]
         || !(1..=2).contains(&channels)
      {
         return Err("the decoded sound has another form");
      }
      let bytes = file
         .metadata()
         .map_err(|_| "could not read the WAV file")?
         .len();
      let data = u32::from_le_bytes([header[40], header[41], header[42], header[43]]);
      if data == 0 || bytes != u64::from(data) + 44 {
         return Err("incomplete WAV file");
      }
      let decoded = Duration::from_millis(u64::from(data) / (96 * u64::from(channels)));
      if decoded.abs_diff(length) > Duration::from_millis(100) {
         return Err("the decoded sound has another length");
      }
      Ok(Self { file, channels })
   }

   /// The samples around `position`, one of every two frames. There is silence
   /// after the last.
   fn around(&self, position: Duration) -> Option<[f32; SPAN]> {
      let size = 4 * usize::from(self.channels);
      let first = usize::try_from(24 * position.as_millis()).unwrap_or(0);
      let first = HEADER + first.saturating_sub(SPAN / 2) * size;
      let mut bytes = [0; 8 * SPAN];
      // Discord unlinks the old file before it starts a second message.
      if !self.file.metadata().is_ok_and(|info| info.nlink() > 0) {
         keep("the WAV file was released");
         return None;
      }
      self
         .file
         .read_at(&mut bytes[..SPAN * size], first as u64)
         .map_err(|_| keep("could not read the WAV file"))
         .ok()?;
      Some(array::from_fn(|index| {
         let frames = bytes[index * size..][..size].as_chunks::<2>().0;
         let sum = frames
            .iter()
            .map(|sample| f32::from(i16::from_le_bytes(*sample)))
            .sum::<f32>();
         sum / (f32::from(2 * self.channels) * 32768.0)
      }))
   }
}

/// How tall the bars are for what is `heard`, and how far up each is. `levels`
/// holds how loud each was drawn last.
#[expect(clippy::cast_precision_loss, reason = "a number of bars")]
fn looks(heard: &[f32; SPAN], levels: &mut [f32], spectrum: bool, wave: bool) -> Vec<[f32; 2]> {
   let count = levels.len();
   // So few bars show a wave only as part of a longer line.
   let columns = trace(heard, 3 * count).zip(levels).enumerate();
   let looks = columns.map(|(index, ([low, high], level))| {
      let middle = f32::midpoint(low, high);
      if !spectrum {
         return [SWING.mul_add(high - low, LOW), SWING * middle];
      }
      *level = loudness(heard, index as f32 / count as f32).max(*level - FALL);
      let up = if wave { SWAY * middle } else { 0.0 };
      [(HIGH - LOW).mul_add(*level, LOW), up]
   });
   looks.collect()
}

#[cfg(test)]
mod tests {
   use std::{
      env,
      f32::consts::TAU,
      path::PathBuf,
   };

   use phoenix_wire::HostCall;

   use super::*;
   use crate::bridge::Action;

   const BARS: i32 = 34;

   fn height(bar: i32) -> f64 {
      f64::from(2 + bar % 9)
   }

   /// Discord's player as it is in a chat, where nothing in it has an id. Its
   /// bars are numbered from `first` up, and the picture in its button follows.
   fn message(first: i32, plays: bool) -> Vec<Op> {
      let [icon, middle, button, wave, touch, progress, player] =
         [0, 1, 2, 3, 4, 5, 6].map(|above| first + BARS + above);
      let node = |id, kind, props| Op::Create { id, kind, props };
      let bar = |bar| {
         node(first + bar, ViewKind::View, vec![
            (prop!("width"), Value::F64(2.0)),
            (Prop::HEIGHT, Value::F64(height(bar))),
            (prop!("radius"), Value::F64(9999.0)),
         ])
      };
      let kids = |id, ids| Op::Children { id, ids };
      let mut ops = (0..BARS).map(bar).collect::<Vec<_>>();
      ops.extend([
         node(icon, ViewKind::Image, picture(plays)),
         node(middle, ViewKind::View, Vec::new()),
         kids(middle, vec![icon]),
         node(button, ViewKind::Stack, Vec::new()),
         kids(button, vec![middle]),
         node(wave, ViewKind::View, Vec::new()),
         kids(wave, (first..first + BARS).collect()),
         node(touch, ViewKind::View, Vec::new()),
         kids(touch, vec![wave]),
         node(progress, ViewKind::Stack, Vec::new()),
         kids(progress, vec![touch]),
         node(player, ViewKind::View, Vec::new()),
         kids(player, vec![button, progress]),
      ]);
      ops
   }

   fn picture(plays: bool) -> Vec<(Prop, Value)> {
      let picture = if plays { "pause" } else { "play" };
      vec![(Prop::URI, Value::Str(format!("res://ic_mana_{picture}")))]
   }

   /// All Discord changes when the message at `first` starts or stops.
   fn press(first: i32, plays: bool) -> Op {
      Op::Update {
         id:    first + BARS,
         props: picture(plays),
      }
   }

   /// The host says where its player is in a message of two seconds.
   fn says(patches: &mut Patches, state: &str, position: i32) {
      host::load_any();
      let host = host::table().unwrap();
      let args = [
         (Field::Event, Value::Str("playback".to_owned())),
         (Field::Id, Value::Str("1".to_owned())),
         (Field::State, Value::Str(state.to_owned())),
         (Field::PositionMs, Value::I32(position)),
         (Field::DurationMs, Value::I32(2000)),
      ];
      let call = HostCall {
         module: 1,
         method: host.event(Event::Voice).unwrap(),
         args:   Value::Obj(
            args
               .map(|(field, value)| (host.key(field).unwrap(), value))
               .to_vec(),
         ),
         body:   Vec::new(),
      };
      let mut frame = call.encode();
      // An event is laid out like a call.
      frame[0] = 3;
      assert!(matches!(patches.filter(&frame), Action::Pass));
   }

   /// A folder with a decoded message: a second at 400 Hz, then one at 3000.
   fn decoded(name: &str, files: u8) -> PathBuf {
      let folder = env::temp_dir().join(format!("{name}-{}", std::process::id()));
      fs::create_dir(&folder).unwrap();
      let mut phase = 0.0_f32;
      let sound = (0..96_000).flat_map(|frame| {
         phase += TAU * if frame < 48_000 { 400.0 } else { 3000.0 } / 48_000.0;
         #[expect(clippy::cast_possible_truncation, reason = "a quiet tone")]
         let sample = (phase.sin() * 3000.0) as i16;
         sample.to_le_bytes()
      });
      let mut wav = b"RIFF\x24\xEE\x02\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
      wav.extend(b"\x80\xBB\0\0\0\x77\x01\0\x02\0\x10\0data\0\xEE\x02\0");
      assert_eq!(wav.len(), HEADER);
      wav.extend(sound);
      for file in 0..files {
         fs::write(folder.join(format!("play-{file}.wav")), &wav).unwrap();
      }
      folder
   }

   /// How much of its height each bar shows, for the ops of one drawing.
   fn scales(ops: &[Op]) -> Vec<f64> {
      let scale = |op: &Op| {
         let Op::Update { props, .. } = op else {
            panic!("{op:?}");
         };
         match get_prop(props, prop!("scaleY")) {
            Some(Value::F64(scale)) => *scale,
            other => panic!("{other:?}"),
         }
      };
      ops.iter().map(scale).collect()
   }

   fn tallest(ops: &[Op]) -> usize {
      let scales = scales(ops);
      let bars = scales.iter().enumerate();
      bars.max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0
   }

   #[test]
   fn a_message_that_plays_is_drawn_until_it_stops() {
      const LENGTH: Duration = Duration::from_secs(2);
      let folder = decoded("sunbird-voice-plays", 1);
      let sound = Sound::open(&folder, LENGTH).unwrap();
      let mut patches = Patches::default();
      assert!(patches.rewrite(message(10, false), false).is_none());
      // Turned on with the message already there.
      let hold = SPECTRUM.take();

      let mut levels = vec![0.0; BARS as usize];
      let mut drawn = |patches: &mut Patches| {
         let turn = patches.player.turn;
         let (length, position, bars) = patches.player.now(turn, Instant::now())?;
         assert_eq!(length, LENGTH);
         levels.resize(bars, 0.0);
         if bars == 0 {
            return Some(patches.player.draw(&[]));
         }
         let looks = looks(&sound.around(position)?, &mut levels, true, false);
         Some(patches.player.draw(&looks))
      };

      says(&mut patches, "playing", 0);
      assert_eq!(
         drawn(&mut patches),
         Some(Vec::new()),
         "the button still says play"
      );
      assert!(patches.rewrite(vec![press(10, true)], false).is_none());
      says(&mut patches, "playing", 200);
      let first = drawn(&mut patches).unwrap();
      assert_eq!(first.len(), BARS as usize);
      let full = (Prop::HEIGHT, Value::F64(HIGH.into()));
      let all = |ops: &[Op], prop: &(Prop, Value)| {
         ops.iter()
            .all(|op| matches!(op, Op::Update { props, .. } if props.contains(prop)))
      };
      assert!(all(&first, &full));
      assert!(tallest(&first).abs_diff(12) <= 1, "400 Hz");

      let mut high = Vec::new();
      for position in (400..=1600).step_by(200) {
         says(&mut patches, "playing", position);
         high = drawn(&mut patches).unwrap();
      }
      assert!(!all(&high, &full), "laid out once");
      assert!(tallest(&high).abs_diff(27) <= 1, "3000 Hz");

      says(&mut patches, "paused", 1600);
      assert!(drawn(&mut patches).is_none());
      let own = (0..BARS).map(|bar| {
         Op::Update {
            id:    10 + bar,
            props: vec![
               (Prop::HEIGHT, Value::F64(height(bar))),
               (prop!("scaleY"), Value::F64(1.0)),
               (prop!("translateY"), Value::F64(0.0)),
            ],
         }
      });
      assert_eq!(patches.player.stop(), own.collect::<Vec<_>>());
      assert!(patches.player.stop().is_empty());

      says(&mut patches, "playing", 1600);
      assert!(drawn(&mut patches).is_some_and(|ops| all(&ops, &full)));
      let host = host::table().unwrap();
      let app = |patches: &mut Patches, state: &str| {
         let state = (
            host.key(Field::State).unwrap(),
            Value::Str(state.to_owned()),
         );
         patches.hear(host.event(Event::App).unwrap(), &Value::Obj(vec![state]));
      };
      app(&mut patches, "background");
      says(&mut patches, "playing", 1650);
      assert!(drawn(&mut patches).is_none());
      assert_eq!(scales(&patches.player.stop()), [1.0; BARS as usize]);
      app(&mut patches, "active");
      says(&mut patches, "playing", 0);
      assert!(drawn(&mut patches).is_some());
      says(&mut patches, "ended", 2000);
      assert!(drawn(&mut patches).is_none());
      says(&mut patches, "playing", 400);
      SPECTRUM.release(hold);
      says(&mut patches, "playing", 1700);
      assert!(drawn(&mut patches).is_none(), "no plugin wants it");
      fs::remove_dir_all(folder).unwrap();
   }

   #[test]
   fn a_row_that_shows_another_message_gets_its_look_back() {
      let looks = [[20.0, 3.0]; BARS as usize];
      let mut patches = Patches::default();
      patches.rewrite(message(10, true), false);
      patches.rewrite(message(100, false), false);
      assert_eq!(patches.player.draw(&looks).len(), BARS as usize);

      // Discord gives the row to a message with another wave.
      let other = vec![press(10, false), Op::Update {
         id:    12,
         props: vec![(Prop::HEIGHT, Value::F64(19.0))],
      }];
      let sent = patches.rewrite(other.clone(), false).unwrap();
      assert_eq!(sent[..2], other);
      assert!(scales(&sent[2..]).iter().all(|&scale| scale == 1.0));
      let Op::Update { id: 12, props } = &sent[4] else {
         panic!("{:?}", sent[4]);
      };
      assert_eq!(get_prop(props, Prop::HEIGHT), Some(&Value::F64(19.0)));
      assert!(patches.player.draw(&looks).is_empty());

      // The other row plays, then two do, of which neither is certain.
      patches.rewrite(vec![press(100, true)], false);
      let drawn = patches.player.draw(&looks);
      assert!(
         drawn
            .iter()
            .all(|op| matches!(op, Op::Update { id: 100.., .. }))
      );
      patches.rewrite(vec![press(10, true)], false);
      let left = patches.player.draw(&looks);
      assert_eq!(scales(&left), [1.0; BARS as usize]);

      // A row that goes takes its bars along.
      patches.rewrite(vec![press(10, false)], false);
      assert_eq!(patches.player.draw(&looks).len(), BARS as usize);
      let gone = (100..100 + BARS + 7).collect::<Vec<_>>();
      patches.rewrite(vec![Op::Delete { ids: gone }], false);
      assert!(patches.player.draw(&looks).is_empty());
      assert_eq!(patches.player.rows.len(), 1);
   }

   #[test]
   fn an_unrelated_or_reused_view_is_never_drawn() {
      let mut patches = Patches::default();
      let looks = [[20.0, 3.0]; BARS as usize];
      let mut unrelated = message(10, true);
      unrelated.pop();
      patches.rewrite(unrelated, false);
      assert!(patches.player.rows.is_empty());
      let mut changed = message(10, true);
      let Op::Create { props, .. } = &mut changed[0] else {
         unreachable!()
      };
      props.push((prop!("scaleY"), Value::F64(0.25)));
      patches.rewrite(changed, false);
      assert!(patches.player.rows.is_empty());
      patches.rewrite(message(10, true), false);
      assert_eq!(patches.player.draw(&looks).len(), BARS as usize);
      let replacement = Op::Create {
         id:    12,
         kind:  ViewKind::Text,
         props: Vec::new(),
      };
      let restored = patches.rewrite(vec![replacement], false).unwrap();
      assert!(
         restored
            .iter()
            .all(|op| !matches!(op, Op::Update { id: 12, .. }))
      );
      assert_eq!(scales(&restored[1..]), [1.0; BARS as usize - 1]);
      assert!(patches.player.draw(&looks).is_empty());
   }

   #[test]
   fn a_row_taken_out_of_its_list_is_not_drawn() {
      let looks = [[20.0, 3.0]; BARS as usize];
      let list = |ids| Op::Children { id: 1, ids };
      let mut ops = message(10, true);
      let player = vec![10 + BARS + 6];
      ops.extend([
         Op::Children {
            id:  2,
            ids: player,
         },
         list(vec![2]),
      ]);
      let mut patches = Patches::default();
      patches.rewrite(ops, false);
      let first = patches.player.draw(&looks);
      assert_eq!(first.len(), BARS as usize);

      patches.rewrite(vec![list(Vec::new())], false);
      let left = patches.player.draw(&looks);
      assert_eq!(scales(&left), [1.0; BARS as usize]);
      patches.rewrite(vec![list(vec![2])], false);
      assert_eq!(patches.player.draw(&looks), first);
   }

   #[test]
   fn the_last_height_of_a_batch_is_given_back() {
      let looks = [[20.0, 3.0]; BARS as usize];
      let tall = |height| {
         Op::Update {
            id:    12,
            props: vec![(Prop::HEIGHT, Value::F64(height))],
         }
      };
      let same = Op::Children {
         id:  10 + BARS + 3,
         ids: (10..10 + BARS).collect(),
      };
      let last = |ops: &[Op]| {
         let height = |op: &Op| {
            match op {
               Op::Update { id: 12, props } => get_prop(props, Prop::HEIGHT).cloned(),
               _ => None,
            }
         };
         ops.iter().rev().find_map(height)
      };
      for batch in [vec![same, tall(19.0)], vec![
         Op::Delete { ids: vec![11] },
         tall(5.0),
         tall(19.0),
      ]] {
         let mut patches = Patches::default();
         let mut ops = message(10, true);
         ops.insert(BARS as usize, tall(7.0));
         patches.rewrite(ops, false);
         patches.player.draw(&looks);
         assert_eq!(last(&patches.player.stop()), Some(Value::F64(7.0)));
         patches.player.draw(&looks);
         let sent = patches.rewrite(batch, false).unwrap();
         assert!(
            scales(&sent[sent.len() - 5..])
               .iter()
               .all(|&scale| scale == 1.0)
         );
         assert_eq!(last(&sent), Some(Value::F64(19.0)));
      }
   }

   #[test]
   fn what_did_not_arrive_is_sent_again() {
      let looks = [[20.0, 3.0]; BARS as usize];
      let mut patches = Patches::default();
      patches.rewrite(message(10, true), false);
      let player = &mut patches.player;
      let first = player.draw(&looks);
      assert!(!player.settle(Batch::Lost));
      assert!(!player.settle(Batch::Empty), "nothing was sent");
      assert_eq!(player.draw(&looks), first);
      assert_ne!(player.draw(&looks), first, "laid out once");

      let back = player.stop();
      assert!(!player.settle(Batch::Lost));
      assert_eq!(player.stop(), back);
      assert!(player.settle(Batch::Arrived));

      let second = Duration::from_secs(1);
      player.report("a", second, Duration::ZERO, Instant::now());
      for batch in [Batch::Lost, Batch::Arrived].repeat(TRIES as usize) {
         assert!(!player.settle(batch), "only some are lost");
      }
      for _ in 1..TRIES {
         assert!(!player.settle(Batch::Lost));
         assert!(!player.settle(Batch::Empty), "overtaken by a newer report");
      }
      assert!(player.settle(Batch::Lost), "nothing arrives");
      assert!(player.refused);

      let sent = patches.rewrite(vec![press(10, true)], false).unwrap();
      assert_eq!(sent[0], press(10, true));
      assert_eq!(sent[1..], back, "with Discord's next batch");
      assert!(patches.rewrite(vec![press(10, true)], false).is_none());
   }

   #[test]
   fn a_newer_report_is_not_stopped() {
      let mut player = Player::default();
      let ms = Duration::from_millis;
      let start = Instant::now();
      // Discord had said nothing for so long that nothing was drawn.
      player.report("a", ms(60_000), ms(0), start + ms(1));
      player.answer(1, None, start, &[], false);
      assert!(player.playing.is_some());
      player.answer(1, None, start + ms(2), &[], false);
      assert!(player.playing.is_none());
   }

   #[test]
   fn only_the_message_that_plays_is_read() {
      let open = |files, millis, header: &[u8]| {
         let folder = decoded("sunbird-voice-open", files);
         if !header.is_empty() {
            fs::write(folder.join("play-0.wav"), header).unwrap();
         }
         let sound = Sound::open(&folder, Duration::from_millis(millis));
         fs::remove_dir_all(folder).unwrap();
         sound.err()
      };
      assert_eq!(open(1, 2080, &[]), None);
      assert_eq!(open(0, 2000, &[]), Some("Discord decoded none"));
      assert_eq!(open(2, 2000, &[]), Some("Discord decoded several"));
      let length = Some("the decoded sound has another length");
      assert_eq!(open(1, 1800, &[]), length);
      let form = Some("the decoded sound has another form");
      assert_eq!(open(1, 2000, b"RIFF"), form);
      assert_eq!(open(1, 2000, &[0; 200]), form);
      let folder = decoded("sunbird-voice-released", 1);
      let sound = Sound::open(&folder, Duration::from_secs(2)).unwrap();
      fs::remove_dir_all(folder).unwrap();
      assert!(sound.around(Duration::ZERO).is_none());
   }

   #[test]
   fn follows_the_speed_and_a_seek() {
      let mut player = Player::default();
      let start = Instant::now();
      let ms = Duration::from_millis;
      let mut said = |id, position, at| player.report(id, ms(60_000), ms(position), start + ms(at));
      assert_eq!(said("a", 0, 0), Some(1));
      assert_eq!(said("a", 400, 200), None);
      // Ten seconds on, at the same speed.
      assert_eq!(said("a", 10_800, 400), None);
      let at = |player: &Player, turn, at| Some(player.now(turn, start + ms(at))?.1);
      assert_eq!(at(&player, 1, 500), Some(ms(11_000)));
      assert_eq!(at(&player, 1, 1000), None, "Discord says nothing any more");
      assert_eq!(
         player.report("b", ms(5000), ms(0), start + ms(600)),
         Some(2)
      );
      assert_eq!(at(&player, 1, 600), None, "another message plays");
      assert_eq!(at(&player, 2, 600), Some(ms(0)));
   }

   #[test]
   fn only_a_message_no_row_ever_showed_is_lost() {
      let mut patches = Patches::default();
      let ms = Duration::from_millis;
      let lost = |patches: &mut Patches, id, position| {
         let player = &mut patches.player;
         player.report(id, ms(60_000), ms(position), Instant::now());
         player.lost()
      };
      patches.rewrite(message(10, false), false);
      assert!(!lost(&mut patches, "a", 0), "the button changes next");
      assert!(lost(&mut patches, "a", 800));

      assert!(!lost(&mut patches, "b", 0));
      patches.rewrite(vec![press(10, true)], false);
      assert!(!lost(&mut patches, "b", 200));
      let gone = vec![10 + BARS + 6];
      patches.rewrite(vec![Op::Delete { ids: gone }], false);
      assert!(patches.player.row().is_none());
      assert!(!lost(&mut patches, "b", 800), "its chat was closed");
      patches.player.playing = None;
      assert!(!lost(&mut patches, "b", 3000), "it goes on without one");
      assert!(!lost(&mut patches, "b", 3200));
   }

   #[test]
   fn the_wave_moves_the_bars() {
      let heard = array::from_fn(|index| {
         #[expect(clippy::cast_precision_loss, reason = "a few thousand")]
         let turn = index as f32 / 60.0;
         (turn * TAU).sin()
      });
      let mut levels = [0.0; BARS as usize];
      let wave = looks(&heard, &mut levels, false, true);
      let [up, down] =
         [f32::max, f32::min].map(|end| wave.iter().map(|look| look[1]).fold(0.0, end));
      assert!(up > 0.9 * SWING && down < -0.9 * SWING, "{up} {down}");
      assert!(
         wave
            .iter()
            .all(|[tall, up]| up.abs() + tall / 2.0 <= HIGH / 2.0 + 0.1)
      );
      let both = looks(&heard, &mut levels, true, true);
      assert!(both.iter().all(|[tall, up]| up.abs() + tall / 2.0 <= 20.0));
      assert!(both.iter().any(|[_, up]| *up > 0.9 * SWAY));
      let still = looks(&heard, &mut levels, true, false);
      assert!(still.iter().all(|[_, up]| *up == 0.0));
   }
}

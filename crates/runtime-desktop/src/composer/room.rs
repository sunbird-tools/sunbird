//! Makes the message box as wide as its row, under the plugin buttons in it,
//! for [`super::flow`]. Two absolute children measure the box and the right
//! edge of the row without replacing either background.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::VecDeque,
   hash::{
      DefaultHasher,
      Hasher as _,
   },
   ptr,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         Ordering,
      },
   },
};

use crate::gpui::{
   self,
   RawDiv,
   W_FULL,
   gpui_px,
   gpui_rems,
   push_div,
   raw_div,
   style_div,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ROW: AtomicU32 = AtomicU32::new(0);

pub fn supported() -> bool {
   super::input::located()
      && super::flow::located()
      && crate::elements::supported()
      && crate::mana_theme::is_supported()
}

pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire) && crate::elements::supported()
}

/// Button registration can run off the UI thread. Only the theme flush can
/// install or remove the quad hook.
pub fn refresh() {
   // The text is beside the buttons or away from them, never both.
   static ONE: Mutex<()> = Mutex::new(());
   let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
   super::place::update();
   ROW.fetch_add(1, Ordering::Relaxed);
   let on = crate::config::load().wide_composer
      && !super::place::wanted()
      && super::buttons::any()
      && supported();
   if ACTIVE.swap(on, Ordering::AcqRel) != on {
      crate::mana_theme::request_apply();
   }
}

type Bounds = [f32; 4];

/// Rounding can move an edge a pixel. A button moves it much further.
const EDGE: f32 = 1.5;
/// Rounding changes the root font size by less, a step of the zoom by more.
const REM: f32 = 0.5;
/// The least room beside the buttons for a first line, one wide letter.
const LEAST_REMS: f32 = 1.0;
const MAX_REFITS: u8 = 4;
const BOXES: usize = 8;

/// A draft's lines, and how high they are.
#[derive(Clone, Copy)]
pub(super) struct Lines {
   pub(super) count: usize,
   pub(super) all:   f32,
   /// How much another line adds, the space before it included.
   pub(super) next:  f32,
}

/// A draft too long for its box.
#[derive(Clone, Copy)]
struct Tall {
   /// How high the box gets, as far as it showed.
   full:  f32,
   /// How high the draft's lines and the box were when painted last.
   drawn: Option<[f32; 2]>,
}

#[derive(Default)]
struct Room {
   /// The entity ID of the box's editor. It can outlive a channel switch.
   editor:  u64,
   hue:     Option<f32>,
   field:   Option<Bounds>,
   area:    Option<Bounds>,
   /// The hash of the draft drawn last. None for a box that keeps the width
   /// Discord gives it.
   draft:   Option<u64>,
   /// How much of the row the buttons take from the text.
   taken:   f32,
   /// Goes up with every change of what the first line shares its width with.
   version: u8,
   /// The draft's lines, as laid out for this render.
   lines:   Option<Lines>,
   /// What the box's editor keeps this render's layouts in: the first one with
   /// the draft's text. The message list lays out an edited message with the
   /// same text later.
   cache:   Option<usize>,
   /// The draft scrolls. The buttons don't scroll along, so the text is below
   /// them until it is shorter.
   tall:    Option<Tall>,
   /// What the box has over and under its lines, which Discord's UI density and
   /// themes change. Known once it grew along with them.
   padding: Option<f32>,
   /// How high the draft's lines and the box were when painted last.
   grown:   Option<[f32; 2]>,
   /// The root font size, a 3.5th of the row's marker.
   rem:     f32,
   row:     u32,
   span:    f32,
   refits:  u8,
}

impl Room {
   fn start(&mut self, hue: f32, text: &str) {
      self.hue = Some(hue);
      self.field = None;
      self.area = None;
      self.lines = None;
      self.cache = None;
      // The placeholder ends at the buttons, and what reads from the right
      // starts there.
      self.draft = (!text.is_empty() && !from_the_right(text)).then(|| hash(text.as_bytes()));
      if self.draft.is_none() && self.tall.take().is_some() {
         self.version = self.version.wrapping_add(1);
      }
   }

   fn drawing(&self, hue: f32) -> Drawing {
      Drawing {
         hue,
         taken: (self.draft.is_some() && self.taken > EDGE).then_some(self.taken),
         below: self.below(),
      }
   }

   /// Whether the draft is below the buttons from its first line on.
   fn below(&self) -> bool {
      let crowded = self.span > 0.0 && self.span - self.taken < LEAST_REMS * self.rem;
      self.draft.is_some() && (self.tall.is_some() || crowded)
   }

   fn painted(&mut self, field: bool, bounds: Bounds, row: u32) -> bool {
      if field {
         self.field = Some(bounds);
      } else {
         self.area = Some(bounds);
      }
      let (Some([left, _, width, height]), Some([right, _, line, _])) = (self.field, self.area)
      else {
         return false;
      };
      // The row marker ends at the inner right edge and is as wide as a
      // single line is tall. Consume this pair only once.
      self.hue = None;
      let below = self.below();
      let rem = line / 3.5;
      // A quote's first line counts its bar in it, and the box may get higher.
      let zoomed = (self.rem - rem).abs() > REM;
      if zoomed {
         self.rem = rem;
         self.tall = None;
         self.padding = None;
         self.grown = None;
         self.version = self.version.wrapping_add(1);
      }
      let span = right + line - left;
      let short = span - width;
      // A window drag changes the available width without changing buttons.
      if self.row != row || (self.span - span).abs() > EDGE {
         self.row = row;
         self.span = span;
         self.refits = 0;
      }
      if self.draft.is_none() {
         // The box has the width Discord gives it.
         self.take(short.max(0.0));
         return false;
      }
      let taken = self.taken;
      if short.abs() <= EDGE {
         self.refits = 0;
      } else if self.refits < MAX_REFITS {
         self.refits += 1;
         // Buttons that need more than the row take more than all of it.
         self.take((taken + short).clamp(0.0, 2.0 * span.max(0.0)));
      } else {
         // A host that ignores the margin must not trigger unlimited redraws
         // or lose the line to buttons that are not there.
         self.take(0.0);
      }
      let moved = (self.taken - taken).abs() > EDGE;
      let again = zoomed | moved | self.overflows(height);
      let turned = self.below() != below;
      if turned {
         self.version = self.version.wrapping_add(1);
      }
      again | turned
   }

   /// Whether the draft began or stopped to be too long for a box `height`
   /// high.
   fn overflows(&mut self, height: f32) -> bool {
      let Some(Lines { count, all, next }) = self.lines else {
         return false;
      };
      let around = height - all;
      if let Some([lines, before]) = self.grown.replace([all, height])
         && (all - lines).abs() > EDGE
         && ((all - lines) - (height - before)).abs() < EDGE
      {
         self.padding = Some(around);
      }
      // A single line always fits. Lines higher than the box scroll for sure.
      let scrolls = count > 1 && around + EDGE < self.padding.unwrap_or_default();
      let was = self.tall;
      self.tall = match was {
         None => {
            scrolls.then_some(Tall {
               full:  height,
               drawn: None,
            })
         },
         // The window got higher and the lines fit by now, beside the buttons
         // maybe as well.
         Some(Tall {
            drawn: Some([lines, before]),
            ..
         }) if !scrolls && (lines - all).abs() < EDGE && height > before + EDGE => None,
         Some(Tall { full, .. }) => {
            let full = if scrolls { height } else { full.max(height) };
            // The first line may take one more beside the buttons.
            let padding = self.padding.unwrap_or_else(|| around.max(0.0));
            (all + next + padding > full).then_some(Tall {
               full,
               drawn: Some([all, height]),
            })
         },
      };
      let moves = self.tall.is_some() != was.is_some();
      if moves {
         self.version = self.version.wrapping_add(1);
      }
      moves
   }

   /// Whether `cache` is the one of this box's editor, the first with its draft
   /// since the box was rendered.
   fn lays_out(&mut self, cache: usize) -> bool {
      *self.cache.get_or_insert(cache) == cache
   }

   fn take(&mut self, taken: f32) {
      if (self.taken - taken).abs() > EDGE {
         self.taken = taken;
         self.version = self.version.wrapping_add(1);
      }
   }
}

fn hash(text: &[u8]) -> u64 {
   let mut hasher = DefaultHasher::new();
   hasher.write(text);
   hasher.finish()
}

/// Whether `c` is punctuation of Hebrew, Arabic or Syriac, which sets the
/// direction as a letter does. Their digits and vowel signs don't.
const fn right_to_left_mark(c: char) -> bool {
   matches!(
      c,
      '\u{5BE}' | '\u{5C0}' | '\u{5C3}' | '\u{5C6}' | '\u{5F3}' | '\u{5F4}' | '\u{608}' | '\u{60B}' | '\u{60D}'
         | '\u{61B}'..='\u{61F}' | '\u{66D}' | '\u{6D4}' | '\u{700}'..='\u{70D}'
   )
}

/// Whether the first line of `text` is read from the right, so that Discord
/// sets it against the box's right edge. A direction mark says so as well as a
/// letter.
fn from_the_right(text: &str) -> bool {
   const LEFT_TO_RIGHT: char = '\u{200E}';
   const RIGHT_TO_LEFT: char = '\u{200F}';
   const ARABIC_LETTER: char = '\u{61C}';
   text
      .lines()
      .next()
      .and_then(|line| {
         line.chars().find(|c| {
            c.is_alphabetic()
               || matches!(*c, LEFT_TO_RIGHT | RIGHT_TO_LEFT | ARABIC_LETTER)
               || right_to_left_mark(*c)
         })
      })
      .is_some_and(|c| {
         matches!(
            c,
            RIGHT_TO_LEFT
               | '\u{590}'..='\u{8FF}'
               | '\u{FB1D}'..='\u{FDFF}'
               | '\u{FE70}'..='\u{FEFF}'
               | '\u{10800}'..='\u{10FFF}'
               | '\u{1E800}'..='\u{1EFFF}'
         )
      })
}

#[derive(Clone, Copy)]
pub(super) struct Drawing {
   hue:   f32,
   taken: Option<f32>,
   below: bool,
}

/// How the box of `editor` shares its row with the buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shared {
   pub(super) editor:  u64,
   pub(super) rem:     f32,
   /// How much of the first line the buttons beside it take.
   pub(super) taken:   f32,
   pub(super) version: u8,
}

#[derive(Default)]
struct Rooms {
   recent:  VecDeque<Room>,
   next:    u16,
   /// What the buttons took in the box painted last and its root font size,
   /// which are the best guess for one that was not painted yet.
   taken:   f32,
   rem:     f32,
   /// What is over and under the lines, the same in every box.
   padding: Option<f32>,
}

impl Rooms {
   fn start(&mut self, editor: u64, text: &str) -> Drawing {
      let mut room = self
         .recent
         .iter()
         .position(|room| room.editor == editor)
         .and_then(|i| self.recent.remove(i))
         .unwrap_or_else(|| {
            Room {
               editor,
               taken: self.taken,
               rem: self.rem,
               ..Room::default()
            }
         });
      // A fresh hue per render keeps late paints from matching the next one.
      self.next = self.next.wrapping_add(1);
      let hue = f32::from(self.next) / 65_536.0;
      room.padding = self.padding;
      room.start(hue, text);
      let drawing = room.drawing(hue);
      self.recent.push_front(room);
      self.recent.truncate(BOXES);
      drawing
   }

   fn painted(&mut self, hue: f32, field: bool, bounds: Bounds, row: u32) -> bool {
      let Some(room) = self.recent.iter_mut().find(|room| room.hue == Some(hue)) else {
         return false;
      };
      let moves = room.painted(field, bounds, row);
      self.taken = room.taken;
      self.rem = room.rem;
      self.padding = room.padding;
      moves
   }

   fn shared(&mut self, text: &[u8], cache: usize) -> Option<Shared> {
      if self.recent.is_empty() {
         return None;
      }
      let draft = Some(hash(text));
      let room = self
         .recent
         .iter_mut()
         .filter(|room| room.draft == draft)
         .find_map(|room| room.lays_out(cache).then_some(room))?;
      let Drawing { taken, below, .. } = room.drawing(0.0);
      Some(Shared {
         editor:  room.editor,
         rem:     room.rem,
         taken:   taken.filter(|_| !below).unwrap_or(0.0),
         version: room.version,
      })
   }

   fn scrolls(&self) -> bool {
      self.recent.front().is_some_and(|room| room.tall.is_some())
   }

   fn laid_out(&mut self, editor: u64, lines: Lines) {
      if let Some(room) = self.recent.iter_mut().find(|room| room.editor == editor) {
         room.lines = Some(lines);
      }
   }
}

thread_local! {
   static ROOMS: RefCell<Rooms> = RefCell::default();
   pub(super) static DRAWING: Cell<Option<Drawing>> = const { Cell::new(None) };
}

pub(super) fn begin(editor: u64, text: &str) -> Drawing {
   ROOMS.with_borrow_mut(|rooms| rooms.start(editor, text))
}

/// The message box drawing `text` as its draft, if that is one to be as wide as
/// its row and its editor keeps its layouts in `cache`.
pub(super) fn shared(text: &[u8], cache: usize) -> Option<Shared> {
   ROOMS.with_borrow_mut(|rooms| rooms.shared(text, cache))
}

/// Whether the draft of the box rendered last scrolls.
pub(super) fn scrolls() -> bool {
   ROOMS.with_borrow(Rooms::scrolls)
}

/// The root font size of the box painted last, 0 before there was one.
pub(super) fn rem() -> f32 {
   ROOMS.with_borrow(|rooms| rooms.rem)
}

/// Notes the lines the box of `editor` has its draft in.
pub(super) fn laid_out(editor: u64, lines: Lines) {
   ROOMS.with_borrow_mut(|rooms| rooms.laid_out(editor, lines));
}

// Distinct from header icon markers. Zero alpha would skip the paint.
const MARK: f32 = 0.314_159_2;
const FIELD: f32 = 0.718_281_8;
const AREA: f32 = 0.618_034;
const ALPHA: f32 = 1.0 / 2048.0;

/// # Safety
/// `out` is the live, uniquely held native Div just named by Discord.
pub(super) unsafe fn named(field: bool, out: *mut RawDiv) {
   let Some(drawing) = DRAWING.get() else { return };
   let (Some(layout), Some(mut marker)) = (gpui::layout(), raw_div()) else {
      return;
   };
   style_div(&mut marker, |s| {
      s.set(s.at.position, 1u8); // Absolute
      s.length(s.at.inset[0], gpui_px(0.0));
      if field {
         s.length(s.at.inset[3], gpui_px(0.0));
         s.lengths(&s.at.size, W_FULL);
      } else {
         // Leave Discord's end padding, 16px that grow with the zoom. A single
         // line with its padding measures 3.5rem, including when the first
         // draft already wraps.
         s.length(s.at.inset[1], gpui_rems(1.0));
         s.length(s.at.size[0], gpui_rems(3.5));
         s.length(s.at.size[1], gpui_px(1.0));
      }
      s.solid_background([drawing.hue, MARK, if field { FIELD } else { AREA }, ALPHA]);
   });
   let mut div = RawDiv::zeroed();
   // SAFETY: the decoded native size fits the scratch buffer, but Discord's
   // return slot may be smaller than RawDiv. Move only the live bytes.
   unsafe { ptr::copy_nonoverlapping(out.cast(), div.as_mut_ptr(), layout.div.size) };
   if field && let Some(taken) = drawing.taken {
      style_div(&mut div, |s| {
         if drawing.below {
            // Lines scrolled up to there end under the buttons.
            s.length(s.at.margin[0], gpui_rems(2.75));
         }
         s.length(s.at.margin[1], gpui_px(-taken));
      });
   }
   let div = push_div(div, marker);
   // SAFETY: move the resulting div back into its original return slot.
   unsafe { ptr::copy_nonoverlapping(div.as_ptr(), out.cast(), layout.div.size) };
}

pub fn quad_painted([hue, mark, part, _]: [f32; 4], bounds: Bounds) {
   if !matches!((mark, part), (MARK, FIELD | AREA)) {
      return;
   }
   let row = ROW.load(Ordering::Relaxed);
   if ROOMS.with_borrow_mut(|rooms| rooms.painted(hue, matches!(part, FIELD), bounds, row)) {
      super::buttons::invalidate_composers();
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   // One 56px line beside plugin buttons, the box as wide as the row, whose
   // inner edge is 16px from its right one, and that edge.
   const BESIDE: Bounds = [447.0, 735.0, 500.0, 56.0];
   const WIDE: Bounds = [447.0, 735.0, 817.0, 56.0];
   const END: Bounds = [1208.0, 735.0, 56.0, 1.0];
   const BUTTONS: f32 = 317.0;

   fn draw(rooms: &mut Rooms, text: &str, field: Bounds, row: u32) -> bool {
      let drawing = rooms.start(1, text);
      assert!(!rooms.painted(drawing.hue, false, END, row));
      rooms.painted(drawing.hue, true, field, row)
   }

   #[test]
   fn a_draft_has_the_whole_row_from_its_first_word() {
      let mut rooms = Rooms::default();
      assert!(!draw(&mut rooms, "", BESIDE, 0));
      assert_eq!(rooms.start(1, "").taken, None, "the placeholder ends early");
      assert_eq!(rooms.start(1, "word").taken, Some(BUTTONS));
      assert_eq!(rooms.shared(b"word", 1).unwrap().taken, BUTTONS);
      assert_eq!(rooms.shared(b"other text", 1), None);
      for text in ["word", "word word", "word\nword", "w"] {
         assert!(!draw(&mut rooms, text, WIDE, 0), "typing moves nothing");
      }
      assert_eq!(rooms.start(2, "draft").taken, Some(BUTTONS), "another box");

      let mut rooms = Rooms::default();
      assert!(draw(&mut rooms, "kept draft", BESIDE, 0), "the first box");
      assert!(!draw(&mut rooms, "kept draft", WIDE, 0));
   }

   #[test]
   fn another_button_shortens_the_first_line() {
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", BESIDE, 0);
      draw(&mut rooms, "word", WIDE, 0);
      let before = rooms.shared(b"word", 1).unwrap();
      let mut squeezed = WIDE;
      squeezed[2] -= 40.0;
      assert!(draw(&mut rooms, "word", squeezed, 1));
      let after = rooms.shared(b"word", 1).unwrap();
      assert_eq!(after.taken, BUTTONS + 40.0);
      assert_ne!(
         before.version, after.version,
         "the old layout must not be found again"
      );
   }

   /// A box whose padding showed when a draft got its second line.
   fn grown(around: f32, between: f32) -> Rooms {
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", BESIDE, 0);
      for count in [1, 2] {
         assert_eq!(
            draw_lines(&mut rooms, count, between, around, 468.0),
            (false, false)
         );
      }
      rooms
   }

   /// Draws `count` lines with `between` two of them in a box that has `around`
   /// over and under them and gets `full` high, for whether it is drawn again
   /// and then below the buttons.
   fn draw_lines(
      rooms: &mut Rooms,
      count: usize,
      between: f32,
      around: f32,
      full: f32,
   ) -> (bool, bool) {
      const LINE: f32 = 22.0;
      let drawing = rooms.start(1, "draft");
      #[expect(clippy::cast_precision_loss, reason = "a few lines")]
      let all = (count as f32).mul_add(LINE, (count as f32 - 1.0) * between);
      rooms.laid_out(1, Lines {
         count,
         all,
         next: LINE + between,
      });
      let top = WIDE[1] + if drawing.below { 36.0 } else { 0.0 };
      rooms.painted(drawing.hue, false, END, 0);
      let field = [WIDE[0], top, WIDE[2], (all + around).min(full)];
      let moved = rooms.painted(drawing.hue, true, field, 0);
      (moved, rooms.start(1, "draft").below)
   }

   #[test]
   fn a_draft_too_long_for_the_box_is_below_the_buttons() {
      let mut rooms = grown(34.0, 0.0);
      let mut lines = |count| draw_lines(&mut rooms, count, 0.0, 34.0, 468.0);
      for count in [1, 2, 19] {
         assert_eq!(lines(count), (false, false), "{count} lines fit");
      }
      assert_eq!(lines(20), (true, true), "474 pixels scroll in 468");
      for count in [40, 20, 19] {
         assert_eq!(lines(count), (false, true), "{count} lines stay below");
      }
      assert_eq!(lines(18), (true, false), "one more still fits");
      assert_eq!(lines(19), (false, false));

      lines(20);
      let shared = rooms.shared(b"draft", 1).unwrap();
      assert_eq!(shared.taken, 0.0, "no line is beside the buttons");
      assert!(rooms.scrolls());
      assert_eq!(rooms.start(1, "draft").taken, Some(BUTTONS));
      rooms.start(1, "");
      assert!(!rooms.start(1, "next draft").below, "a sent draft is gone");
      rooms.start(1, "draft");
      assert_ne!(
         rooms.shared(b"draft", 1).unwrap().version,
         shared.version,
         "its lines were not beside the buttons"
      );
   }

   #[test]
   fn punctuation_of_a_script_read_from_the_right_counts_as_its_letters_do() {
      for text in ["\u{61F} abc", "\"\u{5D0}", "1 \u{60C}\u{627}"] {
         assert!(from_the_right(text), "{text}");
      }
      for text in ["abc \u{61F}", "\u{661}\u{662} abc", "? abc", "12"] {
         assert!(!from_the_right(text), "{text}");
      }
   }

   #[test]
   fn a_first_line_with_room_for_a_letter_stays_beside_the_buttons() {
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", [WIDE[0], WIDE[1], 40.0, WIDE[3]], 0);
      for text in ["w", "w word"] {
         let drawing = rooms.start(1, text);
         assert!(!drawing.below, "{text}");
         assert_eq!(rooms.shared(text.as_bytes(), 1).unwrap().taken, 777.0);
      }
   }

   #[test]
   fn a_draft_without_room_beside_the_buttons_is_below_them() {
      let field = |width| [WIDE[0], WIDE[1], width, WIDE[3]];
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", field(10.0), 0);
      assert!(!rooms.start(1, "").below, "the placeholder stays");
      for text in ["w", "word", "word word"] {
         let drawing = rooms.start(1, text);
         assert!(drawing.below, "{text}");
         assert_eq!(drawing.taken, Some(807.0));
         assert_eq!(rooms.shared(text.as_bytes(), 1).unwrap().taken, 0.0);
         assert!(!draw(&mut rooms, text, WIDE, 0), "typing moves nothing");
      }

      // The buttons are 30 pixels wider than the row.
      let mut rooms = Rooms::default();
      let mut width = 0.0;
      let draws = (0..10)
         .filter(|_| {
            let again = draw(&mut rooms, "word", field(width), 0);
            width = rooms.start(1, "word").taken.unwrap_or_default() - 30.0;
            again
         })
         .count();
      assert_eq!(draws, 2);
      assert_eq!(width, WIDE[2], "the text has the whole row");
      assert!(rooms.start(1, "word").below);
   }

   #[test]
   fn a_line_less_beside_the_buttons_does_not_go_back_and_forth() {
      let mut rooms = grown(34.0, 4.0);
      let mut lines = |count| draw_lines(&mut rooms, count, 4.0, 34.0, 468.0);
      assert_eq!(lines(17), (true, true));
      assert_eq!(
         lines(16),
         (false, true),
         "a 17th line and the space over it need 472 pixels"
      );
      assert_eq!(lines(15), (true, false));
   }

   #[test]
   fn a_higher_window_gets_a_long_draft_beside_the_buttons_again() {
      let mut rooms = grown(34.0, 0.0);
      let mut lines = |full| draw_lines(&mut rooms, 20, 0.0, 34.0, full);
      assert_eq!(lines(468.0), (true, true));
      assert_eq!(lines(468.0), (false, true));
      assert_eq!(lines(470.0), (false, true), "it still scrolls");
      assert_eq!(lines(600.0), (true, false), "474 pixels fit");
      assert_eq!(lines(600.0), (false, false));

      let mut rooms = grown(34.0, 0.0);
      draw_lines(&mut rooms, 20, 0.0, 34.0, 468.0);
      let drawing = rooms.start(1, "draft");
      assert!(drawing.below);
      rooms.painted(drawing.hue, false, [1208.0, 735.0, 70.0, 1.0], 0);
      let field = [WIDE[0], WIDE[1], WIDE[2] + 14.0, 468.0];
      assert!(rooms.painted(drawing.hue, true, field, 0));
      assert!(!rooms.start(1, "draft").below, "another zoom");
   }

   #[test]
   fn a_box_of_another_height_has_its_text_beside_the_buttons() {
      // Discord's compact density has a 40px box.
      let mut rooms = grown(18.0, 0.0);
      let mut lines = |count, around| draw_lines(&mut rooms, count, 0.0, around, 468.0);
      assert_eq!(lines(20, 18.0), (false, false), "458 pixels fit");
      assert_eq!(lines(21, 18.0), (true, true), "480 don't");
      assert_eq!(lines(1, 18.0), (true, false));
      for around in [50.0, 10.0] {
         for count in [1, 2, 3] {
            assert_eq!(lines(count, around), (false, false), "another density");
         }
         lines(1, around);
      }

      // A long draft kept from before is the first to be drawn.
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", BESIDE, 0);
      assert_eq!(draw_lines(&mut rooms, 30, 0.0, 34.0, 468.0), (true, true));
   }

   #[test]
   fn a_quote_is_laid_out_again_once_its_bar_is_known() {
      let mut rooms = Rooms::default();
      assert!(draw(&mut rooms, "> word", WIDE, 0), "the first box");
      let first = rooms.shared(b"> word", 1).unwrap();
      assert_eq!(first.rem, 16.0);
      assert_ne!(first.version, 0, "its layout had no bar");
      assert_eq!(rooms.start(2, "> word").taken, None);
      assert_eq!(rooms.shared(b"> word", 2).unwrap().rem, 16.0, "another box");
   }

   #[test]
   fn an_edited_message_with_the_drafts_text_has_its_own_lines() {
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", BESIDE, 0);
      // Every render has a new cache, in another channel as well.
      for (text, cache) in [("word", 7), ("word", 8), ("other draft", 9)] {
         rooms.start(1, text);
         let text = text.as_bytes();
         for _ in 0..3 {
            assert_eq!(rooms.shared(text, cache).unwrap().taken, BUTTONS);
            assert_eq!(rooms.shared(text, 1), None, "an edited message's editor");
         }
      }
   }

   #[test]
   fn a_box_that_ignores_its_margin_is_left_alone() {
      let mut rooms = Rooms::default();
      let redraws = (0..20)
         .filter(|_| draw(&mut rooms, "word", BESIDE, 0))
         .count();
      assert!(redraws <= usize::from(MAX_REFITS) + 1, "{redraws} redraws");
      assert_eq!(rooms.shared(b"word", 1).unwrap().taken, 0.0);
      assert!(
         draw(&mut rooms, "word", BESIDE, 1),
         "other buttons try again"
      );
   }

   #[test]
   fn a_line_read_from_the_right_keeps_its_place() {
      let mut rooms = Rooms::default();
      draw(&mut rooms, "", BESIDE, 0);
      for text in [
         "\u{5E9}\u{5DC}\u{5D5}\u{5DD}",
         "1. \u{645}\u{631}\u{62D}\u{628}\u{627}",
         "\u{200F}123 abc",
      ] {
         assert_eq!(rooms.start(1, text).taken, None);
      }
      for text in ["a\n\u{5E9}", "\u{200E}\u{5E9}"] {
         assert!(
            rooms.start(1, text).taken.is_some(),
            "only a line below or a letter after a mark"
         );
      }
   }

   #[test]
   fn late_paints_cannot_move_another_box_or_a_new_draft() {
      let first = begin(1, "a\nb");
      let second = begin(2, "abc");
      let current = begin(1, "a\nb");
      let paint = |drawing: Drawing, part, bounds| {
         quad_painted([drawing.hue, MARK, part, ALPHA], bounds);
      };
      paint(first, AREA, END);
      paint(second, AREA, END);
      paint(current, FIELD, BESIDE);
      ROOMS.with_borrow(|rooms| {
         assert!(rooms.recent.iter().all(|room| room.taken == 0.0));
      });
      let mut rooms = Rooms::default();
      let boxes = u64::try_from(BOXES).unwrap();
      for editor in 1..=boxes {
         rooms.start(editor, "");
      }
      rooms.start(1, "still visible");
      rooms.start(boxes + 1, "");
      assert_eq!(rooms.recent.len(), BOXES);
      assert!(rooms.recent.iter().any(|room| room.editor == 1));
      assert!(!rooms.recent.iter().any(|room| room.editor == 2));
   }
}

//! Lets a draft run on under the buttons beside it: the message box is as wide
//! as its row, and only the first line ends where the buttons begin.
//!
//! Discord's editor has one width for all lines of a text. While it fills a
//! line, it asks where the text ends at each place the line could break at, and
//! it takes a word longer than the line apart character by character. Both
//! answers count the buttons in here, for the first line of a draft that
//! [`super::room`] made room for.

use std::{
   cell::Cell,
   ptr,
   slice,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::gpui::rich_text_lines::RichTextLines;

use super::room::{
   Lines,
   Shared,
};

type LayoutFn = unsafe extern "C" fn(usize, *mut u8, usize) -> usize;
type EndFn = unsafe extern "C" fn(usize, usize, usize) -> f32;
/// Rust's own ABI, which returns the two halves of its answer in registers. The
/// character lives as long as the text it is in.
type CharacterFn = unsafe extern "Rust" fn(usize) -> Option<&'static str>;

static LINES: OnceLock<RichTextLines> = OnceLock::new();
static ORIG_LAYOUT: OnceLock<LayoutFn> = OnceLock::new();
static ORIG_END: OnceLock<EndFn> = OnceLock::new();
static ORIG_CHARACTER: OnceLock<CharacterFn> = OnceLock::new();

thread_local! {
   /// The draft whose lines this thread is laying out.
   static DRAFT: Cell<Option<Draft>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct Draft {
   /// The text's address, which every place in it counts from.
   text:  usize,
   len:   usize,
   width: f32,
   /// How much of the first line the buttons take.
   taken: f32,
   /// The entity ID of the box's editor.
   owner: u64,
   /// The `&Text` the first line is measured with, while it is being filled.
   first: Option<usize>,
   /// How much narrower than the box Discord takes its lines to be.
   less:  f32,
}

impl Draft {
   /// Whether the first line has no room for the character of `len` bytes at
   /// the address `at`. Its own first one always goes on it, and so does what
   /// is shown in place of the draft, which is measured from elsewhere.
   fn full(self, at: usize, len: usize, end: impl Fn(usize) -> f32) -> bool {
      at.checked_sub(self.text)
         .filter(|&from| from > 0)
         .and_then(|from| from.checked_add(len))
         .filter(|&to| to <= self.len)
         .is_some_and(|to| end(to) + self.taken > self.width)
   }
}

/// The width in a layout's key while it tells the versions of a draft apart.
/// The caller has its own back once this is gone.
struct Tagged {
   at:    *mut f32,
   width: f32,
}

impl Tagged {
   /// What tells two versions of a key apart, too little to see.
   const VERSION: f32 = 1.0 / 256.0;

   /// # Safety
   /// `at` is the width in a live key, which no one else touches while this
   /// lives.
   unsafe fn new(at: *mut f32, version: u8) -> Self {
      // SAFETY: the caller's guarantee.
      unsafe {
         let width = at.read_unaligned();
         at.write_unaligned(f32::from(version).mul_add(-Self::VERSION, width));
         Self { at, width }
      }
   }

   /// What the key's width lacks while it has `version` in it.
   fn less(version: u8) -> f32 {
      f32::from(version) * Self::VERSION
   }
}

impl Drop for Tagged {
   fn drop(&mut self) {
      // SAFETY: the guarantee `new` asks for.
      unsafe { self.at.write_unaligned(self.width) };
   }
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let lines = match crate::located::RICH_TEXT_LINES.get(ix) {
      Ok(lines) => lines,
      Err(err) => {
         log::warn!("long drafts: {err}, they stay beside the buttons");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and each detour has
   // the ABI the locator read for its function. None changes an answer before
   // `LINES` is set, once all of them are in.
   unsafe {
      if !hook_characters(image, lines.characters) {
         return;
      }
      let Some(end) = crate::hook::<EndFn>(
         image,
         lines.end,
         end_detour as *const () as usize,
         "long drafts: end of a line",
      ) else {
         return;
      };
      let _ = ORIG_END.set(end);
      let Some(layout) = crate::hook::<LayoutFn>(
         image,
         lines.layout,
         layout_detour as *const () as usize,
         "long drafts: layout",
      ) else {
         return;
      };
      let _ = ORIG_LAYOUT.set(layout);
   }
   let _ = LINES.set(lines);
}

/// Hooks the calls at `sites`, whether both of them are in.
///
/// # Safety
/// Both sites call the same [`CharacterFn`].
unsafe fn hook_characters(image: &Image<'static>, sites: [usize; 2]) -> bool {
   let what = "long drafts: character of a long word";
   let detour = character_detour as *const () as usize;
   #[cfg(x86_desktop)]
   {
      sites.into_iter().all(|site| {
         // SAFETY: forwarded from the caller.
         let orig = unsafe { crate::hook_call::<CharacterFn>(image, site, detour, what) };
         // A first call that is in needs it, whatever becomes of the second.
         orig.map(|orig| ORIG_CHARACTER.set(orig)).is_some()
      })
   }
   // SAFETY: forwarded from the caller. One entry takes both calls.
   #[cfg(not(x86_desktop))]
   unsafe {
      crate::typed(image.hook_calls(&sites.map(|site| (site, detour))), what)
         .map(|orig| ORIG_CHARACTER.set(orig))
         .is_some()
   }
}

/// Whether this build's lines can be broken.
pub fn located() -> bool {
   LINES.get().is_some()
}

/// The draft in `key`, if a message box as wide as its row draws it with
/// `cache`.
///
/// # Safety
/// `key` is the live key of a layout about to run, and outlives the answer.
unsafe fn draft(cache: usize, key: *mut u8) -> Option<(Draft, Tagged)> {
   let lines = LINES.get()?;
   if !super::room::active() {
      return None;
   }
   // SAFETY: the locator read where the caller's key has its text and width.
   unsafe {
      let [text, len] = key.add(lines.text).cast::<[usize; 2]>().read_unaligned();
      let written = slice::from_raw_parts(ptr::with_exposed_provenance::<u8>(text), len);
      let Shared {
         editor,
         rem,
         taken,
         version,
      } = super::room::shared(written, cache)?;
      // The same text in the same width breaks elsewhere beside other buttons,
      // but an equal key would find its last layout.
      let tagged = Tagged::new(key.add(lines.width).cast(), version);
      // A quote's lines start after its bar, which a long word's don't tell.
      let bar = if written.starts_with(b">") { rem } else { 0.0 };
      let draft = Draft {
         text,
         len,
         width: tagged.width - bar,
         taken,
         owner: editor,
         first: None,
         less: Tagged::less(version),
      };
      Some((draft, tagged))
   }
}

unsafe extern "C" fn layout_detour(cache: usize, key: *mut u8, window: usize) -> usize {
   let orig = *ORIG_LAYOUT
      .get()
      .expect("the detour only runs once ORIG_LAYOUT is set");
   // SAFETY: the editor's own key, on GPUI's thread.
   let (draft, tagged) = unsafe { draft(cache, key) }.unzip();
   let before = DRAFT.replace(draft);
   // SAFETY: forwards every argument to the layout.
   let out = unsafe { orig(cache, key, window) };
   DRAFT.set(before);
   drop(tagged);
   if let Some(draft) = draft
      && let Some(lines) = LINES.get()
   {
      // SAFETY: the `Rc<Layout>` just returned, which the locator read these
      // through, as the editor does to measure itself.
      let (count, heights) = unsafe {
         let layout = ptr::with_exposed_provenance::<u8>(out);
         (
            layout.add(lines.count).cast::<usize>().read_unaligned(),
            layout
               .add(lines.heights)
               .cast::<[f32; 3]>()
               .read_unaligned(),
         )
      };
      let [line, between, _] = heights;
      super::room::laid_out(draft.owner, Lines {
         count,
         all: height(count, heights),
         next: line + between,
      });
   }
   out
}

/// How high a text of `count` lines is, which without any text is one.
fn height(count: usize, [line, between, added]: [f32; 3]) -> f32 {
   #[expect(clippy::cast_precision_loss, reason = "a draft has few lines")]
   let count = count.max(1) as f32;
   line.mul_add(count, between * (count - 1.0)) + added
}

unsafe extern "C" fn end_detour(text: usize, end: usize, start: usize) -> f32 {
   let orig = *ORIG_END
      .get()
      .expect("the detour only runs once ORIG_END is set");
   // SAFETY: forwards every argument.
   let x = unsafe { orig(text, end, start) };
   let Some(draft) = DRAFT.get() else {
      return x;
   };
   let first = (start == 0).then_some(text);
   DRAFT.set(Some(Draft { first, ..draft }));
   let x = x - draft.less;
   if first.is_some() { x + draft.taken } else { x }
}

/// Rust ABI like the function it stands for, see [`CharacterFn`].
unsafe extern "Rust" fn character_detour(graphemes: usize) -> Option<&'static str> {
   let orig = *ORIG_CHARACTER
      .get()
      .expect("the detour only runs once ORIG_CHARACTER is set");
   // SAFETY: forwards the argument.
   let next = unsafe { orig(graphemes) }?;
   if let Some(draft) = DRAFT.get()
      && let Some(text) = draft.first
   {
      let orig = *ORIG_END
         .get()
         .expect("a first line was measured through ORIG_END");
      // SAFETY: the layout that asks for this character holds the `Text` it
      // measured the line with, and `end` is where a character of it ends.
      if draft.full(next.as_ptr().addr(), next.len(), |end| unsafe {
         orig(text, end, 0)
      }) {
         // An empty one ends the line where it is.
         return Some(&next[..0]);
      }
   }
   Some(next)
}

#[test]
fn a_long_word_leaves_the_first_line_at_the_buttons() {
   let draft = Draft {
      text:  0x1000,
      len:   20,
      width: 100.0,
      taken: 40.0,
      owner: 0,
      first: Some(1),
      less:  0.0,
   };
   // Ten pixels for each byte.
   #[expect(clippy::cast_precision_loss, reason = "a few characters")]
   let end = |end: usize| end as f32 * 10.0;
   let last = (0..20).find(|&at| draft.full(0x1000 + at, 1, end));
   assert_eq!(last, Some(6), "six characters end at 60 pixels");

   let narrow = Draft {
      taken: 95.0,
      ..draft
   };
   assert!(
      !narrow.full(0x1000, 1, end) && narrow.full(0x1001, 1, end),
      "a line has at least one character"
   );
   for at in [0xF00, 0x1000 + draft.len, usize::MAX] {
      assert!(
         !narrow.full(at, 1, |_| panic!("measured outside of the draft")),
         "{at:#x} is no place in the draft"
      );
   }
}

#[test]
fn a_key_has_its_width_back_after_the_layout() {
   let mut key = 700.0;
   // SAFETY: the key is this test's own.
   let tagged = unsafe { Tagged::new(&raw mut key, 3) };
   assert_eq!(tagged.width, 700.0);
   // SAFETY: as above.
   assert_eq!(unsafe { (&raw const key).read() }, 700.0 - 3.0 / 256.0);
   drop(tagged);
   assert_eq!(key, 700.0);
}

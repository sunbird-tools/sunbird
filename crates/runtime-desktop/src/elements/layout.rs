//! Container rules, written into each `Div`'s style as its layout begins,
//! with its place among its parent's children when it is one of them. `svg`
//! rules are written into an `Svg`'s style as its layout begins, and `node`
//! rules into the finished style any other element hands the layout engine,
//! each while a `Div` lays it out inside it. A `::before` and an
//! `::after` are `Div`s of their own, put first and last among a container's
//! children as its layout begins, which GPUI lays out, paints and drops with
//! it.
//!
//! Lengths in `px` are written as rems, a 16th of one at 100% zoom, so they
//! follow Discord's zoom as its own sizes do.

use std::{
   cell::{
      Cell,
      LazyCell,
      RefCell,
   },
   collections::BTreeMap,
   ptr,
   rc::Rc,
   sync::{
      Once,
      PoisonError,
      atomic::Ordering,
   },
};

use phoenix_sigs::locate::{
   elements::NodeStyle,
   gpui_layout::StyleOffsets,
};
use phoenix_themes::elements::{
   Sheet,
   props::{
      Axis,
      Block,
      Edges,
      Flex,
      Len,
      Overflow,
      Placement,
      Prop,
      Sizes,
   },
   rules::Rule,
   selector::{
      Level,
      NameSet,
      Target,
   },
};

use crate::{
   elements::{
      Call,
      FOUND,
      Found,
      Hook,
      InEffect,
      guard,
      image,
      inspecting,
      lays_out,
      path::{
         self,
         DEEPEST,
         FRAMES,
         Frame,
         Stack,
      },
      region,
      seen,
      sheet,
      tint,
   },
   gpui::{
      self,
      RawAnyElement,
      SharedString,
      Style,
   },
   mana_theme::color_to_hsla,
};

pub static DIV: Hook = hook!("div layout", lay_out_div);
pub static NODE: Hook = hook!("layout request", request_layout);
pub static SVG: Hook = hook!("svg layout", lay_out_svg);

thread_local! {
   /// The window the outermost `Div` on this thread is being laid out in, 0
   /// between layouts.
   static WINDOW: Cell<usize> = const { Cell::new(0) };
   /// How many added `::before` and `::after` are being laid out: no rule
   /// applies inside one.
   static ADDING: Cell<u32> = const { Cell::new(0) };
   /// The rem size the layout engine was last handed.
   static REM: Cell<f32> = const { Cell::new(16.0) };
   /// Each window's unnamed wrapper around `wys-panel` in a `profile-modal`.
   static PROFILE_WRAPPER: RefCell<BTreeMap<usize, ProfileWrapper>> =
      const { RefCell::new(BTreeMap::new()) };
   /// The frame depth of `profile-modal` while its subtree is laid out.
   static PROFILE_MODAL: Cell<Option<usize>> = const { Cell::new(None) };
   /// Whether this layout root encountered `profile-modal`.
   static PROFILE_MODAL_SEEN: Cell<bool> = const { Cell::new(false) };
   /// Whether this layout root encountered `wys-panel`.
   static PROFILE_PANEL_SEEN: Cell<bool> = const { Cell::new(false) };
   /// The new profile styles panel and the modal max width it leaves behind.
   static WYS_PANEL: Cell<Option<WysPanel>> = const { Cell::new(None) };
}

/// The ID of the workspace's body, under its title bar.
const BODY: &[u8] = b"app-body";
/// `Option<ElementId>`'s `None`.
const NO_ID: u8 = 0xFF;

/// What `px` pixels at 100% zoom come to at the rem size the layout engine
/// was last handed, for what is painted, which takes no rems.
pub fn at_zoom(px: f32) -> f32 {
   px * REM.try_with(Cell::get).unwrap_or(16.0) / 16.0
}

fn adding() -> bool {
   ADDING.try_with(Cell::get).is_ok_and(|count| count > 0)
}

/// `(engine, [key,] &mut Style, rem, scale, children, count)`, the rem size and
/// scale floats.
///
/// # Safety
/// `call` is Discord's, of the layout engine's entry.
unsafe fn request_layout(call: Call) -> usize {
   let keyed = FOUND.get().is_some_and(|found| found.nodes.keyed);
   let style = 1 + usize::from(keyed);
   let rem = call.float(0, style + 1);
   if (4.0..=256.0).contains(&rem) {
      let _ = REM.try_with(|cell| cell.set(rem));
   }
   let (children, count) = (call.int(style + 1, 2), call.int(style + 2, 2));
   // Keyed builds bring texts and other measured boxes here too, which hand it
   // an empty slice of their own rather than the window's buffer.
   if !keyed || (children, count) != (align_of::<u64>(), 0) {
      // SAFETY: the style the engine is handed, `&mut Style`, and the number
      // of children.
      guard("styling a layout node", || unsafe {
         style_node(call.x[style], count);
      });
   }
   // SAFETY: the caller's call.
   unsafe { NODE.pass(&call) }
}

/// `(window, global_id, app, svg)`.
///
/// # Safety
/// `call` is Discord's, of `Svg`'s layout.
unsafe fn lay_out_svg(call: Call) -> usize {
   // SAFETY: the window and the `Svg` being laid out.
   guard("styling an svg", || unsafe { style_svg(call.x[0], call.x[3]) });
   // SAFETY: the caller's call.
   unsafe { SVG.pass(&call) }
}

/// The rules in effect if any ends in `target`, and the ID stack of `window`,
/// unless an added element is being laid out.
///
/// # Safety
/// `window` is null or the live window being laid out.
unsafe fn leaf_rules(
   target: Target,
   window: usize,
) -> Option<(Rc<InEffect>, &'static Found, Stack<'static>)> {
   let sheet = sheet(|sheet| sheet.index.any_ending_in(target)).filter(|_| !adding())?;
   let found = FOUND.get()?;
   // SAFETY: forwarded from the caller.
   let stack = unsafe { found.stack(window) }?;
   Some((sheet, found, stack))
}

/// Writes the `svg` rules that match an `Svg` into its base style.
///
/// # Safety
/// `window` is the window laying out `svg`.
unsafe fn style_svg(window: usize, svg: usize) {
   // SAFETY: the caller's window.
   let Some((sheet, found, stack)) =
      (unsafe { leaf_rules(Target::Svg, window) }).filter(|_| svg != 0)
   else {
      return;
   };
   let base = LazyCell::new(|| {
      // SAFETY: the `Svg`'s boxed base style, where `svg_layout` found it.
      let boxed =
         unsafe { (svg as *const u8).add(found.svg.style_box).cast::<*mut u8>().read_unaligned() };
      // SAFETY: as read there.
      unsafe { Boxed::open(boxed, found) }
   });
   leaf(&sheet, stack, Target::Svg, None, |rule| {
      if let Some(base) = &*base {
         write(&base.style, base.under, rule.props.iter());
      }
   });
}

/// Runs `apply` for each rule of `sheet` ending in `target` that matches a
/// leaf a `Div` is laying out inside it: its path is the `Div`'s, then any
/// names pushed since, then the leaf, which has no place. A layout request
/// with `count` children, as many as the `Div` has, is the `Div`'s own.
fn leaf(
   sheet: &Sheet,
   stack: Stack<'_>,
   target: Target,
   count: Option<usize>,
   apply: impl FnMut(&Rule),
) {
   let _ = FRAMES.try_with(|frames| {
      let frames = frames.try_borrow().ok()?;
      // SAFETY: the `Div` whose layout is under way, which has laid out its
      // children by the time it asks for its own box.
      let own = |parent: &Frame, count| unsafe { crate::views::children(parent.div as *mut u8) }
         .is_none_or(|children| children.len() == count);
      let parent = frames.last().filter(|parent| count.is_none_or(|count| !own(parent, count)))?;
      let pushed = || stack.names(parent.id_len.min(stack.len()));
      let mut names = parent.names;
      pushed().for_each(|name| names.insert_name(name));
      let mut rules = sheet
         .index
         .ending_in(target)
         .map(|number| &sheet.rules[number as usize])
         .filter(|rule| names.contains(&rule.required))
         .peekable();
      rules.peek()?;
      let mut levels = [Level::EMPTY; DEEPEST];
      let mut count = path::read(&frames, stack, &mut levels)?;
      for (name, target) in pushed().map(|name| (name, Target::Div)).chain([(&[][..], target)]) {
         *levels.get_mut(count)? = Level {
            name,
            place: None,
            target,
            container: false,
         };
         count += 1;
      }
      rules.filter(|rule| rule.selector.matches(&levels[..count])).for_each(apply);
      Some(())
   });
}

/// Writes the `node` rules that match a box a `Div` is laying out as one of
/// its children into the full `Style` it hands the layout engine.
///
/// # Safety
/// `style` is the full `Style` being handed to the layout engine with `count`
/// children.
unsafe fn style_node(style: usize, count: usize) {
   let window = WINDOW.try_with(Cell::get).unwrap_or(0);
   // SAFETY: the window this thread lays out, 0 for none.
   let Some((sheet, found, stack)) =
      (unsafe { leaf_rules(Target::Node, window) }).filter(|_| style != 0)
   else {
      return;
   };
   leaf(&sheet, stack, Target::Node, Some(count), |rule| {
      // SAFETY: the caller's `Style`, whose fields `nodes.style` holds.
      unsafe { write_node(style as *mut u8, &found.nodes.style, &rule.props) };
   });
}

/// `(window, inspector_id, closure) -> LayoutId`, the closure's first word the
/// `Div`. Gives the `Div` a frame for as long as its layout runs, and writes
/// its rules before Discord reads its style or its children.
///
/// # Safety
/// `call` is Discord's, of a `Div`'s layout.
unsafe fn lay_out_div(call: Call) -> usize {
   let mut leave = Leave::default();
   // SAFETY: the caller's call.
   guard("styling a container", || leave = unsafe { enter(&call) });
   let _leave = leave;
   // SAFETY: the caller's call.
   unsafe { DIV.pass(&call) }
}

/// What a `Div`'s layout undoes as it ends: its frame, and the count of added
/// elements being laid out.
#[derive(Default)]
struct Leave {
   depth:  Option<usize>,
   adding: bool,
}

impl Drop for Leave {
   fn drop(&mut self) {
      let Self { depth, adding } = *self;
      if depth.is_none() && !adding {
         return;
      }
      guard("leaving a container", || {
         if let Some(depth) = depth {
            let _ = FRAMES.try_with(|frames| frames.try_borrow_mut().map(|mut f| f.truncate(depth)));
            if depth == 0 {
               let window = WINDOW.try_with(Cell::get).unwrap_or(0);
               let _ = WINDOW.try_with(|cell| cell.set(0));
               if end_profile_pass(window) {
                  crate::accessories::invalidate_discord_windows();
               }
            }
         }
         if adding {
            let _ = ADDING.try_with(|cell| cell.set(cell.get().saturating_sub(1)));
         }
      });
   }
}

/// Gives the `Div` of `call` a frame, at its place among its parent's
/// children when it is one of them, and writes its rules; none while no rule
/// in effect needs one, nor for an added `::before` or `::after`, inside which
/// no rule applies.
///
/// # Safety
/// `call` is Discord's, of a `Div`'s layout.
unsafe fn enter(call: &Call) -> Leave {
   let mut leave = Leave::default();
   let inspecting = inspecting();
   let styling = sheet(lays_out).is_some();
   let hiding = crate::composer::hiding();
   let lensing = super::lensing();
   let room = crate::rail_row::placement();
   let marking = crate::edits::clicking();
   if adding() || !(inspecting || styling || hiding || marking || lensing || room.is_some()) {
      return leave;
   }
   let [window, _, env, ..] = call.x;
   // SAFETY: the closure whose first word is the `Div` being laid out.
   let div = if env == 0 { ptr::null_mut() } else { unsafe { *(env as *const *mut u8) } };
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   if lensing
      // SAFETY: as above.
      && let Some((interactivity, name, _)) = unsafe { own_name(window, div) }
   {
      // SAFETY: as above, with what the `Div` boxes.
      unsafe { super::lens::lay_out(window, div, interactivity, name) };
   }
   if marking {
      // SAFETY: the window and Div belong to this layout call.
      unsafe { mark_edited(window, div) };
   }
   // SAFETY: Discord's live window and the `Div` it is laying out.
   let lit = inspecting && unsafe { inspect(window, div) };
   if styling || hiding {
      // SAFETY: as above.
      unsafe { lay_out(&mut leave, window, div) };
   }
   if let Some((edge, px)) = room
      && !div.is_null()
   {
      // SAFETY: the live Div after the rules wrote it, before child layout.
      unsafe { lay_out_row(window, div, edge, px) };
   }
   if lit {
      // SAFETY: the live `Div` being laid out, after the rules wrote it.
      unsafe { paint_over(div) };
   }
   leave
}

/// # Safety
/// `window` is laying out the live `div`, before visiting its children.
unsafe fn lay_out_row(window: usize, div: *mut u8, edge: usize, px: f32) {
   // SAFETY: the Div and its boxed Interactivity live through layout.
   if let Some(id) = unsafe { crate::views::interactivity(div) } {
      // SAFETY: the caller's Div has not laid out its children yet.
      unsafe { crate::rail_row::lay_out_area(div, id) };
   }
   // SAFETY: the caller's live window and Div.
   let Some((interactivity, name, stack)) = (unsafe { own_name(window, div) }) else {
      return;
   };
   if name == crate::rail_row::RAIL {
      // SAFETY: the caller's live Div, whose children are not laid out yet.
      unsafe { crate::rail_row::hold_row(div) };
      return;
   }
   let in_row = || {
      stack
         .names(0)
         .any(|name| name == crate::rail_row::ID.as_bytes())
   };
   if name != BODY && !in_row() {
      return;
   }
   // SAFETY: own_name returned this Div's live Interactivity.
   let Some(style) = (unsafe { base_style(interactivity) }) else {
      return;
   };
   if name != BODY {
      // SAFETY: the caller's Div has not laid out its children yet.
      if !unsafe { crate::rail_row::turn_zone(name, div, &style) } {
         crate::rail_row::fit_button(name, &style);
      }
      return;
   }
   let field = style.at.padding[edge];
   let Some([unit, bits]) = style.read::<[u32; 2]>(field) else {
      return;
   };
   let value = f32::from_bits(bits);
   let own = match unit {
      0 => value,
      1 => at_zoom(value * 16.0),
      2 => {
         let Some((width, _)) = crate::floating_panels::window_size() else {
            // Until Linux observes a width, keep the percentage and reserve
            // the space on the margin when the theme left it unset.
            let margin = style.at.margin[edge];
            if let Some(unset) = gpui::unset_refinement().and_then(|s| s.get(margin..margin + 4))
               && style
                  .read::<[u8; 4]>(margin)
                  .is_some_and(|tag| tag == unset)
            {
               style.length(margin, gpui::gpui_px(px));
            }
            return;
         };
         width * value
      },
      _ => 0.0,
   };
   style.length(field, gpui::gpui_px(own.max(0.0) + px));
}

/// Gives the `Div` a frame and writes its rules, as [`enter`] says.
///
/// # Safety
/// `window` is the live window laying out `div`, which is null or live.
unsafe fn lay_out(leave: &mut Leave, window: usize, div: *mut u8) {
   leave.depth = FRAMES
      .try_with(|frames| {
         let mut frames = frames.try_borrow_mut().ok()?;
         let child = frames.last().and_then(|parent| {
            // SAFETY: the parent `Div`, whose layout is under way and which
            // reads its children without changing them.
            let children = unsafe { crate::views::children(parent.div as *mut u8) }?;
            let index = crate::views::holding(children, div)?;
            Some(place(index, children.len(), parent.added))
         });
         if child == Some(None) {
            leave.adding = ADDING.try_with(|cell| cell.set(cell.get() + 1)).is_ok();
            return None;
         }
         frames.push(Frame {
            place: child.flatten(),
            div: div.addr(),
            ..Frame::default()
         });
         Some(frames.len() - 1)
      })
      .ok()
      .flatten();
   let Some(depth) = leave.depth else {
      return;
   };
   if depth == 0 {
      let _ = WINDOW.try_with(|cell| cell.set(window));
      begin_profile_pass();
   }
   if let Some(found) = FOUND.get()
      && !div.is_null()
   {
      // SAFETY: Discord's live window and the `Div` being laid out.
      unsafe { style(found, window, div, depth) };
   }
}

/// The `Interactivity` of `div` and the name of its own ID, if it has both.
///
/// # Safety
/// `window` is the live window laying out `div`, which is null or live.
unsafe fn own_name<'a>(window: usize, div: *mut u8) -> Option<(*mut u8, &'a [u8], Stack<'a>)> {
   let found = FOUND.get().filter(|_| !div.is_null())?;
   // SAFETY: as `style` reads them, from the `Div` being laid out.
   let interactivity = unsafe {
      div.add(found.gpui.div.interactivity)
         .cast::<*mut u8>()
         .read_unaligned()
   };
   // SAFETY: the live Interactivity the Div boxes.
   if interactivity.is_null() || unsafe { *interactivity.add(found.layout.element_id) } == NO_ID {
      return None;
   }
   // SAFETY: the caller's live window, whose ID stack ends in the Div's.
   let stack = unsafe { found.stack(window) }?;
   Some((
      interactivity,
      stack.name(stack.len().checked_sub(1)?)?,
      stack,
   ))
}

/// The base style of the `Div` whose `Interactivity` is `interactivity`.
///
/// # Safety
/// `interactivity` is a live `Div`'s.
pub(super) unsafe fn base_style(interactivity: *mut u8) -> Option<Style> {
   let found = FOUND.get()?;
   // SAFETY: the `Div`'s base style, as `style` reads it.
   unsafe {
      let base = interactivity
         .add(found.styles.style)
         .cast::<*mut u8>()
         .read_unaligned();
      Boxed::open(base, found).map(|boxed| boxed.style)
   }
}

/// Points over Discord's "(edited)" mark and hands its presses to
/// [`crate::edits::PRESS`]. The `Div` is built again each frame, so the
/// listener is added once per build of it.
///
/// # Safety
/// `window` is the live window laying out `div`, which is null or live.
unsafe fn mark_edited(window: usize, div: *mut u8) {
   // SAFETY: forwarded from the caller.
   let Some((interactivity, message)) = (unsafe { own_name(window, div) })
      .and_then(|(interactivity, name, _)| Some((interactivity, crate::edits::marked(name)?)))
   else {
      return;
   };
   // SAFETY: the live `Div`'s.
   if let Some(style) = unsafe { base_style(interactivity) } {
      style.set(style.at.mouse_cursor, gpui::CURSOR_POINTING_HAND);
   }
   // SAFETY: the live Div owns this interactivity, and PRESS only uses the id.
   unsafe { crate::modal::listen_mouse_down_at(interactivity, message as *mut u8, &crate::edits::PRESS) };
}

/// Adds voice status lines and records named containers for the debug shell.
/// Returns whether the container needs highlighting.
///
/// # Safety
/// `window` is the live window laying out `div`, which is null or live.
unsafe fn inspect(window: usize, div: *mut u8) -> bool {
   // SAFETY: the caller's live window and nullable Div.
   let Some((interactivity, name, stack)) = (unsafe { own_name(window, div) }) else {
      return false;
   };
   if name == b"rtc-channel"
      && super::VOICE_ACTIVE.load(Ordering::Acquire)
      && stack.names(0).any(|id| id == b"rtc-panel")
   {
      let lines = super::VOICE_LINES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .values()
         .cloned()
         .collect::<Vec<_>>();
      let color = crate::mana_theme::color_to_hsla(
         crate::mana_theme::read_token("text-voice-connected")
            .unwrap_or_else(|| crate::mana_theme::sunbird_palette().positive),
         None,
      );
      let size = crate::headers::chrome_px(12.0);
      let after = lines
         .iter()
         .filter_map(|text| gpui::div_any(gpui::text_line(text, color, size, None)?))
         .collect::<Vec<_>>();
      if !after.is_empty() {
         // The channel link holds the label; stack extra lines below it.
         const COLUMN: u8 = 1;
         const START: u8 = 0;
         // SAFETY: the named div owns the interactivity checked above.
         if let Some(style) = unsafe { base_style(interactivity) } {
            style.set(style.at.flex_direction, COLUMN);
            style.set(style.at.align_items, START);
         }
         // SAFETY: the live div has yet to lay out its children.
         unsafe { crate::views::fill(div, Vec::new(), after, false) };
      }
   }
   if !super::debugging() {
      return false;
   }
   let mut path = [&[][..]; DEEPEST];
   let mut len = 0;
   for name in stack.names(0) {
      let Some(slot) = path.get_mut(len) else {
         return false;
      };
      *slot = name;
      len += 1;
   }
   seen(&path[..len])
}

/// What the debug shell paints over a container it shows.
const PAINT_OVER: [Prop; 6] = {
   let red = phoenix_themes::Color { r: 0xff, g: 0x40, b: 0x40, a: 0xff };
   let width = Len::Dpx(2.0);
   [
      Prop::Background(phoenix_themes::Color { a: 0x40, ..red }),
      Prop::BorderColor(red),
      Prop::Edge(Edges::BorderWidth, 0, width),
      Prop::Edge(Edges::BorderWidth, 1, width),
      Prop::Edge(Edges::BorderWidth, 2, width),
      Prop::Edge(Edges::BorderWidth, 3, width),
   ]
};

/// Paints the debug shell's highlight into `div`'s base style.
///
/// # Safety
/// `div` is the live `Div` being laid out.
unsafe fn paint_over(div: *mut u8) {
   // SAFETY: the caller's live Div and its own boxed style.
   if let Some(style) =
      unsafe { crate::views::interactivity(div).and_then(|id| base_style(id as *mut u8)) }
   {
      write(&style, style.solid(), PAINT_OVER.iter());
   }
}

/// Child `index`'s place among the `count` of a container, `added` so many
/// first and last: none for those, which CSS does not count.
fn place(index: usize, count: usize, [before, after]: [usize; 2]) -> Option<(u32, u32)> {
   let total = count.saturating_sub(before + after);
   let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
   let place = index.checked_sub(before).filter(|&place| place < total)?;
   Some((number(place + 1), number(total)))
}

/// Writes the rules that match the `Div` whose frame is `depth`, and adds its
/// background image, `::before` and `::after`.
///
/// # Safety
/// `window` is the live window and `div` the `Div` it is laying out, which
/// has read neither its style nor its children.
unsafe fn style(found: &Found, window: usize, div: *mut u8, depth: usize) {
   // SAFETY: a laid-out `Div` boxes its `Interactivity`, which boxes its
   // base style and holds its `Option<ElementId>`.
   let (interactivity, base, has_id) = unsafe {
      let interactivity = div.add(found.gpui.div.interactivity).cast::<*mut u8>().read_unaligned();
      if interactivity.is_null() {
         return;
      }
      let base = interactivity.add(found.styles.style).cast::<*mut u8>().read_unaligned();
      (interactivity, base, *interactivity.add(found.layout.element_id) != NO_ID)
   };
   // SAFETY: the caller's live window.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return;
   };
   // SAFETY: the `Div`'s base style, as `interactivity` has it.
   let base = LazyCell::new(|| unsafe { Boxed::open(base, found) });
   let own = has_id
      .then(|| stack.name(stack.len().saturating_sub(1)))
      .flatten();
   let hiding = crate::composer::hiding();
   let profile_styles = hiding && crate::composer::profile_styles_hidden();
   let profile_modal = profile_styles && track_profile_modal(own, depth, stack);
   hide_profile_styles(
      profile_styles,
      profile_modal,
      depth,
      found,
      stack,
      own,
      &base,
   );
   let hidden = hiding
      && (own.is_some_and(|id| crate::composer::row_hidden(id, stack.names(0)))
         || crate::composer::profile_wishlist_hidden() && hide_profile_tab(stack, own, div)
         || profile_styles
            && own.is_none()
            && in_profile_modal(stack, depth)
            && frame_place(depth).is_some_and(|place| {
               profile_wrapper(current_window()).is_some_and(|wrapper| wrapper.place == place)
            }));
   if hidden
      && let Some(boxed) = base.as_ref()
   {
      write(&boxed.style, boxed.under, [Prop::Hidden].iter());
   }
   let mut hover = None;
   let mut pressed = None;
   let mut picture = image::Layer::default();
   let styled = container(stack, depth, has_id, |rule| {
      let region = rule.props.iter().rev().find_map(|prop| {
         match prop {
            Prop::Region(region) => Some(*region),
            _ => None,
         }
      });
      pressed = region.or(pressed);
      if rule.block == Block::Set {
         picture.read(&rule.props);
      }
      let boxed = match rule.block {
         Block::Set => base.as_ref(),
         Block::Hover if has_id => {
            if hover.is_none() {
               // SAFETY: the live `Interactivity`, whose hover box is decoded.
               hover = unsafe { hover_box(found, interactivity, &rule.props) };
            }
            hover.as_ref()
         },
         Block::Hover => None,
      };
      if let Some(boxed) = boxed {
         write(&boxed.style, boxed.under, rule.props.iter());
      }
   });
   if let Some(pressed) = pressed {
      // SAFETY: the live `Interactivity` of the `Div` being laid out.
      unsafe { region::listen(interactivity, pressed) };
   }
   let Some((sheet, since)) = styled else {
      return;
   };
   let [before, after] =
      [Target::Before, Target::After].map(|ending| added(&sheet, stack, since, ending));
   let before = picture.build(&sheet.images, window).into_iter().chain(before).collect::<Vec<_>>();
   let after = after.into_iter().collect::<Vec<_>>();
   let added = [before.len(), after.len()];
   if added == [0; 2] {
      return;
   }
   // SAFETY: the caller's `Div`, whose children are not read yet.
   unsafe { crate::views::fill(div, before, after, false) };
   let _ = FRAMES.try_with(|frames| {
      if let Ok(mut frames) = frames.try_borrow_mut()
         && let Some(frame) = frames.get_mut(depth)
      {
         frame.added = added;
      }
   });
}

/// Runs `apply` for each rule that matches the `Div` whose frame is `depth`,
/// once the frame has what the `Div` adds to the path: the elements inside it
/// need that of a sheet without container rules too. The rules in effect and
/// the length of the stack above the `Div`'s own entries, unless none lays out.
fn container(
   stack: Stack<'_>,
   depth: usize,
   has_id: bool,
   apply: impl FnMut(&Rule),
) -> Option<(Rc<InEffect>, usize)> {
   let sheet = sheet(lays_out)?;
   let len = stack.len();
   let own = has_id.then(|| len.checked_sub(1).and_then(|last| stack.name(last))).flatten();
   let (names, since) = FRAMES
      .try_with(|frames| {
         let mut frames = frames.try_borrow_mut().ok()?;
         let parent = depth
            .checked_sub(1)
            .and_then(|parent| frames.get(parent))
            .copied();
         let mut names = parent.map_or_default(|parent| parent.names);
         let since = parent.map_or(0, |parent| parent.id_len.min(len));
         for name in stack.names(since) {
            names.insert_name(name);
         }
         let frame = frames.get_mut(depth)?;
         frame.id_len = len;
         frame.named = own.is_some();
         frame.names = names;
         Some((names, since))
      })
      .ok()
      .flatten()?;
   apply_matching(&sheet, own.unwrap_or_default(), names, stack, depth, apply);
   Some((sheet, since))
}

/// Runs `apply` for the container rules of `sheet` that can style a `Div`
/// named `own`, whose frame is `depth`, and match its path.
fn apply_matching(
   sheet: &Sheet,
   own: &[u8],
   names: NameSet,
   stack: Stack<'_>,
   depth: usize,
   apply: impl FnMut(&Rule),
) {
   let mut rules = sheet
      .index
      .candidates(own)
      .map(|number| &sheet.rules[number as usize])
      .filter(|rule| names.contains(&rule.required))
      .peekable();
   if rules.peek().is_none() {
      return;
   }
   let mut levels = [Level::EMPTY; DEEPEST];
   let read = FRAMES
      .try_with(|frames| path::read(&frames.try_borrow().ok()?[..=depth], stack, &mut levels));
   if let Ok(Some(count)) = read {
      rules
         .filter(|rule| rule.selector.matches(&levels[..count]))
         .for_each(apply);
   }
}

/// The `::before` or `::after` (`ending`) of the `Div` laid out first under
/// the names pushed since the `since` of its parent, the last of them its
/// own, if a rule that sets `content` matches it: a `Div` styled by each rule
/// that does, holding the last content. Painted things are found by names
/// alone, and so is this.
fn added(sheet: &Sheet, stack: Stack<'_>, since: usize, ending: Target) -> Option<RawAnyElement> {
   let len = stack.len();
   if len <= since || stack.name(len - 1).is_none() || !sheet.index.any_ending_in(ending) {
      return None;
   }
   let names = || stack.names(0).take(DEEPEST - 1);
   let mut present = NameSet::default();
   names().for_each(|name| present.insert_name(name));
   let mut rules = sheet
      .index
      .ending_in(ending)
      .map(|number| &sheet.rules[number as usize])
      .filter(|rule| present.contains(&rule.required))
      .peekable();
   rules.peek()?;
   let level = |name, target| {
      Level {
         name,
         target,
         container: false,
         ..Level::EMPTY
      }
   };
   let path = names()
      .map(|name| level(name, Target::Div))
      .chain([level(&[][..], Target::Box)])
      .collect::<Vec<_>>();
   let props = rules
      .filter(|rule| rule.selector.matches(&path))
      .flat_map(|rule| rule.props.iter())
      .collect::<Vec<_>>();
   let content = props.iter().rev().find_map(|prop| {
      match prop {
         Prop::Content(text) => Some(text),
         _ => None,
      }
   })?;
   let mut div = gpui::raw_div()?;
   gpui::style_div(&mut div, |style| write(style, None, props.iter().copied()));
   if !content.is_empty() {
      let mut text = gpui::str_to_any(content)?;
      gpui::push_any(&mut div, &mut text);
   }
   gpui::div_any(div)
}

/// Applies the profile styles hides for the frame being styled.
fn hide_profile_styles<F: FnOnce() -> Option<Boxed>>(
   profile_styles: bool,
   profile_modal: bool,
   depth: usize,
   found: &Found,
   stack: Stack<'_>,
   own: Option<&[u8]>,
   base: &LazyCell<Option<Boxed>, F>,
) {
   if !profile_styles {
      return;
   }
   let _ = FRAMES.try_with(|frames| {
      if let Ok(mut frames) = frames.try_borrow_mut()
         && let Some(frame) = frames.get_mut(depth)
      {
         frame.id_len = stack.len();
         frame.named = own.is_some();
      }
   });
   if own == Some(b"wys-panel".as_slice()) {
      let _ = PROFILE_PANEL_SEEN.try_with(|seen| seen.set(true));
      remember_profile_wrapper(stack, depth);
   }
   if profile_modal
      && let Some(boxed) = base.as_ref()
   {
      round_profile_surface(stack, depth, &boxed.style);
   }
   if profile_modal {
      WYS_PANEL.set(None);
   } else if stack.names(0).any(|name| name == b"ProfileThemeSurface".as_slice()) {
      let modal = modal_id(stack);
      if WYS_PANEL.get().is_some_and(|panel| panel.modal != modal) {
         WYS_PANEL.set(None);
      }
   }
   if has_wys_marker(stack)
      && let Some(panel) = find_wys_panel(depth, found, stack, modal_id(stack))
   {
      let panel = match WYS_PANEL.get() {
         Some(old) if old.same(&panel) => old,
         _ => panel,
      };
      if WYS_PANEL.replace(Some(panel)) != Some(panel) {
         crate::accessories::invalidate_discord_windows();
      }
   }
   let Some(panel) = WYS_PANEL.get() else {
      return;
   };
   let current = path_hash(stack, depth);
   if depth == panel.depth && current == Some(panel.hash) {
      if let Some(boxed) = base.as_ref() {
         write(&boxed.style, boxed.under, [Prop::Hidden].iter());
      }
   } else if depth == panel.parent_depth
      && current == Some(panel.parent_hash)
      && let Some(boxed) = base.as_ref()
   {
      let width = fixed_width(&boxed.style);
      let _ = FRAMES.try_with(|frames| {
         if let Ok(mut frames) = frames.try_borrow_mut()
            && let Some(frame) = frames.get_mut(depth)
         {
            frame.width = width;
         }
      });
      boxed
         .style
         .length(boxed.style.at.max_size[0], gpui::gpui_px(panel.max_width));
   }
}

const HASH_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const HASH_PRIME: u64 = 0x0000_0100_0000_01b3;

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
   for &byte in bytes {
      *hash = (*hash ^ u64::from(byte)).wrapping_mul(HASH_PRIME);
   }
   *hash = (*hash ^ 0xFF).wrapping_mul(HASH_PRIME);
}

/// A hash of the first `len` names on an ID stack, to recognize a
/// container between passes.
fn stack_hash(stack: Stack<'_>, len: usize) -> u64 {
   let mut hash = HASH_OFFSET;
   for index in 0..len.min(stack.len()) {
      if let Some(name) = stack.name(index) {
         hash_bytes(&mut hash, name);
      }
   }
   hash
}

/// The ID path of the modal containing the stack.
fn modal_id(stack: Stack<'_>) -> u64 {
   let end = (0..stack.len())
      .rev()
      .find(|&index| stack.name(index) == Some(b"mana-modal-content".as_slice()))
      .map_or(0, |index| index + 1);
   stack_hash(stack, end)
}

/// A hash of the IDs and child positions of the containers up to `depth`.
fn path_hash(stack: Stack<'_>, depth: usize) -> Option<u64> {
   FRAMES
      .try_with(|frames| path_hash_in(stack, &frames.try_borrow().ok()?, depth))
      .ok()
      .flatten()
}

fn path_hash_in(stack: Stack<'_>, frames: &[Frame], depth: usize) -> Option<u64> {
   let mut hash = stack_hash(stack, frames.get(depth)?.id_len);
   for frame in frames.get(..=depth)? {
      let (index, total) = frame.place.unwrap_or((u32::MAX, u32::MAX));
      hash_bytes(&mut hash, &index.to_le_bytes());
      hash_bytes(&mut hash, &total.to_le_bytes());
   }
   Some(hash)
}

/// Whether the stack is inside the new profile styles sidebar.
fn has_wys_marker(stack: Stack<'_>) -> bool {
   stack
      .names(0)
      .any(|name| name.starts_with(b"wys-") || name == b"pe-try-style-open")
}

/// A fixed pixel length in a style field.
fn fixed_px(style: &Style, field: usize) -> Option<f32> {
   let word = style.read::<u64>(field)?;
   (word.trailing_zeros() >= 32).then(|| f32::from_bits((word >> 32) as u32))
}

/// A container's fixed size or its maximum width.
fn fixed_width(style: &Style) -> Option<f32> {
   fixed_px(style, style.at.size[0]).or_else(|| fixed_px(style, style.at.max_size[0]))
}

/// A live `Div`'s base style.
///
/// # Safety
/// `div` is a live `Div` being laid out.
unsafe fn div_style(div: *mut u8, found: &Found) -> Option<Style> {
   // SAFETY: a laid-out `Div` boxes its `Interactivity`.
   let interactivity = unsafe {
      div.add(found.gpui.div.interactivity).cast::<*mut u8>().read_unaligned()
   };
   if interactivity.is_null() {
      return None;
   }
   // SAFETY: the live `Div`'s boxed base style.
   unsafe { base_style(interactivity) }
}

/// The unnamed wrapper around `wys-panel` in a legacy `profile-modal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProfileWrapper {
   modal: u64,
   place: (u32, u32),
}

/// The new profile styles sidebar column and the modal max width it leaves.
#[derive(Clone, Copy, PartialEq)]
struct WysPanel {
   modal:        u64,
   depth:        usize,
   hash:         u64,
   parent_depth: usize,
   parent_hash:  u64,
   parent_width: f32,
   width:        f32,
   max_width:    f32,
}

impl WysPanel {
   const fn same(&self, other: &Self) -> bool {
      self.modal == other.modal
         && self.depth == other.depth
         && self.hash == other.hash
         && self.parent_depth == other.parent_depth
         && self.parent_hash == other.parent_hash
         && self.parent_width.to_bits() == other.parent_width.to_bits()
         && self.width.to_bits() == other.width.to_bits()
         && self.max_width.to_bits() == other.max_width.to_bits()
   }
}

/// The sidebar column that holds the new profile styles panel.
fn find_wys_panel(
   depth: usize,
   found: &Found,
   stack: Stack<'_>,
   modal: u64,
) -> Option<WysPanel> {
   /// Fixed-width columns up to here can be the styles sidebar; the modal
   /// frame itself is wider.
   const SIDEBAR_MAX_WIDTH: f32 = 500.0;
   let modal_at = (0..stack.len())
      .rev()
      .find(|&index| stack.name(index) == Some(b"mana-modal-content".as_slice()))?;
   FRAMES
      .try_with(|frames| {
         let frames = frames.try_borrow().ok()?;
         for (index, frame) in frames.iter().take(depth).enumerate() {
            if frame.div == 0 || frame.id_len <= modal_at {
               continue;
            }
            // SAFETY: the live ancestor `Div` in the frame stack.
            let Some(style) = (unsafe { div_style(frame.div as *mut u8, found) }) else {
               continue;
            };
            let Some(width) = fixed_px(&style, style.at.size[0])
               .filter(|&width| width > 0.0 && width <= SIDEBAR_MAX_WIDTH)
            else {
               continue;
            };
            let parent = frames.get(index.checked_sub(1)?)?;
            if parent.div == 0 {
               return None;
            }
            let parent_width = if let Some(width) = parent.width {
               width
            } else {
               // SAFETY: the live parent `Div` in the frame stack.
               let parent_style = unsafe { div_style(parent.div as *mut u8, found) }?;
               fixed_width(&parent_style)?
            };
            if parent_width <= width {
               return None;
            }
            return Some(WysPanel {
               modal,
               depth: index,
               hash: path_hash_in(stack, &frames, index)?,
               parent_depth: index - 1,
               parent_hash: path_hash_in(stack, &frames, index - 1)?,
               parent_width,
               width,
               max_width: parent_width - width,
            });
         }
         None
      })
      .ok()
      .flatten()
}

/// The window currently laying out on this thread.
fn current_window() -> usize {
   WINDOW.try_with(Cell::get).unwrap_or(0)
}

/// The wrapper remembered for `window`, if any.
fn profile_wrapper(window: usize) -> Option<ProfileWrapper> {
   PROFILE_WRAPPER
      .try_with(|wrappers| wrappers.borrow().get(&window).copied())
      .ok()
      .flatten()
}

/// Replaces `window`'s wrapper record, returning whether it changed.
fn set_profile_wrapper(window: usize, wrapper: ProfileWrapper) -> bool {
   PROFILE_WRAPPER
      .try_with(|wrappers| {
         let mut wrappers = wrappers.borrow_mut();
         if wrappers.get(&window) == Some(&wrapper) {
            false
         } else {
            wrappers.insert(window, wrapper);
            true
         }
      })
      .unwrap_or(false)
}

/// Removes `window`'s wrapper record, returning whether one was present.
fn clear_profile_wrapper(window: usize) -> bool {
   PROFILE_WRAPPER
      .try_with(|wrappers| wrappers.borrow_mut().remove(&window).is_some())
      .unwrap_or(false)
}

/// Starts tracking a layout root without dropping the wrapper remembered for
/// an open profile modal.
fn begin_profile_pass() {
   let _ = PROFILE_MODAL.try_with(|cell| cell.set(None));
   let _ = PROFILE_MODAL_SEEN.try_with(|cell| cell.set(false));
   let _ = PROFILE_PANEL_SEEN.try_with(|cell| cell.set(false));
}

/// Ends a layout root. Returns whether the wrapper of `window` was cleared
/// because a `profile-modal` subtree laid out without `wys-panel`.
fn end_profile_pass(window: usize) -> bool {
   let _ = PROFILE_MODAL.try_with(|cell| cell.set(None));
   let modal = PROFILE_MODAL_SEEN.try_with(Cell::get).unwrap_or(false);
   let panel = PROFILE_PANEL_SEEN.try_with(Cell::get).unwrap_or(true);
   if !modal || panel {
      return false;
   }
   clear_profile_wrapper(window)
}

/// Whether the container at `depth` is inside `profile-modal`, tracking the
/// modal's frame depth as its subtree is laid out.
fn track_profile_modal(own: Option<&[u8]>, depth: usize, stack: Stack<'_>) -> bool {
   if own == Some(b"profile-modal".as_slice()) {
      let window = current_window();
      let id = stack_hash(stack, stack.len());
      let _ = PROFILE_WRAPPER.try_with(|wrappers| {
         let mut wrappers = wrappers.borrow_mut();
         if wrappers.get(&window).is_some_and(|wrapper| wrapper.modal != id) {
            wrappers.remove(&window);
         }
      });
      let _ = PROFILE_MODAL_SEEN.try_with(|seen| seen.set(true));
      let _ = PROFILE_MODAL.try_with(|cell| cell.set(Some(depth)));
      return true;
   }
   let Some(modal) = PROFILE_MODAL.try_with(Cell::get).ok().flatten() else {
      return false;
   };
   if depth > modal {
      return true;
   }
   let _ = PROFILE_MODAL.try_with(|cell| cell.set(None));
   false
}

/// Whether the container at `depth` is an unnamed child of `profile-modal`.
fn in_profile_modal(stack: Stack<'_>, depth: usize) -> bool {
   FRAMES
      .try_with(|frames| {
         let frames = frames.try_borrow().ok()?;
         let parent = frames.get(depth.checked_sub(1)?)?;
         (parent.named
            && stack.name(parent.id_len.checked_sub(1)?) == Some(b"profile-modal".as_slice()))
         .then_some(())
      })
      .ok()
      .flatten()
      .is_some()
}

/// Remembers the unnamed wrapper around the profile styles panel when
/// `wys-panel` is laid out directly inside it. The wrapper is laid out before
/// its child, so the redraw hides it on the next pass.
fn remember_profile_wrapper(stack: Stack<'_>, depth: usize) {
   let window = current_window();
   let wrapper = FRAMES
      .try_with(|frames| {
         let frames = frames.try_borrow().ok()?;
         let wrapper = frames.get(depth.checked_sub(1)?)?;
         let modal = frames.get(depth.checked_sub(2)?)?;
         let in_modal = modal.named
            && stack.name(modal.id_len.checked_sub(1)?) == Some(b"profile-modal".as_slice());
         if wrapper.named || !in_modal {
            return None;
         }
         Some(ProfileWrapper {
            modal: stack_hash(stack, modal.id_len),
            place: wrapper.place?,
         })
      })
      .ok()
      .flatten();
   if let Some(wrapper) = wrapper
      && set_profile_wrapper(window, wrapper)
   {
      crate::accessories::invalidate_discord_windows();
   }
}

/// The place among its parent's children of the container at `depth`, while
/// it is laid out.
fn frame_place(depth: usize) -> Option<(u32, u32)> {
   FRAMES
      .try_with(|frames| frames.try_borrow().ok()?.get(depth)?.place)
      .ok()
      .flatten()
}

/// Whether the container at `div` is a profile tab item carrying the
/// Wishlist label. The tab bar gives each item the same ID, `el`.
fn hide_profile_tab(stack: Stack<'_>, own: Option<&[u8]>, div: *mut u8) -> bool {
   if own != Some(b"el".as_slice())
      || !stack.names(0).any(|name| name == b"profile-tab-list")
   {
      return false;
   }
   // SAFETY: `div` is the live `Div` being laid out, before its children are
   // read.
   let Some(children) = (unsafe { crate::views::children(div) }) else {
      return false;
   };
   has_label(children, wishlist_label().as_bytes())
}

/// Discord's text for the Wishlist tab label, in the language it shows.
fn wishlist_label() -> String {
   const KEY: &str = "USER_PROFILE_WISHLIST";
   let hash = crate::discord_text::xxh64(KEY.as_bytes());
   crate::settings::translated(KEY, hash, "Wishlist")
      .filter(|text| !text.is_empty())
      .unwrap_or_else(|| "Wishlist".to_owned())
}

/// Whether any of `children` is a GPUI text element showing `wanted`.
fn has_label(children: &[RawAnyElement], wanted: &[u8]) -> bool {
   use crate::os::DesktopOs as _;
   children.iter().any(|child| {
      // SAFETY: a live `AnyElement` is four words.
      let words = unsafe {
         std::ptr::read_unaligned(std::ptr::from_ref(child).cast::<[usize; 4]>())
      };
      let data = words[1];
      data != 0
         && data.is_multiple_of(8)
         && crate::os::Os::read_memory(data, 0x80)
            .is_some_and(|bytes| text_matches(&bytes, wanted))
   })
}

/// Whether `bytes`, a GPUI element's data, holds a `SharedString` showing
/// `wanted`.
fn text_matches(bytes: &[u8], wanted: &[u8]) -> bool {
   use crate::os::DesktopOs as _;
   (0..bytes.len().saturating_sub(size_of::<SharedString>() - 1)).any(|at| {
      // SAFETY: `at` leaves a whole `SharedString` in the slice.
      let Some((text, len)) = (unsafe { SharedString::text_at(bytes.as_ptr().add(at)) }) else {
         return false;
      };
      len == wanted.len()
         && crate::os::Os::read_memory(text.addr(), len).is_some_and(|text| text == wanted)
   })
}

/// Whether the container at `depth` is the profile modal surface beside the
/// remembered wrapper around its hidden styles sidebar.
fn beside_profile_wrapper(stack: Stack<'_>, depth: usize) -> bool {
   let Some(wrapper) = profile_wrapper(current_window()) else {
      return false;
   };
   let Some(place) = frame_place(depth) else {
      return false;
   };
   if place == wrapper.place
      || place.1 != wrapper.place.1
      || place.0.abs_diff(wrapper.place.0) != 1
   {
      return false;
   }
   FRAMES
      .try_with(|frames| {
         let frames = frames.try_borrow().ok()?;
         let parent = frames.get(depth.checked_sub(1)?)?;
         if !parent.named
            || stack.name(parent.id_len.checked_sub(1)?) != Some(b"profile-modal".as_slice())
            || stack_hash(stack, parent.id_len) != wrapper.modal
         {
            return None;
         }
         Some(())
      })
      .ok()
      .flatten()
      .is_some()
}

/// Rounds the profile modal surface beside the hidden styles sidebar.
fn round_profile_surface(stack: Stack<'_>, depth: usize, style: &Style) {
   if beside_profile_wrapper(stack, depth) {
      round_left_corners(style);
   }
}

/// Copies the right corners' radii onto the left, for a surface inside the
/// profile modal whose left corners sat against the hidden styles sidebar.
fn round_left_corners(style: &Style) {
   let at = style.at;
   let read = |corner: usize| style.read::<u64>(at.corner_radii[corner]).unwrap_or(0);
   let zero = |word: u64| {
      word == 0xFFFF_FFFE || word == 0xFFFF_FFFF || f32::from_bits((word >> 32) as u32) == 0.0
   };
   let (top_left, top_right, bottom_right, bottom_left) =
      (read(0), read(1), read(2), read(3));
   if zero(top_left) && zero(bottom_left) && !zero(top_right) && !zero(bottom_right) {
      style.length(at.corner_radii[0], top_right);
      style.length(at.corner_radii[3], bottom_right);
   }
}

/// A boxed `StyleRefinement`, and the solid color a tint takes, from before
/// any rule wrote to it.
struct Boxed {
   style: Style,
   under: Option<[f32; 4]>,
}

impl Boxed {
   /// The refinement at `ptr`, if that looks like one's box.
   ///
   /// # Safety
   /// `ptr` was read where Discord's element keeps such a box.
   unsafe fn open(ptr: *mut u8, found: &Found) -> Option<Self> {
      // SAFETY: a heap block of a refinement's size, as far as can be told.
      is_style_box(ptr, found).then(|| Self::new(unsafe { Style::at(ptr, &found.gpui.style) }))
   }

   fn new(style: Style) -> Self {
      Self {
         under: style.solid(),
         style,
      }
   }
}

/// The `Div`'s hover box, one added where Discord gave it none and `props` set
/// more than a tint. GPUI frees it with the element.
///
/// # Safety
/// `interactivity` is a live `Div`'s `Interactivity`.
#[expect(clippy::cast_ptr_alignment, reason = "the slot uses unaligned reads and writes")]
unsafe fn hover_box(found: &Found, interactivity: *mut u8, props: &[Prop]) -> Option<Boxed> {
   let at = &found.gpui.style;
   // SAFETY: the caller's live `Interactivity`, the slot decoded inside it.
   unsafe {
      let slot = interactivity.add(found.styles.hover).cast::<*mut u8>();
      let boxed = slot.read_unaligned();
      if !boxed.is_null() {
         return Boxed::open(boxed, found);
      }
      if props.iter().all(|prop| matches!(prop, Prop::BackgroundTint(_))) {
         return None;
      }
      let unset = gpui::unset_refinement()?;
      // No locator reads a refinement's alignment; its widest fields are
      // words, so 8 on every build seen.
      let fresh = gpui::host_alloc(at.bytes, 8)?;
      std::ptr::copy_nonoverlapping(unset.as_ptr(), fresh, unset.len().min(at.bytes));
      slot.write_unaligned(fresh);
      Some(Boxed::new(Style::at(fresh, at)))
   }
}

/// Where a style keeps what a rule sets of a box: its edges, gap, sizes,
/// position and display, a refinement's or a full `Style`'s, which has no
/// border or corners a rule sets.
struct Boxes {
   padding:  [usize; 4],
   margin:   [usize; 4],
   inset:    [usize; 4],
   border:   Option<[usize; 4]>,
   radius:   Option<[usize; 4]>,
   gap:      [usize; 2],
   /// Size, minimum and maximum.
   sizes:    [[usize; 2]; 3],
   position: usize,
   display:  usize,
}

impl From<&StyleOffsets> for Boxes {
   fn from(at: &StyleOffsets) -> Self {
      Self {
         padding:  at.padding,
         margin:   at.margin,
         inset:    at.inset,
         border:   Some(at.border_widths),
         radius:   Some(at.corner_radii),
         gap:      at.gap,
         sizes:    [at.size, at.min_size, at.max_size],
         position: at.position,
         display:  at.display,
      }
   }
}

impl From<&NodeStyle> for Boxes {
   fn from(at: &NodeStyle) -> Self {
      Self {
         padding:  at.padding,
         margin:   at.margin,
         inset:    at.inset,
         border:   None,
         radius:   None,
         gap:      at.gap,
         sizes:    [at.size, at.min_size, at.max_size],
         position: at.position,
         display:  at.display,
      }
   }
}

/// Writes `prop` through `word` and `byte` if it is an edge, a gap, a size, a
/// position or `display: none`: whether it is one.
fn write_box(
   at: &Boxes,
   prop: &Prop,
   mut word: impl FnMut(usize, u64),
   byte: impl FnOnce(usize, u8),
) -> bool {
   match prop {
      Prop::Edge(edges, side, len) => {
         let (fields, encoded) = match edges {
            Edges::Padding => (Some(at.padding), definite_word(*len)),
            Edges::Margin => (Some(at.margin), Some(length_word(*len))),
            Edges::Inset => (Some(at.inset), Some(length_word(*len))),
            Edges::BorderWidth => (at.border, absolute_word(*len)),
            Edges::Radius => (at.radius, absolute_word(*len)),
         };
         if let (Some(fields), Some(encoded)) = (fields, encoded)
            && let Some(&field) = fields.get(usize::from(*side))
         {
            word(field, encoded);
         }
      },
      Prop::Gap(len) => {
         if let Some(encoded) = definite_word(*len) {
            at.gap.iter().for_each(|&field| word(field, encoded));
         }
      },
      Prop::AxisGap(axis, len) => {
         if let Some(encoded) = definite_word(*len) {
            word(at.gap[usize::from(*axis == Axis::Height)], encoded);
         }
      },
      Prop::Size(sizes, axis, len) => {
         let fields = match sizes {
            Sizes::Size => at.sizes[0],
            Sizes::Min => at.sizes[1],
            Sizes::Max => at.sizes[2],
         };
         word(
            fields[usize::from(*axis == Axis::Height)],
            length_word(*len),
         );
      },
      Prop::Position(placement) => byte(at.position, u8::from(*placement == Placement::Absolute)),
      Prop::Hidden => byte(at.display, gpui::DISPLAY_NONE),
      _ => return false,
   }
   true
}

/// Writes `props` into a `StyleRefinement`, a tint over `under`.
fn write<'a>(style: &Style, under: Option<[f32; 4]>, props: impl IntoIterator<Item = &'a Prop>) {
   let at = style.at;
   let boxes = Boxes::from(at);
   for prop in props {
      if write_box(
         &boxes,
         prop,
         |field, word| style.length(field, word),
         |field, byte| {
            style.set(field, byte);
         },
      ) {
         continue;
      }
      match prop {
         Prop::Background(color) => style.solid_background(color_to_hsla(*color, None)),
         Prop::BackgroundTint(color) => {
            if let Some(under) = under {
               style.solid_background(tint(under, *color));
            }
         },
         Prop::TextColor(color) => style.hsla(at.text_color, color_to_hsla(*color, None)),
         Prop::BorderColor(color) => style.hsla(at.border_color, color_to_hsla(*color, None)),
         Prop::Opacity(opacity) => style.float(at.opacity, *opacity),
         Prop::Flex(flex, keyword) => {
            let field = match flex {
               Flex::Direction => at.flex_direction,
               Flex::AlignItems => at.align_items,
               Flex::AlignSelf => at.align_self,
               Flex::JustifyContent => at.justify_content,
               Flex::Wrap => at.flex_wrap,
            };
            style.set(field, *keyword);
         },
         Prop::FlexGrow(grow) => {
            if let Some(field) = at.flex_grow {
               style.float(field, *grow);
            }
         },
         Prop::FlexShrink(shrink) => style.float(at.flex_shrink, *shrink),
         Prop::Overflow(overflow) => {
            style.set(at.overflow_x, overflow_byte(*overflow));
            style.set(at.overflow_y, overflow_byte(*overflow));
         },
         Prop::AxisOverflow(axis, overflow) => {
            let field = match axis {
               Axis::Width => at.overflow_x,
               Axis::Height => at.overflow_y,
            };
            style.set(field, overflow_byte(*overflow));
         },
         // Only an added element's style, which is fresh, takes a font: a
         // family written over one Discord set would leak it.
         Prop::FontFamily(family) => {
            let family = SharedString::from_static(gpui::intern_str(family));
            style.shared_string(at.font_family, family);
         },
         Prop::FontSize(len) => {
            if let Some(word) = absolute_word(*len) {
               style.length(at.font_size, word);
            }
         },
         Prop::LineHeight(len) => {
            if let Some(word) = definite_word(*len) {
               style.length(at.line_height, word);
            }
         },
         Prop::FontWeight(weight) => {
            if let Some(field) = at.font_weight {
               style.float(field, *weight);
            }
         },
         _ => {},
      }
   }
}

/// GPUI's `Overflow`, as a byte.
const fn overflow_byte(overflow: Overflow) -> u8 {
   match overflow {
      Overflow::Visible => 0,
      Overflow::Clip => 1,
      Overflow::Hidden => 2,
   }
}

/// Writes the `node` declarations of `props` into a full `Style`, whose
/// lengths are encoded as a refinement's.
///
/// # Safety
/// `style` is a live full `Style` whose fields `at` holds.
unsafe fn write_node(style: *mut u8, at: &NodeStyle, props: &[Prop]) {
   let boxes = Boxes::from(at);
   for prop in props {
      write_box(
         &boxes,
         prop,
         // SAFETY: a field of the caller's `Style`, eight bytes.
         |field, word| unsafe { style.add(field).cast::<u64>().write_unaligned(word) },
         // SAFETY: as above, one byte.
         |field, byte| unsafe { style.add(field).write(byte) },
      );
   }
}

/// A length as GPUI's styles encode it: `px` in rems, which follow
/// Discord's zoom, and `dpx` in pixels, which do not.
fn length_word(len: Len) -> u64 {
   match len {
      Len::Px(px) => gpui::zoomed(px),
      Len::Dpx(px) => gpui::gpui_px(px),
      Len::Fraction(part) => gpui::fraction(part),
      Len::Auto => gpui::LENGTH_AUTO,
   }
}

/// A gap, padding or line height, which GPUI holds as a `DefiniteLength`:
/// never `auto`.
fn definite_word(len: Len) -> Option<u64> {
   (len != Len::Auto).then(|| length_word(len))
}

/// A border, corner or font size, which GPUI holds as an `AbsoluteLength`:
/// no share of the parent.
pub(super) fn absolute_word(len: Len) -> Option<u64> {
   matches!(len, Len::Px(_) | Len::Dpx(_)).then(|| length_word(len))
}

/// Whether `ptr` looks like a boxed `StyleRefinement`: the system allocator
/// says it is a block of that size. That stops most writes through a box read
/// from a field a build moved, not all: a freed block passes, and so can a
/// stray pointer. Under a preloaded allocator no box does on Linux, so rules
/// that write a style do nothing there.
fn is_style_box(ptr: *const u8, found: &Found) -> bool {
   let boxed =
      !ptr.is_null() && ptr.addr().is_multiple_of(16) && is_block_of(ptr, found.gpui.style.bytes);
   if !boxed && !ptr.is_null() {
      static TOLD: Once = Once::new();
      TOLD.call_once(|| {
         log::warn!(
            "element rules: the system allocator knows no style box at {ptr:p}, so rules that \
             write to one like it do nothing (under a preloaded allocator, all of them)"
         );
      });
   }
   boxed
}

/// `malloc_size` answers with the size class the request was rounded up to.
#[cfg(target_os = "macos")]
fn is_block_of(ptr: *const u8, bytes: usize) -> bool {
   // SAFETY: `malloc_size` answers 0 for a pointer no zone owns, and
   // `malloc_good_size` only rounds.
   unsafe { libc::malloc_size(ptr.cast()) == libc::malloc_good_size(bytes) }
}

/// Discord's Rust heap on Linux is glibc's, which keeps a block's size, three
/// flag bits low, in the word before it: the request plus that word, rounded
/// to 16, or up to one minimum block more when glibc kept a remainder too
/// small to split. `ptr` may be no box at all, so the word is read without
/// faulting.
#[cfg(target_os = "linux")]
fn is_block_of(ptr: *const u8, bytes: usize) -> bool {
   use crate::os::DesktopOs;
   const FLAGS: usize = 0b111;
   const MMAPPED: usize = 0b010;
   const MIN: usize = 32;
   let word = size_of::<usize>();
   let header = crate::os::Os::read_memory(ptr.addr().wrapping_sub(word), word)
      .and_then(|bytes| Some(usize::from_ne_bytes(bytes.try_into().ok()?)));
   let fits = (bytes + word).next_multiple_of(16).max(MIN);
   header.is_some_and(|header| {
      header & MMAPPED == 0 && (fits..fits + MIN).contains(&(header & !FLAGS))
   })
}

/// Discord's Rust heap on Windows is the process heap, whose blocks from
/// std's allocator are the request's size, as `HeapSize` answers. `ptr` may be
/// no box at all, over which `HeapSize` ends the process as heap corruption,
/// so `HeapValidate`, which only answers, vouches for it first: about 15 ns
/// for a block among 200,000 on Windows 11.
#[cfg(windows)]
fn is_block_of(ptr: *const u8, bytes: usize) -> bool {
   use std::ffi::c_void;
   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn GetProcessHeap() -> *mut c_void;
      fn HeapValidate(heap: *mut c_void, flags: u32, block: *const c_void) -> i32;
      fn HeapSize(heap: *mut c_void, flags: u32, block: *const c_void) -> usize;
   }
   // SAFETY: `HeapValidate` reads only the heap's own records, and `HeapSize`
   // runs on a block it vouched for.
   unsafe {
      let heap = GetProcessHeap();
      HeapValidate(heap, 0, ptr.cast()) != 0 && HeapSize(heap, 0, ptr.cast()) == bytes
   }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
const fn is_block_of(_: *const u8, _: usize) -> bool {
   false
}

#[cfg(test)]
mod tests {
   use std::{
      rc::Rc,
      sync::Arc,
   };

   use phoenix_sigs::locate::gpui_layout::StyleOffsets;
   use phoenix_themes::{
      Color,
      ThemeMode,
      ThemeSpec,
      elements::selector::NameSet,
   };

   use super::*;
   use crate::{
      elements::{
         IN_EFFECT,
         InEffect,
         paint::HOOKS,
         path::tests::{
            READS,
            stack,
         },
      },
   };

   /// The wrapper record survives redraws of the same profile modal and
   /// unrelated roots, and clears when that window lays out a profile modal
   /// without its styles panel or a different modal takes over.
   #[test]
   fn a_profile_wrapper_survives_its_layout_pass() {
      let _guard = crate::mana_theme::tests::TEST_LOCK
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      let bytes = stack(&[Some("profile-modal")]);
      let stack = Stack::new(&bytes);
      let modal = Some(b"profile-modal".as_slice());
      let window = 7;
      WINDOW.set(window);
      PROFILE_MODAL.set(None);
      PROFILE_MODAL_SEEN.set(false);
      PROFILE_PANEL_SEEN.set(false);
      PROFILE_WRAPPER.with(|wrappers| wrappers.borrow_mut().clear());
      let id = stack_hash(stack, stack.len());

      begin_profile_pass();
      assert!(track_profile_modal(modal, 2, stack));
      let wrapper = ProfileWrapper { modal: id, place: (1, 3) };
      set_profile_wrapper(window, wrapper);
      PROFILE_PANEL_SEEN.set(true);
      assert!(!end_profile_pass(window));
      assert_eq!(profile_wrapper(window), Some(wrapper));

      // An unrelated root in the same window leaves the record alone.
      begin_profile_pass();
      assert!(!track_profile_modal(None, 0, stack));
      assert!(!end_profile_pass(window));
      assert_eq!(profile_wrapper(window), Some(wrapper));

      // A redraw of the modal reaches its panel and keeps the record.
      begin_profile_pass();
      assert!(!track_profile_modal(None, 0, stack));
      assert!(track_profile_modal(modal, 2, stack));
      PROFILE_PANEL_SEEN.set(true);
      assert_eq!(profile_wrapper(window), Some(wrapper));
      assert!(!end_profile_pass(window));
      assert_eq!(profile_wrapper(window), Some(wrapper));

      // Each window remembers its own wrapper and clearing one leaves the
      // other alone.
      let other_window = window + 1;
      let other_wrapper = ProfileWrapper { modal: id, place: (2, 4) };
      WINDOW.set(other_window);
      set_profile_wrapper(other_window, other_wrapper);
      assert_eq!(profile_wrapper(window), Some(wrapper));
      assert_eq!(profile_wrapper(other_window), Some(other_wrapper));

      begin_profile_pass();
      assert!(track_profile_modal(modal, 2, stack));
      PROFILE_PANEL_SEEN.set(true);
      assert!(!end_profile_pass(other_window));
      assert_eq!(profile_wrapper(window), Some(wrapper));
      assert_eq!(profile_wrapper(other_window), Some(other_wrapper));

      // A profile modal without its panel clears only its window's record.
      begin_profile_pass();
      assert!(track_profile_modal(modal, 2, stack));
      assert!(end_profile_pass(other_window));
      assert_eq!(profile_wrapper(window), Some(wrapper));
      assert_eq!(profile_wrapper(other_window), None);

      // A different modal ID clears only that window's old record.
      WINDOW.set(window);
      set_profile_wrapper(window, ProfileWrapper { modal: id ^ 1, ..wrapper });
      begin_profile_pass();
      assert!(track_profile_modal(modal, 2, stack));
      assert_eq!(profile_wrapper(window), None);
      PROFILE_WRAPPER.with(|wrappers| wrappers.borrow_mut().clear());
      WINDOW.set(0);
   }

   /// A block is as large as the allocator rounds its size to.
   #[cfg(target_os = "macos")]
   #[test]
   fn a_style_box_is_known_by_the_size_it_was_asked_for() {
      for bytes in [0x280, 0x288, 0x3F0, 0x4D0] {
         // SAFETY: a plain allocation, released below.
         unsafe {
            let block = libc::malloc(bytes).cast::<u8>();
            assert!(is_block_of(block, bytes), "{bytes:#x}");
            assert!(!is_block_of(block, bytes / 2), "{bytes:#x}");
            assert!(!is_block_of(block.add(16), bytes), "{bytes:#x}");
            libc::free(block.cast());
         }
      }
   }

   /// A block glibc handed out of a refinement's size is one; a small number
   /// and a pointer whose word before it is on a page not mapped are not, and
   /// reading them does not fault.
   #[cfg(target_os = "linux")]
   #[test]
   fn only_a_heap_block_of_the_size_is_a_style_box() {
      const BYTES: usize = 0x280;
      // SAFETY: plain allocation and mapping calls; each is released below.
      unsafe {
         let block = libc::malloc(BYTES).cast::<u8>();
         assert!(is_block_of(block, BYTES));
         assert!(!is_block_of(block, BYTES / 2));
         libc::free(block.cast());
         assert!(!is_block_of(0x10 as *const u8, BYTES));
         let page = 4096;
         let pages = libc::mmap(
            std::ptr::null_mut(),
            2 * page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
         );
         assert_ne!(pages, libc::MAP_FAILED);
         libc::munmap(pages, page);
         assert!(!is_block_of(pages.cast::<u8>().add(page), BYTES));
         libc::munmap(pages.cast::<u8>().add(page).cast(), page);
      }
   }

   /// A block of the process heap of a refinement's size is one; a smaller
   /// size, a pointer into it and one into no heap are not, and asking does
   /// not end the process.
   #[cfg(windows)]
   #[test]
   fn only_a_process_heap_block_of_the_size_is_a_style_box() {
      const BYTES: usize = 0x280;
      let layout = std::alloc::Layout::from_size_align(BYTES, 8).expect("a layout");
      // SAFETY: a plain allocation, released below.
      unsafe {
         let block = std::alloc::alloc(layout);
         assert!(is_block_of(block, BYTES));
         assert!(!is_block_of(block, BYTES / 2));
         assert!(!is_block_of(block.add(16), BYTES));
         std::alloc::dealloc(block, layout);
      }
      assert!(!is_block_of(0x10 as *const u8, BYTES));
   }

   /// A refinement of 256 bytes, the fields no test writes at its end.
   fn offsets() -> &'static StyleOffsets {
      const ELSEWHERE: usize = 0xF8;
      Box::leak(Box::new(StyleOffsets {
         bytes:           0x100,
         background:      0,
         font_family:     0x48,
         font_weight:     Some(0x60),
         font_size:       0x68,
         line_height:     0x70,
         align_items:     0x78,
         text_color:      ELSEWHERE,
         white_space:     ELSEWHERE,
         font_style:      None,
         underline:       None,
         strikethrough:   None,
         flex_shrink:     ELSEWHERE,
         flex_grow:       None,
         opacity:         ELSEWHERE,
         border_color:    ELSEWHERE,
         overflow_x:      ELSEWHERE,
         restrict_scroll: None,
         overflow_y:      ELSEWHERE,
         position:        ELSEWHERE,
         flex_wrap:       ELSEWHERE,
         display:         ELSEWHERE,
         flex_direction:  ELSEWHERE,
         align_self:      ELSEWHERE,
         justify_content: ELSEWHERE,
         mouse_cursor:    ELSEWHERE,
         border_widths:   [ELSEWHERE; 4],
         corner_radii:    [ELSEWHERE; 4],
         padding:         [ELSEWHERE; 4],
         margin:          [ELSEWHERE; 4],
         inset:           [ELSEWHERE; 4],
         gap:             [ELSEWHERE; 2],
         size:            [0x80, 0x88],
         min_size:        [ELSEWHERE; 2],
         max_size:        [ELSEWHERE; 2],
      }))
   }

   /// A tint recolors only a solid background Discord set, its alpha times
   /// the tint's, and the later of two tints wins; a flex keyword is written
   /// where the refinement keeps it.
   #[test]
   fn a_container_rule_tints_only_a_solid_background() {
      let at = offsets();
      let mut bytes = [0_u8; 0x100];
      bytes[4] = 2;
      // SAFETY: a buffer of `at.bytes` bytes.
      let style = unsafe { Style::at(bytes.as_mut_ptr(), at) };
      let red = Prop::BackgroundTint(Color::rgba(255, 0, 0, 128));
      let boxed = Boxed::new(style);
      write(&boxed.style, boxed.under, [&red]);
      let style = boxed.style;
      assert_eq!(style.solid(), None, "unset stays unset");
      style.solid_background([0.5, 0.5, 0.5, 0.5]);
      let boxed = Boxed::new(style);
      let center = Prop::Flex(Flex::AlignItems, 4);
      write(&boxed.style, boxed.under, &[red, center]);
      let blue = Color::rgba(0, 0, 255, 64);
      write(&boxed.style, boxed.under, &[Prop::BackgroundTint(blue)]);
      let [hue, saturation, lightness, alpha] = color_to_hsla(blue, None);
      assert_eq!(boxed.style.solid(), Some([hue, saturation, lightness, 0.5 * alpha]));
      assert_eq!(bytes[0x78], 4);
   }

   /// With nothing in effect, a hook calls its original once with every
   /// register the caller filled, answers what it answered, and keeps no
   /// frame, even inside one.
   #[test]
   fn a_hook_with_no_rules_passes_every_register_on() {
      thread_local! {
         static CALLS: Cell<Vec<Call>> = const { Cell::new(Vec::new()) };
      }
      unsafe fn note(call: Call) -> usize {
         let mut calls = CALLS.take();
         calls.push(call);
         CALLS.set(calls);
         7
      }
      // Recording turns the hooks on for every thread, which would read the
      // fake registers as pointers.
      let _guard = crate::mana_theme::tests::TEST_LOCK
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      let original = hook!("original", note).detour as *mut std::ffi::c_void;
      let passed = Call {
         x: std::array::from_fn(|at| 1 + at),
         d: std::array::from_fn(|at| f64::from(10 + u8::try_from(at).unwrap_or(0))),
      };
      FRAMES.set(vec![Frame::default()]);
      for hook in [&DIV, &NODE, &SVG].into_iter().chain(&HOOKS) {
         hook.original.store(original, std::sync::atomic::Ordering::Release);
         // SAFETY: the test's own original, which reads nothing.
         let answer = unsafe { passed.invoke(hook.detour) };
         assert_eq!((answer, CALLS.take()), (7, vec![passed]), "{}", hook.what);
         assert_eq!(FRAMES.with_borrow(Vec::len), 1, "{}", hook.what);
      }
      FRAMES.take();
   }

   /// An unnamed `Div` is a level of a leaf's path in a sheet without
   /// container rules too.
   #[test]
   fn a_node_is_below_every_div_though_no_rule_styles_one() {
      let css = "#list > node { gap: 1px; }\n#list > div > node { gap: 2px; }";
      let elements = Arc::new(ThemeSpec::parse_css(css).elements());
      IN_EFFECT.set(Some(Rc::new(InEffect {
         elements,
         images: Vec::new(),
         mode: ThemeMode::Dark,
         generation: 1,
      })));
      let bytes = stack(&[Some("list")]);
      let stack = Stack::new(&bytes);
      let frame = Frame::default();
      FRAMES.set(vec![frame; 2]);
      container(stack, 0, true, |_| {});
      container(stack, 1, false, |_| {});
      let sheet = IN_EFFECT.take().expect("sheet");
      let mut applied = Vec::new();
      leaf(&sheet, stack, Target::Node, None, |rule| applied.extend(rule.props.iter().cloned()));
      FRAMES.take();
      assert_eq!(applied, [Prop::Gap(Len::Px(2.0))]);
   }

   /// A leaf's path is read only once a rule's names are all on it.
   #[test]
   fn a_leafs_path_waits_for_a_rule_whose_names_match() {
      let css = "#list > node { gap: 1px; }";
      let sheet = ThemeSpec::parse_css(css).elements().dark;
      let applied = |name| {
         let bytes = stack(&[Some(name)]);
         let stack = Stack::new(&bytes);
         let mut names = NameSet::default();
         stack.names(0).for_each(|name| names.insert_name(name));
         let frame = Frame {
            id_len: 1,
            named: true,
            names,
            ..Frame::default()
         };
         FRAMES.set(vec![frame]);
         READS.set(0);
         let mut applied = 0;
         leaf(&sheet, stack, Target::Node, None, |_| applied += 1);
         FRAMES.take();
         (READS.get(), applied)
      };
      assert_eq!(applied("other"), (0, 0));
      assert_eq!(applied("list"), (1, 1));
   }

   /// A `node` rule writes only what a full `Style` holds: no `auto` gap or
   /// padding, which GPUI holds as definite lengths, and nothing a node has
   /// no field for.
   #[test]
   fn a_node_rule_writes_only_what_a_style_holds() {
      let at = NodeStyle {
         display:  0,
         position: 1,
         padding:  [8, 16, 24, 32],
         margin:   [40, 48, 56, 64],
         inset:    [72, 80, 88, 96],
         gap:      [104, 112],
         size:     [120, 128],
         min_size: [136, 144],
         max_size: [152, 160],
      };
      let mut style = [0xAA_u8; 168];
      let unwritten = [
         Prop::Gap(Len::Auto),
         Prop::Edge(Edges::Padding, 0, Len::Auto),
         Prop::Opacity(0.5),
         Prop::Edge(Edges::Radius, 0, Len::Px(4.0)),
      ];
      // SAFETY: a buffer as long as the fields `at` holds.
      unsafe {
         write_node(style.as_mut_ptr(), &at, &unwritten);
         assert_eq!(style, [0xAA; 168]);
         write_node(style.as_mut_ptr(), &at, &[Prop::Gap(Len::Px(4.0))]);
      }
      assert_eq!(
         style[104..112],
         gpui::zoomed(4.0).to_ne_bytes(),
         "px in rems"
      );
   }

   /// An inline or static `SharedString` in an element's data matches its text.
   #[test]
   fn a_tab_label_matches_its_inline_and_static_text() {
      let mut inline = [0_u8; 24];
      inline[0] = 8;
      inline[1..9].copy_from_slice(b"Wishlist");
      assert!(text_matches(&inline, b"Wishlist"));
      assert!(!text_matches(&inline, b"Activity"));

      let text = "Wishlist";
      let mut static_label = [0_u8; 24];
      static_label[0] = 0x18;
      static_label[8..16].copy_from_slice(&(text.as_ptr() as usize).to_ne_bytes());
      static_label[16..24].copy_from_slice(&text.len().to_ne_bytes());
      assert!(text_matches(&static_label, b"Wishlist"));
      assert!(!text_matches(&static_label, b"Activity"));
   }

   /// A surface rounded only on its right side gets the same left corners.
   #[test]
   fn a_right_rounded_surface_gets_left_corners() {
      let at = Box::leak(Box::new(StyleOffsets {
         corner_radii: [0xD0, 0xD8, 0xE0, 0xE8],
         ..*offsets()
      }));
      let mut bytes = [0_u8; 0x100];
      // SAFETY: a buffer of `at.bytes` bytes.
      let style = unsafe { Style::at(bytes.as_mut_ptr(), at) };
      style.length(at.corner_radii[1], gpui::gpui_px(16.0));
      style.length(at.corner_radii[2], gpui::gpui_px(16.0));
      round_left_corners(&style);
      assert_eq!(
         style.read::<u64>(at.corner_radii[0]),
         Some(gpui::gpui_px(16.0))
      );
      assert_eq!(
         style.read::<u64>(at.corner_radii[3]),
         Some(gpui::gpui_px(16.0))
      );
   }

   /// Only the profile surface beside the remembered sidebar wrapper is
   /// rounded; a nested right-rounded container is left unchanged.
   #[test]
   fn a_nested_right_rounded_surface_is_not_rounded() {
      let _guard = crate::mana_theme::tests::TEST_LOCK
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      let at = Box::leak(Box::new(StyleOffsets {
         corner_radii: [0xD0, 0xD8, 0xE0, 0xE8],
         ..*offsets()
      }));
      let bytes = stack(&[Some("profile-modal")]);
      let stack = Stack::new(&bytes);
      let window = 9;
      let modal = stack_hash(stack, stack.len());
      WINDOW.set(window);
      PROFILE_WRAPPER.with(|wrappers| {
         wrappers
            .borrow_mut()
            .insert(window, ProfileWrapper { modal, place: (1, 3) });
      });
      FRAMES.set(vec![
         Frame::default(),
         Frame {
            named: true,
            id_len: 1,
            place: Some((1, 1)),
            ..Frame::default()
         },
         Frame {
            place: Some((2, 3)),
            ..Frame::default()
         },
         Frame {
            place: Some((1, 2)),
            ..Frame::default()
         },
      ]);
      let mut surface_bytes = [0_u8; 0x100];
      // SAFETY: a buffer of `at.bytes` bytes.
      let surface = unsafe { Style::at(surface_bytes.as_mut_ptr(), at) };
      surface.length(at.corner_radii[1], gpui::gpui_px(16.0));
      surface.length(at.corner_radii[2], gpui::gpui_px(16.0));
      round_profile_surface(stack, 2, &surface);
      assert_eq!(
         surface.read::<u64>(at.corner_radii[0]),
         Some(gpui::gpui_px(16.0))
      );
      assert_eq!(
         surface.read::<u64>(at.corner_radii[3]),
         Some(gpui::gpui_px(16.0))
      );

      let mut nested_bytes = [0_u8; 0x100];
      // SAFETY: a buffer of `at.bytes` bytes.
      let nested = unsafe { Style::at(nested_bytes.as_mut_ptr(), at) };
      nested.length(at.corner_radii[1], gpui::gpui_px(16.0));
      nested.length(at.corner_radii[2], gpui::gpui_px(16.0));
      round_profile_surface(stack, 3, &nested);
      assert_eq!(nested.read::<u64>(at.corner_radii[0]), Some(0));
      assert_eq!(nested.read::<u64>(at.corner_radii[3]), Some(0));
      FRAMES.take();
      PROFILE_WRAPPER.with(|wrappers| wrappers.borrow_mut().clear());
      WINDOW.set(0);
   }

   /// An added `::before` and `::after` take no place, and the children
   /// Discord gave count as they would without them.
   #[test]
   fn an_added_child_takes_no_place() {
      let places = |added| {
         (0..4)
            .map(|index| place(index, 4, added))
            .collect::<Vec<_>>()
      };
      assert_eq!(places([0; 2]), [
         Some((1, 4)),
         Some((2, 4)),
         Some((3, 4)),
         Some((4, 4))
      ]);
      assert_eq!(places([1, 0]), [
         None,
         Some((1, 3)),
         Some((2, 3)),
         Some((3, 3))
      ]);
      assert_eq!(places([1, 1]), [
         None,
         Some((1, 2)),
         Some((2, 2)),
         None
      ]);
      assert_eq!(places([2, 0]), [
         None,
         None,
         Some((1, 2)),
         Some((2, 2))
      ]);
   }
}

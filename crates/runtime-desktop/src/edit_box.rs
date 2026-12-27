//! puts plugin icons in the box u edit messages in, for `ui.add-edit-button`
//!
//! discord names the emoji button's wrapper right before the button goes in it
//! so we hang ours off its left side there. they cant go inside like normal
//! kids, the wrapper owns the emoji tooltip and that shit would center over all
//! of em

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::composer::edit_emoji;

use crate::{
   accessories,
   composer::buttons::{
      ICON_REMS,
      with_tooltip,
   },
   context_menu::{
      self,
      EditButton,
   },
   gpui::{
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      W_FULL,
      gpui_px,
      gpui_rems,
      h_row,
      hover_style,
      layout,
      push_any,
      push_div,
      str_to_any,
      style_div,
      svg_any,
   },
   mana_theme,
   modal,
};

#[cfg(windows)] pub mod paste;

type NameFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv, *const c_void) -> *mut RawDiv;

static NAME: OnceLock<NameFn> = OnceLock::new();

/// same square discord lights up behind its emoji button
const CELL_REMS: f32 = 2.0;
const GAP_REMS: f32 = 0.25;
const JUSTIFY_CENTER: u8 = 4;
const POSITION_ABSOLUTE: u8 = 1;
/// `CursorStyle::PointingHand`.
const POINTING_HAND: u8 = 5;

/// can this build even do it. no message rows means no clue what ur editing
pub fn ready() -> bool {
   NAME.get().is_some() && accessories::wraps_chat_rows()
}

/// do pasted files work too
pub fn pastes() -> bool {
   cfg!(windows) && ready() && crate::gpui_shortcuts::ready() && crate::ctrl_enter::ready()
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = match crate::located::get("composer::edit_emoji", || edit_emoji(ix)) {
      Ok(site) => site,
      Err(err) => {
         log::warn!("edit box: {err}, it takes no plugin buttons");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and the locator
   // checked the call's three arguments against `NameFn`.
   if let Some(name) = unsafe {
      crate::hook_call::<NameFn>(image, site, name_detour as *const () as usize, "edit box")
   } {
      let _ = NAME.set(name);
      log::info!("edit box: hooked the emoji button @ {site:#x}");
   }
}

unsafe extern "C" fn name_detour(
   out: *mut RawDiv,
   div: *mut RawDiv,
   id: *const c_void,
) -> *mut RawDiv {
   // SAFETY: forwards the call's own arguments.
   let named = unsafe { (NAME.wait())(out, div, id) };
   // if our shit breaks discord still gets its emoji button
   let _ = panic::catch_unwind(AssertUnwindSafe(|| join(out)));
   named
}

fn join(wrapper: *mut RawDiv) {
   // the box draws inside its row or right after so one of these has the id
   let message = match accessories::current_rendering_message_id() {
      0 => accessories::last_rendered_message_id(),
      id => id,
   };
   if wrapper.is_null() || message == 0 {
      return;
   }
   #[cfg(windows)]
   paste::drawn(message);
   let mut cells = context_menu::edit_buttons(message)
      .iter()
      .filter_map(cell)
      .collect::<Vec<_>>();
   if cells.is_empty() {
      return;
   }
   let (Some(layout), Some(mut row)) = (layout(), h_row(0.0, false)) else {
      return;
   };
   #[expect(clippy::cast_precision_loss, reason = "nobody has that many buttons")]
   let room = gpui_rems(cells.len() as f32 * (CELL_REMS + GAP_REMS));
   style_div(&mut row, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&[s.at.inset[0], s.at.inset[2]], gpui_px(0.0));
      s.length(s.at.inset[1], W_FULL);
      s.length(s.at.size[0], room);
   });
   for cell in &mut cells {
      push_any(&mut row, cell);
   }
   let mut div = RawDiv::zeroed();
   // SAFETY: `wrapper` holds the div the call just returned. discords slot can
   // be smaller than `RawDiv` so only the live bytes move.
   unsafe { ptr::copy_nonoverlapping(wrapper.cast(), div.as_mut_ptr(), layout.div.size) };
   // the margin saves us a spot so ur text doesnt run under the buttons
   style_div(&mut div, |s| s.length(s.at.margin[3], room));
   let div = push_div(div, row);
   // SAFETY: the same div goes back in its own slot.
   unsafe { ptr::copy_nonoverlapping(div.as_ptr(), wrapper.cast(), layout.div.size) };
}

/// one icon, or the labels first letter if the plugin was too lazy to pick one
fn cell(button: &EditButton) -> Option<RawAnyElement> {
   let palette = mana_theme::sunbird_palette();
   let color = mana_theme::color_to_hsla(palette.icon, None);
   let mut cell = h_row(0.0, false)?;
   style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, POINTING_HAND);
      s.hsla(s.at.text_color, color);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.lengths(&s.at.size, gpui_rems(CELL_REMS));
      s.length(s.at.margin[1], gpui_rems(GAP_REMS));
      s.float(s.at.flex_shrink, 0.0);
      s.lengths(&s.at.corner_radii, gpui_rems(0.5));
   });
   let id = format!("sunbird-edit-{}", button.action);
   hover_style(&mut cell, &format!("{id}-hover"), |s| {
      s.solid_background(mana_theme::color_to_hsla(palette.text, Some(0.1)));
   });
   let mut face = button
      .icon
      .and_then(|path| svg_any(path, gpui_rems(ICON_REMS), color))
      .or_else(|| str_to_any(&button.label.chars().next()?.to_string()))?;
   push_any(&mut cell, &mut face);
   modal::listen_mouse_down(
      &mut cell,
      ptr::without_provenance_mut(usize::try_from(button.token).ok()?),
      &PRESS_VTBL,
   );
   with_tooltip(cell, &id, &button.label)
}

/// zero sized so the click token just rides in the data pointer, gpui never
/// reads that thing or frees it
static PRESS_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     press as *const c_void,
   call_mut:      press as *const c_void,
   call:          press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   token: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         context_menu::press(token.addr() as u64);
      }
   });
}

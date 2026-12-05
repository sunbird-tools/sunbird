//! What wasm pages draw beyond the first components: node layouts, the
//! `control` components and a dialog's footer.

use std::{
   collections::BTreeSet,
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
};

use phoenix_runtime::{
   ButtonStyle,
   DialogSize,
   IconSpec,
   Justify,
   NodeLayout,
   PageEvent,
   PageKind,
   PageNode,
   PickEntry,
   Surface,
   Width,
};

use super::{
   MODAL_PRESS_VTBL,
   ModalAction,
   Tree,
   force_redraw,
   image_div,
   listen_mouse_down,
   make_modal_button,
   plain_text_div,
   register_modal_action,
};
use crate::{
   gpui::{
      self,
      BtnSize,
      BtnVariant,
      RawAnyElement,
      RawButton,
      RawDiv,
      W_FULL,
      argb_to_hsla,
      fraction,
      gpui_px,
      gpui_rems,
   },
   mana_theme::{
      color_to_argb,
      color_to_hsla,
      sunbird_palette,
   },
};

/// `Some(Length::Auto)` in a `StyleRefinement`, which sizes a box to what it
/// holds. rustc puts `Auto` in the niche below the three definite tags, so it
/// is `u32::MAX`, and `None` is `u32::MAX - 1`.
const LENGTH_AUTO: u64 = 0xFFFF_FFFF;
/// GPUI's `Position::Absolute`.
const POSITION_ABSOLUTE: u8 = 1;
/// Taffy's `JustifyContent` and `AlignItems`.
const FLEX_START: u8 = 2;
const FLEX_END: u8 = 3;
const CENTER: u8 = 4;
const SPACE_BETWEEN: u8 = 6;

/// Selects whose menu is open, by page and node key.
static OPEN_SELECTS: Mutex<BTreeSet<(u64, u32)>> = Mutex::new(BTreeSet::new());

/// `div` styled by the layout its plugin set.
pub(super) fn laid_out(mut div: RawDiv, layout: &NodeLayout) -> RawDiv {
   let pal = sunbird_palette();
   gpui::style_div(&mut div, |s| {
      s.set(s.at.justify_content, match layout.justify {
         Justify::Start => FLEX_START,
         Justify::Center => CENTER,
         Justify::End => FLEX_END,
         Justify::Between => SPACE_BETWEEN,
      });
      if layout.grow {
         if let Some(grow) = s.at.flex_grow {
            s.float(grow, 1.0);
         }
         s.length(s.at.size[0], LENGTH_AUTO);
      }
      match layout.width {
         Width::Fit if !layout.grow => s.length(s.at.size[0], LENGTH_AUTO),
         Width::Fit => {},
         Width::Fill => s.length(s.at.size[0], W_FULL),
         Width::Px(px) => s.length(s.at.size[0], gpui_px(px_f32(px))),
      }
      if layout.padding.px() > 0.0 {
         s.lengths(&s.at.padding, gpui_px(layout.padding.px()));
      }
      match layout.surface {
         Surface::None => {},
         Surface::Card => {
            s.lengths(&s.at.border_widths, gpui_px(1.0));
            s.lengths(&s.at.corner_radii, gpui_px(8.0));
            s.hsla(s.at.border_color, color_to_hsla(pal.border, Some(0.6)));
         },
         Surface::Inset => {
            s.lengths(&s.at.border_widths, gpui_px(1.0));
            s.lengths(&s.at.corner_radii, gpui_px(8.0));
            s.hsla(s.at.border_color, color_to_hsla(pal.border, Some(0.6)));
            s.solid_background(color_to_hsla(pal.bg_code, None));
         },
      }
   });
   div
}

fn px_f32(px: u32) -> f32 {
   f32::from(u16::try_from(px).unwrap_or(u16::MAX))
}

/// The Mana `Modal` size a dialog asks for.
pub(super) const fn dialog_scale(size: DialogSize) -> u8 {
   match size {
      DialogSize::Small => 1,
      DialogSize::Medium => 2,
      DialogSize::Large => 3,
   }
}

/// Where a dialog's icon sits in the modal, in rems: at the body's left edge,
/// centered on the title's capitals, as wide as the room [`TITLE_ROOM`] leaves.
const TITLE_ICON_LEFT: f32 = 1.5;
const TITLE_ICON_TOP: f32 = 1.7;
const TITLE_ICON_SIZE: f32 = 1.25;
/// What goes before the title of a dialog with an icon. The modal draws the
/// title itself, so the icon goes over this room.
const TITLE_ROOM: &str = "      ";

/// A dialog's title icon, set where the title leaves room for it, or `None`
/// when it can't be drawn.
pub(super) fn title_icon(icon: &IconSpec) -> Option<RawDiv> {
   let mut drawn = if let IconSpec::Url(url) = icon {
      image_div(url, 20, 20)?
   } else {
      let path = crate::icons::path(icon)?;
      let color = color_to_hsla(sunbird_palette().text, None);
      let mut svg = gpui::svg_any(path, gpui_rems(TITLE_ICON_SIZE), color)?;
      let mut wrap = gpui::raw_div()?;
      if !gpui::push_any(&mut wrap, &mut svg) {
         return None;
      }
      wrap
   };
   gpui::style_div(&mut drawn, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_rems(TITLE_ICON_TOP));
      s.length(s.at.inset[3], gpui_rems(TITLE_ICON_LEFT));
   });
   Some(drawn)
}

/// `title` with room before it for the dialog's icon.
pub(super) fn icon_title(title: &str) -> String {
   format!("{TITLE_ROOM}{title}")
}

/// `modal` with `icon` over the room its title leaves.
pub(super) fn with_title_icon(mut modal: RawAnyElement, icon: RawDiv) -> Option<RawAnyElement> {
   let mut holder = gpui::raw_div()?;
   if !gpui::push_any(&mut holder, &mut modal) {
      return None;
   }
   gpui::div_any(gpui::push_div(holder, icon))
}

/// The buttons under `footer`, in order, as the modal's footer buttons.
pub(super) fn footer_buttons(
   page: u64,
   footer: &PageNode,
   on_event: &Arc<dyn Fn(PageEvent) + Send + Sync>,
) -> Vec<RawButton> {
   let mut found = Vec::new();
   let mut stack = vec![footer];
   while let Some(node) = stack.pop() {
      if let PageKind::Button {
         label,
         style,
         active,
         disabled,
         ..
      } = &node.kind
      {
         found.push((node.key, label, *style, *active, *disabled));
      }
      stack.extend(node.children.iter().rev());
   }
   found
      .into_iter()
      .filter_map(|(key, label, style, active, disabled)| {
         let variant = match style {
            ButtonStyle::Danger if !disabled => BtnVariant::Critical,
            ButtonStyle::Primary if !disabled => BtnVariant::Primary,
            _ if active && !disabled => BtnVariant::Primary,
            _ => BtnVariant::Secondary,
         };
         let on_event = Arc::clone(on_event);
         let action = ModalAction::PageButton(Arc::new(move || {
            if !disabled {
               on_event(PageEvent::Pressed(key));
            }
         }));
         make_modal_button(
            &format!("sunbird-tree-{page}-{key}"),
            label,
            variant,
            BtnSize::Medium,
            action,
         )
      })
      .collect()
}

/// `div` sending `event` to the page when pressed.
fn pressable(
   div: RawDiv,
   on_event: &Arc<dyn Fn(PageEvent) + Send + Sync>,
   event: PageEvent,
) -> RawDiv {
   let on_event = Arc::clone(on_event);
   pressable_with(div, Arc::new(move || on_event(event.clone())))
}

fn pressable_with(mut div: RawDiv, press: Arc<dyn Fn() + Send + Sync>) -> RawDiv {
   let action = register_modal_action(ModalAction::PageButton(press));
   gpui::pointing(&mut div);
   listen_mouse_down(&mut div, (action + 1) as *mut u8, &MODAL_PRESS_VTBL);
   div
}

fn text_argb() -> u32 {
   color_to_argb(sunbird_palette().text)
}

fn muted_argb() -> u32 {
   color_to_argb(sunbird_palette().text_muted)
}

/// A 16px entry icon, or nothing when it can't be drawn.
fn entry_icon(icon: &IconSpec, color: [f32; 4]) -> Option<RawDiv> {
   if let IconSpec::Url(url) = icon {
      return image_div(url, 16, 16);
   }
   let path = crate::icons::path(icon)?;
   let mut icon = gpui::svg_any(path, gpui_px(16.0), color)?;
   let mut wrap = gpui::raw_div()?;
   gpui::push_any(&mut wrap, &mut icon).then_some(wrap)
}

/// A circle, ringed in the accent and dotted when `on`.
fn radio_dot(on: bool, disabled: bool) -> Option<RawDiv> {
   let pal = sunbird_palette();
   let alpha = if disabled { Some(0.4) } else { None };
   let ring = if on { pal.accent } else { pal.text_muted };
   let mut dot = gpui::h_row(0.0, false)?;
   gpui::style_div(&mut dot, |s| {
      s.lengths(&s.at.size, gpui_px(18.0));
      s.lengths(&s.at.min_size, gpui_px(18.0));
      s.lengths(&s.at.corner_radii, gpui_px(9.0));
      s.lengths(&s.at.border_widths, gpui_px(2.0));
      s.hsla(s.at.border_color, color_to_hsla(ring, alpha));
      s.set(s.at.justify_content, CENTER);
      s.float(s.at.flex_shrink, 0.0);
   });
   if on {
      let mut fill = gpui::raw_div()?;
      gpui::style_div(&mut fill, |s| {
         s.lengths(&s.at.size, gpui_px(8.0));
         s.lengths(&s.at.corner_radii, gpui_px(4.0));
         s.solid_background(color_to_hsla(pal.accent, alpha));
      });
      dot = gpui::push_div(dot, fill);
   }
   Some(dot)
}

/// A rounded box, filled in the accent with a check when `on`.
fn check_box(on: bool, disabled: bool) -> Option<RawDiv> {
   let pal = sunbird_palette();
   let alpha = if disabled { Some(0.4) } else { None };
   let mut check = gpui::h_row(0.0, false)?;
   gpui::style_div(&mut check, |s| {
      s.lengths(&s.at.size, gpui_px(18.0));
      s.lengths(&s.at.min_size, gpui_px(18.0));
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
      s.lengths(&s.at.border_widths, gpui_px(2.0));
      s.set(s.at.justify_content, CENTER);
      s.float(s.at.flex_shrink, 0.0);
      if on {
         s.hsla(s.at.border_color, color_to_hsla(pal.accent, alpha));
         s.solid_background(color_to_hsla(pal.accent, alpha));
      } else {
         s.hsla(s.at.border_color, color_to_hsla(pal.text_muted, alpha));
      }
   });
   if on && let Some(mark) = plain_text_div("\u{2713}", Some(0xFFFF_FFFF), 12.0) {
      check = gpui::push_div(check, mark);
   }
   Some(check)
}

/// A label with a muted line under it.
fn label_block(label: &str, description: Option<&str>, disabled: bool) -> Option<RawDiv> {
   let mut block = gpui::v_stack(2.0)?;
   let color = if disabled { muted_argb() } else { text_argb() };
   if let Some(line) = plain_text_div(label, Some(color), 14.0) {
      block = gpui::push_div(block, line);
   }
   if let Some(description) = description.filter(|text| !text.is_empty())
      && let Some(line) = plain_text_div(description, Some(muted_argb()), 12.5)
   {
      block = gpui::push_div(block, line);
   }
   Some(block)
}

/// A filled bar, `value` from 0 to 1.
fn progress(value: f32) -> Option<RawDiv> {
   let pal = sunbird_palette();
   let mut track = gpui::raw_div()?;
   gpui::style_div(&mut track, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], gpui_px(6.0));
      s.lengths(&s.at.corner_radii, gpui_px(3.0));
      s.solid_background(color_to_hsla(pal.bg_code, None));
   });
   let mut fill = gpui::raw_div()?;
   gpui::style_div(&mut fill, |s| {
      s.length(s.at.size[0], fraction(value.clamp(0.0, 1.0)));
      s.length(s.at.size[1], gpui_px(6.0));
      s.lengths(&s.at.corner_radii, gpui_px(3.0));
      s.solid_background(color_to_hsla(pal.accent, None));
   });
   Some(gpui::push_div(track, fill))
}

/// `text` in a pill, `color` (0xRRGGBB) or the accent behind it. Nothing
/// when `text` is empty.
fn badge(text: &str, color: Option<u32>) -> Option<RawDiv> {
   if text.is_empty() {
      return gpui::raw_div();
   }
   let back = color.map_or_else(
      || color_to_hsla(sunbird_palette().accent, None),
      |rgb| argb_to_hsla(0xFF00_0000 | rgb),
   );
   let mut pill = gpui::h_row(0.0, false)?;
   gpui::style_div(&mut pill, |s| {
      s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui_px(2.0));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(8.0));
      s.lengths(&s.at.corner_radii, gpui_px(10.0));
      s.solid_background(back);
      s.float(s.at.flex_shrink, 0.0);
   });
   let ink = if color.is_some_and(PageKind::dark_badge_text) {
      0xFF06_0607
   } else {
      0xFFFF_FFFF
   };
   let line = plain_text_div(text, Some(ink), 12.0)?;
   Some(gpui::push_div(pill, line))
}

impl Tree<'_> {
   /// A node of one of the kinds `control` adds.
   pub(super) fn control(&self, node: &PageNode) -> Option<RawDiv> {
      match &node.kind {
         PageKind::Radio { entries, selected } => self.radio(node, entries, selected.as_deref()),
         PageKind::Select {
            entries,
            selected,
            placeholder,
         } => self.select(node, entries, selected.as_deref(), placeholder),
         PageKind::Segmented { entries, selected } => {
            self.segmented(node, entries, selected.as_deref())
         },
         PageKind::Checkbox {
            label,
            description,
            checked,
            disabled,
         } => self.checkbox(node, label, description.as_deref(), *checked, *disabled),
         PageKind::Progress(value) => progress(*value),
         PageKind::Badge { text, color } => badge(text, *color),
         _ => None,
      }
   }

   /// One bordered row per entry, with its radio button, label, description
   /// and detail.
   fn radio(
      &self,
      node: &PageNode,
      entries: &[PickEntry],
      selected: Option<&str>,
   ) -> Option<RawDiv> {
      let pal = sunbird_palette();
      let mut list = gpui::v_stack(0.0)?;
      gpui::style_div(&mut list, |s| {
         s.length(s.at.size[0], W_FULL);
         s.lengths(&s.at.border_widths, gpui_px(1.0));
         s.lengths(&s.at.corner_radii, gpui_px(8.0));
         s.hsla(s.at.border_color, color_to_hsla(pal.border, Some(0.6)));
      });
      for (at, entry) in entries.iter().enumerate() {
         let on = selected == Some(entry.value.as_str());
         let mut row = gpui::h_row(12.0, true)?;
         gpui::style_div(&mut row, |s| {
            s.length(s.at.size[0], W_FULL);
            s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui_px(10.0));
            s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(12.0));
            if at > 0 {
               s.length(s.at.border_widths[0], gpui_px(1.0));
               s.hsla(s.at.border_color, color_to_hsla(pal.border, Some(0.6)));
            }
            if on {
               s.solid_background(color_to_hsla(pal.accent, Some(0.08)));
            }
         });
         let mut start = gpui::h_row(10.0, false)?;
         start = gpui::push_div(start, radio_dot(on, entry.disabled)?);
         if let Some(icon) = &entry.icon
            && let Some(icon) = entry_icon(icon, color_to_hsla(pal.text_muted, None))
         {
            start = gpui::push_div(start, icon);
         }
         start = gpui::push_div(
            start,
            label_block(&entry.label, entry.description.as_deref(), entry.disabled)?,
         );
         row = gpui::push_div(row, start);
         if let Some(detail) = &entry.detail
            && let Some(detail) = plain_text_div(detail, Some(muted_argb()), 13.5)
         {
            row = gpui::push_div(row, detail);
         }
         if !entry.disabled && !on {
            row = pressable(
               row,
               self.on_event,
               PageEvent::Typed(node.key, entry.value.clone()),
            );
         }
         list = gpui::push_div(list, row);
      }
      Some(list)
   }

   /// A field showing the pick, opening a menu of the entries under it.
   fn select(
      &self,
      node: &PageNode,
      entries: &[PickEntry],
      selected: Option<&str>,
      placeholder: &str,
   ) -> Option<RawDiv> {
      let id = (self.page, node.key);
      let open = OPEN_SELECTS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .contains(&id);
      let chosen = entries
         .iter()
         .find(|entry| selected == Some(entry.value.as_str()))
         .map_or(placeholder, |entry| entry.label.as_str());
      // A width the plugin set sizes the block, which the picker then fills.
      let fill = node
         .layout
         .is_some_and(|layout| layout.grow || layout.width != Width::Fit);
      let (picker, menu) = gpui::dropdown_parts(chosen, open, fill)?;
      let mut block = gpui::v_stack(4.0)?;
      gpui::style_div(&mut block, |s| s.length(s.at.size[0], W_FULL));
      block = gpui::push_div(
         block,
         pressable_with(picker, Arc::new(move || set_open(id, !open))),
      );
      if let Some(mut menu) = menu {
         for entry in entries {
            menu = gpui::push_div(menu, self.select_option(node, entry, selected)?);
         }
         block = gpui::push_div(block, menu);
      }
      Some(block)
   }

   /// A row of a select's menu: icon and label, then the detail and a check
   /// on the pick.
   fn select_option(
      &self,
      node: &PageNode,
      entry: &PickEntry,
      selected: Option<&str>,
   ) -> Option<RawDiv> {
      let pal = sunbird_palette();
      let on = selected == Some(entry.value.as_str());
      let color = if entry.disabled {
         muted_argb() & 0x80FF_FFFF
      } else if on {
         text_argb()
      } else {
         muted_argb()
      };
      let mut row = gpui::h_row(8.0, true)?;
      gpui::style_div(&mut row, |s| {
         s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui_px(8.0));
         s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(10.0));
         s.lengths(&s.at.corner_radii, gpui_px(6.0));
         if on {
            s.solid_background(color_to_hsla(pal.accent, Some(0.18)));
         }
      });
      let mut start = gpui::h_row(8.0, false)?;
      if let Some(icon) = &entry.icon
         && let Some(icon) = entry_icon(icon, argb_to_hsla(color))
      {
         start = gpui::push_div(start, icon);
      }
      if let Some(label) = plain_text_div(&entry.label, Some(color), 14.0) {
         start = gpui::push_div(start, label);
      }
      row = gpui::push_div(row, start);
      let mut end = gpui::h_row(8.0, false)?;
      if let Some(detail) = &entry.detail
         && let Some(detail) = plain_text_div(detail, Some(muted_argb() & 0xB0FF_FFFF), 13.0)
      {
         end = gpui::push_div(end, detail);
      }
      if on && let Some(check) = plain_text_div("\u{2713}", Some(color_to_argb(pal.accent)), 14.0) {
         end = gpui::push_div(end, check);
      }
      row = gpui::push_div(row, end);
      if entry.disabled {
         return Some(row);
      }
      let on_event = Arc::clone(self.on_event);
      let (id, key, value) = ((self.page, node.key), node.key, entry.value.clone());
      Some(pressable_with(
         row,
         Arc::new(move || {
            set_open(id, false);
            on_event(PageEvent::Typed(key, value.clone()));
         }),
      ))
   }

   /// The entries side by side in a sunken bar, the pick raised in the
   /// accent.
   fn segmented(
      &self,
      node: &PageNode,
      entries: &[PickEntry],
      selected: Option<&str>,
   ) -> Option<RawDiv> {
      let pal = sunbird_palette();
      let mut bar = gpui::h_row(4.0, false)?;
      gpui::style_div(&mut bar, |s| {
         s.lengths(&s.at.padding, gpui_px(3.0));
         s.lengths(&s.at.corner_radii, gpui_px(8.0));
         s.solid_background(color_to_hsla(pal.bg_code, None));
      });
      for entry in entries {
         let on = selected == Some(entry.value.as_str());
         let mut segment = gpui::h_row(6.0, false)?;
         gpui::style_div(&mut segment, |s| {
            s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui_px(5.0));
            s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(12.0));
            s.lengths(&s.at.corner_radii, gpui_px(6.0));
            s.set(s.at.justify_content, CENTER);
            if on {
               s.solid_background(color_to_hsla(pal.accent, None));
            }
         });
         let color = if on {
            0xFFFF_FFFF
         } else if entry.disabled {
            color_to_argb(pal.text_muted) & 0x80FF_FFFF
         } else {
            muted_argb()
         };
         if let Some(icon) = &entry.icon
            && let Some(icon) = entry_icon(icon, argb_to_hsla(color))
         {
            segment = gpui::push_div(segment, icon);
         }
         if let Some(label) = plain_text_div(&entry.label, Some(color), 13.5) {
            segment = gpui::push_div(segment, label);
         }
         if !entry.disabled && !on {
            segment = pressable(
               segment,
               self.on_event,
               PageEvent::Typed(node.key, entry.value.clone()),
            );
         }
         bar = gpui::push_div(bar, segment);
      }
      Some(bar)
   }

   fn checkbox(
      &self,
      node: &PageNode,
      label: &str,
      description: Option<&str>,
      checked: bool,
      disabled: bool,
   ) -> Option<RawDiv> {
      let mut row = gpui::h_row(10.0, false)?;
      row = gpui::push_div(row, check_box(checked, disabled)?);
      row = gpui::push_div(row, label_block(label, description, disabled)?);
      if !disabled {
         row = pressable(row, self.on_event, PageEvent::Toggled(node.key, !checked));
      }
      Some(row)
   }
}

/// Forgets the open menus of selects `live` rejects, by page id and node key.
pub(super) fn retain_selects(live: impl Fn(u64, u32) -> bool) {
   OPEN_SELECTS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|&(page, key)| live(page, key));
}

fn set_open(id: (u64, u32), open: bool) {
   let mut selects = OPEN_SELECTS.lock().unwrap_or_else(PoisonError::into_inner);
   if open {
      selects.insert(id);
   } else {
      selects.remove(&id);
   }
   drop(selects);
   force_redraw();
}

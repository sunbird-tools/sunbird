//! The Sunbird page shell: the content column, the hero card, the tab bar,
//! the toast, and the toolbar shared by the plugins and catalog tabs.

use std::{
   collections::HashSet,
   ffi::c_void,
};

use phoenix_runtime::{
   PluginInfo,
   update,
};

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawAnyElement,
   RawDiv,
   Tab,
   UiState,
   W_FULL,
   catalog,
   chrome::{
      self,
      Theme,
   },
   general,
   gpui_px,
   now_ms,
   plugins,
   safe_mode_on,
};
use crate::modal::PageField;

/// A cross for the details panel and the toast.
pub(super) const CLOSE_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 \
                                    24\"><path fill-rule=\"evenodd\" d=\"M6.4 5 L12 10.6 L17.6 5 \
                                    L19 6.4 L13.4 12 L19 17.6 L17.6 19 L12 13.4 L6.4 19 L5 17.6 \
                                    L10.6 12 L5 6.4Z\"/></svg>";

/// Draws the whole page into `sret`, centred in Discord's settings pane.
pub(super) fn render(
   b: &Builder,
   ui: &UiState,
   all: &[PluginInfo],
   sret: *mut RawAnyElement,
   window: *mut c_void,
   app: *mut c_void,
) {
   const ALIGN_CENTER: u8 = 4;
   let mut page = b.v_stack(chrome::PAGE_GAP);
   b.style_div(&mut page, |s| {
      s.length(s.at.size[0], W_FULL);
      s.set(s.at.align_items, ALIGN_CENTER);
   });
   let mut column = b.v_stack(chrome::SECTION_GAP);
   b.style_div(&mut column, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.max_size[0], gpui_px(chrome::CONTENT_WIDTH));
   });

   column = b.push_div(column, hero(b, all));
   if let Some(toast) = toast(b, ui) {
      column = b.push_div(column, toast);
   }
   if !crate::settings::has_sidebar_pages() {
      column = b.push_div(column, tabs(b, ui));
      column = b.push_div(column, b.divider());
   }

   column = match ui.tab {
      Tab::Plugins => {
         let search = crate::modal::search_field(app, window);
         plugins::render_tab(b, column, all, ui, search)
      },
      Tab::Catalog => {
         let search = crate::modal::search_field(app, window);
         let installed: HashSet<String> = all.iter().map(|plugin| plugin.name.clone()).collect();
         catalog::render_tab(b, column, &installed, ui, search)
      },
      Tab::General => general::render_tab(b, column),
      Tab::Updater => b.push_div(column, general::updater_card(b)),
   };

   page = b.push_div(page, column);
   b.write_any(page, sret);
}

/// The one card above every tab: which Sunbird this is, what state it is in,
/// and the two actions that matter everywhere.
fn hero(b: &Builder, all: &[PluginInfo]) -> RawDiv {
   let total = all.len();
   let enabled = all.iter().filter(|plugin| plugin.state.is_on()).count();
   let failed = all
      .iter()
      .filter(|plugin| plugin.state.error().is_some())
      .count();
   let counts = if total == 0 {
      format!("v{} · No plugins installed yet", update::VERSION)
   } else {
      format!("v{} · {enabled} of {total} plugins on", update::VERSION)
   };

   let mut hero = b.card(10.0, 18.0, 12.0, 0.24);
   let mut top = b.h_row(16.0, true);
   let mut names = b.v_stack(4.0);
   // The styled lines need optional symbols; a build without them still names
   // Sunbird and its version through the required text block.
   match (
      b.text_line_weighted("Sunbird", b.theme.text, 24.0, Some(600.0)),
      b.text_line(&counts, b.theme.muted, 14.0),
   ) {
      (Some(title), Some(sub)) => {
         names = b.push_div(names, title);
         names = b.push_div(names, sub);
      },
      _ => names = b.push_div(names, b.text_block("Sunbird", &counts)),
   }
   top = b.push_div(top, names);

   let mut actions = b.h_row(8.0, false);
   actions = b.push_button(
      actions,
      "sunbird-header-reload",
      "Reload All",
      BtnVariant::Primary,
      BtnSize::Small,
      Action::ReloadAll,
   );
   actions = b.push_button(
      actions,
      "sunbird-header-devtools",
      "DevTools",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::OpenDevTools,
   );
   top = b.push_div(top, actions);
   hero = b.push_div(hero, top);

   // What is wrong or waiting, then where the console is. A healthy build
   // shows only the console chip, so the row never crowds the title.
   let mut chips = b.h_row(8.0, false);
   if failed > 0
      && let Some(chip) = b.chip(&format!("{failed} plugin(s) failed"), b.theme.danger, 0.16)
   {
      chips = b.push_div(chips, chip);
   }
   if safe_mode_on()
      && let Some(chip) = b.chip("Safe mode on", b.theme.danger, 0.16)
   {
      chips = b.push_div(chips, chip);
   }
   let waiting =
      update::found().is_some_and(|found| found.loader.is_some() || !found.plugins.is_empty());
   if waiting && let Some(chip) = b.chip("Update available", b.theme.positive, 0.16) {
      chips = b.push_div(chips, chip);
   }
   let console = format!("DevTools: {}", phoenix_ui_desktop::DEVTOOLS_SHORTCUT);
   if let Some(chip) = b.chip(&console, b.theme.accent, 0.10) {
      chips = b.push_div(chips, chip);
   }
   b.push_div(hero, chips)
}

/// The tab row shown when the native sidebar cannot host Sunbird's pages.
fn tabs(b: &Builder, ui: &UiState) -> RawDiv {
   let mut bar = b.h_row(8.0, false);
   for tab in Tab::ALL {
      let variant = if ui.tab == tab {
         BtnVariant::Primary
      } else {
         BtnVariant::Secondary
      };
      bar = b.push_button(
         bar,
         tab.id(),
         tab.title(),
         variant,
         BtnSize::Small,
         Action::SetTab(tab),
      );
   }
   bar
}

/// What the last action reported, until it expires or is dismissed.
fn toast(b: &Builder, ui: &UiState) -> Option<RawDiv> {
   let (message, until) = ui.toast.as_ref()?;
   if super::toast_expired(*until, now_ms()) {
      return None;
   }
   let mut bar = b.card(6.0, 12.0, 8.0, 0.30);
   b.style_div(&mut bar, |s| {
      s.solid_background(Theme::alpha(b.theme.accent, 0.12));
   });
   let mut row = b.h_row(8.0, true);
   // The styled line needs optional symbols; a build without them still shows
   // the message through the required text block.
   match b.text_line(message, b.theme.text, 13.0) {
      Some(line) => row = b.push_div(row, line),
      None => row = b.push_div(row, b.text_block(message, "")),
   }
   match b.icon_button(CLOSE_SVG, "\u{00d7}", Action::DismissToast) {
      Some(close) => row = b.push_div(row, close),
      None => {
         // A native button still dismisses when icons cannot render.
         row = b.push_button(
            row,
            "sunbird-toast-dismiss",
            "Dismiss",
            BtnVariant::Secondary,
            BtnSize::Small,
            Action::DismissToast,
         );
      },
   }
   Some(b.push_div(bar, row))
}

/// A dropdown above the grid: its label, whether its menu shows, and each
/// option with whether it is the chosen one.
pub(super) struct Dropdown {
   pub(super) label:   &'static str,
   pub(super) open:    bool,
   pub(super) toggle:  Action,
   pub(super) options: Vec<(&'static str, bool, Action)>,
}

/// The unified toolbar: search and the filter picker with `primary` beside
/// them, then `secondary` under a divider. Returns what the box holds.
pub(super) fn toolbar(
   b: &Builder,
   root: RawDiv,
   search: Option<PageField>,
   dropdown: &Dropdown,
   actions: (RawDiv, Option<RawDiv>),
) -> (RawDiv, String) {
   let mut bar = b.card(10.0, 12.0, 10.0, 0.22);
   let mut query = String::new();
   if let Some(mut field) = search {
      let mut wrap = b.raw_div();
      b.style_div(&mut wrap, |s| s.length(s.at.size[0], W_FULL));
      if b.push_any(&mut wrap, &mut field.element) {
         bar = b.push_div(bar, wrap);
         query = field.text;
      }
   }

   let labels: Vec<(&str, bool)> = dropdown
      .options
      .iter()
      .map(|&(label, chosen, _)| (label, chosen))
      .collect();
   let (mut picker, menu) = b.dropdown(dropdown.label, dropdown.open, &labels, false, |div, at| {
      let action = at.map_or_else(
         || dropdown.toggle.clone(),
         |at| dropdown.options[at].2.clone(),
      );
      b.clickable(div, action)
   });
   b.style_div(&mut picker, |s| s.length(s.at.size[0], gpui_px(190.0)));
   let mut row = b.h_row(10.0, true);
   row = b.push_div(row, picker);
   row = b.push_div(row, actions.0);
   bar = b.push_div(bar, row);

   if let Some(mut menu) = menu {
      b.style_div(&mut menu, |s| s.length(s.at.size[0], gpui_px(190.0)));
      bar = b.push_div(bar, menu);
   }
   if let Some(secondary) = actions.1 {
      bar = b.push_div(b.push_div(bar, b.divider()), secondary);
   }
   (b.push_div(root, bar), query)
}

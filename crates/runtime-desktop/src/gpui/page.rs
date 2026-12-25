//! The Sunbird page shell: the content column, its sections and notices, the
//! tab bar, and the toolbar shared by the plugins and catalog tabs.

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
   RELEASE,
   RawAnyElement,
   RawDiv,
   SELECT_FN_VTBL,
   Tab,
   UiState,
   W_FULL,
   catalog,
   chrome,
   general,
   gpui_px,
   native_select,
   plugins,
   register_action,
   themes,
};
use crate::modal::PageField;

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
   let mut page = b.v_stack(0.0);
   b.style_div(&mut page, |s| {
      s.length(s.at.size[0], W_FULL);
      s.set(s.at.align_items, ALIGN_CENTER);
   });
   let mut column = b.v_stack(16.0);
   b.style_div(&mut column, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.max_size[0], gpui_px(chrome::CONTENT_WIDTH));
   });

   if !crate::settings::has_sidebar_pages() {
      column = b.push_div(column, tabs(b, ui));
      column = b.push_div(column, b.divider());
   }
   column = notices(b, column, ui.tab);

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
      Tab::Themes => themes::render_tab(b, column),
      Tab::General => b.push_div(column, general::general_tab(b, overview(b, all))),
      Tab::Updater => b.push_div(column, general::updater_tab(b)),
   };

   page = b.push_div(page, column);
   b.write_any(page, sret);
}

pub(super) fn section(b: &Builder, title: &str, rows: Vec<RawDiv>) -> RawDiv {
   let mut section = b.v_stack(chrome::TITLE_GAP);
   if let Some(heading) = section_title(b, title) {
      section = b.push_div(section, heading);
   }
   // Discord's rows bring their own padding.
   let mut body = b.v_stack(0.0);
   for row in rows {
      body = b.push_div(body, row);
   }
   b.push_div(section, body)
}

fn section_title(b: &Builder, title: &str) -> Option<RawDiv> {
   b.text_line_weighted(
      title,
      b.theme.text,
      chrome::TITLE_PX,
      Some(chrome::TITLE_WEIGHT),
   )
}

pub(super) fn sections(b: &Builder, all: Vec<RawDiv>) -> RawDiv {
   let mut stack = b.v_stack(chrome::SECTION_GAP);
   for (at, section) in all.into_iter().enumerate() {
      if at > 0 {
         stack = b.push_div(stack, b.divider());
      }
      stack = b.push_div(stack, section);
   }
   stack
}

fn overview(b: &Builder, all: &[PluginInfo]) -> RawDiv {
   let total = all.len();
   let enabled = all.iter().filter(|plugin| plugin.state.is_on()).count();
   let counts = if total == 0 {
      format!("v{RELEASE} · No plugins installed yet")
   } else {
      format!("v{RELEASE} · {enabled} of {total} plugins on")
   };

   let reload = b.push_button(
      b.h_row(0.0, false),
      "sunbird-header-reload",
      "Reload All",
      BtnVariant::Secondary,
      BtnSize::Medium,
      Action::ReloadAll,
   );
   header(b, "Sunbird", &counts, Some(reload))
}

pub(super) fn header(b: &Builder, title: &str, about: &str, actions: Option<RawDiv>) -> RawDiv {
   let mut names = b.v_stack(4.0);
   // The styled lines need optional symbols; a build without them still names
   // the tab through the required text block.
   match (
      section_title(b, title),
      b.text_line(about, b.theme.muted, 14.0),
   ) {
      (Some(heading), Some(line)) => {
         names = b.push_div(names, heading);
         names = b.push_div(names, line);
      },
      _ => names = b.push_div(names, b.text_block(title, about)),
   }
   b.style_div(&mut names, |s| {
      s.length(s.at.min_size[0], gpui_px(0.0));
      s.float(s.at.flex_shrink, 1.0);
   });
   let row = b.push_div(b.h_row(16.0, true), names);
   let Some(mut actions) = actions else {
      return row;
   };
   b.style_div(&mut actions, |s| s.float(s.at.flex_shrink, 0.0));
   b.push_div(row, actions)
}

/// What is wrong or waiting: a healthy, current build shows none.
fn notices(b: &Builder, mut column: RawDiv, tab: Tab) -> RawDiv {
   let failed = crate::health::snapshot().feature_failures();
   if !failed.is_empty() {
      let names = failed.iter().map(|patch| patch.name).collect::<Vec<_>>();
      let text = if tab == Tab::General {
         format!(
            "Some features did not hook on this Discord build and are off: {}. The rest of \
             Sunbird works.",
            names.join(", ")
         )
      } else {
         let plural = if names.len() == 1 { "patch" } else { "patches" };
         format!("{} {plural} off on this Discord build", names.len())
      };
      column = b.push_div(column, b.notice(&text, b.theme.danger));
   }
   if crate::safe_mode::reason().is_some() {
      let notice = b.notice("Safe mode: plugins off", b.theme.danger);
      column = b.push_div(column, notice);
   }
   // The Updater's own row says so.
   if tab != Tab::Updater
      && let Some(found) = update::found()
   {
      let text = if crate::update_is_staged(&found) {
         "Restart to apply the update"
      } else {
         "Update available"
      };
      column = b.push_div(column, b.notice(text, b.theme.positive));
   }
   column
}

/// The tab row shown when the native sidebar cannot host Sunbird's pages.
fn tabs(b: &Builder, ui: &UiState) -> RawDiv {
   let mut bar = b.h_row(8.0, false);
   for tab in Tab::ALL.into_iter().filter(|tab| tab.shown()) {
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

/// A dropdown above the grid: its label, whether its menu shows, and each
/// option with whether it is the chosen one.
pub(super) struct Dropdown {
   pub(super) label:   &'static str,
   pub(super) open:    bool,
   pub(super) toggle:  Action,
   pub(super) options: Vec<(&'static str, bool, Action)>,
}

/// The toolbar: search, then the filter picker with `actions` beside it.
/// Returns what the search box holds.
pub(super) fn toolbar(
   b: &Builder,
   root: RawDiv,
   search: Option<PageField>,
   dropdown: &Dropdown,
   actions: RawDiv,
) -> (RawDiv, String) {
   let mut bar = b.v_stack(10.0);
   let mut query = String::new();
   if let Some(mut field) = search {
      let mut wrap = b.raw_div();
      b.style_div(&mut wrap, |s| s.length(s.at.size[0], W_FULL));
      if b.push_any(&mut wrap, &mut field.element) {
         bar = b.push_div(bar, wrap);
         query = field.text;
      }
   }

   let mut row = b.h_row(10.0, true);
   // Discord's own select, where this build has one.
   let mut native = false;
   let names: Vec<&str> = dropdown.options.iter().map(|&(label, ..)| label).collect();
   let chosen = dropdown.options.iter().position(|&(_, chosen, _)| chosen);
   let choose = register_action(Action::Choose(
      dropdown
         .options
         .iter()
         .map(|(.., action)| action.clone())
         .collect(),
   ));
   let id = match dropdown.toggle {
      Action::ToggleCatalogFilterMenu => "sunbird-catalog-filter",
      _ => "sunbird-plugin-filter",
   };
   if b.sym.div_push_any.is_some()
      && let Some(mut select) = native_select(id, &names, chosen, &raw const SELECT_FN_VTBL, choose)
   {
      let mut wrap = b.raw_div();
      b.style_div(&mut wrap, |s| s.length(s.at.size[0], gpui_px(190.0)));
      if b.push_any(&mut wrap, &mut select) {
         row = b.push_div(row, wrap);
         native = true;
      }
   }
   let menu = if native {
      None
   } else {
      let labels: Vec<(&str, bool)> = dropdown
         .options
         .iter()
         .map(|&(label, chosen, _)| (label, chosen))
         .collect();
      let (mut picker, picker_menu) =
         b.dropdown(dropdown.label, dropdown.open, &labels, false, |div, at| {
            let action = at.map_or_else(
               || dropdown.toggle.clone(),
               |at| dropdown.options[at].2.clone(),
            );
            b.clickable(div, action)
         });
      b.style_div(&mut picker, |s| s.length(s.at.size[0], gpui_px(190.0)));
      row = b.push_div(row, picker);
      picker_menu
   };
   row = b.push_div(row, actions);
   bar = b.push_div(bar, row);

   if let Some(mut menu) = menu {
      b.style_div(&mut menu, |s| s.length(s.at.size[0], gpui_px(190.0)));
      bar = b.push_div(bar, menu);
   }
   (b.push_div(root, bar), query)
}

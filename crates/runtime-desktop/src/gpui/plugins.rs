//! The Plugins tab: one toolbar for search, install and bulk actions, an
//! equal-height card grid, and a details panel beside it.

use phoenix_runtime::PluginInfo;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   DesktopCompat,
   PluginFilter,
   RawDiv,
   UiState,
   chain,
   chrome::{
      self,
      Theme,
   },
   fraction,
   gpui_px,
   matches_query,
   safe_mode_on,
};
/// Settings' gear, for a card whose plugin has settings.
const GEAR_SVG: &str =
   "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path fill-rule=\"evenodd\" \
    d=\"M19.90 9.81 L22.64 10.17 L22.64 13.83 L19.90 14.19 L19.13 16.04 L20.82 18.23 L18.23 20.82 \
    L16.04 19.13 L14.19 19.90 L13.83 22.64 L10.17 22.64 L9.81 19.90 L7.96 19.13 L5.77 20.82 L3.18 \
    18.23 L4.87 16.04 L4.10 14.19 L1.36 13.83 L1.36 10.17 L4.10 9.81 L4.87 7.96 L3.18 5.77 L5.77 \
    3.18 L7.96 4.87 L9.81 4.10 L10.17 1.36 L13.83 1.36 L14.19 4.10 L16.04 4.87 L18.23 3.18 L20.82 \
    5.77 L19.13 7.96Z M12 8.6 A3.4 3.4 0 1 0 12 15.4 A3.4 3.4 0 1 0 12 8.6Z\"/></svg>";

/// An `i` in a ring, for a card whose plugin has only details.
const INFO_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                        fill-rule=\"evenodd\" d=\"M12 2 A10 10 0 1 0 12 22 A10 10 0 1 0 12 2Z M12 \
                        3.8 A8.2 8.2 0 1 1 12 20.2 A8.2 8.2 0 1 1 12 3.8Z M10.9 10.5 H13.1 V17 \
                        H10.9Z M12 6.4 A1.35 1.35 0 1 0 12 9.1 A1.35 1.35 0 1 0 12 6.4Z\"/></svg>";

/// The filters, the install buttons and the bulk controls, then the plugin
/// grid with the details panel beside it while one is selected.
pub(super) fn render_tab(
   b: &Builder,
   root: RawDiv,
   plugins: &[PluginInfo],
   ui: &UiState,
   search: Option<crate::modal::PageField>,
) -> RawDiv {
   const FILTERS: [PluginFilter; 3] = [
      PluginFilter::All,
      PluginFilter::Enabled,
      PluginFilter::Disabled,
   ];
   let dropdown = super::page::Dropdown {
      label:   ui.filter.label(),
      open:    ui.filter_open,
      toggle:  Action::ToggleFilterMenu,
      options: FILTERS
         .into_iter()
         .map(|filter| {
            (
               filter.label(),
               filter == ui.filter,
               Action::SetFilter(filter),
            )
         })
         .collect(),
   };
   let (primary, secondary) = toolbar_actions(b);
   let (root, query) = super::page::toolbar(b, root, search, &dropdown, (primary, Some(secondary)));

   let shown: Vec<&PluginInfo> = plugins
      .iter()
      .filter(|plugin| {
         ui.filter.keeps(plugin)
            && matches_query(&plugin.name, plugin.header.description.as_deref(), &query)
      })
      .collect();
   let cards = shown
      .iter()
      .map(|plugin| {
         card(
            b,
            plugin,
            ui.details.as_deref() == Some(plugin.name.as_str()),
         )
      })
      .collect();
   let empty = if plugins.is_empty() {
      "Open Plugin Catalog to install plugins."
   } else {
      "No plugins match the current filters."
   };
   let grid = grid(b, "Plugins", cards, empty);
   let body = match ui
      .details
      .as_deref()
      .and_then(|name| plugins.iter().find(|plugin| plugin.name == name))
   {
      Some(plugin) => with_details(b, grid, plugin),
      None => grid,
   };
   b.push_div(root, body)
}

/// The install buttons for the toolbar's first row, and the bulk controls
/// for its second.
fn toolbar_actions(b: &Builder) -> (RawDiv, RawDiv) {
   let mut install = b.h_row(6.0, false);
   install = b.push_button(
      install,
      "sunbird-toolbar-install-url",
      "+ URL",
      BtnVariant::Primary,
      BtnSize::Small,
      Action::OpenInstallUrl,
   );
   install = b.push_button(
      install,
      "sunbird-toolbar-install-file",
      "+ File",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::InstallFromFile,
   );

   let (safe_label, safe_variant) = if safe_mode_on() {
      ("Leave Safe Mode", BtnVariant::Primary)
   } else {
      ("Safe Mode", BtnVariant::Secondary)
   };
   let mut bulk = b.h_row(6.0, false);
   bulk = b.push_button(
      bulk,
      "sunbird-bulk-enable",
      "Enable All",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::SetAllPlugins(true),
   );
   bulk = b.push_button(
      bulk,
      "sunbird-bulk-disable",
      "Disable All",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::SetAllPlugins(false),
   );
   bulk = b.push_button(
      bulk,
      "sunbird-safe-mode",
      safe_label,
      safe_variant,
      BtnSize::Small,
      Action::ToggleSafeMode,
   );
   (install, bulk)
}

/// A plugin's card: a clickable name and its description on the left, the
/// details and settings icons over its switch on the right.
fn card(b: &Builder, plugin: &PluginInfo, selected: bool) -> RawDiv {
   let mut desc = plugin.header.description.clone().unwrap_or_default();
   // The panel shows the whole error; a stack trace would stretch the card.
   if let Some(err) = plugin.state.error().and_then(|err| err.lines().next()) {
      if !desc.is_empty() {
         desc.push_str(" · ");
      }
      desc.push_str("Error: ");
      desc.push_str(err);
   }

   let mut text = b.v_stack(6.0);
   // The styled lines need optional symbols; a build without them still names
   // the plugin and shows its description through the required text block.
   if let (Some(title), Some(line)) = (
      b.text_line_weighted(&plugin.name, b.theme.text, 15.0, Some(600.0)),
      b.text_line(&desc, b.theme.muted, 13.0),
   ) {
      text = b.push_div(
         text,
         b.clickable(title, Action::SelectPlugin(Some(plugin.name.clone()))),
      );
      text = b.push_div(text, line);
   } else {
      let block = b.text_block(&plugin.name, &desc);
      text = b.push_div(
         text,
         b.clickable(block, Action::SelectPlugin(Some(plugin.name.clone()))),
      );
   }
   let mut tags = Vec::new();
   if let Some(badge) = b.compat_badge(DesktopCompat::of(&plugin.name)) {
      tags.push(badge);
   }
   tags.push(state_chip(b, plugin));
   let mut tag_row = b.h_row(6.0, false);
   for tag in tags {
      tag_row = b.push_div(tag_row, tag);
   }
   text = b.push_div(text, tag_row);

   let mut controls = b.h_row(8.0, false);
   if !plugin.settings.is_empty()
      && let Some(icon) = b.icon_button(
         GEAR_SVG,
         "\u{2699}",
         Action::OpenPlugin(plugin.name.clone()),
      )
   {
      controls = b.push_div(controls, icon);
   }
   if let Some(icon) = b.icon_button(
      INFO_SVG,
      "i",
      Action::SelectPlugin(Some(plugin.name.clone())),
   ) {
      controls = b.push_div(controls, icon);
   }
   controls = b.push_div(
      controls,
      b.switch_row(
         &format!("sunbird-plugin-{}", plugin.name),
         "",
         None,
         plugin.state.is_on(),
         Action::TogglePlugin(plugin.name.clone()),
      ),
   );
   frame(b, text, controls, selected)
}

/// On, off, or what failed, as a chip under the description.
fn state_chip(b: &Builder, plugin: &PluginInfo) -> RawDiv {
   let (label, tint, alpha) = if plugin.state.error().is_some() {
      ("Error", b.theme.danger, 0.16)
   } else if plugin.state.is_on() {
      ("On", b.theme.positive, 0.14)
   } else {
      ("Off", b.theme.muted, 0.10)
   };
   b.chip(label, tint, alpha).unwrap_or_else(|| {
      b.text_line(label, tint, 12.0)
         .unwrap_or_else(|| b.raw_div())
   })
}

fn with_details(b: &Builder, grid: RawDiv, plugin: &PluginInfo) -> RawDiv {
   const ALIGN_START: u8 = 2;
   let mut row = b.h_row(16.0, false);
   b.style_div(&mut row, |s| s.set(s.at.align_items, ALIGN_START));
   let mut main = grid;
   b.style_div(&mut main, |s| {
      s.float(s.at.flex_shrink, 1.0);
      s.length(s.at.min_size[0], gpui_px(0.0));
   });
   row = b.push_div(row, main);
   b.push_div(row, details(b, plugin))
}

/// The selected plugin's details and actions, in a panel beside the grid.
fn details(b: &Builder, plugin: &PluginInfo) -> RawDiv {
   let mut panel = b.card(10.0, 14.0, 10.0, 0.30);
   b.style_div(&mut panel, |s| {
      s.length(s.at.size[0], gpui_px(chrome::PANEL_WIDTH));
      s.float(s.at.flex_shrink, 0.0);
   });

   let mut head = b.h_row(8.0, true);
   if let Some(title) = b.text_line_weighted(&plugin.name, b.theme.text, 18.0, Some(600.0)) {
      head = b.push_div(head, title);
   }
   if let Some(close) = b.icon_button(
      super::page::CLOSE_SVG,
      "\u{00d7}",
      Action::SelectPlugin(None),
   ) {
      head = b.push_div(head, close);
   }
   panel = b.push_div(panel, head);

   if let Some(desc) = &plugin.header.description
      && let Some(line) = b.text_line(desc, b.theme.muted, 13.0)
   {
      panel = b.push_div(panel, line);
   }
   if let Some(line) = b.text_line(&metadata(plugin), b.theme.muted, 12.0) {
      panel = b.push_div(panel, line);
   }
   if let Some(err) = plugin.state.error() {
      let shown = err.lines().take(3).collect::<Vec<_>>().join("\n");
      if let Some(line) = b.text_line(&shown, b.theme.danger, 12.0) {
         panel = b.push_div(panel, line);
      }
   }
   panel = b.push_div(panel, b.divider());

   let mut actions = b.v_stack(8.0);
   // The modal carries the full error even when the plugin has no settings.
   let (label, id) = if plugin.settings.is_empty() {
      ("Details", "sunbird-details-open")
   } else {
      ("Plugin Settings", "sunbird-details-settings")
   };
   actions = b.push_button(
      actions,
      id,
      label,
      BtnVariant::Primary,
      BtnSize::Small,
      Action::OpenPlugin(plugin.name.clone()),
   );
   if plugin.state.is_on() && plugin.installed {
      actions = b.push_button(
         actions,
         "sunbird-details-reload",
         "Reload",
         BtnVariant::Secondary,
         BtnSize::Small,
         Action::ReloadPlugin(plugin.name.clone()),
      );
   }
   actions = b.push_button(
      actions,
      "sunbird-details-code",
      "Edit Code",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::EditPluginCode(plugin.name.clone()),
   );
   if plugin.installed && !plugin.state.is_on() {
      actions = b.push_button(
         actions,
         "sunbird-details-remove",
         "Remove",
         BtnVariant::Critical,
         BtnSize::Small,
         Action::UninstallPlugin(plugin.name.clone()),
      );
   }
   b.push_div(panel, actions)
}

/// The one muted line under a plugin's description in the details panel.
fn metadata(plugin: &PluginInfo) -> String {
   let mut parts = Vec::new();
   match (&plugin.header.version, &plugin.header.author) {
      (Some(version), Some(author)) => parts.push(format!("v{version} by {author}")),
      (Some(version), None) => parts.push(format!("v{version}")),
      (None, Some(author)) => parts.push(format!("By {author}")),
      (None, None) => {},
   }
   parts.push(if plugin.installed {
      "Installed".to_owned()
   } else {
      "Bundled".to_owned()
   });
   let settings = plugin.settings.len();
   if settings == 1 {
      parts.push("1 setting".to_owned());
   } else {
      parts.push(format!("{settings} settings"));
   }
   if let Some(tag) = DesktopCompat::of(&plugin.name).tag() {
      parts.push(tag.to_owned());
   }
   if !plugin.permissions.is_empty() {
      let labels = plugin
         .permissions
         .iter()
         .map(|permission| permission.label())
         .collect::<Vec<_>>();
      parts.push(format!("Reaches {}", labels.join(", ")));
   }
   parts.join(" · ")
}

/// `title` and its count over `cards`, two to a row and as tall as the
/// tallest in their row, or `empty` when there are none.
pub(super) fn grid(b: &Builder, title: &str, cards: Vec<RawDiv>, empty: &str) -> RawDiv {
   let mut body = b.v_stack(10.0);
   if let Some(label) = b.text_line_weighted(
      &format!("{title} ({})", cards.len()),
      b.theme.text,
      16.0,
      Some(600.0),
   ) {
      body = b.push_div(body, label);
   }
   if cards.is_empty() {
      let mut message = b.card(8.0, 16.0, 8.0, 0.18);
      message = b.push_div(message, b.text_block("Nothing here", empty));
      return b.push_div(body, message);
   }
   let mut rows = b.v_stack(chrome::GRID_GAP);
   for (first, second) in pair(cards) {
      const ALIGN_STRETCH: u8 = 6;
      let mut row = b.h_row(chrome::GRID_GAP, false);
      b.style_div(&mut row, |s| s.set(s.at.align_items, ALIGN_STRETCH));
      row = b.push_div(row, first);
      if let Some(second) = second {
         row = b.push_div(row, second);
      } else {
         // An empty half keeps a lone last card as wide as the others.
         let mut spacer = b.raw_div();
         b.style_div(&mut spacer, |s| {
            s.length(s.at.size[0], fraction(0.5));
            s.float(s.at.flex_shrink, 0.0);
         });
         row = b.push_div(row, spacer);
      }
      rows = b.push_div(rows, row);
   }
   b.push_div(body, rows)
}

/// `items` in twos, with `None` for a last one without a partner.
fn pair<T>(items: Vec<T>) -> Vec<(T, Option<T>)> {
   let mut paired = Vec::with_capacity(items.len().div_ceil(2));
   let mut items = items.into_iter();
   while let Some(first) = items.next() {
      paired.push((first, items.next()));
   }
   paired
}

/// A half-width card: `body` on the left, `controls` on the right, tinted
/// with the accent while `selected`.
pub(super) fn frame(b: &Builder, body: RawDiv, controls: RawDiv, selected: bool) -> RawDiv {
   const ALIGN_START: u8 = 2;
   const JUSTIFY_SPACE_BETWEEN: u8 = 6;
   let border = if selected {
      Theme::alpha(b.theme.accent, 0.55)
   } else {
      Theme::alpha(b.theme.border, 0.24)
   };
   let mut card = chain(b.sym.div_flex, b.raw_div());
   b.style_div(&mut card, |s| {
      s.lengths(&s.at.gap, gpui_px(12.0));
      s.set(s.at.align_items, ALIGN_START);
      s.set(s.at.justify_content, JUSTIFY_SPACE_BETWEEN);
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.lengths(&s.at.corner_radii, gpui_px(10.0));
      s.lengths(&s.at.padding, gpui_px(14.0));
      s.hsla(s.at.border_color, border);
      // A faint tint of the text color lifts the card off whatever the theme
      // paints behind it, where a solid surface gray clashed with dark themes.
      s.solid_background(Theme::alpha(b.theme.text, 0.03));
      s.length(s.at.size[0], fraction(0.5));
      // Flex items keep their content's width unless allowed below it, which
      // pushed the pair past the page and the text past the controls.
      s.length(s.at.min_size[0], gpui_px(0.0));
   });
   let mut body = body;
   b.style_div(&mut body, |s| {
      s.length(s.at.min_size[0], gpui_px(0.0));
      s.float(s.at.flex_shrink, 1.0);
   });
   card = b.push_div(card, body);
   let mut controls = controls;
   b.style_div(&mut controls, |s| s.float(s.at.flex_shrink, 0.0));
   b.push_div(card, controls)
}

#[cfg(test)]
mod tests {
   use super::pair;

   #[test]
   fn cards_pair_two_to_a_row() {
      let paired = pair(vec![1, 2, 3, 4, 5]);
      assert_eq!(paired.len(), 3);
      assert_eq!(paired[0], (1, Some(2)));
      assert_eq!(paired[1], (3, Some(4)));
      assert_eq!(paired[2], (5, None));
   }
}

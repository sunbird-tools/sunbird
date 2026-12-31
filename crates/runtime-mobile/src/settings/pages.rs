//! General, Plugins, Plugin Catalog and Updater pages.

use phoenix_runtime::{
   PluginInfo,
   i18n,
   language,
   plugin_list::PluginFilter,
   repos::{
      self,
      Fetch,
   },
   update::{
      Catalog,
      Listed,
   },
};
use phoenix_ui_mobile::{
   Prop,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   Field,
   ICON_CHECK,
   ICON_EXPORT,
   ICON_FILE,
   ICON_PLUGIN,
   ICON_RELOAD,
   ICON_SEARCH,
   ICON_SETTINGS,
   ICON_UNINSTALL,
   Import,
   Press,
   Search,
   Show,
   cards::{
      SURFACE,
      badge,
      bar,
      button,
      card,
      column,
      divider,
      grow,
      heading,
      label,
      line,
      pill,
      row,
      small_button,
   },
   rows::{
      InputKind,
      button_row,
      picked_row,
      section,
      select_row,
      switch_row,
      switch_widget,
      text_field,
      value_row,
   },
   theme::{
      Color,
      Role,
      template_color,
   },
   tree::{
      Filter,
      Tree,
      text,
   },
};

/// The Sunbird page: general and developer switches and what this build runs.
pub fn main_sections(plugins: &[PluginInfo]) -> Vec<Tree> {
   let enabled = plugins.iter().filter(|plugin| plugin.state.is_on()).count();
   let mut sections = vec![
      section(i18n::t("General"), vec![switch_row(
         None,
         i18n::t("Expand message box"),
         Some(i18n::t("Move the message box above plugin buttons when text no longer fits beside them")),
         phoenix_runtime::expand_composer_enabled(),
         Press::ToggleExpandComposer,
         None,
      )]),
      language_section(),
      debug_section(),
   ];
   #[cfg(target_os = "android")]
   sections.extend(app_icon_sections());
   sections.push(section(i18n::t("About"), vec![
      value_row(i18n::t("Version"), phoenix_runtime::update::VERSION),
      value_row(i18n::t("Runtime"), "rquickjs"),
      value_row(i18n::t("Gateway hooks"), i18n::t("registry pointer swap")),
      // iOS hooks nothing inline: it swaps the bridge's vtable slots.
      value_row(
         i18n::t("Hook library"),
         if cfg!(target_os = "ios") {
            i18n::t("vtable slot swap")
         } else {
            "ShadowHook"
         },
      ),
      value_row(
         i18n::t("Enabled"),
         &i18n::args("{} of {}", &[&enabled.to_string(), &plugins.len().to_string()]),
      ),
   ]));
   sections
}

/// Which launcher icon is on and the rows that change it, with how the change
/// under way stands below them.
#[cfg(target_os = "android")]
fn app_icon_sections() -> Vec<Tree> {
   use patcher::LauncherIcon;

   use crate::app_icon::{
      self,
      Installed,
      State,
   };
   let shown = match app_icon::installed() {
      Installed::Ready(shown) => shown,
      Installed::Unavailable(reason) => {
         return vec![
            section(i18n::t("App icon"), Vec::new()),
            line(i18n::t(reason), Color::Muted.argb()),
         ];
      },
   };
   let state = app_icon::state();
   let press = |press| (state != State::Preparing).then_some(press);
   let mut rows = vec![
      value_row(
         i18n::t("Icon"),
         if shown == LauncherIcon::Discord {
            i18n::t("Discord's")
         } else {
            i18n::t("Custom image")
         },
      ),
      button_row(i18n::t("Choose image"), ICON_FILE, press(Press::PickAppIcon), false),
   ];
   if shown == LauncherIcon::Custom {
      rows.push(button_row(
         i18n::t("Use Discord's icon"),
         ICON_RELOAD,
         press(Press::RestoreAppIcon),
         false,
      ));
   }
   let note = match &state {
      State::Preparing => {
         Some((
            i18n::t("Changing the icon, Android's installer opens when it is ready."),
            Color::Muted.argb(),
         ))
      },
      State::Handed => {
         Some((
            i18n::t("Android's installer has it. Tap Update there, then open Discord again."),
            Color::Muted.argb(),
         ))
      },
      State::Failed(error) => Some((error.as_str(), Color::Error.argb())),
      State::Idle if shown == LauncherIcon::CustomUnkept => {
         Some((
            i18n::t("To go back to Discord's icon, patch Discord again without one."),
            Color::Muted.argb(),
         ))
      },
      State::Idle => None,
   };
   let mut sections = vec![section(i18n::t("App icon"), rows)];
   sections.extend(note.map(|(text, color)| line(text, color)));
   sections
}

pub fn plugins_sections(plugins: &[PluginInfo], show: Show) -> Vec<Tree> {
   let mut sections = vec![
      search_section(Search::Plugins),
      filter_section(Search::Plugins, show),
   ];
   sections.extend(
      plugins
         .iter()
         .enumerate()
         .map(|(index, plugin)| plugin_card(index, plugin)),
   );
   let kept = plugins.is_empty() || plugins.iter().any(|plugin| show.keeps(Some(plugin)));
   sections.push(no_plugins(show, kept));
   sections
}

impl Show {
   /// What the filter sheet of `page` offers.
   pub const fn choices(page: Search) -> &'static [Self] {
      match page {
         Search::Plugins => {
            &[
               Self::Plugins(PluginFilter::All),
               Self::Plugins(PluginFilter::Enabled),
               Self::Plugins(PluginFilter::Disabled),
            ]
         },
         Search::Catalog => {
            &[
               Self::Plugins(PluginFilter::All),
               Self::NotInstalled,
               Self::Plugins(PluginFilter::Enabled),
               Self::Plugins(PluginFilter::Disabled),
            ]
         },
         Search::Themes => &[],
      }
   }

   pub fn label(self) -> &'static str {
      match self {
         Self::Plugins(filter) => i18n::t(filter.label()),
         Self::NotInstalled => i18n::t("Not Installed"),
      }
   }

   /// Whether a plugin shows, by its installed copy.
   pub fn keeps(self, present: Option<&PluginInfo>) -> bool {
      match self {
         Self::Plugins(filter) => {
            present.map_or(filter == PluginFilter::All, |plugin| filter.keeps(plugin))
         },
         Self::NotInstalled => present.is_none(),
      }
   }
}

const ICON_LINK: &str = "res://ic_mana_link_plus";

impl Import {
   pub fn title(self) -> &'static str {
      match self {
         Self::Plugin => i18n::t("Install from a link"),
         Self::Theme => i18n::t("Import a theme"),
         Self::Icons => i18n::t("Import an icon pack"),
         Self::Repositories => i18n::t("Repositories"),
      }
   }

   pub fn sections(self, status: Option<&(String, i64)>) -> Vec<Tree> {
      let (field, hint, action) = match self {
         Self::Plugin => (Field::Install, "https://example.com/plugin.js", i18n::t("Install")),
         Self::Theme => (Field::ThemeUrl, "https://.../name.theme.css", i18n::t("Import")),
         Self::Icons => (Field::IconUrl, "https://.../manifest.json", i18n::t("Import")),
         Self::Repositories => {
            (
               Field::Repository,
               i18n::t("owner/repo or an https:// index URL"),
               i18n::t("Add repository"),
            )
         },
      };
      let mut form = vec![text_field(
         field,
         Some(ICON_LINK),
         hint,
         "",
         InputKind::Text,
      )];
      if self == Self::Repositories {
         form.push(line(
            i18n::t("Sunbird does not review plugins from repositories. Add only those of people you \
             trust."),
            Color::Muted.argb(),
         ));
      }
      form.push(button(action, Press::Submit(field)));
      let mut sections = vec![column(12.0, form)];
      if matches!(self, Self::Theme | Self::Icons) {
         let (label, press) = if self == Self::Theme {
            (i18n::t("Import a file or ZIP"), Press::PickTheme)
         } else {
            (i18n::t("Import a file"), Press::PickIcon)
         };
         sections.push(section("", vec![button_row(
            label,
            ICON_FILE,
            Some(press),
            false,
         )]));
      }
      if let Some((message, color)) = status {
         sections.push(line(message, *color));
      }
      if self == Self::Repositories {
         for (at, repo) in repos::list().iter().enumerate() {
            let mut rows = Vec::new();
            match &repo.state {
               Fetch::Failed(err) => {
                  rows.push(load_failed(err));
                  rows.push(button_row(
                     i18n::t("Try again"),
                     ICON_RELOAD,
                     Some(Press::RefetchRepos),
                     false,
                  ));
               },
               Fetch::Unfetched | Fetch::Loading => {
                  rows.push(line(i18n::t("Loading the plugin list..."), Color::Muted.argb()));
               },
               Fetch::Loaded(_) => {},
            }
            rows.push(button_row(
               i18n::t("Remove repository"),
               ICON_UNINSTALL,
               Some(Press::RemoveRepo(at)),
               false,
            ));
            sections.push(section(&repo.label(), rows));
         }
      }
      sections
   }
}

pub(super) fn search_section(search: Search) -> Tree {
   let hint = if search == Search::Themes {
      i18n::t("Search themes and icon packs")
   } else {
      i18n::t("Search plugins")
   };
   section("", vec![text_field(
      Field::Search(search),
      Some(ICON_SEARCH),
      hint,
      "",
      InputKind::Text,
   )])
}

/// The row under a page's search box with its filter, which opens the others.
fn filter_section(page: Search, show: Show) -> Tree {
   const TITLE: &str = "Filter plugins";
   let label = show.label();
   let mut row = picked_row(label, Press::OpenFilter(page));
   row.set(
      Prop::ACCESSIBILITY_LABEL,
      Some(text(&format!("{}, {label}", i18n::t(TITLE)))),
   );
   row.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{TITLE}"))),
   );
   section("", vec![row])
}

/// The row for when no card shows: the filter left them all out, or, when it
/// `kept` some, the search did.
fn no_plugins(show: Show, kept: bool) -> Tree {
   let (title, icon) = match show {
      Show::NotInstalled if !kept => ("Every listed plugin is installed", ICON_CHECK),
      Show::Plugins(PluginFilter::Enabled) if !kept => ("No enabled plugins", ICON_SEARCH),
      Show::Plugins(PluginFilter::Disabled) if !kept => ("No disabled plugins", ICON_SEARCH),
      _ => ("No plugins found", ICON_SEARCH),
   };
   empty_results(i18n::t(title), icon)
}

pub(super) fn empty_results(title: &str, icon: &str) -> Tree {
   let mut empty = section("", vec![button_row(title, icon, None, false)]);
   empty.filter = Some(Filter::Empty);
   empty
}

fn plugin_card(index: usize, plugin: &PluginInfo) -> Tree {
   let supported = plugin.state.supported();
   let subtitle = if !supported {
      i18n::t("Unsupported").to_owned()
   } else if let Some(error) = plugin.state.error() {
      format!("Failed: {error}")
   } else {
      plugin
         .header
         .author
         .as_ref()
         .map_or_default(|author| format!("by {author}"))
   };
   let button = settings_button(&plugin.name, Press::OpenPlugin(index));
   let mut controls = row(6.0, vec![button]);
   controls.set(prop!("width"), None);
   if supported {
      controls.kids.extend(switch_widget(
         plugin.state.is_on(),
         Press::Toggle(index),
         &format!("Toggle {}", plugin.name),
      ));
   }
   let mut tile = plugin_tile(
      &plugin.name,
      plugin.header.version.as_deref(),
      plugin.header.description.as_deref().unwrap_or_default(),
      &subtitle,
      supported,
      Some(controls),
      None,
   );
   // Like a switch row, the nested track consumes its own press. Even a
   // plugin without controls has a page for status, permissions and removal.
   tile.press = Some(Press::OpenPlugin(index));
   tile.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   tile.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{} card", plugin.name))),
   );
   tile
}

fn plugin_tile(
   name: &str,
   version: Option<&str>,
   description: &str,
   subtitle: &str,
   supported: bool,
   trailing: Option<Tree>,
   warning: Option<&str>,
) -> Tree {
   let icon = if supported {
      badge(Role::Brand.argb(), Role::OnBrand.argb(), 36.0, ICON_PLUGIN)
   } else {
      badge(Color::Muted.argb(), 0xFFFF_FFFF, 36.0, ICON_PLUGIN)
   };
   let mut title = label(name, 16.0, 700, Color::Text.argb());
   if let Some(version) = version.filter(|version| !version.is_empty()) {
      // One wrapping text node keeps long names out of the controls on narrow
      // screens.
      let suffix = format!("  v{}", version.trim_start_matches('v'));
      title.set(Prop::TEXT, Some(text(&format!("{name}{suffix}"))));
      title.set(
         prop!("spans"),
         Some(Value::Arr(vec![
            super::tree::span(name, Color::Text.argb()),
            Value::Obj(vec![
               (Prop::TEXT.key(), text(&suffix)),
               (Prop::COLOR.key(), Value::I64(Color::Muted.argb())),
               (Prop::FONT_SIZE.key(), Value::F64(12.0)),
            ]),
         ])),
      );
   }
   let mut lines = vec![title];
   if !subtitle.is_empty() {
      lines.push(label(subtitle, 14.0, 400, Color::Muted.argb()));
   }
   let mut header = vec![icon, grow(column(2.0, lines))];
   header.extend(trailing);
   let mut kids = vec![row(10.0, header)];
   if !description.is_empty() {
      kids.push(line(description, Color::Muted.argb()));
   }
   if let Some(warning) = warning {
      kids.push(line(&format!("\u{26A0} {warning}"), Color::Warn.argb()));
   }
   let mut result = card(kids);
   result.filter = Some(Filter::Card(name.into(), description.into()));
   result
}

pub fn settings_button(name: &str, press: Press) -> Tree {
   let mut button = badge(
      template_color(SURFACE),
      Color::Text.argb(),
      36.0,
      ICON_SETTINGS,
   );
   let label = format!("{name} settings");
   button.press = Some(press);
   button.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   button.set(Prop::ROLE, Some(text("button")));
   button.set(Prop::ACCESSIBILITY_LABEL, Some(text(&label)));
   button.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{label}"))),
   );
   button
}

/// The Updater page: Sunbird's and Discord's updates, and the channel switch.
pub fn updater_sections() -> Vec<Tree> {
   let mut sections = updates_section().into_iter().collect::<Vec<_>>();
   sections.push(section("", vec![button_row(
      i18n::t("Check for updates"),
      ICON_RELOAD,
      Some(Press::CheckUpdates),
      false,
   )]));
   sections.extend(channel_section());
   sections
}

/// The language Sunbird's own settings draw in, or the phone's.
fn language_section() -> Tree {
   let chosen = language::choice();
   let rows = language::options()
      .map(|(language, name)| select_row(name, chosen == language, Press::SetLanguage(language)))
      .collect();
   section(i18n::t("Language"), rows)
}

/// One card for what can update: Sunbird and its plugins, and on Android
/// Discord itself.
fn updates_section() -> Option<Tree> {
   let mut items = sunbird_item().into_iter().collect::<Vec<_>>();
   if let Some(discord) = discord_item() {
      if !items.is_empty() {
         items.push(divider());
      }
      items.push(discord);
   }
   if items.is_empty() {
      return None;
   }
   let mut header = Tree::from_template(&templates().header);
   header.set(Prop::TEXT, Some(text(i18n::t("Updates"))));
   Some(column(0.0, vec![header, card(items)]))
}

fn sunbird_item() -> Option<Tree> {
   let found = phoenix_runtime::update::found();
   let status = phoenix_runtime::update::status();
   let busy = phoenix_runtime::update::busy();
   let Some(update) = found else {
      // The line can be a success or a failure, so it gets the old warning
      // color under a neutral heading.
      let status = status?;
      return Some(column(12.0, vec![
         heading(
            badge(Color::Muted.argb(), 0xFFFF_FFFF, 44.0, ICON_RELOAD),
            "Sunbird",
            phoenix_runtime::update::VERSION,
            None,
         ),
         line(&status, Color::Warn.argb()),
      ]));
   };
   let title = update.loader.as_ref().map_or_else(
      || i18n::t("Plugin updates").to_owned(),
      |version| i18n::args("Sunbird {}", &[version]),
   );
   let platform = phoenix_runtime::platform()?;
   let in_app = platform.loader_updates().in_app();
   let by_hand = update.loader.is_some() && !in_app;
   let subtitle = if busy {
      status.unwrap_or_else(|| i18n::t("Updating...").to_owned())
   } else if by_hand {
      i18n::args("To update, {}", &[platform.loader_update_hint()])
   } else {
      let plugins = summary(&update.plugins);
      match (&update.loader, plugins) {
         (Some(_), Some(plugins)) => i18n::args("New loader, and {}", &[&plugins]),
         (Some(_), None) => i18n::t("A new loader, installed in-app").to_owned(),
         (None, plugins) => plugins.unwrap_or_default(),
      }
   };
   let trailing = if busy {
      Some(label(i18n::t("Updating"), 14.0, 700, Role::Brand.argb()))
   } else if by_hand {
      cfg!(target_os = "ios").then(|| pill(i18n::t("Site"), Press::OpenSite))
   } else {
      Some(pill(i18n::t("Update"), Press::ApplyUpdate))
   };
   let mut kids = vec![heading(
      badge(Role::Positive.argb(), 0xFFFF_FFFF, 44.0, ICON_RELOAD),
      &title,
      &subtitle,
      trailing,
   )];
   // Plugins update in place, so the site's full download is only for an
   // in-app loader install.
   if update.loader.is_some() && in_app && !busy {
      kids.push(row(8.0, vec![
         grow(label(
            i18n::t("Or get the full download from the site"),
            13.0,
            400,
            Color::Muted.argb(),
         )),
         pill(i18n::t("Site"), Press::OpenSite),
      ]));
   }
   if let Some(status) = phoenix_runtime::update::status().filter(|_| !busy) {
      kids.push(line(&status, Color::Warn.argb()));
   }
   Some(column(12.0, kids))
}

/// The Stable/Prerelease switch. Only installs that update their loader in-app
/// can switch channels; iOS and externally signed Android builds stay on their
/// build's own channel.
fn channel_section() -> Option<Tree> {
   use phoenix_runtime::update::{
      self,
      Channel,
   };
   if !phoenix_runtime::platform()?.loader_updates().in_app() {
      return None;
   }
   let chosen = update::channel();
   let subtitle = match (chosen, Channel::of_build()) {
      (Channel::Stable, Channel::Stable) => i18n::t(
         "Get Sunbird builds from the prerelease branch before they reach a release. They can \
          break, and switching back is one tap.",
      ),
      (Channel::Prerelease, Channel::Prerelease) => i18n::t(
         "On prerelease builds. Turn this off, then tap Update to go back to Stable.",
      ),
      (Channel::Prerelease, Channel::Stable) => {
         i18n::t("Tap Update above to install the prerelease loader.")
      },
      (Channel::Stable, Channel::Prerelease) => {
         i18n::t("Tap Update above to go back to the stable loader.")
      },
   };
   Some(section(i18n::t("Update channel"), vec![switch_row(
      None,
      i18n::t("Prerelease builds"),
      Some(subtitle),
      chosen == Channel::Prerelease,
      Press::ToggleChannel,
      None,
   )]))
}

/// "a, b and 3 more have updates".
fn summary(plugins: &[String]) -> Option<String> {
   match plugins {
      [] => None,
      [one] => Some(i18n::args("{} has an update", &[one])),
      [first, second] => Some(i18n::args("{} and {} have updates", &[first, second])),
      [first, second, rest @ ..] => {
         Some(i18n::args(
            "{}, {} and {} more have updates",
            &[first, second, &rest.len().to_string()],
         ))
      },
   }
}

/// Discord's own update, with its progress while it runs.
fn discord_item() -> Option<Tree> {
   #[cfg(target_os = "android")]
   {
      use crate::discord_update::State;
      let (title, subtitle, progress, pill_text) = match crate::discord_update::state() {
         State::Current if phoenix_runtime::developer_mode() => {
            (
               "Discord".to_owned(),
               "Choose any Android version".to_owned(),
               None,
               "Choose",
            )
         },
         State::Current => return None,
         State::Available(build) => {
            (
               i18n::args("Discord {}", &[&build.version_name]),
               i18n::args("Checked for Sunbird \u{00B7} {} MB", &[
                  &(crate::discord_update::download_size(&build) >> 20).to_string(),
               ]),
               None,
               i18n::t("View"),
            )
         },
         State::Running(build, progress) => {
            let step = progress
               .steps
               .get(progress.at)
               .map_or_default(|step| step.label.clone());
            (
               i18n::args("Discord {}", &[&build.version_name]),
               format!("{step} \u{00B7} {}%", progress.percent()),
               Some(progress.fraction()),
               i18n::t("View"),
            )
         },
         State::Failed { build, .. } => {
            (
               i18n::args("Discord {}", &[&build.version_name]),
               i18n::t("The update failed").to_owned(),
               None,
               i18n::t("Retry"),
            )
         },
         State::Handed(build) => {
            (
               i18n::args("Discord {}", &[&build.version_name]),
               i18n::t("Ready to install").to_owned(),
               None,
               i18n::t("Install"),
            )
         },
      };
      let mut kids = vec![heading(
         badge(Role::Brand.argb(), Role::OnBrand.argb(), 44.0, ICON_RELOAD),
         &title,
         &subtitle,
         Some(pill(pill_text, Press::OpenDiscordUpdate)),
      )];
      kids.extend(progress.map(|fraction| bar(fraction, 6.0, Role::Brand.argb())));
      Some(column(12.0, kids))
   }
   #[cfg(not(target_os = "android"))]
   None
}

/// The site's plugins as cards with their install buttons. A bundled one
/// cannot go.
fn listed_sections(
   plugins: &[PluginInfo],
   installing: &[String],
   show: Show,
   sources: &repos::Sources,
) -> Vec<Tree> {
   let listed = match phoenix_runtime::update::catalog() {
      Catalog::Unfetched | Catalog::Loading => {
         return vec![section(i18n::t("From Sunbird"), vec![button_row(
            i18n::t("Loading the plugin list..."),
            ICON_PLUGIN,
            None,
            false,
         )])];
      },
      Catalog::Failed(err) => {
         return vec![section("From Sunbird", vec![load_failed(&err)])];
      },
      Catalog::Loaded(listed) => listed,
   };
   let mut sections = vec![section(i18n::t("From Sunbird"), Vec::new())];
   sections.extend(catalog_cards(
      &listed, plugins, installing, show, sources, None,
   ));
   sections
}

pub(super) fn catalog_cards(
   listed: &[Listed],
   plugins: &[PluginInfo],
   installing: &[String],
   show: Show,
   sources: &repos::Sources,
   repo: Option<usize>,
) -> Vec<Tree> {
   let mut cards = Vec::new();
   let mut kept = false;
   for (index, plugin) in listed.iter().enumerate() {
      let present = plugins.iter().find(|other| other.name == plugin.name);
      let supported =
         plugin.platform.catalog_candidate() && present.is_none_or(|other| other.state.supported());
      if cfg!(target_os = "android") && !supported {
         continue;
      }
      kept |= show.keeps(present);
      // The same name can appear in multiple sources. Only the source the
      // copy came from can offer to uninstall it.
      let ours = sources.get(&plugin.name) == plugin.repo.as_ref();
      let press = repo.map_or(Press::Listed(index), |at| Press::RepoListed(at, index));
      cards.push(plugin_row(
         plugin, present, installing, ours, supported, press,
      ));
   }
   cards.push(no_plugins(show, kept || cards.is_empty()));
   cards
}

fn load_failed(err: &str) -> Tree {
   line(
      &i18n::args("The plugin list did not load: {}", &[err]),
      Color::Error.argb(),
   )
}

fn plugin_row(
   plugin: &Listed,
   present: Option<&PluginInfo>,
   installing: &[String],
   ours: bool,
   supported: bool,
   press: Press,
) -> Tree {
   let installing = installing.contains(&plugin.name);
   let subtitle = if !supported {
      i18n::t("Unsupported")
   } else if installing {
      i18n::t("Installing...")
   } else if present.is_some() {
      i18n::t("Installed")
   } else {
      ""
   };
   let trailing = match present {
      None if supported && !installing => Some(pill("Install", press)),
      Some(other) if other.installed && ours && !installing => {
         Some(small_button("Uninstall", press, true))
      },
      _ => None,
   };
   plugin_tile(
      &plugin.name,
      plugin.version.as_deref(),
      &plugin.description,
      subtitle,
      supported,
      trailing,
      plugin.warning.as_deref(),
   )
}

fn debug_section() -> Tree {
   let debug_rows = vec![
      #[cfg(target_os = "android")]
      switch_row(
         None,
         "Developer Mode",
         Some("Choose unverified or older Discord builds in Updater"),
         phoenix_runtime::developer_mode(),
         Press::ToggleDeveloperMode,
         None,
      ),
      switch_row(
         None,
         i18n::t("Staff unlock"),
         Some(if cfg!(target_os = "ios") {
            i18n::t(
               "Unlock Discord's staff settings and developer tools; relaunch Discord to \
                apply",
            )
         } else {
            i18n::t("Grant the staff flag to unlock Discord experiments")
         }),
         phoenix_runtime::staff_enabled(),
         Press::ToggleStaff,
         None,
      ),
      switch_row(
         None,
         i18n::t("Remote debug shell"),
         Some(i18n::t(
            "Listen on 127.0.0.1:4242 for ADB eval, logs & plugin hot-reload (adb forward \
             tcp:4242 tcp:4242)",
         )),
         phoenix_runtime::remote_shell_enabled(),
         Press::ToggleRemoteShell,
         None,
      ),
   ];
   section(i18n::t("Debug"), debug_rows)
}

fn install_controls(repositories: usize) -> Tree {
   let list_button = |title, icon, press| {
      let mut group = Tree::from_template(&templates().group);
      group.kids.push(button_row(title, icon, Some(press), false));
      grow(group)
   };
   column(6.0, vec![
      section("", vec![
         button_row(
            Import::Plugin.title(),
            ICON_LINK,
            Some(Press::OpenImport(Import::Plugin)),
            true,
         ),
         button_row(
            "Install a .js or .wasm file",
            ICON_FILE,
            Some(Press::PickFile),
            false,
         ),
         button_row(
            &format!("{} ({repositories})", Import::Repositories.title()),
            ICON_PLUGIN,
            Some(Press::OpenImport(Import::Repositories)),
            true,
         ),
      ]),
      row(6.0, vec![
         list_button("Copy list", ICON_EXPORT, Press::ExportList),
         list_button("Import list", ICON_FILE, Press::ImportList),
      ]),
   ])
}

pub fn install_sections(
   status: Option<&(String, i64)>,
   plugins: &[PluginInfo],
   installing: &[String],
   show: Show,
) -> Vec<Tree> {
   let added = repos::list();
   let mut sections = vec![
      install_controls(added.len()),
      search_section(Search::Catalog),
      filter_section(Search::Catalog, show),
   ];
   if let Some((message, color)) = status {
      sections.push(line(message, *color));
   }
   let sources = repos::sources();
   sections.extend(listed_sections(plugins, installing, show, &sources));
   for (at, repo) in added.iter().enumerate() {
      sections.push(section(&repo.label(), Vec::new()));
      match &repo.state {
         Fetch::Unfetched | Fetch::Loading => {
            sections.push(line("Loading the plugin list...", Color::Muted.argb()));
         },
         Fetch::Failed(err) => sections.push(load_failed(err)),
         Fetch::Loaded(listed) => {
            sections.extend(catalog_cards(
               listed,
               plugins,
               installing,
               show,
               &sources,
               Some(at),
            ));
         },
      }
   }
   sections
}

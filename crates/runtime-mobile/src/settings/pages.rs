//! The main page, with its update and debug sections, and the install page.

use phoenix_runtime::{
   PluginInfo,
   i18n,
   language,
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
   ICON_CONSOLE,
   ICON_EXPORT,
   ICON_FILE,
   ICON_PLUGIN,
   ICON_RELOAD,
   ICON_THEMES,
   ICON_UNINSTALL,
   Press,
   cards::{
      BLURPLE,
      GREEN,
      RED,
      badge,
      bar,
      card,
      column,
      divider,
      grow,
      heading,
      label,
      line,
      pill,
      row,
   },
   rows::{
      InputKind,
      button_row,
      section,
      select_row,
      switch_row,
      text_field,
      value_row,
   },
   theme::Color,
   tree::{
      Tree,
      text,
   },
};

pub fn main_sections(plugins: &[PluginInfo]) -> Vec<Tree> {
   let rows = if plugins.is_empty() {
      vec![button_row(
         i18n::t("No plugins found"),
         ICON_PLUGIN,
         None,
         false,
      )]
   } else {
      plugins
         .iter()
         .enumerate()
         .map(|(index, plugin)| {
            if !plugin.state.supported() {
               return button_row(
                  &i18n::args("{} (Unsupported)", &[&plugin.name]),
                  ICON_PLUGIN,
                  Some(Press::OpenPlugin(index)),
                  true,
               );
            }
            let subtitle = plugin
               .state
               .error()
               .map(|error| i18n::args("Failed: {}", &[error]))
               .or_else(|| plugin.header.description.clone());
            switch_row(
               Some(ICON_PLUGIN),
               &plugin.name,
               subtitle.as_deref(),
               plugin.state.is_on(),
               Press::OpenPlugin(index),
               Press::Toggle(index),
            )
         })
         .collect()
   };
   let enabled = plugins.iter().filter(|plugin| plugin.state.is_on()).count();
   let actions = section("", vec![
      button_row(
         i18n::t("Check for updates"),
         ICON_RELOAD,
         Some(Press::CheckUpdates),
         true,
      ),
      button_row(
         i18n::t("Install plugin"),
         ICON_FILE,
         Some(Press::OpenInstall),
         true,
      ),
      button_row(i18n::t("Themes"), ICON_THEMES, Some(Press::OpenThemes), true),
      button_row(
         i18n::t("Console"),
         ICON_CONSOLE,
         Some(Press::OpenConsole),
         true,
      ),
   ]);
   std::iter::once(actions)
      .chain([language_section()])
      .chain(updates_section())
      .chain(channel_section())
      .chain([
         section(i18n::t("Plugins"), rows),
         debug_section(),
         section(i18n::t("About"), vec![
            value_row(i18n::t("Version"), phoenix_runtime::update::VERSION),
            value_row(i18n::t("Runtime"), "rquickjs"),
            value_row(i18n::t("Gateway hooks"), "registry pointer swap"),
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
         ]),
      ])
      .collect()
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
            badge(Color::Muted.argb(), 44.0, ICON_RELOAD),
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
   // The IPA is signed, so iOS takes a new loader only from a reinstall.
   let reinstall = cfg!(target_os = "ios") && update.loader.is_some();
   let subtitle = if busy {
      status.unwrap_or_else(|| i18n::t("Updating...").to_owned())
   } else if reinstall {
      i18n::t("Patch a new IPA on the site and install it over this one").to_owned()
   } else {
      let plugins = summary(&update.plugins);
      match (&update.loader, plugins) {
         (Some(_), Some(plugins)) => i18n::args("New loader, and {}", &[&plugins]),
         (Some(_), None) => i18n::t("A new loader, installed in-app").to_owned(),
         (None, plugins) => plugins.unwrap_or_default(),
      }
   };
   let trailing = if busy {
      label(i18n::t("Updating"), 14.0, 700, BLURPLE)
   } else if reinstall {
      pill(i18n::t("Site"), Press::OpenSite)
   } else {
      pill(i18n::t("Update"), Press::ApplyUpdate)
   };
   let mut kids = vec![heading(
      badge(GREEN, 44.0, ICON_RELOAD),
      &title,
      &subtitle,
      Some(trailing),
   )];
   // Plugins update in place, so the site's full download is only for a
   // loader.
   if update.loader.is_some() && !busy && !reinstall {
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

/// The Stable/Prerelease switch. Android installs the other channel's loader
/// in-app; an iOS loader comes only with a new IPA from the site, which
/// patches stable, so iOS stays there.
fn channel_section() -> Option<Tree> {
   use phoenix_runtime::update::{
      self,
      Channel,
   };
   if !cfg!(target_os = "android") {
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
      Press::ToggleChannel,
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
         badge(BLURPLE, 44.0, ICON_RELOAD),
         &title,
         &subtitle,
         Some(pill(pill_text, Press::OpenDiscordUpdate)),
      )];
      kids.extend(progress.map(|fraction| bar(fraction, 6.0, BLURPLE)));
      Some(column(12.0, kids))
   }
   #[cfg(not(target_os = "android"))]
   None
}

/// The site's plugins, each with an Install button, or Uninstall once
/// downloaded, under a switch that leaves out the ones already installed when
/// `hide_installed`. One bundled in the APK cannot go.
fn listed_rows(plugins: &[PluginInfo], installing: &[String], hide_installed: bool) -> Vec<Tree> {
   let listed = match phoenix_runtime::update::catalog() {
      Catalog::Unfetched | Catalog::Loading => {
         return vec![button_row(
            i18n::t("Loading the plugin list..."),
            ICON_PLUGIN,
            None,
            false,
         )];
      },
      Catalog::Failed(err) => return vec![load_failed(&err)],
      Catalog::Loaded(listed) => listed,
   };
   let mut rows = vec![switch_row(
      None,
      i18n::t("Hide installed plugins"),
      None,
      hide_installed,
      Press::ToggleHideInstalled,
      Press::ToggleHideInstalled,
   )];
   // A row keeps its index in the catalog, which its press names it by.
   rows.extend(listed.iter().enumerate().filter_map(|(index, plugin)| {
      let present = plugins.iter().any(|other| other.name == plugin.name);
      (!(present && hide_installed))
         .then(|| plugin_row(plugin, plugins, installing, true, Press::Listed(index)))
   }));
   if hide_installed && rows.len() == 1 {
      rows.push(button_row(
         i18n::t("Every listed plugin is installed"),
         ICON_CHECK,
         None,
         false,
      ));
   }
   rows
}

/// A section for each repository the user added: its plugins, like the
/// site's, over a row that removes it.
fn repo_sections(plugins: &[PluginInfo], installing: &[String]) -> Vec<Tree> {
   let sources = repos::sources();
   repos::list()
      .iter()
      .enumerate()
      .map(|(at, repo)| {
         let mut rows = match &repo.state {
            Fetch::Unfetched | Fetch::Loading => {
               vec![button_row(
                  i18n::t("Loading the plugin list..."),
                  ICON_PLUGIN,
                  None,
                  false,
               )]
            },
            Fetch::Failed(err) => {
               vec![
                  load_failed(err),
                  button_row(i18n::t("Try again"), ICON_RELOAD, Some(Press::RefetchRepos), false),
               ]
            },
            Fetch::Loaded(listed) => {
               listed
                  .iter()
                  .enumerate()
                  .map(|(index, plugin)| {
                     // A copy from the site or another repository is not this
                     // one's to uninstall.
                     let ours = sources.get(&plugin.name) == Some(&repo.url);
                     plugin_row(
                        plugin,
                        plugins,
                        installing,
                        ours,
                        Press::RepoListed(at, index),
                     )
                  })
                  .collect()
            },
         };
         rows.push(button_row(
            i18n::t("Remove repository"),
            ICON_UNINSTALL,
            Some(Press::RemoveRepo(at)),
            false,
         ));
         section(&repo.label(), rows)
      })
      .collect()
}

fn load_failed(err: &str) -> Tree {
   line(
      &i18n::args("The plugin list did not load: {}", &[err]),
      Color::Error.argb(),
   )
}

/// A listed plugin with its Install button, or Uninstall when the downloaded
/// copy is `ours`, the one this list installed.
fn plugin_row(
   plugin: &Listed,
   plugins: &[PluginInfo],
   installing: &[String],
   ours: bool,
   press: Press,
) -> Tree {
   let present = plugins.iter().find(|other| other.name == plugin.name);
   if !plugin.platform.supported() || present.is_some_and(|other| !other.state.supported()) {
      return value_row(&plugin.name, i18n::t("Unsupported"));
   }
   let subtitle = plugin.warning.as_ref().map_or_else(
      || plugin.description.clone(),
      |warning| format!("{} \u{26A0} {warning}", plugin.description),
   );
   let trailing = match present {
      None if installing.contains(&plugin.name) => {
         label(i18n::t("Installing..."), 14.0, 600, Color::Muted.argb())
      },
      None => pill(i18n::t("Install"), press),
      Some(other) if other.installed && ours => {
         let mut button = pill(i18n::t("Uninstall"), press);
         button.set(prop!("background"), Some(Value::I64(RED)));
         button.set(
            prop!("activeBackground"),
            Some(Value::I64(RED & 0xCCFF_FFFF)),
         );
         button
      },
      Some(_) => label(i18n::t("Installed"), 14.0, 600, Color::Muted.argb()),
   };
   listed_row(&plugin.name, &subtitle, trailing)
}

/// A switch row's layout with `trailing` in the switch's place.
fn listed_row(title: &str, subtitle: &str, trailing: Tree) -> Tree {
   let mut root = switch_row(
      Some(ICON_PLUGIN),
      title,
      Some(subtitle),
      false,
      Press::Back,
      Press::Back,
   );
   root.press = None;
   root.set(Prop::ACCESSIBILITY_CHECKED, None);
   root.set(Prop::ON, None);
   root.set(Prop::ROLE, None);
   if let Some(slot) = root.kids.first_mut().and_then(|row| row.kids.get_mut(2)) {
      *slot = trailing;
   }
   root
}

fn debug_section() -> Tree {
   let debug_rows = vec![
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
         Press::ToggleStaff,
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
         Press::ToggleRemoteShell,
      ),
   ];
   section(i18n::t("Debug"), debug_rows)
}

/// The URL field and the outcome of the last install come first: under the
/// plugin list the keyboard covers the field, and the outcome is off screen.
pub fn install_sections(
   status: Option<&(String, i64)>,
   plugins: &[PluginInfo],
   installing: &[String],
   hide_installed: bool,
) -> Vec<Tree> {
   let mut sections = vec![
      section(i18n::t("From a URL"), vec![text_field(
         Field::Install,
         Some(ICON_PLUGIN),
         "https://example.com/plugin.js",
         "",
         InputKind::Text,
      )]),
      section(i18n::t("From a file"), vec![button_row(
         i18n::t("Choose a .js or .wasm file"),
         ICON_FILE,
         Some(Press::PickFile),
         false,
      )]),
      section(i18n::t("Plugin list"), vec![
         button_row(
            i18n::t("Copy your plugin list"),
            ICON_EXPORT,
            Some(Press::ExportList),
            false,
         ),
         button_row(
            i18n::t("Import a sunbird-plugins.json"),
            ICON_FILE,
            Some(Press::ImportList),
            false,
         ),
      ]),
   ];
   if let Some((message, color)) = status {
      sections.push(section("", vec![line(message, *color)]));
   }
   sections.push(section(i18n::t("From a repository"), vec![
      text_field(
         Field::Repository,
         Some(ICON_PLUGIN),
         i18n::t("owner/repo or an https:// index URL"),
         "",
         InputKind::Text,
      ),
      line(
         i18n::t(
            "Sunbird does not review plugins from repositories. Add only those of people you \
             trust.",
         ),
         Color::Muted.argb(),
      ),
   ]));
   sections.extend(repo_sections(plugins, installing));
   sections.push(section(
      i18n::t("From Sunbird"),
      listed_rows(plugins, installing, hide_installed),
   ));
   sections
}

//! The General and Updater tabs: Sunbird's own switches and its update state.

use phoenix_runtime::update;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawDiv,
};

pub(super) const SERVER_INVITE: &str = "https://discord.gg/qbgpUg4ZFj";

pub(super) fn render_tab(b: &Builder, mut root: RawDiv) -> RawDiv {
   root = heading(b, root, "Developer");
   root = b.push_div(root, developer_card(b));
   root = heading(b, root, "Startup");
   root = b.push_div(root, startup_card(b));
   root
}

/// A muted heading above a card, so a long tab reads as groups.
fn heading(b: &Builder, mut root: RawDiv, title: &str) -> RawDiv {
   if let Some(label) = b.text_line_weighted(title, b.theme.muted, 13.0, Some(600.0)) {
      root = b.push_div(root, label);
   }
   root
}

/// Discord's staff switches and the two runtime controls.
fn developer_card(b: &Builder) -> RawDiv {
   let mut dev_card = b.card(12.0, 16.0, 8.0, 0.20);
   dev_card = b.push_div(
      dev_card,
      b.switch_row(
         "sunbird-staff-unlock",
         "Staff Unlock",
         Some("Unlock Discord staff-only settings, experiments, and internal developer menus."),
         phoenix_runtime::staff_enabled(),
         Action::ToggleStaff,
      ),
   );
   dev_card = b.push_div(dev_card, b.divider());
   dev_card = b.push_div(
      dev_card,
      b.action_row(
         "sunbird-open-devtools",
         "Runtime Console & DevTools",
         &format!(
            "Evaluate JavaScript in QuickJS and view live runtime logs ({}).",
            phoenix_ui_desktop::DEVTOOLS_SHORTCUT
         ),
         "Open DevTools",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::OpenDevTools,
      ),
   );
   dev_card
}

/// How the launcher starts Sunbird (`launcher.conf`), and what failed to hook.
fn startup_card(b: &Builder) -> RawDiv {
   let config = crate::config::load();
   let mut start_card = b.card(12.0, 16.0, 8.0, 0.20);
   start_card = b.push_div(
      start_card,
      b.switch_row(
         "sunbird-auto-start",
         "Start Sunbird on login",
         Some("Open Discord with Sunbird when you sign in to your computer."),
         config.auto_start,
         Action::SetStartupSetting(|config, on| config.auto_start = on),
      ),
   );
   #[cfg(windows)]
   {
      start_card = b.push_div(start_card, b.divider());
      start_card = b.push_div(
         start_card,
         b.switch_row(
            "sunbird-start-minimized",
            "Start minimized on login",
            Some("Open Discord in the system tray when Sunbird starts at Windows sign-in."),
            config.start_minimized,
            Action::SetStartupSetting(|config, on| config.start_minimized = on),
         ),
      );
   }
   start_card = b.push_div(start_card, b.divider());
   start_card = b.push_div(
      start_card,
      b.switch_row(
         "sunbird-auto-update",
         "Auto-update Sunbird on launch",
         Some("Download the newest Sunbird loader each time the launcher starts Discord."),
         config.auto_update,
         Action::SetStartupSetting(|config, on| config.auto_update = on),
      ),
   );
   let failed = crate::health::snapshot().feature_failures();
   if !failed.is_empty() {
      let names = failed
         .iter()
         .map(|patch| patch.name)
         .collect::<Vec<_>>()
         .join(", ");
      start_card = b.push_div(start_card, b.divider());
      start_card = b.push_div(
         start_card,
         b.text_block(
            "Patch Health",
            &format!(
               "Some features did not hook on this Discord build and are off: {names}. The rest \
                of Sunbird works."
            ),
         ),
      );
   }
   start_card
}

/// Sunbird's own update check, then the server invite.
pub(super) fn updater_card(b: &Builder) -> RawDiv {
   let (desc, button, variant, action) = update_state();
   let mut card = b.card(10.0, 16.0, 8.0, 0.20);
   card = b.push_div(
      card,
      b.action_row(
         "sunbird-updates",
         "Sunbird Updates",
         &desc,
         button,
         variant,
         BtnSize::Medium,
         action,
      ),
   );
   card = b.push_div(card, b.divider());
   card = b.push_div(
      card,
      b.action_row(
         "sunbird-join-server",
         "Sunbird Discord Server",
         "Get help, report bugs, and follow new releases.",
         "Join Server",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::JoinServer,
      ),
   );
   card = b.push_div(card, b.divider());
   card = b.push_div(
      card,
      b.text_line(
         &format!("Running Sunbird {}", update::VERSION),
         b.theme.muted,
         12.0,
      )
      .unwrap_or_else(|| b.raw_div()),
   );
   card
}

fn update_state() -> (String, &'static str, BtnVariant, Action) {
   let status = update::status();
   if update::busy() {
      return (
         status.unwrap_or_else(|| "Checking for updates...".to_owned()),
         "Working...",
         BtnVariant::Secondary,
         Action::CheckUpdates,
      );
   }
   if let Some(found) = update::found() {
      if !found.plugins.is_empty() {
         let desc = match &found.loader {
            Some(version) => {
               let updates_loader = phoenix_runtime::platform()
                  .is_some_and(<dyn phoenix_runtime::Platform>::updates_loader);
               let hint = if crate::loader_is_installed(version) {
                  " (restart to apply)"
               } else if updates_loader {
                  ""
               } else {
                  " (restart to update)"
               };
               format!(
                  "Plugin updates ready: {} · Sunbird {version} available{hint}",
                  found.plugins.join(", ")
               )
            },
            None => format!("Plugin updates ready: {}", found.plugins.join(", ")),
         };
         return (
            desc,
            "Apply Updates",
            BtnVariant::Primary,
            Action::ApplyUpdates,
         );
      }
      if let Some(version) = found.loader {
         if crate::recovery::installs_loader() {
            if crate::loader_is_installed(&version) {
               return (
                  "Restart Sunbird to apply the installed update.".to_owned(),
                  "Check for Updates",
                  BtnVariant::Secondary,
                  Action::CheckUpdates,
               );
            }
            return (
               status.unwrap_or_else(|| format!("Sunbird {version} is available.")),
               "Apply Updates",
               BtnVariant::Primary,
               Action::ApplyUpdates,
            );
         }
         return (
            format!("Sunbird {version} is available. Restart Sunbird to update."),
            "Check for Updates",
            BtnVariant::Secondary,
            Action::CheckUpdates,
         );
      }
   }
   (
      status.unwrap_or_else(|| format!("Sunbird {} is up to date.", update::VERSION)),
      "Check for Updates",
      BtnVariant::Secondary,
      Action::CheckUpdates,
   )
}

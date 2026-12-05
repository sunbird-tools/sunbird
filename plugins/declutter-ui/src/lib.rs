use std::cell::RefCell;

use sunbird::plugin::{
   log,
   ui::{
      add_header_button,
      collapse_channels,
      hide,
      hide_count,
      toast,
   },
};

const SIDEBAR_ICON: &str = "res://ic_mana_panel_open";

#[derive(Clone, sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "hideGiftButton",
      title = "Hide Nitro Gift button",
      description = "Remove the Gift button from the message composer.",
      default = "on"
   )]
   hide_gift_button: String,

   #[setting(
      key = "hideDmCallButtons",
      title = "Hide direct message call buttons",
      description = "Hide both the voice-call and video-call buttons in direct messages.",
      default = "off"
   )]
   hide_dm_call_buttons: String,

   #[setting(
      key = "hideFriendRequestCount",
      title = "Hide friend request counts",
      description = "Hide pending-friend-request counts without removing the requests. Desktop Phoenix only.",
      default = "off"
   )]
   hide_friend_request_count: String,

   #[setting(
      key = "hideMessageRequestCount",
      title = "Hide message request counts",
      description = "Hide message-request counts without removing the requests themselves. Desktop Phoenix only.",
      default = "off"
   )]
   hide_message_request_count: String,

   #[setting(
      key = "collapseChannelSidebar",
      title = "Collapse channel sidebar",
      description = "Controls the channel sidebar. The chat-header button says Hide Sidebar while the sidebar is visible and Show Sidebar while it is collapsed.",
      default = "off"
   )]
   collapse_channel_sidebar: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionKind {
   ComposerGift,
   DmCallButtons,
   FriendRequestCount,
   MessageRequestCount,
   CollapseChannelSidebar,
}

impl ActionKind {
   fn label(self) -> &'static str {
      match self {
         Self::ComposerGift => "Nitro Gift button",
         Self::DmCallButtons => "Direct message voice and video call buttons",
         Self::FriendRequestCount => "Friend request counts",
         Self::MessageRequestCount => "Message request counts",
         Self::CollapseChannelSidebar => "Channel sidebar",
      }
   }
}

struct ActiveAction {
   kind: ActionKind,
   _handle: u32,
}

struct State {
   options: Options,
   active: Vec<ActiveAction>,
   header_button_id: Option<u32>,
}

thread_local! {
   static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn is_on(value: &str) -> bool {
   value.trim().eq_ignore_ascii_case("on")
}

fn sidebar_button_label(collapsed: bool) -> &'static str {
   if collapsed {
      "Show Sidebar"
   } else {
      "Hide Sidebar"
   }
}

fn desired_kinds(options: &Options) -> Vec<ActionKind> {
   let mut desired = Vec::new();
   if is_on(&options.hide_gift_button) {
      desired.push(ActionKind::ComposerGift);
   }
   if is_on(&options.hide_dm_call_buttons) {
      desired.push(ActionKind::DmCallButtons);
   }
   if is_on(&options.hide_friend_request_count) {
      desired.push(ActionKind::FriendRequestCount);
   }
   if is_on(&options.hide_message_request_count) {
      desired.push(ActionKind::MessageRequestCount);
   }
   if is_on(&options.collapse_channel_sidebar) {
      desired.push(ActionKind::CollapseChannelSidebar);
   }
   desired
}

fn apply_action(kind: ActionKind) -> Option<u32> {
   match kind {
      ActionKind::ComposerGift => Some(hide("composer.gift")),
      ActionKind::DmCallButtons => Some(hide("dm.call")),
      ActionKind::FriendRequestCount => Some(hide_count("friendRequests")),
      ActionKind::MessageRequestCount => Some(hide_count("messageRequests")),
      ActionKind::CollapseChannelSidebar => Some(collapse_channels()),
   }
}

fn on_sidebar_button_press() {
   STATE.with_borrow_mut(|state| {
      let Some(state) = state.as_mut() else {
         return;
      };

      let next_collapsed = !is_on(&state.options.collapse_channel_sidebar);
      state.options.collapse_channel_sidebar = if next_collapsed {
         "on".to_owned()
      } else {
         "off".to_owned()
      };

      reconcile_state(state);
      toast(if next_collapsed {
         "Channel sidebar hidden"
      } else {
         "Channel sidebar shown"
      });
   });
}

fn reconcile_state(state: &mut State) {
   let desired = desired_kinds(&state.options);

   // Remove actions that are no longer enabled.
   state.active.retain(|item| desired.contains(&item.kind));

   // Add actions that are newly enabled.
   for kind in desired {
      let already_active = state.active.iter().any(|item| item.kind == kind);
      if already_active {
         continue;
      }

      let handle = apply_action(kind);
      match handle {
         Some(id) => {
            state.active.push(ActiveAction {
               kind,
               _handle: id,
            });
         }
         None => {
            log::info(&format!(
               "[Declutter UI] {} could not be changed by this Phoenix build.",
               kind.label()
            ));
         }
      }
   }

   let label = sidebar_button_label(is_on(&state.options.collapse_channel_sidebar));
   if state.header_button_id.is_none() {
      state.header_button_id = Some(add_header_button(SIDEBAR_ICON, label, 0, on_sidebar_button_press));
   }
}

struct DeclutterUi;

#[sunbird_sdk::plugin(
   settings: Options,
   description: "Declutters Discord by hiding selected interface elements and toggling the channel sidebar from the chat header.",
   version: "0.1.5",
   author: "Toxin.Zero",
)]
impl Plugin for DeclutterUi {
   async fn init() -> Result<(), String> {
      let mut state = State {
         options: Options::load(),
         active: Vec::new(),
         header_button_id: None,
      };
      reconcile_state(&mut state);
      STATE.set(Some(state));
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      STATE.with_borrow_mut(|state| {
         if let Some(state) = state.as_mut() {
            state.options = options;
            reconcile_state(state);
         }
      });
   }
}

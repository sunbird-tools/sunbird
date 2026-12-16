//! The switches plugins of either engine hold on. Each stays on while any
//! plugin holds it.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use phoenix_runtime::{
   FolderAct,
   RoleColorPlace,
   RowLook,
};

#[cfg(all(target_os = "linux", x86_desktop))] use crate::wheel;
use crate::{
   avatar_viewer,
   call_buttons,
   call_idle::{
      self,
      Timer,
   },
   composer,
   custom_sounds::Clip,
   counts::{
      self,
      Count,
   },
   folder_icons,
   forward,
   idle_timeout,
   reactions,
   roles,
   sidebar,
   sound_volume,
   spotify::{
      self,
      Tweak,
   },
   stream,
   super_reactions,
   user_link,
};

#[derive(Clone, PartialEq, Eq)]
pub enum Hold {
   HiddenCount(Count),
   CallIdleOff(Timer),
   AvatarViewer,
   FavoriteMedia,
   StreamQuality,
   CollapsedChannels,
   FolderColumn,
   /// The server list across the window.
   HorizontalServers(RowLook),
   ExpandRoles,
   StayAfterForward,
   NoDeleteConfirm,
   OpenUnloadedUsers,
   SuperReactions,
   QuickReactions(u8),
   SoundVolume(u8),
   Sound(u16, Clip),
   IdleTimeout(u16),
   #[cfg(all(windows, target_arch = "x86_64"))]
   PreserveVoiceVolume,
   #[cfg(all(windows, target_arch = "x86_64"))]
   NativeVoiceVolume(phoenix_runtime::native_scale::VolumeLimit),
   HiddenGift,
   HiddenCalls,
   HiddenRow(composer::Row),
   NoF1,
   Spotify(Tweak),
   SpotifyPremium,
   WheelLineHeight,
   Autoscroll,
   NativeTitlebar,
   NoMessageFade,
   RoleColors(RoleColorPlace),
   CtrlEnterSend,
   GifPaste,
   ExpandedMessageToolbar,
   ActiveAccountBadge,
   PlainFolders,
   Folders(FolderAct),
}

struct Held {
   id:    u64,
   owner: String,
   hold:  Hold,
}

impl Hold {
   /// What the hold patches, for a plugin whose hold this build lacks.
   const fn what(&self) -> &'static str {
      match self {
         Self::HiddenCount(_) => "request counts",
         Self::CallIdleOff(_) => "call idle timers",
         Self::AvatarViewer => "avatar viewer",
         Self::FavoriteMedia => "favorite media",
         Self::StreamQuality => "stream quality",
         Self::CollapsedChannels => "channel sidebar",
         Self::FolderColumn => "server folder column",
         Self::HorizontalServers(_) => "horizontal server list",
         Self::ExpandRoles => "profile roles",
         Self::StayAfterForward => "forwarding",
         Self::NoDeleteConfirm => "delete confirmation",
         Self::OpenUnloadedUsers => "user links",
         Self::SuperReactions => "super reactions",
         Self::QuickReactions(_) => "quick reactions",
         Self::SoundVolume(_) => "sound volume",
         Self::Sound(..) => "sounds",
         Self::IdleTimeout(_) => "idle timeout",
         #[cfg(all(windows, target_arch = "x86_64"))]
         Self::PreserveVoiceVolume => "voice volume synchronization",
         #[cfg(all(windows, target_arch = "x86_64"))]
         Self::NativeVoiceVolume(_) => "native voice volume",
         Self::HiddenGift => "gift button",
         Self::HiddenCalls => "DM call buttons",
         Self::HiddenRow(_) => "DM list rows",
         Self::NoF1 => "F1 key",
         Self::Spotify(_) => "Spotify",
         Self::SpotifyPremium => "Spotify profile",
         Self::WheelLineHeight => "scroll wheel",
         Self::Autoscroll => "middle-click scrolling",
         Self::NativeTitlebar => "titlebar",
         Self::NoMessageFade => "message fade",
         Self::RoleColors(RoleColorPlace::Mentions) => "mention role colors",
         Self::RoleColors(RoleColorPlace::MemberList) => "member list role colors",
         Self::RoleColors(RoleColorPlace::VoiceUsers) => "voice user role colors",
         Self::RoleColors(RoleColorPlace::Reactors) => "reactor role colors",
         Self::RoleColors(RoleColorPlace::PollVoters) => "poll voter role colors",
         Self::CtrlEnterSend => "message box keys",
         Self::GifPaste => "GIF picker",
         Self::ActiveAccountBadge => "active account badge",
         Self::ExpandedMessageToolbar => "expanded message toolbar",
         Self::PlainFolders => "server folders",
         Self::Folders(_) => "server folder toggles",
      }
   }
}

static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Each plugin and what it tried to hold that this build lacks. One entry
/// per plugin and label, so it stays as small as the plugin list.
static MISSING: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());

/// What plugin `owner` tried to hold on this Discord build and could not, or
/// holds and lost since.
pub fn missing(owner: &str) -> Vec<&'static str> {
   let mut missing = MISSING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .filter_map(|(known, what)| (known == owner).then_some(*what))
      .collect::<Vec<_>>();
   let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The row's layout hook goes in at the flush after `take`, so it can still
   // fail once the hold is taken.
   let lost = held.iter().filter(|entry| {
      entry.owner == owner
         && matches!(entry.hold, Hold::HorizontalServers(_))
         && !crate::rail_row::ready()
   });
   for what in lost.map(|entry| entry.hold.what()) {
      // A retake that failed noted the same feature already.
      if !missing.contains(&what) {
         missing.push(what);
      }
   }
   drop(held);
   missing
}

fn note(owner: &str, hold: &Hold, taken: bool) {
   let what = hold.what();
   let mut missing = MISSING.lock().unwrap_or_else(PoisonError::into_inner);
   let at = missing
      .iter()
      .position(|(known, label)| known == owner && *label == what);
   match (at, taken) {
      (Some(at), true) => {
         missing.remove(at);
      },
      (None, false) => missing.push((owner.to_owned(), what)),
      _ => {},
   }
}

/// Takes `hold` for plugin `owner`, or `None` where this build lacks it.
pub fn take(owner: &str, hold: Hold) -> Option<u64> {
   let taken = match hold {
      Hold::CollapsedChannels => sidebar::collapse(true),
      Hold::FolderColumn => crate::folder_column::ready(),
      Hold::HorizontalServers(_) => crate::rail_row::ready(),
      Hold::ExpandRoles => roles::acquire(),
      Hold::StayAfterForward => forward::acquire(),
      Hold::NoDeleteConfirm => crate::delete_confirm::ready(),
      Hold::OpenUnloadedUsers => user_link::acquire(),
      #[cfg(all(target_os = "linux", x86_desktop))]
      Hold::WheelLineHeight => wheel::acquire(),
      #[cfg(not(all(target_os = "linux", x86_desktop)))]
      Hold::WheelLineHeight => false,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      Hold::Autoscroll => crate::autoscroll::acquire(),
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      Hold::Autoscroll => false,
      #[cfg(target_os = "linux")]
      Hold::NativeTitlebar => crate::titlebar::ready(),
      #[cfg(not(target_os = "linux"))]
      Hold::NativeTitlebar => false,
      #[cfg(x86_desktop)]
      Hold::NoMessageFade => crate::message_fade::ready(),
      #[cfg(not(x86_desktop))]
      Hold::NoMessageFade => false,
      #[cfg(x86_desktop)]
      Hold::RoleColors(place) => crate::role_colors::ready(place),
      #[cfg(not(x86_desktop))]
      Hold::RoleColors(_) => false,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      Hold::CtrlEnterSend => crate::ctrl_enter::ready(),
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      Hold::CtrlEnterSend => false,
      #[cfg(any(x86_desktop, arm64_desktop))]
      Hold::GifPaste => crate::gif_paste::ready(),
      #[cfg(not(any(x86_desktop, arm64_desktop)))]
      Hold::GifPaste => false,
      #[cfg(all(x86_desktop, windows))]
      Hold::ActiveAccountBadge => crate::unread_badge::active::ready(),
      #[cfg(all(x86_desktop, windows))]
      Hold::ExpandedMessageToolbar => crate::message_toolbar::expanded::ready(),
      #[cfg(not(all(x86_desktop, windows)))]
      Hold::ActiveAccountBadge | Hold::ExpandedMessageToolbar => false,
      Hold::PlainFolders => folder_icons::plain_ready(),
      Hold::Folders(_) => crate::folder_toggle::ready(),
      Hold::QuickReactions(_) => reactions::ready(),
      Hold::SoundVolume(_) => sound_volume::ready(),
      Hold::Sound(..) => crate::custom_sounds::ready(),
      Hold::IdleTimeout(_) => idle_timeout::ready(),
      #[cfg(all(windows, target_arch = "x86_64"))]
      Hold::PreserveVoiceVolume => crate::voice_sync::available(),
      #[cfg(all(windows, target_arch = "x86_64"))]
      Hold::NativeVoiceVolume(_) => crate::voice_native::can_take(owner),
      Hold::HiddenGift => composer::hide_gift(true),
      Hold::Spotify(tweak) => spotify::acquire(tweak),
      Hold::SpotifyPremium => crate::discord::rewrites_responses(),
      Hold::AvatarViewer => avatar_viewer::ready(),
      #[cfg(x86_desktop)]
      Hold::FavoriteMedia => crate::favorite_media::ready(),
      #[cfg(not(x86_desktop))]
      Hold::FavoriteMedia => false,
      Hold::StreamQuality => stream::ready(),
      Hold::SuperReactions => super_reactions::ready(),
      Hold::HiddenCalls => call_buttons::ready(),
      Hold::HiddenRow(_) => composer::buttons::ids_hooked(),
      Hold::HiddenCount(_) | Hold::CallIdleOff(_) | Hold::NoF1 => true,
   };
   note(owner, &hold, taken);
   if !taken {
      return None;
   }
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The newest hold wins, so its count is the one to show.
   if let Hold::QuickReactions(count) = hold
      && !reactions::set(Some(count))
   {
      return None;
   }
   #[cfg(all(windows, target_arch = "x86_64"))]
   let first_voice_request =
      matches!(hold, Hold::NativeVoiceVolume(_)) && requested_limit(&holds).is_none();
   holds.push(Held {
      id,
      owner: owner.to_owned(),
      hold,
   });
   apply(&holds);
   #[cfg(all(windows, target_arch = "x86_64"))]
   if first_voice_request && crate::voice_native::needs_restart() {
      crate::voice_native::offer_restart();
   }
   drop(holds);
   Some(id)
}

/// Drops the hold [`take`] returned `id` for.
pub fn release(id: u64) {
   drop_where(|held| held.id == id);
}

/// Drops every hold plugin `owner` took.
pub fn forget(owner: &str) {
   drop_where(|held| held.owner == owner);
}

fn drop_where(gone: impl Fn(&Held) -> bool) {
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   let mut reactions_gone = false;
   #[cfg(all(windows, target_arch = "x86_64"))]
   let mut released_voice = false;
   holds.retain(|entry| {
      if !gone(entry) {
         return true;
      }
      match entry.hold {
         Hold::CollapsedChannels => {
            sidebar::collapse(false);
         },
         Hold::StayAfterForward => forward::release(),
         Hold::OpenUnloadedUsers => user_link::release(),
         Hold::ExpandRoles => roles::release(),
         #[cfg(all(target_os = "linux", x86_desktop))]
         Hold::WheelLineHeight => wheel::release(),
         #[cfg(not(all(target_os = "linux", x86_desktop)))]
         Hold::WheelLineHeight => {},
         #[cfg(any(x86_desktop, target_os = "macos"))]
         Hold::Autoscroll => crate::autoscroll::release(),
         #[cfg(not(any(x86_desktop, target_os = "macos")))]
         Hold::Autoscroll => {},
         Hold::HiddenGift => {
            composer::hide_gift(false);
         },
         Hold::Spotify(tweak) => spotify::release(tweak),
         Hold::QuickReactions(_) => reactions_gone = true,
         #[cfg(all(windows, target_arch = "x86_64"))]
         Hold::NativeVoiceVolume(_) => released_voice = true,
         #[cfg(all(windows, target_arch = "x86_64"))]
         Hold::PreserveVoiceVolume => {},
         Hold::AvatarViewer
         | Hold::FavoriteMedia
         | Hold::FolderColumn
         | Hold::HorizontalServers(_)
         | Hold::NoMessageFade
         | Hold::RoleColors(_)
         | Hold::NoDeleteConfirm
         | Hold::NativeTitlebar
         | Hold::CtrlEnterSend
         | Hold::GifPaste
         | Hold::ActiveAccountBadge
         | Hold::ExpandedMessageToolbar
         | Hold::PlainFolders
         | Hold::Folders(_)
         | Hold::StreamQuality
         | Hold::SpotifyPremium
         | Hold::SuperReactions
         | Hold::HiddenCalls
         | Hold::HiddenRow(_)
         | Hold::NoF1
         | Hold::SoundVolume(_)
         | Hold::Sound(..)
         | Hold::IdleTimeout(_)
         | Hold::HiddenCount(_)
         | Hold::CallIdleOff(_) => {},
      }
      false
   });
   #[cfg(all(windows, target_arch = "x86_64"))]
   if released_voice && crate::voice_native::needs_restart() && requested_limit(&holds).is_none() {
      crate::voice_native::cancel_restart();
   }
   if reactions_gone {
      reactions::set(quick_reactions(&holds));
   }
   apply(&holds);
   drop(holds);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn requested_limit(held: &[Held]) -> Option<phoenix_runtime::native_scale::VolumeLimit> {
   // A multiplier change takes its replacement before dropping the old hold.
   held.iter().rev().find_map(|entry| match entry.hold {
      Hold::NativeVoiceVolume(limit) => Some(limit),
      _ => None,
   })
}

fn quick_reactions(held: &[Held]) -> Option<u8> {
   held.iter().rev().find_map(|entry| {
      if let Hold::QuickReactions(count) = entry.hold { Some(count) } else { None }
   })
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn voice_holds(
   held: &[Held],
) -> (Option<phoenix_runtime::native_scale::VolumeLimit>, bool) {
   let requested = requested_limit(held);
   let preserve = held
      .iter()
      .any(|entry| matches!(entry.hold, Hold::PreserveVoiceVolume));
   (requested, preserve)
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn apply_voice(held: &[Held]) {
   let (requested, preserve) = voice_holds(held);
   crate::voice_native::sync_holds(requested, preserve);
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub fn offer_voice_restart_if_needed() {
   let holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   if requested_limit(&holds).is_some() && crate::voice_native::needs_restart() {
      crate::voice_native::offer_restart();
   }
   drop(holds);
}

#[cfg(all(test, windows, target_arch = "x86_64"))]
#[test]
fn replacing_a_limit_preserves_the_restart_request_and_independent_sync() {
   use phoenix_runtime::native_scale::VolumeLimit;

   let native = |id, limit| {
      Held {
         id,
         owner: "volume-booster".into(),
         hold: Hold::NativeVoiceVolume(limit),
      }
   };
   let mut held = vec![native(1, VolumeLimit::DEFAULT)];
   assert_eq!(voice_holds(&held), (Some(VolumeLimit::DEFAULT), false));
   held.push(native(2, VolumeLimit::MAX));
   assert_eq!(voice_holds(&held), (Some(VolumeLimit::MAX), false));
   held.remove(0);
   assert_eq!(requested_limit(&held), Some(VolumeLimit::MAX));
   held.push(Held {
      id:    3,
      owner: "sync".into(),
      hold:  Hold::PreserveVoiceVolume,
   });
   assert_eq!(voice_holds(&held), (Some(VolumeLimit::MAX), true));
   held[0] = native(4, VolumeLimit::STOCK);
   assert_eq!(voice_holds(&held), (Some(VolumeLimit::STOCK), true));
   held.remove(0);
   assert_eq!(requested_limit(&held), None);
   assert_eq!(voice_holds(&held), (None, true));
   held.clear();
   assert_eq!(voice_holds(&held), (None, false));
}

/// Sets the switches that take the whole set of holds at once.
fn apply(held: &[Held]) {
   #[cfg(all(windows, target_arch = "x86_64"))]
   apply_voice(held);
   counts::hide(held.iter().filter_map(|entry| {
      if let Hold::HiddenCount(count) = entry.hold { Some(count) } else { None }
   }));
   call_idle::turn_off(held.iter().filter_map(|entry| {
      if let Hold::CallIdleOff(timer) = entry.hold { Some(timer) } else { None }
   }));
   sound_volume::set(held.iter().filter_map(|entry| {
      if let Hold::SoundVolume(percent) = entry.hold { Some(percent) } else { None }
   }));
   crate::custom_sounds::set(held.iter().filter_map(|entry| {
      match entry.hold {
         Hold::Sound(index, ref clip) => Some((index, clip)),
         _ => None,
      }
   }));
   idle_timeout::set(held.iter().filter_map(|entry| {
      if let Hold::IdleTimeout(minutes) = entry.hold { Some(minutes) } else { None }
   }));
   avatar_viewer::unlock(held.iter().any(|entry| entry.hold == Hold::AvatarViewer));
   crate::folder_column::enable(held.iter().any(|entry| entry.hold == Hold::FolderColumn));
   crate::rail_row::enable(held.iter().rev().find_map(|entry| {
      if let Hold::HorizontalServers(look) = entry.hold {
         Some(look)
      } else {
         None
      }
   }));
   #[cfg(x86_desktop)]
   crate::favorite_media::enable(held.iter().any(|entry| entry.hold == Hold::FavoriteMedia));
   #[cfg(target_os = "linux")]
   crate::titlebar::enable(held.iter().any(|entry| entry.hold == Hold::NativeTitlebar));
   crate::delete_confirm::skip(held.iter().any(|entry| entry.hold == Hold::NoDeleteConfirm));
   #[cfg(x86_desktop)]
   crate::message_fade::enable(held.iter().any(|entry| entry.hold == Hold::NoMessageFade));
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::ctrl_enter::enable(held.iter().any(|entry| entry.hold == Hold::CtrlEnterSend));
   #[cfg(any(x86_desktop, arm64_desktop))]
   crate::gif_paste::enable(held.iter().any(|entry| entry.hold == Hold::GifPaste));
   #[cfg(all(x86_desktop, windows))]
   crate::unread_badge::active::enable(held.iter().any(|h| h.hold == Hold::ActiveAccountBadge));
   #[cfg(all(x86_desktop, windows))]
   crate::message_toolbar::expanded::enable(
      held
         .iter()
         .any(|entry| entry.hold == Hold::ExpandedMessageToolbar),
   );
   crate::folder_toggle::set(held.iter().filter_map(|entry| {
      if let Hold::Folders(act) = entry.hold { Some(act) } else { None }
   }));
   #[cfg(x86_desktop)]
   crate::role_colors::show(held.iter().filter_map(|entry| {
      if let Hold::RoleColors(place) = entry.hold { Some(place) } else { None }
   }));
   folder_icons::show_plain(held.iter().any(|entry| entry.hold == Hold::PlainFolders));
   stream::unlock(held.iter().any(|entry| entry.hold == Hold::StreamQuality));
   phoenix_runtime::discord::premium_spotify(
      held.iter().any(|entry| entry.hold == Hold::SpotifyPremium),
   );
   super_reactions::enable(held.iter().any(|entry| entry.hold == Hold::SuperReactions));
   call_buttons::hide(held.iter().any(|entry| entry.hold == Hold::HiddenCalls));
   composer::hide_rows(held.iter().filter_map(|entry| {
      if let Hold::HiddenRow(row) = entry.hold { Some(row) } else { None }
   }));
   phoenix_ui_desktop::take_f1(held.iter().any(|entry| entry.hold == Hold::NoF1));
}

//! The names of the Phoenix host calls, events and fields phoenix uses. Their
//! numbers change between Discord builds, so the runtime reads them at
//! startup, and CI checks a new build still has every one.

/// A host module's method, named `Module.method`.
#[derive(Clone, Copy)]
pub enum Method {
   NetworkingRequest,
   LinkingOpenUrl,
   SystemOverlayToast,
   ClipboardSetString,
   MediaPickerPick,
   MediaPickerRead,
   MediaPickerRelease,
   TimingSet,
   AppStateSetTheme,
   KeyboardDismiss,
   HapticsPerform,
   UpdatesRestart,
   WebFrameOpen,
   WebSocketClose,
   WebSocketDropEarly,
   WebSocketOpen,
}

impl Method {
   pub const ALL: [Self; 16] = [
      Self::NetworkingRequest,
      Self::LinkingOpenUrl,
      Self::SystemOverlayToast,
      Self::ClipboardSetString,
      Self::MediaPickerPick,
      Self::MediaPickerRead,
      Self::MediaPickerRelease,
      Self::TimingSet,
      Self::AppStateSetTheme,
      Self::KeyboardDismiss,
      Self::HapticsPerform,
      Self::UpdatesRestart,
      Self::WebFrameOpen,
      Self::WebSocketClose,
      Self::WebSocketDropEarly,
      Self::WebSocketOpen,
   ];

   #[must_use]
   pub const fn name(self) -> &'static str {
      match self {
         Self::NetworkingRequest => "Networking.request",
         Self::LinkingOpenUrl => "Linking.openURL",
         Self::SystemOverlayToast => "SystemOverlay.toast",
         Self::ClipboardSetString => "Clipboard.setString",
         Self::MediaPickerPick => "MediaPicker.pick",
         Self::MediaPickerRead => "MediaPicker.read",
         Self::MediaPickerRelease => "MediaPicker.release",
         Self::TimingSet => "Timing.set",
         Self::AppStateSetTheme => "AppState.setTheme",
         Self::KeyboardDismiss => "Keyboard.dismiss",
         Self::HapticsPerform => "Haptics.perform",
         Self::UpdatesRestart => "Updates.restart",
         Self::WebFrameOpen => "WebFrame.open",
         Self::WebSocketClose => "WebSocket.close",
         Self::WebSocketDropEarly => "WebSocket.dropEarly",
         Self::WebSocketOpen => "WebSocket.open",
      }
   }

   #[must_use]
   pub fn module(self) -> &'static str {
      let name = self.name();
      name.split_once('.').map_or(name, |(module, _)| module)
   }
}

/// A host event Phoenix's Java side dispatches to the guest.
#[derive(Clone, Copy)]
pub enum Event {
   Http,
   Picked,
   Read,
   Timer,
   Ws,
   Appearance,
   App,
   Voice,
}

impl Event {
   pub const ALL: [Self; 8] = [
      Self::Http,
      Self::Picked,
      Self::Read,
      Self::Timer,
      Self::Ws,
      Self::Appearance,
      Self::App,
      Self::Voice,
   ];

   #[must_use]
   pub const fn name(self) -> &'static str {
      match self {
         Self::Http => "@http",
         Self::Picked => "@picked",
         Self::Read => "@read",
         Self::Timer => "@timer",
         Self::Ws => "@ws",
         Self::Appearance => "@appearance",
         Self::App => "@app",
         Self::Voice => "@voice",
      }
   }
}

/// A field of a host call's or event's arguments.
#[derive(Clone, Copy)]
pub enum Field {
   Id,
   Error,
   Method,
   Url,
   Headers,
   Status,
   Text,
   Kind,
   Type,
   Max,
   Extensions,
   Files,
   Handle,
   Handles,
   Name,
   Size,
   Denied,
   Delay,
   Dark,
   Surface,
   TextDefault,
   TextMuted,
   Ripple,
   Danger,
   Background,
   WindowBackground,
   LightBarIcons,
   StatusBarLight,
   FrameScript,
   FrameScriptOrigins,
   Event,
   State,
   PositionMs,
   DurationMs,
}

impl Field {
   pub const ALL: [Self; 34] = [
      Self::Id,
      Self::Error,
      Self::Method,
      Self::Url,
      Self::Headers,
      Self::Status,
      Self::Text,
      Self::Kind,
      Self::Type,
      Self::Max,
      Self::Extensions,
      Self::Files,
      Self::Handle,
      Self::Handles,
      Self::Name,
      Self::Size,
      Self::Denied,
      Self::Delay,
      Self::Dark,
      Self::Surface,
      Self::TextDefault,
      Self::TextMuted,
      Self::Ripple,
      Self::Danger,
      Self::Background,
      Self::WindowBackground,
      Self::LightBarIcons,
      Self::StatusBarLight,
      Self::FrameScript,
      Self::FrameScriptOrigins,
      Self::Event,
      Self::State,
      Self::PositionMs,
      Self::DurationMs,
   ];

   #[must_use]
   pub const fn name(self) -> &'static str {
      match self {
         Self::Id => "id",
         Self::Error => "error",
         Self::Method => "method",
         Self::Url => "url",
         Self::Headers => "headers",
         Self::Status => "status",
         Self::Text => "text",
         Self::Kind => "kind",
         Self::Type => "type",
         Self::Max => "max",
         Self::Extensions => "extensions",
         Self::Files => "files",
         Self::Handle => "handle",
         Self::Handles => "handles",
         Self::Name => "name",
         Self::Size => "size",
         Self::Denied => "denied",
         Self::Delay => "delay",
         Self::Dark => "dark",
         Self::Surface => "surface",
         Self::TextDefault => "textDefault",
         Self::TextMuted => "textMuted",
         Self::Ripple => "ripple",
         Self::Danger => "danger",
         Self::Background => "background",
         Self::WindowBackground => "windowBackground",
         Self::LightBarIcons => "lightBarIcons",
         Self::StatusBarLight => "statusBarLight",
         Self::FrameScript => "frameScript",
         Self::FrameScriptOrigins => "frameScriptOrigins",
         Self::Event => "event",
         Self::State => "state",
         Self::PositionMs => "positionMs",
         Self::DurationMs => "durationMs",
      }
   }
}

/// A host module whose calls phoenix matches by module number alone.
#[derive(Clone, Copy)]
pub enum Module {
   Haptics,
   MediaPicker,
}

impl Module {
   pub const ALL: [Self; 2] = [Self::Haptics, Self::MediaPicker];

   #[must_use]
   pub const fn name(self) -> &'static str {
      match self {
         Self::Haptics => "Haptics",
         Self::MediaPicker => "MediaPicker",
      }
   }
}

/// Every name, laid out as the module and method of each [`Method`], then each
/// [`Event`], then each [`Field`], then each [`Module`].
#[must_use]
pub fn all() -> Vec<&'static str> {
   let mut names = Vec::new();
   for method in Method::ALL {
      names.extend([method.module(), method.name()]);
   }
   names.extend(Event::ALL.map(Event::name));
   names.extend(Field::ALL.map(Field::name));
   names.extend(Module::ALL.map(Module::name));
   names
}

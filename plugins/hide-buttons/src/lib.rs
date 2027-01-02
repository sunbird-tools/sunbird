//! Hides extra buttons and tabs in the server list, message box, message
//! context menus and profile.

#[derive(sunbird_sdk::Settings)]
#[expect(dead_code, reason = "the host reads these switches and headings itself")]
struct Options {
   #[setting(key = "serverListHeading", title = "Server list")]
   server_list_heading:   (),
   #[setting(
      key = "discover",
      title = "Hide Discover",
      description = "Remove the Discover row from the server list",
      default = true,
      hide = "rail.discover"
   )]
   discover:              bool,
   #[setting(key = "messageBoxHeading", title = "Message box")]
   message_box_heading:   (),
   #[setting(
      key = "composerApps",
      title = "Hide Apps",
      description = "Remove the Apps button beside the message box",
      default = true,
      hide = "composer.apps"
   )]
   composer_apps:         bool,
   #[setting(
      key = "emoji",
      title = "Hide Emoji",
      description = "Remove the Emoji button beside the message box",
      default = true,
      hide = "composer.emoji"
   )]
   emoji:                 bool,
   #[setting(
      key = "stickers",
      title = "Hide Stickers",
      description = "Remove the Stickers button beside the message box",
      default = true,
      hide = "composer.stickers"
   )]
   stickers:              bool,
   #[setting(
      key = "gifs",
      title = "Hide GIFs",
      description = "Remove the GIF button beside the message box",
      default = true,
      hide = "composer.gifs"
   )]
   gifs:                  bool,
   #[setting(key = "messageMenusHeading", title = "Message context menus")]
   message_menus_heading: (),
   #[setting(
      key = "speakMessage",
      title = "Hide Speak Message",
      description = "Remove Speak Message from the right-click and more message menus",
      default = true,
      hide = "message.menu.tts"
   )]
   speak_message:         bool,
   #[setting(
      key = "messageApps",
      title = "Hide Apps",
      description = "Remove Apps from the right-click and more message menus",
      default = true,
      hide = "message.menu.apps"
   )]
   message_apps:          bool,
   #[setting(
      key = "shareLink",
      title = "Hide Share Link",
      description = "Remove Share Link from the right-click and more message menus",
      default = true,
      hide = "message.menu.share-link"
   )]
   share_link:            bool,
   #[setting(key = "profileHeading", title = "Profile")]
   profile_heading:       (),
   #[setting(
      key = "profileWishlist",
      title = "Hide Wishlist tab",
      description = "Remove the Wishlist tab from profiles",
      default = true,
      hide = "profile.wishlist"
   )]
   profile_wishlist:      bool,
   #[setting(
      key = "profileStyles",
      title = "Hide Nitro sidebar",
      description = "Remove the Nitro profile styles sidebar and its collapsed button from your profile",
      default = true,
      hide = "profile.styles"
   )]
   profile_styles:        bool,
   #[setting(
      key = "profileShop",
      title = "Hide Shop button",
      description = "Remove the Shop button from your profile",
      default = true,
      hide = "profile.shop"
   )]
   profile_shop:          bool,
}

struct HideButtons;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Hides extra buttons and tabs in the server list, message box, message context menus and profile",
   version: "0.1.0",
   author: "lake",
   min_sunbird: "2026.12.29.0304",
)]
impl Plugin for HideButtons {}

//! Blocks ads in YouTube embeds and plays embeds YouTube keeps off other
//! sites, like Vencord's BetterYouTubeEmbeds.

use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::Tweak;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "block-ads",
      title = "Block ads",
      description = "Plays YouTube embeds without their ads. A video may take a few seconds to \
                     start",
      default = true
   )]
   block_ads:   bool,
   #[setting(
      key = "fix-blocked",
      title = "Play blocked videos",
      description = "Reopens a video YouTube won't play outside its site, like many music videos, \
                     from youtube-nocookie.com",
      default = true
   )]
   fix_blocked: bool,
}

thread_local! {
   static HELD: RefCell<Vec<(Tweak, Held)>> = const { RefCell::new(Vec::new()) };
}

fn sync(options: &Options) {
   let wanted: Vec<Tweak> = [
      (options.block_ads, Tweak::YoutubeEmbedAds),
      (options.fix_blocked, Tweak::YoutubeEmbedUnblock),
   ]
   .into_iter()
   .filter_map(|(on, tweak)| on.then_some(tweak))
   .collect();

   HELD.with_borrow_mut(|held| {
      held.retain(|(tweak, _)| wanted.contains(tweak));
      for tweak in wanted {
         if held.iter().any(|(known, _)| *known == tweak) {
            continue;
         }
         match take(tweak.name()) {
            Ok(handle) => held.push((tweak, handle)),
            Err(err) => write(Level::Info, &format!("{}: {}", tweak.name(), err.name())),
         }
      }
   });
}

struct BetterYoutubeEmbeds;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [],
   description: "Blocks ads in YouTube embeds and plays videos YouTube keeps off other sites",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for BetterYoutubeEmbeds {
   async fn init() -> Result<(), String> {
      sync(&Options::load());
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      sync(&options);
   }
}

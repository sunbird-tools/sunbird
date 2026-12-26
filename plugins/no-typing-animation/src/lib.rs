//! Keeps the typing dots still, and shows them for everyone. People with Nitro
//! can pick emojis and words of their own, which come with the event that says
//! they are typing. Discord draws its dots for an event without them.

use std::cell::RefCell;

use exports::sunbird::plugin::rewrite_handler::Verdict;
use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
   },
   log::{
      Level,
      write,
   },
   rewrite::intercept,
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::{
   Event,
   Tweak,
};

const STYLE: &str = "typing_indicator_style";

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "defaultDots",
      title = "Default dots for everyone",
      description = "Show Discord's own dots and \"is typing...\" in place of the emojis and words people pick",
      default = true
   )]
   default_dots: bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Typing,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
   static TYPING: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

struct NoTypingAnimation;

#[sunbird_sdk::plugin(
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [rewrite],
   description: "Keeps the typing dots still, and shows them in place of people's custom typing \
                 emojis",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   tags: Hook,
)]
impl Plugin for NoTypingAnimation {
   async fn init() -> Result<(), String> {
      match take(Tweak::NoAnimationTypingDots.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("typing dots keep pulsing here: {}", err.name()),
            );
         },
      }
      let typing = intercept(Hook::Typing.into(), Event::TypingStart.name(), Filter {
         channel: None,
         guild:   None,
         author:  None,
      })?;
      TYPING.set(Some(typing));
      Ok(())
   }

   fn rewrite(_tag: Hook, payload: &Payload) -> Verdict {
      if Options::load().default_dots {
         payload.json().remove(STYLE);
      }
      Verdict::Keep
   }
}

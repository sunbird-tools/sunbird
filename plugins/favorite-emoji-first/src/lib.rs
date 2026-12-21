use std::cell::RefCell;

use sunbird::plugin::{
   discord::{
      FavoritesError,
      favorite_emojis,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      sleep,
   },
   log::{
      Level,
      write,
   },
   ui::{
      FavoriteEmojis,
      set_favorite_emojis,
   },
};
use sunbird_sdk::Event;

#[derive(Default)]
struct Held {
   favorites:     Option<FavoriteEmojis>,
   subscriptions: Vec<Subscription>,
   /// How many refreshes have started, so only the latest applies.
   refreshes:     u64,
}

thread_local! {
   static HELD: RefCell<Held> = RefCell::new(Held::default());
}

/// Fetches the account's favorite emoji from Discord and puts them first.
/// Returns whether the settings could be read or a newer read is in flight.
async fn refresh() -> bool {
   let started = HELD.with_borrow_mut(|held| {
      held.refreshes += 1;
      held.refreshes
   });
   let emojis = match favorite_emojis().await {
      Ok(emojis) => emojis,
      Err(FavoritesError::NoSessionYet) => {
         return HELD.with_borrow(|held| held.refreshes != started);
      },
      Err(err) => {
         if HELD.with_borrow(|held| held.refreshes == started) {
            let why = match err {
               FavoritesError::NoSessionYet => "Discord is not signed in yet",
               FavoritesError::Network => "Discord's settings could not be fetched",
               FavoritesError::Unreadable => "Discord's favorites did not decode",
            };
            write(Level::Warn, &format!("favorite emojis: {why}"));
         }
         return true;
      },
   };
   HELD.with_borrow_mut(|held| {
      if held.refreshes != started {
         return;
      }
      held.favorites = None;
      if !emojis.is_empty() {
         match set_favorite_emojis(&emojis) {
            Ok(favorites) => held.favorites = Some(favorites),
            Err(err) => {
               write(
                  Level::Warn,
                  &format!("favorite emojis were refused: {}", err.name()),
               );
            },
         }
      }
   });
   true
}

/// Waits for Discord's session to be ready, up to a minute, then fetches the
/// favorites.
async fn wait_for_session() {
   for _ in 0..120 {
      sleep(500).await;
      if refresh().await {
         return;
      }
   }
   write(
      Level::Warn,
      "favorite emojis: Discord was not signed in after a minute",
   );
}

struct FavoriteEmojiFirst;

#[sunbird_sdk::plugin(
   grants: [gateway, discord_read],
   description: "Puts your favorite emoji first in the emoji autocomplete",
   version: "0.1.0",
   author: "Lia Milenakos",
   platform: "desktop",
   min_sunbird: "2026.12.21.1347",
)]
impl Plugin for FavoriteEmojiFirst {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let subscriptions = [Event::Ready, Event::UserSettingsProtoUpdate]
         .into_iter()
         .filter_map(|event| {
            subscribe(0, event.name(), all)
               .map_err(|err| {
                  write(
                     Level::Warn,
                     &format!("no favorite emoji refresh on {}: {}", event.name(), err.name()),
                  );
               })
               .ok()
         })
         .collect();
      HELD.with_borrow_mut(|held| held.subscriptions = subscriptions);
      if !refresh().await {
         defer(0, 0);
      }
      Ok(())
   }

   async fn gateway_event(_tag: u32, _payload: &Payload) {
      if !refresh().await {
         defer(0, 0);
      }
   }

   async fn deferred(_tag: u32, _id: u64) {
      wait_for_session().await;
   }
}

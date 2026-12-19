use plugin_harness::{
   App,
   scenario,
};
use serde_json::{
   Value,
   json,
};

const PLAYING_NOW: &str = "https://api.listenbrainz.org/1/user/listener/playing-now";
const LASTFM_API: &str = "https://ws.audioscrobbler.com/2.0/";
const LASTFM_TRACK_URL: &str = "https://www.last.fm/music/Test+Artist/_/Test+Song";
const LASTFM_ARTIST_URL: &str = "https://www.last.fm/music/Test%20Artist";
const LASTFM_ALBUM_URL: &str = "https://www.last.fm/music/Test%20Artist/Test%20Album";
const RECORDING: &str = "11111111-1111-1111-1111-111111111111";
const RELEASE: &str = "22222222-2222-2222-2222-222222222222";
const ARTIST: &str = "33333333-3333-3333-3333-333333333333";
const COVER: &str = "https://coverartarchive.org/release/22222222-2222-2222-2222-222222222222";
const COVER_URL: &str = "https://archive.org/download/cover.jpg";

fn answer(app: &App, playing: bool) {
   let listens = if playing {
      json!([{
         "playing_now": true,
         "track_metadata": {
            "track_name": "Test Song",
            "artist_name": "Test Artist",
            "release_name": "Test Album",
            "additional_info": {
               "recording_mbid": RECORDING,
               "release_mbid": RELEASE,
               "artist_mbids": [ARTIST],
            },
         },
      }])
   } else {
      json!([])
   };
   app.web(
      PLAYING_NOW,
      200,
      &json!({ "payload": { "listens": listens } }),
   );
}

fn wait_for_song(app: &App, before: usize) {
   app.wait_for_activity(|activities| {
      activities.len() > before
         && matches!(activities.last(), Some(Some(activity)) if activity["details"] == "Test Song")
   });
}

fn listen(app: &App) {
   answer(app, true);
   app.web(
      COVER,
      200,
      &json!({
         "images": [{ "thumbnails": { "large": COVER_URL } }],
      }),
   );
   app.setting("backend").pick("listenbrainz");
   app.setting("shareUsername").switch(true);
   let before = app.activities().len();
   app.setting("username").text("listener");
   wait_for_song(app, before);
}

fn last_activity(app: &App) -> Value {
   app.activities()
      .last()
      .expect("the plugin set an activity")
      .clone()
      .expect("an activity, not a clear")
}

scenario!(shows_the_listenbrainz_track_as_an_activity, |app| {
   listen(app);

   let activity = last_activity(app);
   assert_eq!(activity["name"], "some music");
   assert_eq!(activity["type"], 0);
   assert_eq!(activity["details"], "Test Song");
   assert_eq!(activity["state"], "Test Artist");
   assert_eq!(activity["status_display_type"], 1);
   assert_eq!(
      activity["details_url"],
      format!("https://listenbrainz.org/track/{RECORDING}")
   );
   assert_eq!(
      activity["state_url"],
      format!("https://listenbrainz.org/artist/{ARTIST}")
   );
   assert_eq!(activity["assets"]["large_image"], COVER_URL);
   assert_eq!(activity["assets"]["large_text"], "Test Album");
   assert_eq!(
      activity["assets"]["large_url"],
      format!("https://listenbrainz.org/release/{RELEASE}")
   );
   assert_eq!(activity["assets"]["small_image"], "listenbrainz-small");
   assert_eq!(activity["assets"]["small_text"], "listenbrainz");
   assert_eq!(
      activity["buttons"],
      json!([{
         "label": "ListenBrainz Profile",
         "url": "https://listenbrainz.org/user/listener",
      }])
   );
   assert_eq!(activity["flags"], 1);
});

scenario!(shows_the_lastfm_track_as_an_activity, |app| {
   app.web(
      LASTFM_API,
      200,
      &json!({
         "recenttracks": {
            "track": [{
               "@attr": { "nowplaying": "true" },
               "name": "Test Song",
               "artist": { "#text": "Test Artist" },
               "album": { "#text": "Test Album" },
               "url": LASTFM_TRACK_URL,
               "image": [
                  { "size": "small", "#text": "https://img.example/small.jpg" },
                  { "size": "large", "#text": "https://img.example/cover.jpg" },
               ],
            }],
         },
      }),
   );
   app.setting("backend").pick("lastfm");
   app.setting("apiKey").text("test-api-key");
   app.setting("shareUsername").switch(true);
   let before = app.activities().len();
   app.setting("username").text("listener");
   wait_for_song(app, before);

   let activity = last_activity(app);
   assert_eq!(activity["name"], "some music");
   assert_eq!(activity["details"], "Test Song");
   assert_eq!(activity["state"], "Test Artist");
   assert_eq!(activity["details_url"], LASTFM_TRACK_URL);
   assert_eq!(activity["state_url"], LASTFM_ARTIST_URL);
   assert_eq!(
      activity["assets"]["large_image"],
      "https://img.example/cover.jpg"
   );
   assert_eq!(activity["assets"]["large_text"], "Test Album");
   assert_eq!(activity["assets"]["large_url"], LASTFM_ALBUM_URL);
   assert_eq!(activity["assets"]["small_image"], "lastfm-small");
   assert_eq!(activity["assets"]["small_text"], "lastfm");
   assert_eq!(
      activity["buttons"],
      json!([{
         "label": "Last.fm Profile",
         "url": "https://www.last.fm/user/listener",
      }])
   );
});

scenario!(clears_the_activity_when_nothing_is_playing, |app| {
   listen(app);
   assert!(last_activity(app).is_object());

   let before = app.activities().len();
   answer(app, false);
   app.setting("clickableLinks").switch(false);
   app.wait_for_activity(|activities| {
      activities.len() > before && activities.last() == Some(&None)
   });

   assert_eq!(app.activities().last(), Some(&None));
   assert!(
      app.trace()
         .iter()
         .any(|line| line.starts_with("set_activity ") && line.ends_with(" null"))
   );
});

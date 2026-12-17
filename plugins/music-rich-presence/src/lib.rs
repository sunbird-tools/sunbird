//! Shows the song you are playing on Last.fm or ListenBrainz as rich presence
//! on your Discord profile, through Discord's local RPC server.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::BTreeMap,
};

use sunbird::plugin::{
   discord_write::set_activity,
   host::{
      defer,
      now,
      sleep,
   },
   http::{
      Method as HttpMethod,
      Request as HttpRequest,
      fetch,
   },
   json::{
      Kind as JsonKind,
      Value,
   },
   log::{
      Level,
      write,
   },
};
use sunbird_sdk::url_encode;

/// The Last.fm and ListenBrainz rich presence application on Discord.
const DISCORD_APP_ID: u64 = 1_108_588_077_900_898_414;
const LASTFM_BASE: &str = "https://www.last.fm";
const LASTFM_API: &str = "https://ws.audioscrobbler.com/2.0/";
const LASTFM_PLACEHOLDER_IMAGE_HASH: &str = "2a96cbd8b46e442fc41c2b86b821562f";
const LISTENBRAINZ_BASE: &str = "https://listenbrainz.org";
const LISTENBRAINZ_API: &str = "https://api.listenbrainz.org";
const COVER_ART_ARCHIVE: &str = "https://coverartarchive.org";
const MUSICBRAINZ: &str = "https://musicbrainz.org";
const USER_AGENT: &str = "SunbirdMusicRichPresence/1.0 (https://sunbird.tools)";
const POLL_MS: u64 = 16_000;
/// Host `sleep` caps one call at one hour; short slices also let a settings
/// change take effect without waiting out the whole poll interval.
const SLEEP_SLICE_MS: u32 = 1_000;
const CACHE_TTL_MS: u64 = 15 * 60 * 1_000;
const MAX_CACHE_ENTRIES: usize = 256;
const STATUS_NAME_UNITS: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Backend {
   #[choice(value = "lastfm", label = "Last.fm")]
   Lastfm,
   #[choice(value = "listenbrainz", label = "ListenBrainz")]
   Listenbrainz,
   #[choice(
      value = "listenbrainz-compatible",
      label = "ListenBrainz compatible (self-hosted)"
   )]
   ListenbrainzCompatible,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum StatusDisplayType {
   #[choice(value = "off", label = "Don't show (shows generic listening message)")]
   Off,
   #[choice(value = "artist", label = "Show artist name")]
   Artist,
   #[choice(value = "track", label = "Show track name")]
   Track,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum NameFormat {
   #[choice(value = "status-name", label = "Use custom status name")]
   StatusName,
   #[choice(
      value = "service-name",
      label = "Use music service name (falls back to custom status text)"
   )]
   ServiceName,
   #[choice(value = "artist-first", label = "Use format 'artist - song'")]
   ArtistFirst,
   #[choice(value = "song-first", label = "Use format 'song - artist'")]
   SongFirst,
   #[choice(value = "artist", label = "Use artist name only")]
   ArtistOnly,
   #[choice(value = "song", label = "Use song name only")]
   SongOnly,
   #[choice(
      value = "album",
      label = "Use album name (falls back to custom status text if song has no album)"
   )]
   AlbumName,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum MissingArt {
   #[choice(value = "logo", label = "Use large scrobbler logo")]
   Logo,
   #[choice(value = "placeholder", label = "Use generic placeholder")]
   Placeholder,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "backend",
      title = "Scrobbler",
      description = "Which service to read your currently playing track from",
      default = Backend::Lastfm
   )]
   backend:               Backend,
   #[setting(
      key = "apiKey",
      title = "Last.fm API key (optional)",
      description = "Your own Last.fm API key, or an API key from another Last.fm app. Without \
                     one, the plugin reads your public Last.fm page instead",
      default = "",
      secret
   )]
   api_key:               String,
   #[setting(
      key = "username",
      title = "Username",
      description = "Your Last.fm or ListenBrainz username",
      default = ""
   )]
   username:              String,
   #[setting(
      key = "instanceBaseURL",
      title = "ListenBrainz instance base URL",
      description = "For a self-hosted ListenBrainz instance, like https://example.org",
      default = ""
   )]
   instance_base_url:     String,
   #[setting(
      key = "instanceAPIBaseURL",
      title = "ListenBrainz API base URL",
      description = "API base URL of the self-hosted ListenBrainz instance, like https://api.example.org",
      default = ""
   )]
   instance_api_base_url: String,
   #[setting(
      key = "shareUsername",
      title = "Show profile link",
      description = "Add a button linking to your scrobbler profile",
      default = false
   )]
   share_username:        bool,
   #[setting(
      key = "clickableLinks",
      title = "Clickable links",
      description = "Make the track, artist and album names clickable links",
      default = true
   )]
   clickable_links:       bool,
   #[setting(
      key = "statusName",
      title = "Custom status text",
      description = "Used in the status name; supports {artist}, {album} and {title}",
      default = "some music"
   )]
   status_name:           String,
   #[setting(
      key = "statusDisplayType",
      title = "Show in member list",
      description = "What the member list shows under your name while listening",
      default = StatusDisplayType::Artist
   )]
   status_display_type:   StatusDisplayType,
   #[setting(
      key = "nameFormat",
      title = "Status name format",
      description = "How the song and artist are shown in the activity name",
      default = NameFormat::StatusName
   )]
   name_format:           NameFormat,
   #[setting(
      key = "useListeningStatus",
      title = "Use \"Listening to\" status",
      description = "Show \"Listening to\" instead of \"Playing\"",
      default = false
   )]
   use_listening_status:  bool,
   #[setting(
      key = "missingArt",
      title = "When album art is missing",
      description = "Which image to show when the track has no album cover",
      default = MissingArt::Logo
   )]
   missing_art:           MissingArt,
   #[setting(
      key = "showLogo",
      title = "Show scrobbler logo",
      description = "Show the scrobbler service logo beside the album cover",
      default = true
   )]
   show_logo:             bool,
   #[setting(
      key = "showAlbumCover",
      title = "Show album cover",
      description = "Show album art. Turning this off uses the missing art setting",
      default = true
   )]
   show_album_cover:      bool,
}

#[derive(Clone)]
struct Track {
   name:         String,
   album:        Option<String>,
   artist:       String,
   track_url:    Option<String>,
   artist_url:   Option<String>,
   album_url:    Option<String>,
   image_url:    Option<String>,
   service_name: Option<String>,
}

#[derive(Clone, Default)]
struct Meta {
   image_url:  Option<String>,
   track_url:  Option<String>,
   album_url:  Option<String>,
   artist_url: Option<String>,
   album:      Option<String>,
}

#[derive(Clone, Default)]
struct CachedMeta {
   track_url:        Option<String>,
   album_url:        Option<String>,
   artist_url:       Option<String>,
   album:            Option<String>,
   release_id:       Option<String>,
   release_group_id: Option<String>,
}

#[derive(Clone)]
enum CachedMetaStatus {
   Found(CachedMeta),
   Missing,
}

#[derive(Clone)]
enum CachedCover {
   Missing,
   Found(String),
}

enum CoverLookup {
   Found(String),
   Missing,
   Failed,
}

struct Lookup {
   recording_id:     String,
   artist_id:        Option<String>,
   release_id:       Option<String>,
   release_group_id: Option<String>,
   release_title:    Option<String>,
}

enum LookupResult {
   Found(Lookup),
   Missing,
   Failed,
}

#[derive(Default)]
struct Caches {
   cover_art: BTreeMap<String, (u64, CachedCover)>,
   metadata:  BTreeMap<String, (u64, CachedMetaStatus)>,
}

thread_local! {
   static REFRESH: Cell<bool> = const { Cell::new(false) };
   static SHOWN: Cell<bool> = const { Cell::new(false) };
   static GENERATION: Cell<u64> = const { Cell::new(0) };
   static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
   static LAST_CLEAR_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
   static UNUSABLE_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
   static CACHES: RefCell<Caches> = RefCell::default();
}

struct MusicRichPresence;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [discord_write, http],
   description: "Shows the song you are playing on Last.fm or ListenBrainz as rich presence (Desktop)",
   version: "1.0.0",
   author: "lake",
   platform: "desktop",
   // The first loader with the set-activity WIT function; 0.8.5 predates it.
   min_sunbird: "2026.12.17.1328",
)]
impl Plugin for MusicRichPresence {
   async fn init() -> Result<(), String> {
      defer(0, 0);
      Ok(())
   }

   async fn deferred(_tag: u32, _id: u64) {
      loop {
         REFRESH.set(false);
         refresh().await;
         let mut remaining = POLL_MS;
         loop {
            if REFRESH.get() || remaining == 0 {
               break;
            }
            let slice =
               u32::try_from(remaining.min(u64::from(SLEEP_SLICE_MS))).unwrap_or(SLEEP_SLICE_MS);
            sleep(slice).await;
            remaining = remaining.saturating_sub(u64::from(slice));
         }
      }
   }

   async fn setting_changed(_key: OptionsKey, _settings: Options) {
      GENERATION.set(GENERATION.get().wrapping_add(1));
      CACHES.with_borrow_mut(|caches| {
         caches.cover_art.clear();
         caches.metadata.clear();
      });
      REFRESH.set(true);
   }
}

async fn refresh() {
   let generation = GENERATION.get();
   let options = Options::load();
   let result = current_activity(&options, generation).await;
   if generation != GENERATION.get() {
      return;
   }
   match result {
      Ok(Some(activity)) => {
         match set_activity(DISCORD_APP_ID, Some(activity)).await {
            Ok(()) => {
               SHOWN.set(true);
               clear_error();
               clear_clear_error();
            },
            Err(err) => report_error(format!("Discord did not take the activity: {err}")),
         }
      },
      Ok(None) => {
         if clear_presence().await {
            clear_error();
         }
      },
      Err(message) => {
         report_error(message);
         let _ = clear_presence().await;
      },
   }
   // Settings can change while the RPC is in flight; reconcile immediately
   // rather than leaving the old activity until the next poll interval.
   if generation != GENERATION.get() {
      REFRESH.set(true);
   }
}

async fn clear_presence() -> bool {
   if !SHOWN.get() {
      clear_clear_error();
      return true;
   }
   match set_activity(DISCORD_APP_ID, None).await {
      Ok(()) => {
         SHOWN.set(false);
         clear_clear_error();
         true
      },
      Err(err) => {
         report_clear_error(format!("Discord did not clear the activity: {err}"));
         false
      },
   }
}

fn report_error(message: String) {
   LAST_ERROR.with_borrow_mut(|last| {
      if last.as_deref() != Some(message.as_str()) {
         write(Level::Warn, &format!("[Music Rich Presence] {message}"));
         *last = Some(message);
      }
   });
}

fn clear_error() {
   LAST_ERROR.with_borrow_mut(|last| *last = None);
}

fn report_clear_error(message: String) {
   LAST_CLEAR_ERROR.with_borrow_mut(|last| {
      if last.as_deref() != Some(message.as_str()) {
         write(Level::Warn, &format!("[Music Rich Presence] {message}"));
         *last = Some(message);
      }
   });
}

fn clear_clear_error() {
   LAST_CLEAR_ERROR.with_borrow_mut(|last| *last = None);
}

async fn current_activity(options: &Options, generation: u64) -> Result<Option<String>, String> {
   let username = options.username.trim();
   if username.is_empty() {
      return Ok(None);
   }
   let track = match options.backend {
      Backend::Lastfm => fetch_lastfm(username, &options.api_key, generation).await?,
      Backend::Listenbrainz | Backend::ListenbrainzCompatible => {
         let (base, api) = listenbrainz_urls(options)?;
         fetch_listenbrainz(username, &base, &api, generation).await?
      },
   };
   Ok(track.map(|track| build_activity(options, username, &track)))
}

fn listenbrainz_base(options: &Options) -> String {
   if options.backend == Backend::ListenbrainzCompatible {
      options
         .instance_base_url
         .trim()
         .trim_end_matches('/')
         .to_owned()
   } else {
      LISTENBRAINZ_BASE.to_owned()
   }
}

fn listenbrainz_urls(options: &Options) -> Result<(String, String), String> {
   match options.backend {
      Backend::ListenbrainzCompatible => {
         let base = listenbrainz_base(options);
         let api = options
            .instance_api_base_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
         if !valid_web_url(&base) || !valid_web_url(&api) {
            return Err(
               "Set both the ListenBrainz instance base URL and API base URL to http(s) URLs"
                  .to_owned(),
            );
         }
         Ok((base, api))
      },
      _ => Ok((LISTENBRAINZ_BASE.to_owned(), LISTENBRAINZ_API.to_owned())),
   }
}

fn valid_web_url(url: &str) -> bool {
   ["https://", "http://"].iter().any(|scheme| {
      url.strip_prefix(scheme).is_some_and(|rest| {
         !rest.is_empty() && !rest.starts_with('/') && !rest.contains('?') && !rest.contains('#')
      })
   })
}

// Activity JSON

#[derive(sunbird_sdk::ToJson)]
struct Activity {
   name:                String,
   #[json(rename = "type")]
   activity_type:       u32,
   details:             String,
   state:               String,
   status_display_type: u32,
   #[json(skip_if_none)]
   details_url:         Option<String>,
   #[json(skip_if_none)]
   state_url:           Option<String>,
   assets:              Assets,
   #[json(skip_if_none)]
   buttons:             Option<Vec<ActivityButton>>,
   flags:               u32,
}

#[derive(sunbird_sdk::ToJson)]
struct Assets {
   #[json(skip_if_none)]
   large_image: Option<String>,
   #[json(skip_if_none)]
   large_text:  Option<String>,
   #[json(skip_if_none)]
   large_url:   Option<String>,
   #[json(skip_if_none)]
   small_image: Option<String>,
   #[json(skip_if_none)]
   small_text:  Option<String>,
}

#[derive(sunbird_sdk::ToJson)]
struct ActivityButton {
   label: String,
   url:   String,
}

fn build_activity(options: &Options, username: &str, track: &Track) -> String {
   let (backend_id, backend_name) = match options.backend {
      Backend::Lastfm => ("lastfm", "Last.fm"),
      Backend::Listenbrainz | Backend::ListenbrainzCompatible => ("listenbrainz", "ListenBrainz"),
   };
   let image = if options.show_album_cover {
      track
         .image_url
         .as_deref()
         .filter(|url| !url.contains(LASTFM_PLACEHOLDER_IMAGE_HASH))
         .and_then(secure_url)
   } else {
      None
   };
   let placeholder = options.missing_art == MissingArt::Placeholder;
   let use_small_logo = options.show_logo && (image.is_some() || placeholder);
   let large_image = match &image {
      Some(url) => url.clone(),
      None if placeholder => "placeholder".to_owned(),
      None => format!("{backend_id}-large"),
   };
   let small_image = use_small_logo.then(|| format!("{backend_id}-small"));
   let small_text = use_small_logo.then(|| backend_id.to_owned());

   let status_name = match options.name_format {
      NameFormat::ArtistFirst => format!("{} - {}", track.artist.trim(), track.name.trim()),
      NameFormat::SongFirst => format!("{} - {}", track.name.trim(), track.artist.trim()),
      NameFormat::ArtistOnly => track.artist.trim().to_owned(),
      NameFormat::SongOnly => track.name.trim().to_owned(),
      NameFormat::AlbumName => {
         track
            .album
            .as_deref()
            .map(str::trim)
            .filter(|album| !album.is_empty())
            .map_or_else(|| fill_template(&options.status_name, track), str::to_owned)
      },
      NameFormat::ServiceName => {
         track
            .service_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| fill_template(&options.status_name, track), str::to_owned)
      },
      NameFormat::StatusName => fill_template(&options.status_name, track),
   };
   let status_name = fit_status_name(&status_name);

   let status_display_type = match options.status_display_type {
      StatusDisplayType::Off => 0,
      StatusDisplayType::Artist => 1,
      StatusDisplayType::Track => 2,
   };
   let activity_type = if options.use_listening_status { 2 } else { 0 };
   let album_text = track.album.as_deref().and_then(asset_text);
   let album_has_text = album_text.is_some();

   let mut buttons = Vec::new();
   if options.share_username {
      let base = if options.backend == Backend::Lastfm {
         LASTFM_BASE.to_owned()
      } else {
         listenbrainz_base(options)
      };
      buttons.push(ActivityButton {
         label: truncate_utf16(&format!("{backend_name} Profile"), 32),
         url:   format!("{base}/user/{}", url_encode(username)),
      });
   }

   let clickable = options.clickable_links;
   let details_url = clickable
      .then(|| track.track_url.clone())
      .flatten()
      .filter(|url| !url.is_empty());
   let state_url = clickable
      .then(|| track.artist_url.clone())
      .flatten()
      .filter(|url| !url.is_empty());
   let large_url = (clickable && album_has_text)
      .then(|| track.album_url.clone())
      .flatten()
      .filter(|url| !url.is_empty());

   Activity {
      name: status_name,
      activity_type,
      details: required_text(&track.name, "Unknown"),
      state: required_text(&track.artist, "Unknown"),
      status_display_type,
      details_url,
      state_url,
      assets: Assets {
         large_image: Some(large_image),
         large_text: album_text,
         large_url,
         small_image,
         small_text,
      },
      buttons: (!buttons.is_empty()).then_some(buttons),
      flags: 1,
   }
   .to_json()
}

struct BoundedName {
   out:           String,
   pending:       String,
   pending_units: usize,
   units:         usize,
   started:       bool,
   full:          bool,
}

impl BoundedName {
   fn new(template_len: usize) -> Self {
      Self {
         out:           String::with_capacity(template_len.min(STATUS_NAME_UNITS * 4)),
         pending:       String::new(),
         pending_units: 0,
         units:         0,
         started:       false,
         full:          false,
      }
   }

   fn push_str(&mut self, text: &str) {
      for ch in text.chars() {
         self.push(ch);
         if self.full {
            break;
         }
      }
   }

   fn push(&mut self, ch: char) {
      if self.full {
         return;
      }
      if ch.is_whitespace() {
         if !self.started {
            return;
         }
         let width = ch.len_utf16();
         if self.pending_units + width <= STATUS_NAME_UNITS {
            self.pending.push(ch);
            self.pending_units += width;
         }
         return;
      }
      if !self.pending.is_empty() {
         self.flush_pending();
         if self.full {
            return;
         }
      }
      let width = ch.len_utf16();
      if self.units + width > STATUS_NAME_UNITS {
         self.full = true;
         return;
      }
      self.out.push(ch);
      self.units += width;
      self.started = true;
      if self.units == STATUS_NAME_UNITS {
         self.full = true;
      }
   }

   fn flush_pending(&mut self) {
      let pending = std::mem::take(&mut self.pending);
      self.pending_units = 0;
      for ch in pending.chars() {
         let width = ch.len_utf16();
         if self.units + width > STATUS_NAME_UNITS {
            self.full = true;
            break;
         }
         self.out.push(ch);
         self.units += width;
      }
      if self.units == STATUS_NAME_UNITS {
         self.full = true;
      }
   }

   fn finish(self) -> String {
      self.out
   }
}

fn fill_template(template: &str, track: &Track) -> String {
   let album = track.album.as_deref().unwrap_or("").trim();
   let mut name = BoundedName::new(template.len());
   let mut rest = template;
   while let Some(start) = rest.find('{') {
      name.push_str(&rest[..start]);
      if name.full {
         return name.finish();
      }
      let candidate = &rest[start..];
      if let Some(after) = candidate.strip_prefix("{artist}") {
         name.push_str(track.artist.trim());
         rest = after;
      } else if let Some(after) = candidate.strip_prefix("{album}") {
         name.push_str(album);
         rest = after;
      } else if let Some(after) = candidate.strip_prefix("{title}") {
         name.push_str(track.name.trim());
         rest = after;
      } else {
         name.push('{');
         rest = &candidate[1..];
      }
      if name.full {
         return name.finish();
      }
   }
   name.push_str(rest);
   name.finish()
}

fn fit_status_name(text: &str) -> String {
   let trimmed = text.trim();
   if trimmed.is_empty() {
      "some music".to_owned()
   } else {
      truncate_utf16(trimmed, STATUS_NAME_UNITS)
   }
}

fn truncate_utf16(text: &str, max: usize) -> String {
   let mut out = String::new();
   let mut units = 0usize;
   for ch in text.chars() {
      let width = ch.len_utf16();
      if units + width > max {
         break;
      }
      out.push(ch);
      units += width;
   }
   out
}

/// Discord requires `details` and `state` to be 2 to 128 characters long.
fn required_text(text: &str, fallback: &str) -> String {
   let trimmed = text.trim();
   let source = if trimmed.is_empty() {
      fallback
   } else {
      trimmed
   };
   let mut out = truncate_utf16(source, 128);
   if out.encode_utf16().count() < 2 {
      out.push(' ');
   }
   out
}

fn asset_text(text: &str) -> Option<String> {
   let trimmed = text.trim();
   if trimmed.is_empty() {
      return None;
   }
   let mut out = truncate_utf16(trimmed, 128);
   if out.encode_utf16().count() < 2 {
      out.push(' ');
   }
   Some(out)
}

fn secure_url(url: &str) -> Option<String> {
   let trimmed = url.trim();
   if trimmed.is_empty() {
      return None;
   }
   if trimmed.starts_with("https://") {
      Some(trimmed.to_owned())
   } else {
      trimmed
         .strip_prefix("http://")
         .map(|rest| format!("https://{rest}"))
   }
}

// Last.fm

enum ApiResult {
   Track(Track),
   NotPlaying,
   UnusableKey,
   Temporary,
   Failed(String),
}

async fn fetch_lastfm(
   username: &str,
   api_key: &str,
   generation: u64,
) -> Result<Option<Track>, String> {
   let key = api_key.trim();
   if !key.is_empty() && !key_is_unusable(key) {
      let result = lastfm_api(username, key).await;
      if matches!(&result, ApiResult::UnusableKey) {
         mark_key_unusable(key);
      }
      if generation != GENERATION.get() {
         return Ok(None);
      }
      match result {
         ApiResult::Track(track) => return Ok(Some(track)),
         ApiResult::NotPlaying => return Ok(None),
         ApiResult::UnusableKey => {},
         // Temporary failures (rate limits, unclassified 403) use the page
         // for this poll and try the API again next poll without retiring the
         // key.
         ApiResult::Temporary => {},
         ApiResult::Failed(message) => return Err(message),
      }
   }
   if generation != GENERATION.get() {
      return Ok(None);
   }
   scrape_lastfm(username).await
}

fn key_is_unusable(key: &str) -> bool {
   UNUSABLE_KEY.with_borrow(|unusable| unusable.as_deref() == Some(key))
}

fn mark_key_unusable(key: &str) {
   UNUSABLE_KEY.with_borrow_mut(|unusable| *unusable = Some(key.to_owned()));
}

fn redact_secret(message: &str, secret: &str) -> String {
   if secret.is_empty() {
      return message.to_owned();
   }
   let encoded = url_encode(secret);
   let redacted = message.replace(secret, "***");
   if encoded == secret {
      redacted
   } else {
      redacted.replace(&encoded, "***")
   }
}

fn lastfm_error(code: &str, message: &str, api_key: &str) -> String {
   redact_secret(&format!("Last.fm API error {code}: {message}"), api_key)
}

async fn lastfm_api(username: &str, api_key: &str) -> ApiResult {
   let url = format!(
      "{LASTFM_API}?method=user.getrecenttracks&api_key={}&user={}&limit=1&format=json",
      url_encode(api_key),
      url_encode(username)
   );
   let response = match http_get(url, Vec::new()).await {
      Ok(response) => response,
      Err(err) => {
         return ApiResult::Failed(format!(
            "Last.fm API request failed: {}",
            redact_secret(&err, api_key)
         ));
      },
   };
   parse_lastfm_api(response.status, &response.body, api_key)
}

fn lastfm_key_rejection(code: Option<i64>) -> bool {
   matches!(code, Some(10 | 26))
}

fn parse_lastfm_api(status: u16, body: &[u8], api_key: &str) -> ApiResult {
   let body = String::from_utf8_lossy(body);
   if status == 429 {
      return ApiResult::Temporary;
   }
   if status == 403 {
      let parsed = Value::parse(&body);
      let code = parsed
         .as_ref()
         .and_then(|json| json.get("error"))
         .and_then(|value| value.integer());
      if code == Some(17) {
         let message = parsed
            .as_ref()
            .and_then(|json| json.get("message"))
            .and_then(|value| value.text())
            .unwrap_or_default();
         return ApiResult::Failed(lastfm_error("17", &message, api_key));
      }
      if lastfm_key_rejection(code) {
         return ApiResult::UnusableKey;
      }
      // A 403 without a permanent key rejection (including non-JSON proxy
      // pages) is retried next poll, with the page as this poll's fallback.
      return ApiResult::Temporary;
   }
   if status != 200 {
      return ApiResult::Failed(format!("Last.fm API returned HTTP {status}"));
   }
   let Some(json) = Value::parse(&body) else {
      return ApiResult::Failed("Last.fm API returned unreadable JSON".to_owned());
   };
   if let Some(error) = json.get("error") {
      let code_value = error.integer();
      if lastfm_key_rejection(code_value) {
         return ApiResult::UnusableKey;
      }
      let code = code_value.map_or_else(
         || error.text().unwrap_or_default(),
         |value| value.to_string(),
      );
      let message = json
         .get("message")
         .and_then(|value| value.text())
         .unwrap_or_default();
      return ApiResult::Failed(lastfm_error(&code, &message, api_key));
   }
   let Some(track) = json
      .get("recenttracks")
      .and_then(|recent| recent.get("track"))
      .and_then(|track| track.items().into_iter().next())
   else {
      return ApiResult::NotPlaying;
   };
   let now_playing = track
      .get("@attr")
      .and_then(|attr| attr.get("nowplaying"))
      .is_some_and(|value| {
         value.boolean() == Some(true) || value.text().as_deref() == Some("true")
      });
   if !now_playing {
      return ApiResult::NotPlaying;
   }

   let name = text_field(&track, "name").unwrap_or_else(|| "Unknown".to_owned());
   let artist = nested_text(&track, "artist").unwrap_or_default();
   let album = nested_text(&track, "album");
   let track_url = text_field(&track, "url");
   let image_url = track.get("image").and_then(|images| {
      images.items().into_iter().find_map(|image| {
         let size = image.get("size").and_then(|size| size.text());
         if size.as_deref() == Some("large") {
            image
               .get("#text")
               .and_then(|text| text.text())
               .filter(|text| !text.trim().is_empty())
         } else {
            None
         }
      })
   });
   let artist_name = artist.trim();
   let album_name = album.as_deref().unwrap_or("").trim();
   let artist_url =
      (!artist_name.is_empty()).then(|| format!("{LASTFM_BASE}/music/{}", url_encode(artist_name)));
   let album_url = (!artist_name.is_empty() && !album_name.is_empty()).then(|| {
      format!(
         "{LASTFM_BASE}/music/{}/{}",
         url_encode(artist_name),
         url_encode(album_name)
      )
   });
   ApiResult::Track(Track {
      name,
      album,
      artist,
      track_url,
      artist_url,
      album_url,
      image_url,
      service_name: None,
   })
}

fn text_field(value: &Value, key: &str) -> Option<String> {
   value
      .get(key)
      .and_then(|field| field.text())
      .filter(|text| !text.trim().is_empty())
}

fn nested_text(value: &Value, key: &str) -> Option<String> {
   let field = value.get(key)?;
   match field.kind() {
      JsonKind::Object => {
         field
            .get("#text")
            .and_then(|text| text.text())
            .filter(|text| !text.trim().is_empty())
      },
      _ => field.text().filter(|text| !text.trim().is_empty()),
   }
}

const SCRAPE_HEADERS: &[(&str, &str)] = &[
   (
      "accept",
      "text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,image/avif,image/webp,\
       image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
   ),
   ("accept-language", "en-US,en;q=0.9"),
   ("cache-control", "no-cache"),
   ("pragma", "no-cache"),
   ("priority", "u=0, i"),
   ("upgrade-insecure-requests", "1"),
   (
      "user-agent",
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
       Chrome/158.0.0.0 Safari/537.36",
   ),
   (
      "sec-ch-ua",
      "\"Chromium\";v=\"158\", \"Not.A/Brand\";v=\"24\", \"Google Chrome\";v=\"158\"",
   ),
   ("sec-ch-ua-mobile", "?0"),
   ("sec-ch-ua-platform", "\"Windows\""),
   ("sec-fetch-dest", "document"),
   ("sec-fetch-mode", "navigate"),
   ("sec-fetch-site", "none"),
   ("sec-fetch-user", "?1"),
   (
      "cookie",
      "lfmjs=1; X-UA-Device-Type=desktop; X-UA-Country-Code=US; lpfrmo=0; lfmanon=0; \
       not_first_visit=1",
   ),
];

fn valid_lastfm_username(username: &str) -> bool {
   (2..=15).contains(&username.len())
      && username
         .chars()
         .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

async fn scrape_lastfm(username: &str) -> Result<Option<Track>, String> {
   if !valid_lastfm_username(username) {
      return Err("A Last.fm username is 2 to 15 letters, digits, - or _".to_owned());
   }
   let url = format!("{LASTFM_BASE}/user/{username}/partial/recenttracks");
   let headers = SCRAPE_HEADERS
      .iter()
      .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
      .collect();
   let response = http_get(url, headers)
      .await
      .map_err(|err| format!("Last.fm page request failed: {err}"))?;
   if response.status != 200 {
      return Err(format!("Last.fm page returned HTTP {}", response.status));
   }
   let body = String::from_utf8_lossy(&response.body);
   Ok(parse_lastfm_now_playing(&body))
}

fn parse_lastfm_now_playing(html: &str) -> Option<Track> {
   let row = find_element_by_class(html, "chartlist-row--now-scrobbling")?;
   let name_cell = find_element_by_class(row.body, "chartlist-name")?;
   let name_link = find_element_by_tag(name_cell.body, "a")?;
   let name = attr(name_link.attrs, "title")
      .filter(|title| !title.trim().is_empty())
      .unwrap_or_else(|| plain_text(name_link.body));
   if name.trim().is_empty() {
      return None;
   }
   let track_url = attr(name_link.attrs, "href")
      .map(|href| resolve_url(&href, LASTFM_BASE))
      .filter(|url| !url.is_empty());

   let artist_cell = find_element_by_class(row.body, "chartlist-artist")?;
   let artist_link = find_element_by_tag(artist_cell.body, "a")?;
   let artist = attr(artist_link.attrs, "title")
      .filter(|title| !title.trim().is_empty())
      .unwrap_or_else(|| plain_text(artist_link.body));
   let artist_url = attr(artist_link.attrs, "href")
      .map(|href| resolve_url(&href, LASTFM_BASE))
      .filter(|url| !url.is_empty());

   let cover = find_element_by_class(row.body, "cover-art");
   let album = cover
      .as_ref()
      .and_then(|cover| find_element_by_tag(cover.body, "img"))
      .and_then(|image| attr(image.attrs, "alt"))
      .map(|album| album.trim().to_owned())
      .filter(|album| !album.is_empty());
   let image_url = cover
      .as_ref()
      .and_then(|cover| find_element_by_tag(cover.body, "img"))
      .and_then(|image| attr(image.attrs, "src"))
      .filter(|src| !src.trim().is_empty())
      .map(|src| upgrade_cover_url(&resolve_url(&src, LASTFM_BASE)));
   let album_url = cover
      .as_ref()
      .and_then(|cover| attr(cover.attrs, "href"))
      .map(|href| resolve_url(&href, LASTFM_BASE))
      .filter(|url| !url.is_empty());

   Some(Track {
      name,
      album,
      artist,
      track_url,
      artist_url,
      album_url,
      image_url,
      service_name: None,
   })
}

fn resolve_url(href: &str, base: &str) -> String {
   let href = href.trim();
   if href.starts_with("https://") || href.starts_with("http://") {
      href.to_owned()
   } else if let Some(rest) = href.strip_prefix("//") {
      format!("https://{rest}")
   } else if href.starts_with('/') {
      format!("{base}{href}")
   } else {
      format!("{base}/{href}")
   }
}

/// Last.fm's cover URLs are tiny at `64s`; the `174s` size loads quickly and
/// still looks sharp in Discord.
fn upgrade_cover_url(url: &str) -> String {
   let Some((scheme, rest)) = url.split_once("://") else {
      return url.to_owned();
   };
   let host_end = rest.find('/').unwrap_or(rest.len());
   let host = &rest[..host_end];
   let path = rest[host_end..]
      .split(['?', '#'])
      .next()
      .unwrap_or_default();
   let Some(filename) = path.rsplit('/').next().filter(|name| !name.is_empty()) else {
      return url.to_owned();
   };
   format!("{scheme}://{host}/i/u/174s/{filename}")
}

// Small HTML helper for the Last.fm page: enough to read attributes and text
// out of the chart list without an HTML parser.

struct TagInfo<'a> {
   name:       &'a str,
   attrs:      &'a str,
   closing:    bool,
   self_close: bool,
   start:      usize,
   end:        usize,
}

struct Element<'a> {
   attrs: &'a str,
   body:  &'a str,
}

fn find_tag_end(rest: &str) -> Option<usize> {
   let mut quote = None;
   for (index, ch) in rest.char_indices() {
      match quote {
         Some(open) if ch == open => quote = None,
         Some(_) => {},
         None if ch == '"' || ch == '\'' => quote = Some(ch),
         None if ch == '>' => return Some(index),
         None => {},
      }
   }
   None
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
   let haystack = haystack.as_bytes();
   let needle = needle.as_bytes();
   if needle.is_empty() || needle.len() > haystack.len() {
      return None;
   }
   (0..=haystack.len() - needle.len())
      .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

fn next_tag(html: &str, from: usize) -> Option<TagInfo<'_>> {
   let mut search = from;
   loop {
      let relative = html[search..].find('<')?;
      let start = search + relative;
      let rest = &html[start + 1..];
      if rest.starts_with("!--") {
         let close = rest.find("-->")?;
         search = start + 1 + close + 3;
         continue;
      }
      if rest.starts_with('!') || rest.starts_with('?') {
         let close = find_tag_end(rest)?;
         search = start + 1 + close + 1;
         continue;
      }
      let close = find_tag_end(rest)?;
      let inner = &rest[..close];
      let end = start + 1 + close + 1;
      let closing = inner.starts_with('/');
      let body = if closing {
         inner[1..].trim_start()
      } else {
         inner
      };
      let name_len = body
         .find(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
         .unwrap_or(body.len());
      let name = &body[..name_len];
      if name.is_empty() {
         search = end;
         continue;
      }
      let attrs = &body[name_len..];
      let self_close = !closing && attrs.trim_end().ends_with('/');
      if !closing
         && !self_close
         && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style"))
      {
         let closing_tag = if name.eq_ignore_ascii_case("script") {
            "</script"
         } else {
            "</style"
         };
         let at = find_ascii_case_insensitive(&html[end..], closing_tag)?;
         search = end + at;
         continue;
      }
      return Some(TagInfo {
         name,
         attrs,
         closing,
         self_close,
         start,
         end,
      });
   }
}

fn is_void_tag(name: &str) -> bool {
   [
      "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
      "source", "track", "wbr",
   ]
   .iter()
   .any(|void| name.eq_ignore_ascii_case(void))
}

fn find_element<'a>(html: &'a str, matches: impl Fn(&TagInfo<'_>) -> bool) -> Option<Element<'a>> {
   let mut pos = 0;
   while let Some(tag) = next_tag(html, pos) {
      pos = tag.end;
      if tag.closing || !matches(&tag) {
         continue;
      }
      if tag.self_close || is_void_tag(tag.name) {
         return Some(Element {
            attrs: tag.attrs,
            body:  "",
         });
      }
      let body_start = tag.end;
      let mut depth = 1usize;
      let mut body_end = html.len();
      while let Some(inner) = next_tag(html, pos) {
         pos = inner.end;
         if inner.name.eq_ignore_ascii_case(tag.name) {
            if inner.closing {
               depth -= 1;
               if depth == 0 {
                  body_end = inner.start;
                  break;
               }
            } else if !inner.self_close && !is_void_tag(inner.name) {
               depth += 1;
            }
         }
      }
      return Some(Element {
         attrs: tag.attrs,
         body:  &html[body_start..body_end],
      });
   }
   None
}

fn find_element_by_class<'a>(html: &'a str, class: &str) -> Option<Element<'a>> {
   find_element(html, |tag| {
      attr(tag.attrs, "class")
         .is_some_and(|classes| classes.split_whitespace().any(|token| token == class))
   })
}

fn find_element_by_tag<'a>(html: &'a str, name: &str) -> Option<Element<'a>> {
   find_element(html, |tag| tag.name.eq_ignore_ascii_case(name))
}

fn attr(attrs: &str, wanted: &str) -> Option<String> {
   let bytes = attrs.as_bytes();
   let mut index = 0usize;
   while index < bytes.len() {
      while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
         index += 1;
      }
      if index >= bytes.len() {
         break;
      }
      let name_start = index;
      while index < bytes.len()
         && !bytes[index].is_ascii_whitespace()
         && bytes[index] != b'='
         && bytes[index] != b'/'
      {
         index += 1;
      }
      if index == name_start {
         index += 1;
         continue;
      }
      let name = &attrs[name_start..index];
      while index < bytes.len() && bytes[index].is_ascii_whitespace() {
         index += 1;
      }
      let mut value = None;
      if index < bytes.len() && bytes[index] == b'=' {
         index += 1;
         while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
         }
         if index < bytes.len() && (bytes[index] == b'"' || bytes[index] == b'\'') {
            let quote = bytes[index];
            index += 1;
            let value_start = index;
            while index < bytes.len() && bytes[index] != quote {
               index += 1;
            }
            value = Some(&attrs[value_start..index]);
            if index < bytes.len() {
               index += 1;
            }
         } else {
            let value_start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
               index += 1;
            }
            value = Some(&attrs[value_start..index]);
         }
      }
      if name.eq_ignore_ascii_case(wanted) {
         return Some(decode_entities(value.unwrap_or_default()));
      }
   }
   None
}

fn decode_entities(text: &str) -> String {
   let mut out = String::with_capacity(text.len());
   let mut rest = text;
   while let Some(amp) = rest.find('&') {
      out.push_str(&rest[..amp]);
      let after = &rest[amp..];
      let limit = after.len().min(13);
      let Some(semi) = after.as_bytes()[..limit]
         .iter()
         .position(|&byte| byte == b';')
      else {
         out.push('&');
         rest = &after[1..];
         continue;
      };
      let entity = &after[1..semi];
      let decoded = match entity {
         "amp" => Some('&'),
         "lt" => Some('<'),
         "gt" => Some('>'),
         "quot" => Some('"'),
         "apos" => Some('\''),
         "nbsp" => Some(' '),
         _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
               .ok()
               .and_then(char::from_u32)
         },
         _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
         _ => None,
      };
      if let Some(ch) = decoded {
         out.push(ch);
      } else {
         out.push_str(&after[..=semi]);
      }
      rest = &after[semi + 1..];
   }
   out.push_str(rest);
   out
}

fn plain_text(html: &str) -> String {
   let mut text = String::new();
   let mut pos = 0usize;
   while let Some(tag) = next_tag(html, pos) {
      text.push_str(&html[pos..tag.start]);
      pos = tag.end;
   }
   text.push_str(&html[pos..]);
   decode_entities(&text)
      .split_whitespace()
      .collect::<Vec<_>>()
      .join(" ")
}

// ListenBrainz, MusicBrainz and Cover Art Archive

async fn fetch_listenbrainz(
   username: &str,
   base: &str,
   api: &str,
   generation: u64,
) -> Result<Option<Track>, String> {
   let url = format!("{api}/1/user/{}/playing-now", url_encode(username));
   let headers = vec![("User-Agent".to_owned(), USER_AGENT.to_owned())];
   let response = http_get(url, headers)
      .await
      .map_err(|err| format!("ListenBrainz request failed: {err}"))?;
   if response.status != 200 {
      return Err(format!("ListenBrainz returned HTTP {}", response.status));
   }
   let body = String::from_utf8_lossy(&response.body);
   let Some(json) = Value::parse(&body) else {
      return Err("ListenBrainz returned unreadable JSON".to_owned());
   };
   let truthy =
      |value: &Value| value.boolean() == Some(true) || value.text().as_deref() == Some("true");
   let payload = json.get("payload");
   let payload_playing = payload
      .as_ref()
      .and_then(|payload| payload.get("playing_now"))
      .is_some_and(|value| truthy(&value));
   let Some(listen) = payload
      .and_then(|payload| payload.get("listens"))
      .and_then(|listens| listens.items().into_iter().next())
   else {
      return Ok(None);
   };
   let listen_playing = listen
      .get("playing_now")
      .is_some_and(|value| truthy(&value));
   if !listen_playing && !payload_playing {
      return Ok(None);
   }
   let Some(metadata) = listen.get("track_metadata") else {
      return Ok(None);
   };
   let track_name = metadata
      .get("track_name")
      .and_then(|value| value.text())
      .filter(|name| !name.trim().is_empty())
      .unwrap_or_else(|| "Unknown".to_owned());
   let artist_name = metadata
      .get("artist_name")
      .and_then(|value| value.text())
      .unwrap_or_default();
   let release_name = metadata
      .get("release_name")
      .and_then(|value| value.text())
      .unwrap_or_default();
   let additional = metadata.get("additional_info");
   let info = additional.as_ref();
   let service_name = ai_text(info, "music_service_name")
      .filter(|name| !name.trim().is_empty())
      .or_else(|| ai_text(info, "submission_client").filter(|name| !name.trim().is_empty()));
   let meta = get_urls(
      info,
      &track_name,
      &artist_name,
      &release_name,
      base,
      generation,
   )
   .await;
   let album = meta
      .album
      .filter(|album| !album.trim().is_empty())
      .or_else(|| {
         let release = release_name.trim();
         (!release.is_empty()).then(|| release.to_owned())
      });
   let artist = if artist_name.trim().is_empty() {
      "Unknown".to_owned()
   } else {
      artist_name
   };
   Ok(Some(Track {
      name: track_name,
      album,
      artist,
      track_url: meta.track_url,
      artist_url: meta.artist_url,
      album_url: meta.album_url,
      image_url: meta.image_url,
      service_name,
   }))
}

fn ai_text(info: Option<&Value>, key: &str) -> Option<String> {
   info?.get(key)?.text()
}

async fn get_urls(
   info: Option<&Value>,
   track_name: &str,
   artist_name: &str,
   release_name: &str,
   base: &str,
   generation: u64,
) -> Meta {
   let origin_url = ai_text(info, "origin_url");
   let recording_mbid = ai_text(info, "recording_mbid").filter(|id| !id.trim().is_empty());
   if let Some(recording) = recording_mbid {
      let release_mbid = ai_text(info, "release_mbid").filter(|id| !id.trim().is_empty());
      let group_mbid = ai_text(info, "release_group_mbid").filter(|id| !id.trim().is_empty());
      let artist_mbid = info
         .and_then(|info| info.get("artist_mbids"))
         .and_then(|ids| {
            ids.items()
               .into_iter()
               .find_map(|id| id.text().filter(|id| !id.trim().is_empty()))
         });
      let image_url = fetch_cover_art(
         release_mbid.as_deref(),
         group_mbid.as_deref(),
         origin_url.as_deref(),
         generation,
      )
      .await;
      return Meta {
         image_url,
         track_url: Some(format!("{base}/track/{recording}")),
         album_url: release_mbid
            .map(|id| format!("{base}/release/{id}"))
            .or_else(|| group_mbid.map(|id| format!("{base}/release-group/{id}"))),
         artist_url: artist_mbid.map(|id| format!("{base}/artist/{id}")),
         album: None,
      };
   }

   let mut queries = Vec::new();
   if let Some(isrc) = ai_text(info, "isrc").filter(|isrc| !isrc.trim().is_empty()) {
      queries.push(url_encode(&format!("isrc:{isrc}")));
   }
   queries.push(mb_name_query(artist_name, track_name, release_name));

   let mut missed: Vec<String> = Vec::new();
   for query in &queries {
      let key = metadata_key(base, query, release_name);
      if let Some(cached) = metadata_cached(&key) {
         match cached {
            CachedMetaStatus::Found(cached) => {
               let image_url = fetch_cover_art(
                  cached.release_id.as_deref(),
                  cached.release_group_id.as_deref(),
                  origin_url.as_deref(),
                  generation,
               )
               .await;
               if generation != GENERATION.get() {
                  return Meta::default();
               }
               for missed_key in &missed {
                  cache_metadata(missed_key.clone(), CachedMetaStatus::Missing);
               }
               return Meta {
                  image_url,
                  track_url: cached.track_url,
                  album_url: cached.album_url,
                  artist_url: cached.artist_url,
                  album: cached.album,
               };
            },
            CachedMetaStatus::Missing => continue,
         }
      }
      if generation != GENERATION.get() {
         return Meta::default();
      }
      match try_lookup(query, release_name).await {
         LookupResult::Found(lookup) => {
            if generation != GENERATION.get() {
               return Meta::default();
            }
            let album = ai_text(info, "release_name")
               .filter(|album| !album.trim().is_empty())
               .or_else(|| {
                  lookup
                     .release_title
                     .filter(|album| !album.trim().is_empty())
               });
            let cached = CachedMeta {
               track_url: Some(format!("{base}/track/{}/", lookup.recording_id)),
               album_url: lookup
                  .release_id
                  .as_ref()
                  .map(|id| format!("{base}/release/{id}/"))
                  .or_else(|| {
                     lookup
                        .release_group_id
                        .as_ref()
                        .map(|id| format!("{base}/release-group/{id}/"))
                  }),
               artist_url: lookup
                  .artist_id
                  .as_ref()
                  .map(|id| format!("{base}/artist/{id}/")),
               album,
               release_id: lookup.release_id.clone(),
               release_group_id: lookup.release_group_id.clone(),
            };
            let image_url = fetch_cover_art(
               cached.release_id.as_deref(),
               cached.release_group_id.as_deref(),
               origin_url.as_deref(),
               generation,
            )
            .await;
            if generation != GENERATION.get() {
               return Meta::default();
            }
            // Earlier confirmed misses (such as an ISRC) stay negative so
            // repeated polls skip only those queries; the positive result is
            // cached only under the query that returned it.
            for missed_key in &missed {
               cache_metadata(missed_key.clone(), CachedMetaStatus::Missing);
            }
            cache_metadata(key, CachedMetaStatus::Found(cached.clone()));
            return Meta {
               image_url,
               track_url: cached.track_url,
               album_url: cached.album_url,
               artist_url: cached.artist_url,
               album: cached.album,
            };
         },
         LookupResult::Missing => {
            if generation != GENERATION.get() {
               return Meta::default();
            }
            missed.push(key);
         },
         LookupResult::Failed => {
            if generation != GENERATION.get() {
               return Meta::default();
            }
         },
      }
   }

   let fallback = Meta {
      image_url: youtube_thumbnail(origin_url.as_deref()),
      ..Meta::default()
   };
   if generation == GENERATION.get() {
      for key in &missed {
         cache_metadata(key.clone(), CachedMetaStatus::Missing);
      }
   }
   fallback
}

/// Encodes a MusicBrainz name query the way Vencord does: percent-encode it,
/// then backslash-escape the Lucene characters `encodeURIComponent` leaves.
fn mb_name_query(artist: &str, title: &str, release: &str) -> String {
   let artist = mb_escape_term(artist);
   let title = mb_escape_term(title);
   let release = mb_escape_term(release);
   let raw = if release.trim().is_empty() {
      format!("artist:\"{artist}\" AND recording:\"{title}\"")
   } else {
      format!("artist:\"{artist}\" AND recording:\"{title}\" AND release:\"{release}\"")
   };
   let encoded = js_encode_uri_component(&raw);
   let mut out = String::with_capacity(encoded.len() + 8);
   for ch in encoded.chars() {
      if matches!(ch, '!' | '(' | ')' | '*' | '-' | '~') {
         out.push('\\');
      }
      out.push(ch);
   }
   out
}

/// Escapes characters that would end or alter a quoted MusicBrainz query term.
fn mb_escape_term(value: &str) -> String {
   let mut out = String::with_capacity(value.len());
   for ch in value.chars() {
      if matches!(ch, '\\' | '"') {
         out.push('\\');
      }
      out.push(ch);
   }
   out
}

fn js_encode_uri_component(value: &str) -> String {
   let mut out = String::with_capacity(value.len());
   for byte in value.bytes() {
      match byte {
         b'A'..=b'Z'
         | b'a'..=b'z'
         | b'0'..=b'9'
         | b'-'
         | b'_'
         | b'.'
         | b'!'
         | b'~'
         | b'*'
         | b'\''
         | b'('
         | b')' => out.push(char::from(byte)),
         _ => push_percent(byte, &mut out),
      }
   }
   out
}

fn push_percent(byte: u8, out: &mut String) {
   const HEX: &[u8; 16] = b"0123456789ABCDEF";
   out.push('%');
   out.push(char::from(HEX[usize::from(byte >> 4)]));
   out.push(char::from(HEX[usize::from(byte & 0x0F)]));
}

async fn try_lookup(query: &str, release_name: &str) -> LookupResult {
   let url = format!("{MUSICBRAINZ}/ws/2/recording/?fmt=json&limit=1&query={query}");
   let headers = vec![("User-Agent".to_owned(), USER_AGENT.to_owned())];
   let response = match http_get(url, headers).await {
      Ok(response) => response,
      Err(_) => return LookupResult::Failed,
   };
   if response.status != 200 {
      return LookupResult::Failed;
   }
   let body = String::from_utf8_lossy(&response.body);
   let Some(json) = Value::parse(&body) else {
      return LookupResult::Failed;
   };
   let Some(recording) = json
      .get("recordings")
      .and_then(|recordings| recordings.items().into_iter().next())
   else {
      return LookupResult::Missing;
   };
   let Some(recording_id) = recording.get("id").and_then(|id| id.text()) else {
      return LookupResult::Missing;
   };
   let artist_id = recording
      .get("artist-credit")
      .and_then(|credits| credits.items().into_iter().next())
      .and_then(|credit| credit.get("artist"))
      .and_then(|artist| artist.get("id"))
      .and_then(|id| id.text());
   let releases = recording
      .get("releases")
      .map(|releases| releases.items())
      .unwrap_or_default();
   let wanted = release_name.trim();
   let matched = releases.iter().find(|release| {
      release
         .get("title")
         .and_then(|title| title.text())
         .is_some_and(|title| title.trim() == wanted)
   });
   let release = if wanted.is_empty() {
      matched.or_else(|| releases.first())
   } else {
      matched
   };
   let release_id = release
      .and_then(|release| release.get("id"))
      .and_then(|id| id.text());
   let release_group_id = release
      .and_then(|release| release.get("release-group"))
      .and_then(|group| group.get("id"))
      .and_then(|id| id.text());
   let release_title = release
      .and_then(|release| release.get("title"))
      .and_then(|title| title.text());
   LookupResult::Found(Lookup {
      recording_id,
      artist_id,
      release_id,
      release_group_id,
      release_title,
   })
}

fn metadata_key(base: &str, query: &str, release: &str) -> String {
   format!(
      "{}\n{}\n{query}",
      release.trim(),
      base.trim_end_matches('/')
   )
}

fn prune_cached<K: Ord, V>(map: &mut BTreeMap<K, (u64, V)>, current: u64) {
   map.retain(|_, (at, _)| current.saturating_sub(*at) < CACHE_TTL_MS);
}

fn insert_cached<K: Ord + Clone, V>(
   map: &mut BTreeMap<K, (u64, V)>,
   key: K,
   value: V,
   current: u64,
) {
   prune_cached(map, current);
   if !map.contains_key(&key)
      && map.len() >= MAX_CACHE_ENTRIES
      && let Some(oldest) = map
         .iter()
         .min_by_key(|(_, (at, _))| *at)
         .map(|(key, _)| key.clone())
   {
      map.remove(&oldest);
   }
   map.insert(key, (current, value));
}

fn cover_cached(id: &str) -> Option<CachedCover> {
   let current = now();
   CACHES.with_borrow_mut(|caches| {
      prune_cached(&mut caches.cover_art, current);
      caches.cover_art.get(id).map(|(_, value)| value.clone())
   })
}

fn cache_cover(id: String, value: CachedCover) {
   let current = now();
   CACHES.with_borrow_mut(|caches| {
      insert_cached(&mut caches.cover_art, id, value, current);
   });
}

fn metadata_cached(key: &str) -> Option<CachedMetaStatus> {
   let current = now();
   CACHES.with_borrow_mut(|caches| {
      prune_cached(&mut caches.metadata, current);
      caches.metadata.get(key).map(|(_, meta)| meta.clone())
   })
}

fn cache_metadata(key: String, meta: CachedMetaStatus) {
   let current = now();
   CACHES.with_borrow_mut(|caches| {
      insert_cached(&mut caches.metadata, key, meta, current);
   });
}

async fn fetch_cover_art(
   release: Option<&str>,
   release_group: Option<&str>,
   origin_url: Option<&str>,
   generation: u64,
) -> Option<String> {
   if generation != GENERATION.get() {
      return None;
   }
   if let Some(id) = release
      && let Some(url) = cover_art_for(id, &format!("/release/{id}"), generation).await
   {
      return Some(url);
   }
   if generation != GENERATION.get() {
      return None;
   }
   if let Some(id) = release_group
      && let Some(url) = cover_art_for(id, &format!("/release-group/{id}"), generation).await
   {
      return Some(url);
   }
   if generation != GENERATION.get() {
      return None;
   }
   youtube_thumbnail(origin_url)
}

async fn cover_art_for(id: &str, path: &str, generation: u64) -> Option<String> {
   if generation != GENERATION.get() {
      return None;
   }
   if let Some(cached) = cover_cached(id) {
      return match cached {
         CachedCover::Found(url) => Some(url),
         CachedCover::Missing => None,
      };
   }
   let found = fetch_cover_art_archive(path).await;
   if generation == GENERATION.get() {
      match &found {
         CoverLookup::Found(url) => cache_cover(id.to_owned(), CachedCover::Found(url.clone())),
         CoverLookup::Missing => cache_cover(id.to_owned(), CachedCover::Missing),
         CoverLookup::Failed => {},
      }
   }
   match found {
      CoverLookup::Found(url) => Some(url),
      CoverLookup::Missing | CoverLookup::Failed => None,
   }
}

async fn fetch_cover_art_archive(path: &str) -> CoverLookup {
   let url = format!("{COVER_ART_ARCHIVE}{path}");
   let headers = vec![("User-Agent".to_owned(), USER_AGENT.to_owned())];
   let Ok(response) = http_get(url, headers).await else {
      return CoverLookup::Failed;
   };
   if response.status == 404 {
      return CoverLookup::Missing;
   }
   if response.status != 200 {
      return CoverLookup::Failed;
   }
   let body = String::from_utf8_lossy(&response.body);
   let Some(json) = Value::parse(&body) else {
      return CoverLookup::Failed;
   };
   let Some(url) = json.get("images").and_then(|images| {
      images.items().into_iter().find_map(|image| {
         let url = image.get("thumbnails")?.get("large")?.text()?;
         let url = url.trim();
         if url.is_empty() {
            return None;
         }
         secure_url(url)
      })
   }) else {
      return CoverLookup::Missing;
   };
   CoverLookup::Found(url)
}

fn youtube_thumbnail(url: Option<&str>) -> Option<String> {
   let id = youtube_id(url?)?;
   Some(format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"))
}

fn youtube_id(url: &str) -> Option<String> {
   let rest = url
      .strip_prefix("https://")
      .or_else(|| url.strip_prefix("http://"))
      .or_else(|| url.strip_prefix("//"))
      .unwrap_or(url);
   let (authority, path) = match rest.find('/') {
      Some(index) => (&rest[..index], &rest[index..]),
      None => (rest, ""),
   };
   let host = authority.rsplit('@').next().unwrap_or(authority);
   let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
   let is_youtube = host == "youtu.be"
      || host == "youtube.com"
      || host.ends_with(".youtube.com")
      || host == "youtube-nocookie.com"
      || host.ends_with(".youtube-nocookie.com");
   if !is_youtube {
      return None;
   }
   let candidate = if host == "youtu.be" {
      path.trim_start_matches('/').split(['/', '?', '#']).next()
   } else {
      let (path_only, query) = path.split_once('?').map_or((path, ""), |(p, q)| (p, q));
      let segments = path_only
         .split('/')
         .filter(|segment| !segment.is_empty())
         .collect::<Vec<_>>();
      match segments.first().copied() {
         Some("watch") => query.split('&').find_map(|pair| pair.strip_prefix("v=")),
         Some("embed" | "live" | "v" | "shorts") => segments.get(1).copied(),
         _ => None,
      }
   }?;
   let id = candidate.split(['&', '#']).next()?;
   if (6..=20).contains(&id.len())
      && id
         .chars()
         .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
   {
      Some(id.to_owned())
   } else {
      None
   }
}

async fn http_get(
   url: String,
   headers: Vec<(String, String)>,
) -> Result<sunbird::plugin::http::Response, String> {
   fetch(HttpRequest {
      method: HttpMethod::Get,
      url,
      headers,
      body: None,
   })
   .await
   .map_err(String::from)
}

#[cfg(test)]
mod tests {
   use std::collections::BTreeMap;

   use super::{
      ApiResult,
      Backend,
      CACHE_TTL_MS,
      CachedCover,
      CachedMeta,
      CachedMetaStatus,
      LASTFM_BASE,
      LASTFM_PLACEHOLDER_IMAGE_HASH,
      MAX_CACHE_ENTRIES,
      MissingArt,
      NameFormat,
      Options,
      STATUS_NAME_UNITS,
      StatusDisplayType,
      Track,
      build_activity,
      decode_entities,
      fill_template,
      fit_status_name,
      insert_cached,
      js_encode_uri_component,
      lastfm_error,
      lastfm_key_rejection,
      listenbrainz_base,
      listenbrainz_urls,
      mb_escape_term,
      mb_name_query,
      metadata_key,
      parse_lastfm_api,
      parse_lastfm_now_playing,
      plain_text,
      prune_cached,
      redact_secret,
      required_text,
      resolve_url,
      secure_url,
      truncate_utf16,
      upgrade_cover_url,
      url_encode,
      valid_lastfm_username,
      youtube_id,
      youtube_thumbnail,
   };

   fn options() -> Options {
      Options {
         backend:               Backend::Lastfm,
         api_key:               String::new(),
         username:              "tester".to_owned(),
         instance_base_url:     String::new(),
         instance_api_base_url: String::new(),
         share_username:        false,
         clickable_links:       true,
         status_name:           "some music".to_owned(),
         status_display_type:   StatusDisplayType::Artist,
         name_format:           NameFormat::StatusName,
         use_listening_status:  false,
         missing_art:           MissingArt::Logo,
         show_logo:             true,
         show_album_cover:      true,
      }
   }

   fn track() -> Track {
      Track {
         name:         "Song".to_owned(),
         album:        Some("Album".to_owned()),
         artist:       "Artist".to_owned(),
         track_url:    Some("https://www.last.fm/music/Artist/_/Song".to_owned()),
         artist_url:   Some("https://www.last.fm/music/Artist".to_owned()),
         album_url:    Some("https://www.last.fm/music/Artist/Album".to_owned()),
         image_url:    Some("http://img.example/cover.jpg".to_owned()),
         service_name: None,
      }
   }

   fn activity_json(options: &Options, track: &Track) -> serde_json::Value {
      let json = build_activity(options, "tester", track);
      serde_json::from_str(&json).expect("activity is JSON")
   }

   fn text_at(value: &serde_json::Value, key: &str) -> Option<String> {
      value
         .get(key)
         .and_then(|field| field.as_str())
         .map(str::to_owned)
   }

   fn array(value: &serde_json::Value, key: &str) -> Vec<serde_json::Value> {
      value
         .get(key)
         .and_then(|field| field.as_array())
         .cloned()
         .unwrap_or_default()
   }

   #[test]
   fn parses_lastfm_now_playing_html() {
      let html = r#"
         <!doctype html>
         <html><head><script>const fake = "<li class='chartlist-row--now-scrobbling'>";</script></head>
         <body>
         <!-- <li class="chartlist-row--now-scrobbling">commented</li> -->
         <ol class="chartlist">
           <li class="chartlist-row">
             <td class="chartlist-name"><a href="/music/Old/_/Old">Old</a></td>
           </li>
           <li class="chartlist-row chartlist-row--now-scrobbling js-link-block">
             <div class="chartlist-image">
               <a class="cover-art" href="/music/Artist/Album">
                 <img alt="Album &amp; More" src="https://lastfm.freetls.fastly.net/i/u/64s/abc123.jpg?x=1"/>
               </a>
             </div>
             <td class="chartlist-name">
               <a title="Song &quot;One&quot; &amp; Two" href="/music/Artist/_/Song+One">Song &quot;One&quot;</a>
             </td>
             <td class="chartlist-artist">
               <a title="Artist" href="https://www.last.fm/music/Artist">Artist</a>
             </td>
           </li>
         </ol>
         </body></html>
      "#;
      let parsed = parse_lastfm_now_playing(html).expect("now playing row");
      assert_eq!(parsed.name, "Song \"One\" & Two");
      assert_eq!(parsed.artist, "Artist");
      assert_eq!(parsed.album.as_deref(), Some("Album & More"));
      assert_eq!(
         parsed.track_url.as_deref(),
         Some("https://www.last.fm/music/Artist/_/Song+One")
      );
      assert_eq!(
         parsed.artist_url.as_deref(),
         Some("https://www.last.fm/music/Artist")
      );
      assert_eq!(
         parsed.album_url.as_deref(),
         Some("https://www.last.fm/music/Artist/Album")
      );
      assert_eq!(
         parsed.image_url.as_deref(),
         Some("https://lastfm.freetls.fastly.net/i/u/174s/abc123.jpg")
      );
   }

   #[test]
   fn falls_back_to_link_text_and_handles_relative_urls() {
      let html = r#"
         <li class="chartlist-row--now-scrobbling">
           <div class="cover-art"><img alt="Album" src="//cdn.example/i/u/64s/cover.png"></div>
           <td class="chartlist-name"><a href="music/Artist/_/Song">  Song&nbsp;Name  </a></td>
           <td class="chartlist-artist"><a href="/music/Artist">&#65;rtist</a></td>
         </li>
      "#;
      let parsed = parse_lastfm_now_playing(html).expect("now playing row");
      assert_eq!(parsed.name, "Song Name");
      assert_eq!(parsed.artist, "Artist");
      assert_eq!(
         parsed.track_url.as_deref(),
         Some("https://www.last.fm/music/Artist/_/Song")
      );
      assert_eq!(
         parsed.image_url.as_deref(),
         Some("https://cdn.example/i/u/174s/cover.png")
      );
   }

   #[test]
   fn returns_none_when_nothing_is_playing() {
      let html = r#"<ol class="chartlist"><li class="chartlist-row">
         <td class="chartlist-name"><a title="Old">Old</a></td></li></ol>"#;
      assert!(parse_lastfm_now_playing(html).is_none());
      assert!(parse_lastfm_now_playing("<html></html>").is_none());
   }

   #[test]
   fn rewrites_and_normalizes_urls() {
      assert_eq!(
         upgrade_cover_url("https://img.example/i/u/64s/abc.jpg"),
         "https://img.example/i/u/174s/abc.jpg"
      );
      assert_eq!(
         upgrade_cover_url("https://img.example/path/to/abc.jpg?size=large#frag"),
         "https://img.example/i/u/174s/abc.jpg"
      );
      assert_eq!(
         upgrade_cover_url("https://img.example/"),
         "https://img.example/"
      );
      assert_eq!(
         resolve_url("//cdn.example/x", LASTFM_BASE),
         "https://cdn.example/x"
      );
      assert_eq!(
         resolve_url("http://example.com/x", LASTFM_BASE),
         "http://example.com/x"
      );
      assert_eq!(
         secure_url("http://example.com/x").as_deref(),
         Some("https://example.com/x")
      );
      assert_eq!(
         secure_url("https://example.com/x").as_deref(),
         Some("https://example.com/x")
      );
      assert_eq!(secure_url("  "), None);
   }

   #[test]
   fn decodes_entities_and_strips_tags() {
      assert_eq!(
         decode_entities("a &amp; b &#x41; &#66; &unknown; &lt;"),
         "a & b A B &unknown; <"
      );
      assert_eq!(
         plain_text("<b>Hello</b> <i>&amp;</i>  world"),
         "Hello & world"
      );
   }

   #[test]
   fn extracts_youtube_ids() {
      assert_eq!(
         youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10").as_deref(),
         Some("dQw4w9WgXcQ")
      );
      assert_eq!(
         youtube_id("https://youtu.be/dQw4w9WgXcQ?si=x").as_deref(),
         Some("dQw4w9WgXcQ")
      );
      assert_eq!(
         youtube_id("https://music.youtube.com/watch?v=abc_123-XYZ").as_deref(),
         Some("abc_123-XYZ")
      );
      assert_eq!(
         youtube_id("https://www.youtube.com/embed/abc123?start=4").as_deref(),
         Some("abc123")
      );
      assert_eq!(
         youtube_id("https://www.youtube.com/shorts/abc123").as_deref(),
         Some("abc123")
      );
      assert_eq!(
         youtube_id("https://www.youtube.com/live/abc123").as_deref(),
         Some("abc123")
      );
      assert_eq!(youtube_id("https://example.com/watch?v=abc123"), None);
      assert_eq!(youtube_id("https://www.youtube.com/watch?v=bad!"), None);
      assert_eq!(youtube_id("https://www.youtube.com/watch?v=x"), None);
      assert_eq!(
         youtube_thumbnail(Some("https://youtu.be/abc123")).as_deref(),
         Some("https://i.ytimg.com/vi/abc123/maxresdefault.jpg")
      );
      assert_eq!(youtube_thumbnail(None), None);
   }

   #[test]
   fn encodes_musicbrainz_queries_like_the_js_client() {
      assert_eq!(
         mb_name_query("A&B (Live)!", "T-1", ""),
         "artist%3A%22A%26B%20\\(Live\\)\\!%22%20AND%20recording%3A%22T\\-1%22"
      );
      assert_eq!(
         mb_name_query("Artist", "Song", "Album"),
         "artist%3A%22Artist%22%20AND%20recording%3A%22Song%22%20AND%20release%3A%22Album%22"
      );
      assert_eq!(
         mb_name_query("Say \"Hi\"", "Song", ""),
         "artist%3A%22Say%20%5C%22Hi%5C%22%22%20AND%20recording%3A%22Song%22"
      );
      assert_eq!(mb_escape_term("a\\b\"c"), "a\\\\b\\\"c");
   }

   #[test]
   fn redacts_secrets_from_error_messages() {
      let message = "key SECRET KEY or SECRET%20KEY failed";
      let redacted = redact_secret(message, "SECRET KEY");
      assert_eq!(redacted, "key *** or *** failed");
      assert_eq!(redact_secret("no secret here", ""), "no secret here");
      assert_eq!(redact_secret("plain", "plain"), "***");

      let error = lastfm_error("SECRET KEY", "SECRET%20KEY", "SECRET KEY");
      assert_eq!(error, "Last.fm API error ***: ***");
      assert!(lastfm_key_rejection(Some(10)));
      assert!(lastfm_key_rejection(Some(26)));
      assert!(!lastfm_key_rejection(Some(17)));
      assert!(!lastfm_key_rejection(None));
      assert!(matches!(
         parse_lastfm_api(429, b"", "SECRET KEY"),
         ApiResult::Temporary
      ));
   }

   #[test]
   fn builds_full_activity_json() {
      let mut opts = options();
      opts.share_username = true;
      opts.status_name = "{artist} - {title} ({album})".to_owned();
      let json = activity_json(&opts, &track());
      assert_eq!(
         text_at(&json, "name").as_deref(),
         Some("Artist - Song (Album)")
      );
      assert_eq!(json.get("type").and_then(|value| value.as_u64()), Some(0));
      assert_eq!(text_at(&json, "details").as_deref(), Some("Song"));
      assert_eq!(text_at(&json, "state").as_deref(), Some("Artist"));
      assert_eq!(
         json
            .get("status_display_type")
            .and_then(|value| value.as_u64()),
         Some(1)
      );
      assert_eq!(
         text_at(&json, "details_url").as_deref(),
         Some("https://www.last.fm/music/Artist/_/Song")
      );
      assert_eq!(
         text_at(&json, "state_url").as_deref(),
         Some("https://www.last.fm/music/Artist")
      );
      assert_eq!(json.get("flags").and_then(|value| value.as_u64()), Some(1));
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "large_image").as_deref(),
         Some("https://img.example/cover.jpg")
      );
      assert_eq!(text_at(assets, "large_text").as_deref(), Some("Album"));
      assert_eq!(
         text_at(assets, "large_url").as_deref(),
         Some("https://www.last.fm/music/Artist/Album")
      );
      assert_eq!(
         text_at(assets, "small_image").as_deref(),
         Some("lastfm-small")
      );
      assert_eq!(text_at(assets, "small_text").as_deref(), Some("lastfm"));
      let buttons = array(&json, "buttons");
      assert_eq!(buttons.len(), 1);
      assert_eq!(
         text_at(&buttons[0], "label").as_deref(),
         Some("Last.fm Profile")
      );
      assert_eq!(
         text_at(&buttons[0], "url").as_deref(),
         Some("https://www.last.fm/user/tester")
      );
   }

   #[test]
   fn chooses_assets_for_missing_and_hidden_cover_art() {
      let mut opts = options();
      opts.use_listening_status = true;
      let mut no_image = track();
      no_image.image_url = None;
      no_image.album = None;
      let json = activity_json(&opts, &no_image);
      assert_eq!(json.get("type").and_then(|value| value.as_u64()), Some(2));
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "large_image").as_deref(),
         Some("lastfm-large")
      );
      assert_eq!(text_at(assets, "large_text"), None);
      assert_eq!(text_at(assets, "large_url"), None);
      assert_eq!(text_at(assets, "small_image"), None);
      assert!(json.get("details_url").is_some());

      opts.clickable_links = false;
      opts.missing_art = MissingArt::Placeholder;
      let json = activity_json(&opts, &no_image);
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "large_image").as_deref(),
         Some("placeholder")
      );
      assert_eq!(
         text_at(assets, "small_image").as_deref(),
         Some("lastfm-small")
      );
      assert!(json.get("details_url").is_none());
      assert!(json.get("state_url").is_none());

      opts.show_logo = false;
      let json = activity_json(&opts, &track());
      let assets = json.get("assets").expect("assets");
      assert_eq!(text_at(assets, "small_image"), None);
      assert_eq!(text_at(assets, "large_url"), None);

      opts.show_album_cover = false;
      opts.missing_art = MissingArt::Logo;
      opts.show_logo = true;
      let json = activity_json(&opts, &track());
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "large_image").as_deref(),
         Some("lastfm-large")
      );
      assert_eq!(text_at(assets, "small_image"), None);

      let mut placeholder_image = track();
      placeholder_image.image_url = Some(format!(
         "https://lastfm.freetls.fastly.net/i/u/{LASTFM_PLACEHOLDER_IMAGE_HASH}.png"
      ));
      opts.show_album_cover = true;
      let json = activity_json(&opts, &placeholder_image);
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "large_image").as_deref(),
         Some("lastfm-large")
      );
   }

   #[test]
   fn handles_name_formats_and_text_limits() {
      let mut opts = options();
      let mut track = track();
      track.service_name = Some("Spotify".to_owned());

      opts.name_format = NameFormat::ArtistFirst;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Artist - Song")
      );
      opts.name_format = NameFormat::SongFirst;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Song - Artist")
      );
      opts.name_format = NameFormat::ArtistOnly;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Artist")
      );
      opts.name_format = NameFormat::SongOnly;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Song")
      );
      opts.name_format = NameFormat::AlbumName;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Album")
      );
      opts.name_format = NameFormat::ServiceName;
      assert_eq!(
         text_at(&activity_json(&opts, &track), "name").as_deref(),
         Some("Spotify")
      );

      let mut plain = track.clone();
      plain.service_name = None;
      plain.album = None;
      opts.status_name = "{artist}: {title}".to_owned();
      opts.name_format = NameFormat::ServiceName;
      assert_eq!(
         text_at(&activity_json(&opts, &plain), "name").as_deref(),
         Some("Artist: Song")
      );
      opts.name_format = NameFormat::AlbumName;
      assert_eq!(
         text_at(&activity_json(&opts, &plain), "name").as_deref(),
         Some("Artist: Song")
      );

      opts.status_name = "   ".to_owned();
      opts.name_format = NameFormat::StatusName;
      assert_eq!(
         text_at(&activity_json(&opts, &plain), "name").as_deref(),
         Some("some music")
      );

      let mut long = track.clone();
      long.name = "x".repeat(200);
      long.artist = "A".to_owned();
      opts.status_name = "y".repeat(200);
      let json = activity_json(&opts, &long);
      assert_eq!(
         text_at(&json, "name").map(|name| name.encode_utf16().count()),
         Some(128)
      );
      assert_eq!(
         text_at(&json, "details").map(|text| text.encode_utf16().count()),
         Some(128)
      );
      assert_eq!(text_at(&json, "state").as_deref(), Some("A "));

      let mut emoji = track.clone();
      emoji.name = "🎵".repeat(100);
      assert_eq!(
         required_text(&emoji.name, "Unknown").encode_utf16().count(),
         128
      );
      assert_eq!(required_text("", "Unknown"), "Unknown");
      assert_eq!(truncate_utf16("a🎵b", 2), "a");
      assert_eq!(fit_status_name(""), "some music");

      let mut single = track.clone();
      single.name = "x".to_owned();
      single.album = Some("z".to_owned());
      let json = activity_json(&opts, &single);
      assert_eq!(text_at(&json, "details").as_deref(), Some("x "));
      let assets = json.get("assets").expect("assets");
      assert_eq!(text_at(assets, "large_text").as_deref(), Some("z "));
   }

   #[test]
   fn handles_listenbrainz_urls_and_profile_buttons() {
      let mut opts = options();
      assert_eq!(listenbrainz_base(&opts), "https://listenbrainz.org");
      opts.backend = Backend::Lastfm;
      assert!(listenbrainz_urls(&opts).is_ok());
      opts.backend = Backend::ListenbrainzCompatible;
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_base_url = "https://lb.example/".to_owned();
      opts.instance_api_base_url = "https://api.lb.example/".to_owned();
      let (base, api) = listenbrainz_urls(&opts).expect("valid URLs");
      assert_eq!(base, "https://lb.example");
      assert_eq!(api, "https://api.lb.example");
      opts.share_username = true;
      let json = activity_json(&opts, &track());
      let buttons = array(&json, "buttons");
      assert_eq!(
         text_at(&buttons[0], "label").as_deref(),
         Some("ListenBrainz Profile")
      );
      assert_eq!(
         text_at(&buttons[0], "url").as_deref(),
         Some("https://lb.example/user/tester")
      );
      let odd = build_activity(&opts, "a#b", &track());
      let odd: serde_json::Value = serde_json::from_str(&odd).expect("activity is JSON");
      let odd_buttons = array(&odd, "buttons");
      assert_eq!(
         text_at(&odd_buttons[0], "url").as_deref(),
         Some("https://lb.example/user/a%23b")
      );
      let assets = json.get("assets").expect("assets");
      assert_eq!(
         text_at(assets, "small_image").as_deref(),
         Some("listenbrainz-small")
      );
      opts.instance_base_url = "ftp://lb.example".to_owned();
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_base_url = "https:///path".to_owned();
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_base_url = "https://lb.example/api?view=prod".to_owned();
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_base_url = "https://lb.example/api#frag".to_owned();
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_base_url = "https://lb.example/api".to_owned();
      opts.instance_api_base_url = "https://api.lb.example/api?x=1".to_owned();
      assert!(listenbrainz_urls(&opts).is_err());
      opts.instance_api_base_url = "https://api.lb.example/api".to_owned();
      assert_eq!(
         listenbrainz_urls(&opts).expect("prefix bases stay valid"),
         (
            "https://lb.example/api".to_owned(),
            "https://api.lb.example/api".to_owned()
         )
      );
   }

   #[test]
   fn validates_lastfm_usernames() {
      assert!(valid_lastfm_username("tester"));
      assert!(valid_lastfm_username("a-b_c9"));
      assert!(!valid_lastfm_username("a"));
      assert!(!valid_lastfm_username("this_username_is_too_long"));
      assert!(!valid_lastfm_username("bad name"));
      assert!(!valid_lastfm_username("bad/name"));
   }

   #[test]
   fn encodes_url_components() {
      assert_eq!(url_encode("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
      assert_eq!(url_encode("AZaz09-_.~"), "AZaz09-_.~");
      assert_eq!(js_encode_uri_component("!'()*~ -"), "!'()*~%20-");
   }

   #[test]
   fn expands_template_tokens_once() {
      let mut track = track();
      track.artist = "{title}".to_owned();
      track.name = "Song {album}".to_owned();
      track.album = Some("{artist}".to_owned());
      assert_eq!(
         fill_template("By {artist} - {album} / {title} {unknown}", &track),
         "By {title} - {artist} / Song {album} {unknown}"
      );
      track.album = None;
      assert_eq!(
         fill_template("By {artist} / {album} / {title}", &track),
         "By {title} /  / Song {album}"
      );
      let mut huge = track;
      huge.artist = "a".repeat(100_000);
      let expanded = fill_template(&"{artist}".repeat(1024), &huge);
      assert_eq!(expanded.encode_utf16().count(), STATUS_NAME_UNITS);
      assert!(expanded.chars().all(|ch| ch == 'a'));
   }

   #[test]
   fn keeps_missing_album_absent() {
      let mut opts = options();
      opts.status_name = "{artist}: {title}".to_owned();
      opts.name_format = NameFormat::AlbumName;
      let mut track = track();
      track.album = None;
      let json = activity_json(&opts, &track);
      assert_eq!(text_at(&json, "name").as_deref(), Some("Artist: Song"));
      let assets = json.get("assets").expect("assets");
      assert_eq!(text_at(assets, "large_text"), None);
      assert_eq!(text_at(assets, "large_url"), None);

      opts.name_format = NameFormat::StatusName;
      opts.status_name = "{album}|{artist}|{title}".to_owned();
      let json = activity_json(&opts, &track);
      assert_eq!(text_at(&json, "name").as_deref(), Some("|Artist|Song"));
   }

   #[test]
   fn keys_and_bounds_caches() {
      assert_ne!(
         metadata_key("https://lb.example", "isrc:abc", "Release One"),
         metadata_key("https://lb.example", "isrc:abc", "Release Two")
      );
      assert_ne!(
         metadata_key("https://lb.example", "isrc:abc", "Release One"),
         metadata_key("https://other.example", "isrc:abc", "Release One")
      );
      let mut map: BTreeMap<String, (u64, CachedMetaStatus)> = BTreeMap::new();
      for index in 0..(MAX_CACHE_ENTRIES + 20) {
         insert_cached(
            &mut map,
            format!("m{index}"),
            CachedMetaStatus::Found(CachedMeta::default()),
            1_000,
         );
      }
      assert_eq!(map.len(), MAX_CACHE_ENTRIES);
      prune_cached(&mut map, 1_000 + CACHE_TTL_MS);
      assert!(map.is_empty());

      let mut covers: BTreeMap<String, (u64, CachedCover)> = BTreeMap::new();
      insert_cached(
         &mut covers,
         "a".to_owned(),
         CachedCover::Found("one".to_owned()),
         100,
      );
      insert_cached(
         &mut covers,
         "b".to_owned(),
         CachedCover::Missing,
         100 + CACHE_TTL_MS,
      );
      assert!(!covers.contains_key("a"));
      assert!(covers.contains_key("b"));

      for index in 0..=MAX_CACHE_ENTRIES {
         let at = 2_000 + index as u64;
         let status = if index % 2 == 0 {
            CachedMetaStatus::Missing
         } else {
            CachedMetaStatus::Found(CachedMeta::default())
         };
         insert_cached(&mut map, format!("n{index}"), status, at);
      }
      assert_eq!(map.len(), MAX_CACHE_ENTRIES);
      assert!(!map.contains_key("n0"));
      assert!(map.contains_key(&format!("n{MAX_CACHE_ENTRIES}")));
   }
}

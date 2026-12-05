use std::{
   cell::RefCell,
   collections::BTreeMap,
};

use exports::sunbird::plugin::discord_write_handler::RequestVerdict;
use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
      Pattern,
      Request,
      Route,
   },
   discord_write::intercept_requests,
   entities::Body,
   host::{
      defer,
      now,
   },
   log::{
      Level,
      write,
   },
   storage,
   ui::{
      copy,
      toast,
   },
};

const STATS_KEY: &str = "stats";

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum ActionMode {
   #[choice(value = "drop", label = "Block — drop the request")]
   Drop,
   #[choice(value = "neutralize", label = "Neutralize — send an empty JSON object")]
   Neutralize,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "protectionEnabled",
      title = "Enable No Telemetry protection",
      description = "Master switch. When disabled, all monitored requests are allowed.",
      default = true
   )]
   protection_enabled: bool,

   #[setting(
      key = "gameBadgeCompatibility",
      title = "Game badge compatibility (allow /science)",
      description = "Allows all POST /science traffic and GET /applications/detectable. This may help Game Time / Game Variety badge progress, but is not guaranteed and also allows other /science analytics events.",
      default = false
   )]
   game_badge_compatibility: bool,

   #[setting(
      key = "blockScience",
      title = "Protect analytics events (/science)",
      description = "Enable the selected action for Discord's main batched analytics route.",
      default = true
   )]
   block_science: bool,
   #[setting(
      key = "modeScience",
      title = "Handling mode — /science",
      description = "Drop prevents the request from being sent. Neutralize replaces the POST body with {} and still sends the request; Discord may reject that body.",
      default = ActionMode::Drop
   )]
   mode_science: ActionMode,

   #[setting(
      key = "blockMetrics",
      title = "Protect client metrics (/metrics)",
      description = "Enable the selected action for client performance and usage metrics.",
      default = true
   )]
   block_metrics: bool,
   #[setting(
      key = "modeMetrics",
      title = "Handling mode — /metrics",
      description = "Drop prevents the request from being sent. Neutralize replaces its POST body with {}.",
      default = ActionMode::Drop
   )]
   mode_metrics: ActionMode,

   #[setting(
      key = "blockTrack",
      title = "Protect legacy tracking (/track)",
      description = "Enable the selected action for the legacy tracking endpoint.",
      default = true
   )]
   block_track: bool,
   #[setting(
      key = "modeTrack",
      title = "Handling mode — /track",
      description = "Drop prevents the request from being sent. Neutralize replaces its POST body with {}.",
      default = ActionMode::Drop
   )]
   mode_track: ActionMode,

   #[setting(
      key = "blockTelemetry",
      title = "Protect additional telemetry (/telemetry)",
      description = "Optional endpoint. Disabled by default because its use varies between Discord client builds.",
      default = false
   )]
   block_telemetry: bool,
   #[setting(
      key = "modeTelemetry",
      title = "Handling mode — /telemetry",
      description = "Drop prevents the request from being sent. Neutralize replaces its POST body with {}.",
      default = ActionMode::Drop
   )]
   mode_telemetry: ActionMode,

   #[setting(
      key = "blockAnalytics",
      title = "Protect additional analytics (/analytics)",
      description = "Optional endpoint. Disabled by default to avoid interfering with unknown features.",
      default = false
   )]
   block_analytics: bool,
   #[setting(
      key = "modeAnalytics",
      title = "Handling mode — /analytics",
      description = "Drop prevents the request from being sent. Neutralize replaces its POST body with {}.",
      default = ActionMode::Drop
   )]
   mode_analytics: ActionMode,

   #[setting(
      key = "blockGameDetection",
      title = "Block game-detection database",
      description = "GET endpoint with no request body. It can only be allowed or dropped; blocking may interfere with game detection and gaming badges.",
      default = false
   )]
   block_game_detection: bool,

   #[setting(
      key = "blockFriendSuggestions",
      title = "Block friend suggestions",
      description = "GET endpoint with no request body. Blocking may disable friend recommendations.",
      default = false
   )]
   block_friend_suggestions: bool,

   #[setting(
      key = "notifyOnBlock",
      title = "Notify when a tracker is handled",
      description = "Shows a Phoenix toast for each dropped or neutralized request. Repeated Discord events can produce frequent toasts.",
      default = false
   )]
   notify_on_block: bool,

   #[setting(
      key = "collectStats",
      title = "Collect local statistics",
      description = "Counts dropped and neutralized requests separately. No request bodies or dynamic paths are saved.",
      default = true
   )]
   collect_stats: bool,

   #[setting(
      key = "persistStats",
      title = "Persist statistics between restarts",
      description = "Off by default. When enabled, saves only aggregate counters for the fixed route names.",
      default = false
   )]
   persist_stats: bool,

   #[setting(
      key = "logBlocks",
      title = "Log handled endpoints",
      description = "Logs only the static method and endpoint name, never query strings or payloads.",
      default = false
   )]
   log_blocks: bool,

   #[setting(
      key = "showCounters",
      title = "Show counters now (toggle on)",
      description = "Copies a detailed endpoint-by-endpoint counter report to the clipboard and shows a confirmation toast. Toggle off and on again to refresh it.",
      default = false
   )]
   show_counters: bool,

   #[setting(
      key = "resetCounters",
      title = "Reset counters now (toggle on)",
      description = "Resets all session counters. Toggle off and on again to reset them a second time.",
      default = false
   )]
   reset_counters: bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Science,
   Metrics,
   Track,
   Telemetry,
   Analytics,
   GameDetection,
   FriendSuggestions,
}

#[derive(Clone, Copy)]
struct RouteInfo {
   tag: Hook,
   key: &'static str,
   method: Method,
   path: &'static str,
   title: &'static str,
   description: &'static str,
}

const ROUTES: [RouteInfo; 7] = [
   RouteInfo {
      tag: Hook::Science,
      key: "science",
      method: Method::Post,
      path: "/science",
      title: "Analytics events",
      description: "Discord's batched analytics route. Game badge compatibility allows this entire stream, including its other analytics events.",
   },
   RouteInfo {
      tag: Hook::Metrics,
      key: "metrics",
      method: Method::Post,
      path: "/metrics",
      title: "Client metrics",
      description: "Client performance and usage metrics, when this client build uses the route.",
   },
   RouteInfo {
      tag: Hook::Track,
      key: "track",
      method: Method::Post,
      path: "/track",
      title: "Legacy tracking",
      description: "Legacy tracking endpoint, when present in the client build.",
   },
   RouteInfo {
      tag: Hook::Telemetry,
      key: "telemetry",
      method: Method::Post,
      path: "/telemetry",
      title: "Additional telemetry",
      description: "Optional endpoint; its use may vary between Discord client builds.",
   },
   RouteInfo {
      tag: Hook::Analytics,
      key: "analytics",
      method: Method::Post,
      path: "/analytics",
      title: "Additional analytics",
      description: "Optional endpoint; disabled by default to avoid interfering with unknown features.",
   },
   RouteInfo {
      tag: Hook::GameDetection,
      key: "gameDetection",
      method: Method::Get,
      path: "/applications/detectable",
      title: "Game-detection database",
      description: "GET request with no request body. It can only be allowed or dropped.",
   },
   RouteInfo {
      tag: Hook::FriendSuggestions,
      key: "friendSuggestions",
      method: Method::Get,
      path: "/friend-suggestions",
      title: "Friend suggestions",
      description: "GET request with no body. Blocking may disable friend recommendations; this is not a telemetry endpoint.",
   },
];

#[derive(Clone, Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct RouteCount {
   #[json(default)]
   dropped: u64,
   #[json(default)]
   neutralized: u64,
}

#[derive(Clone, Default, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Counters {
   #[json(rename = "droppedRequests", default)]
   dropped_requests: u64,
   #[json(rename = "neutralizedRequests", default)]
   neutralized_requests: u64,
   #[json(rename = "estimatedDroppedBodyBytes", default)]
   estimated_dropped_body_bytes: u64,
   #[json(rename = "estimatedNeutralizedBodyBytes", default)]
   estimated_neutralized_body_bytes: u64,
   #[json(rename = "startedAt", default)]
   started_at: u64,
   #[json(default)]
   routes: BTreeMap<String, RouteCount>,
}

impl Counters {
   fn fresh() -> Self {
      let mut counters = Self {
         started_at: now(),
         ..Self::default()
      };
      for route in ROUTES {
         counters.routes.insert(route.key.to_owned(), RouteCount::default());
      }
      counters
   }

   fn ensure_routes(&mut self) {
      for route in ROUTES {
         self.routes.entry(route.key.to_owned()).or_default();
      }
      if self.started_at == 0 {
         self.started_at = now();
      }
   }

   fn total(&self) -> u64 {
      self.dropped_requests.saturating_add(self.neutralized_requests)
   }
}

thread_local! {
   static COUNTERS: RefCell<Counters> = RefCell::new(Counters::fresh());
   static INTERCEPTORS: RefCell<Vec<Interceptor>> = const { RefCell::new(Vec::new()) };
}

fn bare_path(path: &str) -> &str {
   path.split(['?', '#']).next().unwrap_or(path)
}

fn same_method(left: Method, right: Method) -> bool {
   matches!(
      (left, right),
      (Method::Get, Method::Get)
         | (Method::Post, Method::Post)
         | (Method::Put, Method::Put)
         | (Method::Patch, Method::Patch)
         | (Method::Delete, Method::Delete)
   )
}

fn is_quest_progress(request: &Request) -> bool {
   if !matches!(request.method, Method::Post) {
      return false;
   }

   let path = bare_path(&request.path);
   let Some(rest) = path.strip_prefix("/quests/") else {
      return false;
   };

   let parts: Vec<&str> = rest.split('/').collect();
   if parts.len() != 2 && !(parts.len() == 3 && parts[2].is_empty()) {
      return false;
   }

   let id = parts[0];
   let action = parts[1];

   !id.is_empty()
      && id.bytes().all(|byte| byte.is_ascii_digit())
      && matches!(action, "heartbeat" | "video-progress")
}

fn route_enabled(options: &Options, route: RouteInfo) -> bool {
   if !options.protection_enabled {
      return false;
   }

   if options.game_badge_compatibility
      && matches!(route.tag, Hook::Science | Hook::GameDetection)
   {
      return false;
   }

   match route.key {
      "science" => options.block_science,
      "metrics" => options.block_metrics,
      "track" => options.block_track,
      "telemetry" => options.block_telemetry,
      "analytics" => options.block_analytics,
      "gameDetection" => options.block_game_detection,
      "friendSuggestions" => options.block_friend_suggestions,
      _ => false,
   }
}

fn selected_mode(options: &Options, route: RouteInfo) -> ActionMode {
   match route.key {
      "science" => options.mode_science,
      "metrics" => options.mode_metrics,
      "track" => options.mode_track,
      "telemetry" => options.mode_telemetry,
      "analytics" => options.mode_analytics,
      // GET endpoints have no body to replace. They always drop when enabled.
      _ => ActionMode::Drop,
   }
}

fn route_action(options: &Options, route: RouteInfo) -> Option<ActionMode> {
   if !route_enabled(options, route) {
      return None;
   }

   if matches!(route.method, Method::Get) {
      return Some(ActionMode::Drop);
   }

   Some(selected_mode(options, route))
}

fn request_matches(route: RouteInfo, request: &Request) -> bool {
   if !same_method(route.method, request.method) {
      return false;
   }

   let path = bare_path(&request.path);
   path == route.path || path == format!("{}/", route.path)
}

fn body_size(body: &Body) -> u64 {
   body.text().map_or(0, |text| text.len() as u64)
}

fn record_action(route: RouteInfo, action: ActionMode, bytes: u64, options: &Options) {
   if !options.collect_stats {
      return;
   }

   COUNTERS.with_borrow_mut(|stats| {
      match action {
         ActionMode::Drop => {
            stats.dropped_requests = stats.dropped_requests.saturating_add(1);
            stats.estimated_dropped_body_bytes =
               stats.estimated_dropped_body_bytes.saturating_add(bytes);
            let count = stats.routes.entry(route.key.to_owned()).or_default();
            count.dropped = count.dropped.saturating_add(1);
         },
         ActionMode::Neutralize => {
            stats.neutralized_requests = stats.neutralized_requests.saturating_add(1);
            stats.estimated_neutralized_body_bytes =
               stats.estimated_neutralized_body_bytes.saturating_add(bytes);
            let count = stats.routes.entry(route.key.to_owned()).or_default();
            count.neutralized = count.neutralized.saturating_add(1);
         },
      }
   });

   // Phoenix storage writes behind asynchronously; save on each handled
   // request so a plugin reload does not discard the final partial batch.
   if options.persist_stats {
      save_counters(options);
   }
}

fn save_counters(options: &Options) {
   if !options.collect_stats || !options.persist_stats {
      return;
   }

   let json = COUNTERS.with_borrow(|stats| stats.to_json());
   let _ = storage::set(STATS_KEY, &json);
}

fn clear_saved_counters() {
   storage::delete(STATS_KEY);
}

fn reset_counters(options: &Options) {
   COUNTERS.with_borrow_mut(|stats| *stats = Counters::fresh());
   if options.collect_stats && options.persist_stats {
      save_counters(options);
   } else {
      clear_saved_counters();
   }
}

fn notify_action(route: RouteInfo, action: ActionMode) {
   let description = match action {
      ActionMode::Drop => "dropped — request not sent",
      ActionMode::Neutralize => "neutralized — empty JSON body sent",
   };

   toast(&format!(
      "No Telemetry: {} {} — {}",
      match route.method {
         Method::Get => "GET",
         Method::Post => "POST",
         Method::Put => "PUT",
         Method::Patch => "PATCH",
         Method::Delete => "DELETE",
      },
      route.path,
      description
   ));
}

fn log_action(route: RouteInfo, action: ActionMode) {
   let verb = match action {
      ActionMode::Drop => "dropped",
      ActionMode::Neutralize => "neutralized",
   };
   write(
      Level::Info,
      &format!("No Telemetry: {verb} {} {}", route.method_name(), route.path),
   );
}

impl RouteInfo {
   fn method_name(self) -> &'static str {
      match self.method {
         Method::Get => "GET",
         Method::Post => "POST",
         Method::Put => "PUT",
         Method::Patch => "PATCH",
         Method::Delete => "DELETE",
      }
   }
}

fn handle_request(
   route: RouteInfo,
   request: Request,
   body: &Body,
) -> RequestVerdict {
   // These progress endpoints are not in ROUTES, but keep the guard explicit
   // so adding a broader path filter later cannot block them accidentally.
   if is_quest_progress(&request) {
      return RequestVerdict::Keep;
   }

   if !request_matches(route, &request) {
      return RequestVerdict::Keep;
   }

   let options = Options::load();
   let Some(action) = route_action(&options, route) else {
      return RequestVerdict::Keep;
   };

   let bytes = body_size(body);
   record_action(route, action, bytes, &options);

   if options.notify_on_block {
      // Queue UI work after this synchronous network hook returns. This avoids
      // trying to show a toast from inside the request-interception callback.
      let action_id = if matches!(action, ActionMode::Neutralize) { 1 } else { 0 };
      defer(route.tag.into(), action_id);
   }

   if options.log_blocks {
      log_action(route, action);
   }

   match action {
      ActionMode::Drop => RequestVerdict::Drop,
      ActionMode::Neutralize if matches!(route.method, Method::Post) => {
         RequestVerdict::Replace("{}".to_owned())
      },
      // A GET request has no outgoing body to neutralize; drop it instead.
      ActionMode::Neutralize => RequestVerdict::Drop,
   }
}

fn load_counters(options: &Options) {
   if !options.collect_stats || !options.persist_stats {
      COUNTERS.with_borrow_mut(|stats| *stats = Counters::fresh());
      clear_saved_counters();
      return;
   }

   let loaded = storage::get(STATS_KEY)
      .and_then(|text| Counters::parse(&text))
      .unwrap_or_else(Counters::fresh);

   COUNTERS.with_borrow_mut(|stats| {
      *stats = loaded;
      stats.ensure_routes();
   });
}

fn format_size(bytes: u64) -> String {
   if bytes < 1024 {
      format!("{bytes} B")
   } else if bytes < 1024 * 1024 {
      format!("{:.1} KB", bytes as f64 / 1024.0)
   } else if bytes < 1024 * 1024 * 1024 {
      format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
   } else {
      format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
   }
}

fn build_summary(options: &Options) -> String {
   COUNTERS.with_borrow(|stats| {
      let mut out = format!(
         "NO TELEMETRY — DETAILED COUNTERS\n\n\
          Protection: {}\n\
          Notifications: {}\n\
          Game badge compatibility: {}\n\n\
          Total handled: {}\n\
          Dropped requests (not sent): {}\n\
          Neutralized requests (empty JSON sent): {}\n\
          Original body bytes omitted by Drop: {}\n\
          Original body bytes replaced by Neutralize: {}\n\
          Session started (Unix ms): {}\n\n\
          ENDPOINT BREAKDOWN\n",
         if options.protection_enabled { "enabled" } else { "disabled" },
         if options.notify_on_block { "enabled" } else { "disabled" },
         if options.game_badge_compatibility { "enabled — /science and game catalogue are allowed" } else { "disabled" },
         stats.total(),
         stats.dropped_requests,
         stats.neutralized_requests,
         format_size(stats.estimated_dropped_body_bytes),
         format_size(stats.estimated_neutralized_body_bytes),
         stats.started_at,
      );

      for route in ROUTES {
         let count = stats.routes.get(route.key).cloned().unwrap_or_default();
         let current = match route_action(options, route) {
            None => "allowed (route disabled or master switch off)".to_owned(),
            Some(ActionMode::Drop) => "Drop — matching request is not sent".to_owned(),
            Some(ActionMode::Neutralize) => "Neutralize — POST body replaced with {}".to_owned(),
         };

         out.push_str(&format!(
            "\n{} {} — {}\n\
             Dropped: {} | Neutralized: {}\n\
             Current action: {}\n\
             Description: {}\n",
            route.method_name(),
            route.path,
            route.title,
            count.dropped,
            count.neutralized,
            current,
            route.description,
         ));
      }

      out.push_str(
         "\nHOW THE ACTIONS WORK\n\
          Drop cancels the matched request. Neutralize sends the POST request with its original body replaced by {}. Discord may reject an empty object if an endpoint requires specific fields. GET requests have no request body, so selecting protection for them always drops the request.\n\n\
          QUEST PROGRESS\n\
          POST /quests/{id}/heartbeat and POST /quests/{id}/video-progress are always allowed.\n\n\
          GAME BADGES\n\
          Discord does not document a dedicated Game Time / Game Variety reporting endpoint. Allowing /science is a broad exception and also sends its other analytics events. Discord's personalization setting and desktop app are also required.\n\n\
          PRIVACY & LIMITATIONS\n\
          Only aggregate counts for fixed route keys are saved. No request bodies, query strings, dynamic paths, headers, cookies or tokens are stored. Body-size figures count UTF-8 bytes when the body is readable as text. This is a targeted REST API filter, not a complete network firewall; it does not cover every WebSocket/gateway event, native diagnostic, crash report or other network destination."
      );

      out
   })
}

fn show_counters(options: &Options) {
   let summary = build_summary(options);
   copy(&summary);
   toast("No Telemetry: detailed counters copied to clipboard");
}

fn register_route(route: RouteInfo) -> Interceptor {
   // This is a prefix candidate filter; request_matches() performs the final
   // exact-path check and also accepts one trailing slash.
   let filter = Route {
      method: Some(route.method),
      endpoint: Endpoint::Path(Pattern {
         prefix: route.path.to_owned(),
         suffix: None,
      }),
   };

   intercept_requests(route.tag.into(), &filter)
}

struct NoTelemetry;

#[sunbird_sdk::plugin(
   settings: Options,
   tags: Hook,
   grants: [discord_write],
   description: "Blocks or neutralizes selected Discord telemetry requests",
   version: "1.5.0",
   author: "Toxin.Zero, Fluxenite",
)]
impl Plugin for NoTelemetry {
   async fn init() -> Result<(), String> {
      let options = Options::load();
      load_counters(&options);

      let interceptors = ROUTES
         .iter()
         .copied()
         .map(register_route)
         .collect();

      INTERCEPTORS.with_borrow_mut(|slot| *slot = interceptors);
      Ok(())
   }

   fn discord_request(
      tag: Hook,
      request: Request,
      body: &Body,
   ) -> RequestVerdict {
      let route = match tag {
         Hook::Science => ROUTES[0],
         Hook::Metrics => ROUTES[1],
         Hook::Track => ROUTES[2],
         Hook::Telemetry => ROUTES[3],
         Hook::Analytics => ROUTES[4],
         Hook::GameDetection => ROUTES[5],
         Hook::FriendSuggestions => ROUTES[6],
      };

      handle_request(route, request, body)
   }

   async fn deferred(tag: Hook, action_id: u64) {
      let route = match tag {
         Hook::Science => ROUTES[0],
         Hook::Metrics => ROUTES[1],
         Hook::Track => ROUTES[2],
         Hook::Telemetry => ROUTES[3],
         Hook::Analytics => ROUTES[4],
         Hook::GameDetection => ROUTES[5],
         Hook::FriendSuggestions => ROUTES[6],
      };
      let action = if action_id == 1 {
         ActionMode::Neutralize
      } else {
         ActionMode::Drop
      };
      notify_action(route, action);
   }

   async fn setting_changed(key: OptionsKey, options: Options) {
      match key {
         OptionsKey::ShowCounters if options.show_counters => {
            show_counters(&options);
         },
         OptionsKey::ResetCounters if options.reset_counters => {
            reset_counters(&options);
            toast("No Telemetry: counters reset");
         },
         OptionsKey::CollectStats if !options.collect_stats => {
            reset_counters(&options);
            clear_saved_counters();
         },
         OptionsKey::PersistStats if options.persist_stats => {
            save_counters(&options);
         },
         OptionsKey::PersistStats => {
            clear_saved_counters();
         },
         _ => {},
      }
   }
}

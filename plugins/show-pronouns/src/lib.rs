use std::{
    cell::RefCell,
    collections::HashMap,
};

use sunbird::plugin::{
    discord::{
        observe,
        Interceptor,
        Method,
        Request,
        Route,
    },
    entities::Body,
    gateway::{
        Filter,
        Payload,
        Subscription,
        subscribe,
    },
    host::{
        current_user,
        now,
    },
    json::{
        Kind as JsonKind,
        Value,
    },
    log::{
        Level,
        write,
    },
    storage,
    ui::{
        decorate,
        Decorator,
        Piece,
        Rendered,
    },
};

use sunbird_sdk::{
    Api,
    Decoration,
    Event,
};

const CACHE_KEY: &str = "show-pronouns-cache:global-v1";
const CACHE_LIMIT: usize = 5_000;
const POSITIVE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const EMPTY_TTL_MS: u64 = 12 * 60 * 60 * 1_000;
const PRONOUN_COLOR: u32 = 0xFF949BA4;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum PronounFormat {
    #[choice(value = "written", label = "As written")]
    Written,

    #[choice(value = "lowercase", label = "lowercase")]
    Lowercase,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
    #[setting(
        key = "format",
        title = "Pronoun format",
        description = "Preserve the capitalization entered by the user or display pronouns in lowercase.",
        default = PronounFormat::Written
    )]
    format: PronounFormat,

    #[setting(
        key = "showSelf",
        title = "Show my own pronouns",
        description = "Also display your pronouns next to your own name when a profile response can be safely attributed to your account.",
        default = true
    )]
    show_self: bool,

    #[setting(
        key = "fetchProfiles",
        title = "Observe profiles Discord loads",
        description = "Cache pronouns from numeric-user profile responses Discord requests itself. Responses for /users/@me/profile are skipped because their originating account cannot be reliably identified after an account switch. This plugin never sends profile requests.",
        default = false
    )]
    fetch_profiles: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
    Ready,
    Profile,
    AuthorName,
}

#[derive(Clone)]
struct Entry {
    text: String,
    fetched_at: u64,
    expires_at: u64,
}

#[derive(Clone, sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct StoredEntry {
    user_id: String,
    text: String,
    fetched_at: u64,
    expires_at: u64,
}

#[derive(Default)]
struct State {
    account_id: Option<u64>,
    cache: HashMap<u64, Entry>,

    decorator: Option<Decorator>,
    _subscriptions: Vec<Subscription>,
    _observers: Vec<Interceptor>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn log(level: Level, message: &str) {
    write(level, &format!("show-pronouns: {message}"));
}

fn invalidate(user_id: Option<u64>) {
    STATE.with_borrow(|state| {
        if let Some(decorator) = state.decorator.as_ref() {
            decorator.invalidate(user_id);
        }
    });
}

/// Pronouns belong to the profile owner, not the account viewing the profile.
///
/// This prevents profile data from being associated with the wrong account.
fn normalize(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

/// Removes the oldest entries until the cache is within its limit.
///
/// Returns the IDs of all evicted users. Callers must invalidate their
/// decorations after releasing the mutable STATE borrow.
fn trim_cache(state: &mut State) -> Vec<u64> {
    let mut evicted = Vec::new();

    while state.cache.len() > CACHE_LIMIT {
        let oldest_id = state
            .cache
            .iter()
            .min_by_key(|(_, entry)| entry.fetched_at)
            .map(|(user_id, _)| *user_id);

        let Some(oldest_id) = oldest_id else {
            break;
        };

        state.cache.remove(&oldest_id);
        evicted.push(oldest_id);
    }

    evicted
}

fn save_cache() {
    let json = STATE.with_borrow(|state| {
        let time = now();

        let rows = state
            .cache
            .iter()
            .filter(|(_, entry)| entry.expires_at > time)
            .map(|(user_id, entry)| StoredEntry {
                user_id: user_id.to_string(),
                text: entry.text.clone(),
                fetched_at: entry.fetched_at,
                expires_at: entry.expires_at,
            })
            .collect::<Vec<_>>();

        rows.to_json()
    });

    if let Err(error) = storage::set(CACHE_KEY, &json) {
        log(
            Level::Warn,
            &format!("could not save the pronoun cache: {}", error.name()),
        );
    }
}

fn load_cache() {
    let Some(json) = storage::get(CACHE_KEY) else {
        return;
    };

    let Some(rows) = Vec::<StoredEntry>::parse(&json) else {
        log(
            Level::Warn,
            "saved pronoun cache could not be parsed; starting with an empty cache",
        );
        return;
    };

    let time = now();

    STATE.with_borrow_mut(|state| {
        for row in rows {
            let Ok(user_id) = row.user_id.parse::<u64>() else {
                continue;
            };

            if row.fetched_at == 0
                || row.expires_at <= time
                || row.expires_at <= row.fetched_at
            {
                continue;
            }

            state.cache.insert(user_id, Entry {
                text: normalize(&row.text),
                fetched_at: row.fetched_at,
                expires_at: row.expires_at,
            });
        }

        // There is no decorator to invalidate yet during initialization.
        let _ = trim_cache(state);
    });
}

fn set_account(account_id: Option<u64>) {
    let changed = STATE.with_borrow_mut(|state| {
        if state.account_id == account_id {
            return false;
        }

        state.account_id = account_id;
        true
    });

    if changed {
        // The global profile cache is deliberately preserved.
        // Only author decorations need to be redrawn.
        invalidate(None);
    }
}

fn cached(user_id: u64) -> Option<Entry> {
    let time = now();

    STATE.with_borrow_mut(|state| {
        let expired = state
            .cache
            .get(&user_id)
            .is_some_and(|entry| entry.expires_at <= time);

        if expired {
            state.cache.remove(&user_id);
            return None;
        }

        state.cache.get(&user_id).cloned()
    })
}

fn pronouns_from_json(profile: &Value) -> Option<String> {
    let user_profile = profile.get("user_profile")?;

    match user_profile.kind() {
        JsonKind::Null => Some(String::new()),

        JsonKind::Object => match user_profile.get("pronouns") {
            None => Some(String::new()),

            Some(value) => match value.kind() {
                JsonKind::Null => Some(String::new()),

                JsonKind::Text => value.text().map(|text| text.to_owned()),

                _ => None,
            },
        },

        _ => None,
    }
}

/// Checks whether a request targets the special @me profile endpoint.
fn is_me_profile_request(request: &Request) -> bool {
    let path = request
        .path
        .split(['?', '#'])
        .next()
        .unwrap_or(&request.path);

    path == "/users/@me/profile"
}

/// Identifies a profile owner from a numeric user ID in the request path.
///
/// IMPORTANT:
/// The host resolves Request.user for an @me endpoint using the active
/// account at response interception time. It does not guarantee that this
/// is the account that originally sent the request.
///
/// The read-only response observer has no request-start callback with which
/// to reliably establish the originating account. Therefore, @me responses
/// are deliberately skipped instead of risking cross-account cache entries.
fn profile_id_from_request(request: &Request) -> Option<u64> {
    let path = request
        .path
        .split(['?', '#'])
        .next()
        .unwrap_or(&request.path);

    let rest = path.strip_prefix("/users/")?;
    let (id, suffix) = rest.split_once('/')?;

    if suffix != "profile" || id == "@me" {
        return None;
    }

    id.parse::<u64>().ok()
}

fn store_pronouns(user_id: u64, raw_text: &str) {
    let text = normalize(raw_text);
    let time = now();

    let ttl = if text.is_empty() {
        EMPTY_TTL_MS
    } else {
        POSITIVE_TTL_MS
    };

    let (changed, evicted_ids) = STATE.with_borrow_mut(|state| {
        let changed = state
            .cache
            .get(&user_id)
            .is_none_or(|entry| entry.text != text);

        state.cache.insert(user_id, Entry {
            text,
            fetched_at: time,
            expires_at: time.saturating_add(ttl),
        });

        // Eviction happens inside the borrow, but invalidation must happen
        // outside it because invalidate() borrows STATE again.
        let evicted_ids = trim_cache(state);

        (changed, evicted_ids)
    });

    // Redraw authors whose cache entries were evicted.
    for evicted_id in evicted_ids {
        if evicted_id != user_id {
            invalidate(Some(evicted_id));
        }
    }

    // Redraw the author whose pronouns were inserted or changed.
    if changed {
        invalidate(Some(user_id));
    }

    save_cache();
}

fn render_author(user_id: u64) -> Option<Rendered> {
    let options = Options::load();

    // Respect the option that hides the signed-in user's pronouns.
    if !options.show_self
        && STATE.with_borrow(|state| state.account_id == Some(user_id))
    {
        return None;
    }

    let Some(entry) = cached(user_id) else {
        return None;
    };

    if entry.text.is_empty() {
        return None;
    }

    let pronouns = match options.format {
        PronounFormat::Written => entry.text,

        PronounFormat::Lowercase => entry.text.to_lowercase(),
    };

    Some(Rendered {
        pieces: vec![Piece {
            text: format!("• {pronouns}"),
            color: Some(PRONOUN_COLOR),
            icons: Vec::new(),
        }],
        tint: None,
    })
}

struct ShowPronouns;

#[sunbird_sdk::plugin(
    tags: Hook,
    settings: Options,
    grants: [gateway, discord_read],
    description: "Shows pronouns from Discord profile responses without making profile requests",
    version: "0.3.2",
    author: "Toxin.Zero",
)]
impl Plugin for ShowPronouns {
    async fn init() -> Result<(), String> {
        // Restore cached profiles.
        load_cache();

        let all = Filter {
            channel: None,
            guild: None,
            author: None,
        };

        // READY initializes the active account where the gateway reports it.
        // Desktop account switches are handled separately by account_switched.
        let subscriptions = vec![
            subscribe(Hook::Ready.into(), Event::Ready.name(), all)?,
        ];

        // Observe Discord's own GET profile requests.
        // This does not send any requests or modify their responses.
        let profile_observer = observe(
            Hook::Profile.into(),
            &Route {
                method: Some(Method::Get),
                endpoint: Api::Profile.into(),
            },
        );

        // Add pronouns next to message author names.
        let decorator = decorate(
            Hook::AuthorName.into(),
            Decoration::AuthorName.name(),
            0,
        )
        .map_err(|error| error.name().to_owned())?;

        STATE.with_borrow_mut(|state| {
            state._subscriptions = subscriptions;
            state._observers = vec![profile_observer];
            state.decorator = Some(decorator);
        });

        // Initialize the active account.
        set_account(current_user());

        Ok(())
    }

    fn render(tag: Hook, id: u64) -> Option<Rendered> {
        if tag != Hook::AuthorName {
            return None;
        }

        render_author(id)
    }

    async fn gateway_event(tag: Hook, payload: &Payload) {
        if tag != Hook::Ready {
            return;
        }

        let json = payload.json();

        let account_id = json
            .get("user")
            .and_then(|user| user.get("id"))
            .and_then(|id| id.text())
            .and_then(|id| id.parse::<u64>().ok())
            .or_else(current_user);

        set_account(account_id);
    }

    /// Desktop account switches do not send READY.
    ///
    /// The SDK's account-handler export supplies the account that has
    /// come to the foreground. Update the active account without clearing
    /// the shared profile cache.
    async fn account_switched(user: u64) {
        set_account(Some(user));
    }

    async fn discord_response(
        tag: Hook,
        request: Request,
        status: u16,
        body: &Body,
    ) {
        if tag != Hook::Profile || !Options::load().fetch_profiles {
            return;
        }

        // A 429 is not cached, but it must not prevent later successful
        // responses from being stored. The plugin never sends requests.
        if status == 429 {
            log(
                Level::Debug,
                "Discord returned HTTP 429 for an observed profile request",
            );
            return;
        }

        // Only successful profile responses can populate the cache.
        if !(200..300).contains(&status) {
            return;
        }

        let Some(user_id) = profile_id_from_request(&request) else {
            if is_me_profile_request(&request) {
                log(
                    Level::Debug,
                    "skipping /users/@me/profile response because its originating account cannot be identified safely",
                );
            } else {
                log(
                    Level::Debug,
                    "could not identify the owner of an observed profile response",
                );
            }

            return;
        };

        let Some(profile) = body.json() else {
            log(
                Level::Debug,
                "profile response could not be decoded; it was not cached",
            );
            return;
        };

        let Some(pronouns) = pronouns_from_json(&profile) else {
            log(
                Level::Debug,
                &format!(
                    "profile response for {user_id} contained an invalid pronouns field; it was not cached"
                ),
            );
            return;
        };

        // Store by the numeric profile owner ID.
        // @me responses are skipped because the host resolves Request.user
        // at response interception time, which may be after an account switch.
        store_pronouns(user_id, &pronouns);
    }

    async fn setting_changed(_key: OptionsKey, _options: Options) {
        // Redraw author names when display settings change.
        invalidate(None);
    }
}

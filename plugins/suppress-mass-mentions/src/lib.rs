use std::{
   cell::RefCell,
   collections::{
      BTreeMap,
      HashSet,
   },
   fmt::Write as _,
};

use sunbird::plugin::{
   discord::{
      RequestError,
      Response,
   },
   discord_write::{
      Write,
      WriteMethod,
      send,
      send_as,
   },
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      sleep,
   },
   json::{
      Kind as JsonKind,
      Value as Json,
   },
   log::{
      Level,
      write as log_write,
   },
   settings::{
      Choice,
      Field,
      FieldKind,
      Kind,
      Multiselect,
      Value as SettingValue,
      define_page,
      get_list,
   },
   storage,
   stores::{
      Cell,
      sql,
   },
   ui::toast,
};
use sunbird_sdk::Event;

const KEY_SCOPE: &str = "scope";
const KEY_SKIP: &str = "skip";
const KEY_APPLY: &str = "apply";
const KEY_UNDO: &str = "undo";
const CHUNK_SIZE: usize = 50;
const CHUNK_DELAY_MS: u32 = 1_000;
const MAX_RATE_LIMIT_RETRIES: u8 = 2;
const MAX_RETRY_WAIT_MS: u32 = 15_000;

#[derive(Clone, Copy, Default, PartialEq, Eq, sunbird_sdk::Choice)]
enum Scope {
   #[default]
   #[choice(value = "all", label = "Every server")]
   All,
   #[choice(value = "except", label = "Every server except selected")]
   Except,
}

#[expect(
   clippy::struct_excessive_bools,
   reason = "each switch setting is a bool field"
)]
#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "everyone",
      title = "Suppress @everyone and @here",
      description = "Mute @everyone and @here notifications on Discord's servers",
      default = true
   )]
   everyone:   bool,
   #[setting(
      key = "roles",
      title = "Suppress role mentions",
      description = "Mute @role notifications on Discord's servers",
      default = true
   )]
   roles:      bool,
   #[setting(
      key = "highlights",
      title = "Suppress highlights",
      description = "Disable highlight notifications on Discord's servers",
      default = false
   )]
   highlights: bool,
   #[setting(
      key = "events",
      title = "Mute new events",
      description = "Mute scheduled event notifications on Discord's servers",
      default = false
   )]
   events:     bool,
   #[setting(
      key = "scope",
      title = "Servers",
      description = "Apply to every server or pick servers to skip",
      default = Scope::All
   )]
   scope:      Scope,
}

#[derive(sunbird_sdk::ToJson)]
struct MentionPatch {
   #[json(skip_if_none)]
   suppress_everyone:     Option<bool>,
   #[json(skip_if_none)]
   suppress_roles:        Option<bool>,
   #[json(skip_if_none)]
   notify_highlights:     Option<u8>,
   #[json(skip_if_none)]
   mute_scheduled_events: Option<bool>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct GuildPrefs {
   everyone:   bool,
   roles:      bool,
   highlights: u8,
   events:     bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ActionState {
   #[default]
   Idle,
   ConfirmApply(usize),
   ConfirmUndo,
   Running,
}

#[derive(Clone, Copy)]
enum OpKind {
   Apply,
   Undo,
}

impl OpKind {
   const fn gerund(self) -> &'static str {
      match self {
         Self::Apply => "updating",
         Self::Undo => "restoring",
      }
   }

   const fn past(self) -> &'static str {
      match self {
         Self::Apply => "Updated",
         Self::Undo => "Restored",
      }
   }

   const fn infinitive(self) -> &'static str {
      match self {
         Self::Apply => "update",
         Self::Undo => "restore",
      }
   }
}

struct SendOutcome {
   updated_ids: Vec<u64>,
   completed:   bool,
   switched:    bool,
}

#[derive(Default)]
struct State {
   action:      ActionState,
   has_backup:  bool,
   scope:       Scope,
   guilds:      BTreeMap<u64, String>,
   account_gen: u64,
   setting_gen: u64,
}

/// Previous values per server, grouped by the patch that restores them.
type Backup = BTreeMap<String, Vec<u64>>;

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
   static READY_HOOK: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

fn current_gen() -> u64 {
   STATE.with_borrow(|state| state.account_gen)
}

fn is_current_op(generation: u64, account: Option<u64>) -> bool {
   current_user() == account && current_gen() == generation
}

fn switched_away(generation: u64, account: Option<u64>, message: &str) -> bool {
   let same_gen = current_gen() == generation;
   if same_gen && current_user() == account {
      return false;
   }
   if same_gen {
      set_idle(has_saved_backup(current_user()));
   }
   toast(message);
   true
}

fn backup_key(account: Option<u64>) -> String {
   account.map_or_else(|| "backup".to_owned(), |user| format!("backup:{user}"))
}

fn has_saved_backup(account: Option<u64>) -> bool {
   load_backup(account).is_some()
}

fn load_backup(account: Option<u64>) -> Option<Backup> {
   let mut backup = Backup::parse(&storage::get(&backup_key(account))?)?;
   backup.retain(|patch, ids| {
      !ids.is_empty() && Json::parse(patch).is_some_and(|json| json.kind() == JsonKind::Object)
   });
   (!backup.is_empty()).then_some(backup)
}

/// Whether storage now holds exactly `backup` (an empty one deletes the entry).
fn save_backup(account: Option<u64>, backup: &Backup) -> bool {
   if backup.is_empty() {
      storage::delete(&backup_key(account));
      return true;
   }
   match storage::set(&backup_key(account), &backup.to_json()) {
      Ok(()) => true,
      Err(err) => {
         log_write(
            Level::Warn,
            &format!("could not save local undo backup: {}", err.name()),
         );
         false
      },
   }
}

/// Keeps the servers that were (`updated`) or were not (`!updated`) in `done`.
fn filter_backup(backup: &Backup, done: &[u64], updated: bool) -> Backup {
   backup
      .iter()
      .filter_map(|(patch, ids)| {
         let kept = ids
            .iter()
            .copied()
            .filter(|id| done.contains(id) == updated)
            .collect::<Vec<_>>();
         (!kept.is_empty()).then_some((patch.clone(), kept))
      })
      .collect()
}

fn cell_guild_id(cell: &Cell) -> Option<u64> {
   let raw = match cell {
      Cell::Integer(value) => return u64::try_from(*value).ok().filter(|&id| id != 0),
      Cell::Text(text) => text.as_str(),
      Cell::Blob(bytes) => std::str::from_utf8(bytes).ok()?,
      Cell::Null | Cell::Real(_) => return None,
   };
   let tail = raw.split(':').next_back().unwrap_or(raw);
   (!tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit()))
      .then(|| tail.parse::<u64>().ok().filter(|&id| id != 0))
      .flatten()
}

fn cell_bool(cell: Option<&Cell>) -> bool {
   match cell {
      Some(Cell::Integer(value)) => *value != 0,
      Some(Cell::Text(text)) => text == "1" || text.eq_ignore_ascii_case("true"),
      _ => false,
   }
}

fn cell_u8(cell: Option<&Cell>) -> u8 {
   match cell {
      Some(Cell::Integer(value)) => u8::try_from(*value).unwrap_or(0),
      Some(Cell::Text(text)) => text.parse::<u8>().unwrap_or(0),
      _ => 0,
   }
}

fn plural(count: usize, word: &str) -> String {
   let suffix = if count == 1 { "" } else { "s" };
   format!("{count} {word}{suffix}")
}

fn skipped_note(skipped: usize) -> String {
   if skipped > 0 {
      format!(" ({skipped} skipped)")
   } else {
      String::new()
   }
}

fn bulk_body(guild_ids: &[u64], patch: &str) -> String {
   let mut out = String::from("{\"guilds\":{");
   for (index, id) in guild_ids.iter().enumerate() {
      if index > 0 {
         out.push(',');
      }
      let _ = write!(out, "\"{id}\":{patch}");
   }
   out.push_str("}}");
   out
}

fn retry_after_ms(body: &str) -> u32 {
   Json::parse(body)
      .and_then(|value| value.get("retry_after"))
      .and_then(|value| value.number())
      .filter(|secs| secs.is_finite() && *secs >= 0.0)
      .and_then(|secs| {
         format!("{:.0}", (secs * 1_000.0).min(f64::from(MAX_RETRY_WAIT_MS)))
            .parse::<u32>()
            .ok()
      })
      .unwrap_or(CHUNK_DELAY_MS)
}

fn read_skipped() -> HashSet<u64> {
   get_list(KEY_SKIP)
      .unwrap_or_default()
      .into_iter()
      .filter_map(|raw| raw.parse::<u64>().ok())
      .collect()
}

fn build_backup(options: &Options, targets: &[u64], current: &BTreeMap<u64, GuildPrefs>) -> Backup {
   let mut by_patch = Backup::new();
   for &id in targets {
      let prev = current.get(&id).copied().unwrap_or_default();
      let patch = MentionPatch {
         suppress_everyone:     options.everyone.then_some(prev.everyone),
         suppress_roles:        options.roles.then_some(prev.roles),
         notify_highlights:     options.highlights.then_some(prev.highlights),
         mute_scheduled_events: options.events.then_some(prev.events),
      }
      .to_json();
      by_patch.entry(patch).or_default().push(id);
   }
   by_patch
}

fn button(key: &str, title: String, description: &str) -> Field {
   Field {
      key: key.to_owned(),
      title,
      description: Some(description.to_owned()),
      kind: FieldKind::Basic(Kind::Button(None)),
   }
}

fn define_settings(state: &State) {
   let apply_title = match state.action {
      ActionState::ConfirmApply(count) => {
         format!("Press again to apply to {}", plural(count, "server"))
      },
      ActionState::Running => "Working...".to_owned(),
      ActionState::Idle | ActionState::ConfirmUndo => "Apply to servers".to_owned(),
   };
   let mut fields = Options::specs()
      .into_iter()
      .map(|spec| {
         Field {
            key:         spec.key,
            title:       spec.title,
            description: spec.description,
            kind:        FieldKind::Basic(spec.kind),
         }
      })
      .collect::<Vec<_>>();
   if state.scope == Scope::Except {
      let mut sorted = state.guilds.iter().collect::<Vec<_>>();
      sorted.sort_by(|(id_a, name_a), (id_b, name_b)| {
         name_a
            .to_lowercase()
            .cmp(&name_b.to_lowercase())
            .then_with(|| id_a.cmp(id_b))
      });
      let options = sorted
         .into_iter()
         .map(|(id, name)| {
            Choice {
               value: id.to_string(),
               label: name.clone(),
            }
         })
         .collect();
      fields.push(Field {
         key:         KEY_SKIP.to_owned(),
         title:       "Servers to skip".to_owned(),
         description: Some("Selected servers stay untouched when applying".to_owned()),
         kind:        FieldKind::Multiselect(Multiselect {
            options,
            default: Vec::new(),
         }),
      });
   }
   fields.push(button(
      KEY_APPLY,
      apply_title,
      "Applies only the enabled options to non-skipped servers",
   ));
   if state.has_backup {
      let title = if state.action == ActionState::ConfirmUndo {
         "Press again to restore changed settings"
      } else {
         "Undo last apply"
      };
      fields.push(button(
         KEY_UNDO,
         title.to_owned(),
         "Restores the saved settings from before last apply",
      ));
   }
   define_page(&fields);
}

fn redraw() {
   STATE.with_borrow(define_settings);
}

fn set_action(action: ActionState) {
   if STATE.with_borrow_mut(|state| std::mem::replace(&mut state.action, action) != action) {
      redraw();
   }
}

fn set_idle(has_backup: bool) {
   let changed = STATE.with_borrow_mut(|state| {
      let changed = state.action != ActionState::Idle || state.has_backup != has_backup;
      state.action = ActionState::Idle;
      state.has_backup = has_backup;
      changed
   });
   if changed {
      redraw();
   }
}

async fn send_pinned(
   account: Option<u64>,
   method: WriteMethod,
   path: String,
   body: Option<String>,
) -> Result<Response, RequestError> {
   let active = current_user();
   if active != account {
      return Err(RequestError::NoSessionYet);
   }
   let request = Write { method, path, body };
   match active {
      Some(user) => send_as(user, request).await,
      None => send(request).await,
   }
}

/// Rows of the front account's cache. The runtime can fall back to another
/// account's cache, so the query also checks that the cache belongs to the
/// account we are acting for.
async fn own_cache_rows(select: &str) -> Option<Vec<Vec<Cell>>> {
   let me = current_user()?;
   let query = format!(
      "{select} WHERE (SELECT CAST(json_extract(CAST(v AS TEXT), '$.id') AS TEXT) FROM meta WHERE \
       k = 'me') = ?"
   );
   sql(query, vec![me.to_string()])
      .await
      .map(|rows| rows.rows)
      .inspect_err(|err| log_write(Level::Warn, &format!("could not read cache: {err}")))
      .ok()
}

async fn load_guilds() -> Option<BTreeMap<u64, String>> {
   let rows =
      own_cache_rows("SELECT k, json_extract(CAST(v AS TEXT), '$.properties.name') FROM guilds")
         .await?;
   Some(
      rows
         .iter()
         .filter_map(|row| {
            let id = row.first().and_then(cell_guild_id)?;
            let name = match row.get(1) {
               Some(Cell::Text(text)) => Some(text.trim().to_owned()),
               Some(Cell::Blob(bytes)) => {
                  String::from_utf8(bytes.clone())
                     .ok()
                     .map(|text| text.trim().to_owned())
               },
               _ => None,
            }
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| format!("Server {id}"));
            Some((id, name))
         })
         .collect(),
   )
}

async fn load_guild_prefs() -> Option<BTreeMap<u64, GuildPrefs>> {
   let rows = own_cache_rows(
      "SELECT k, json_extract(CAST(v AS TEXT), '$.suppress_everyone'), json_extract(CAST(v AS \
       TEXT), '$.suppress_roles'), json_extract(CAST(v AS TEXT), '$.notify_highlights'), \
       json_extract(CAST(v AS TEXT), '$.mute_scheduled_events') FROM user_guild_settings",
   )
   .await?;
   Some(
      rows
         .iter()
         .filter_map(|row| {
            let id = row.first().and_then(cell_guild_id)?;
            Some((id, GuildPrefs {
               everyone:   cell_bool(row.get(1)),
               roles:      cell_bool(row.get(2)),
               highlights: cell_u8(row.get(3)),
               events:     cell_bool(row.get(4)),
            }))
         })
         .collect(),
   )
}

enum ChunkResult {
   Done,
   Failed,
   Switched,
}

async fn send_chunk(
   account: Option<u64>,
   generation: u64,
   chunk: &[u64],
   patch: &str,
   op: OpKind,
   updated_ids: &mut Vec<u64>,
) -> ChunkResult {
   let mut retries = 0u8;
   loop {
      let switched_msg = format!(
         "Account changed after {} {}",
         op.gerund(),
         plural(updated_ids.len(), "server")
      );
      if switched_away(generation, account, &switched_msg) {
         log_write(
            Level::Warn,
            &format!(
               "stopped {} servers after account switch ({} done)",
               op.gerund(),
               updated_ids.len()
            ),
         );
         return ChunkResult::Switched;
      }
      let response = send_pinned(
         account,
         WriteMethod::Patch,
         "/users/@me/guilds/settings".to_owned(),
         Some(bulk_body(chunk, patch)),
      )
      .await;
      let err = match response {
         Ok(res) if (200..300).contains(&res.status) => {
            updated_ids.extend_from_slice(chunk);
            let done_msg = format!(
               "Account changed after {} {}",
               op.gerund(),
               plural(updated_ids.len(), "server")
            );
            return if switched_away(generation, account, &done_msg) {
               ChunkResult::Switched
            } else {
               ChunkResult::Done
            };
         },
         Ok(res) if res.status == 429 && retries < MAX_RATE_LIMIT_RETRIES => {
            if switched_away(generation, account, &switched_msg) {
               return ChunkResult::Switched;
            }
            retries += 1;
            sleep(retry_after_ms(&res.body)).await;
            continue;
         },
         Ok(res) => format!("HTTP {}", res.status),
         Err(RequestError::NoSessionYet) if updated_ids.is_empty() => {
            if switched_away(generation, account, &switched_msg) {
               return ChunkResult::Switched;
            }
            log_write(
               Level::Warn,
               &format!("failed {} server settings: no-session-yet", op.gerund()),
            );
            toast("Discord isn't connected yet");
            return ChunkResult::Failed;
         },
         Err(err) => err.name().to_owned(),
      };
      log_write(
         Level::Warn,
         &format!("failed {} server settings: {err}", op.gerund()),
      );
      if switched_away(generation, account, &switched_msg) {
         return ChunkResult::Switched;
      }
      let message = if updated_ids.is_empty() {
         format!("Couldn't {} server settings ({err})", op.infinitive())
      } else {
         format!(
            "{} {}, then failed ({err})",
            op.past(),
            plural(updated_ids.len(), "server")
         )
      };
      toast(&message);
      return ChunkResult::Failed;
   }
}

async fn send_groups(
   account: Option<u64>,
   generation: u64,
   groups: &Backup,
   op: OpKind,
) -> SendOutcome {
   let mut updated_ids = Vec::new();
   let mut sent_any = false;
   for (patch, targets) in groups {
      for chunk in targets.chunks(CHUNK_SIZE) {
         if sent_any {
            sleep(CHUNK_DELAY_MS).await;
         }
         sent_any = true;
         match send_chunk(account, generation, chunk, patch, op, &mut updated_ids).await {
            ChunkResult::Done => {},
            ChunkResult::Failed => {
               return SendOutcome {
                  updated_ids,
                  completed: false,
                  switched: false,
               };
            },
            ChunkResult::Switched => {
               return SendOutcome {
                  updated_ids,
                  completed: false,
                  switched: true,
               };
            },
         }
      }
   }
   SendOutcome {
      updated_ids,
      completed: true,
      switched: false,
   }
}

async fn handle_apply_press() {
   let (prior, generation, setting_gen) =
      STATE.with_borrow(|state| (state.action, state.account_gen, state.setting_gen));
   if prior == ActionState::Running {
      return;
   }

   let options = Options::load();
   let skipped_ids = if options.scope == Scope::Except {
      read_skipped()
   } else {
      HashSet::new()
   };
   if !options.everyone && !options.roles && !options.highlights && !options.events {
      set_action(ActionState::Idle);
      toast("Enable at least one option first");
      return;
   }

   let armed = matches!(prior, ActionState::ConfirmApply(_));
   let account = current_user();
   if armed {
      set_action(ActionState::Running);
   }

   let Some(guilds) = load_guilds().await else {
      if is_current_op(generation, account) {
         set_action(ActionState::Idle);
         toast("Couldn't read servers");
      }
      return;
   };
   if switched_away(generation, account, "Account changed before applying") {
      return;
   }
   let need_redraw = STATE.with_borrow_mut(|state| {
      let changed = state.guilds != guilds;
      state.guilds.clone_from(&guilds);
      changed && state.scope == Scope::Except
   });
   if need_redraw {
      redraw();
   }

   let targets = guilds
      .keys()
      .copied()
      .filter(|id| !skipped_ids.contains(id))
      .collect::<Vec<_>>();
   let skipped = guilds.len() - targets.len();
   if targets.is_empty() {
      set_action(ActionState::Idle);
      if skipped > 0 {
         toast(&format!("No servers updated{}", skipped_note(skipped)));
      } else {
         toast("No servers found yet");
      }
      return;
   }

   if !armed {
      let still_fresh = STATE.with_borrow(|state| {
         state.action != ActionState::Running && state.setting_gen == setting_gen
      });
      if still_fresh && is_current_op(generation, account) {
         set_action(ActionState::ConfirmApply(targets.len()));
      }
      return;
   }

   run_apply(account, generation, &options, targets, skipped).await;
}

async fn run_apply(
   account: Option<u64>,
   generation: u64,
   options: &Options,
   targets: Vec<u64>,
   skipped: usize,
) {
   let prefs = load_guild_prefs().await;
   if switched_away(generation, account, "Account changed before applying") {
      return;
   }
   let previous = load_backup(account);
   // Saved before the first request, so a crash mid-apply still leaves an Undo.
   let Some(backup) = prefs
      .map(|prefs| build_backup(options, &targets, &prefs))
      .filter(|backup| save_backup(account, backup))
   else {
      set_idle(previous.is_some());
      toast("Couldn't prepare an Undo backup, nothing was changed");
      return;
   };

   let patch = MentionPatch {
      suppress_everyone:     options.everyone.then_some(true),
      suppress_roles:        options.roles.then_some(true),
      notify_highlights:     options.highlights.then_some(1),
      mute_scheduled_events: options.events.then_some(true),
   }
   .to_json();
   let groups = Backup::from([(patch, targets)]);

   let outcome = send_groups(account, generation, &groups, OpKind::Apply).await;
   let mut kept = filter_backup(&backup, &outcome.updated_ids, true);
   if kept.is_empty() {
      kept = previous.unwrap_or_default();
   }
   save_backup(account, &kept);
   if !outcome.switched && is_current_op(generation, account) {
      set_idle(!kept.is_empty());
      if outcome.completed {
         toast(&format!(
            "Updated {}{}",
            plural(outcome.updated_ids.len(), "server"),
            skipped_note(skipped)
         ));
      }
   }
}

async fn handle_undo_press() {
   let (prior, has_backup, generation) =
      STATE.with_borrow(|state| (state.action, state.has_backup, state.account_gen));
   if !has_backup || prior == ActionState::Running {
      return;
   }
   if prior != ActionState::ConfirmUndo {
      set_action(ActionState::ConfirmUndo);
      return;
   }

   let account = current_user();
   let Some(groups) = load_backup(account) else {
      storage::delete(&backup_key(account));
      set_idle(false);
      toast("Undo backup no longer exists");
      return;
   };
   set_action(ActionState::Running);
   let outcome = send_groups(account, generation, &groups, OpKind::Undo).await;
   let remaining = filter_backup(&groups, &outcome.updated_ids, false);
   // If this save fails, the old backup stays and still covers what is left.
   save_backup(account, &remaining);
   let has_remaining = !remaining.is_empty();
   if !outcome.switched && is_current_op(generation, account) {
      set_idle(has_remaining);
      if outcome.completed {
         toast("Restored previous server settings");
      }
   }
}

struct SuppressMassMentions;

#[sunbird_sdk::plugin(
   grants: [gateway, discord_write],
   description: "Suppresses @everyone, @here, and role mentions across your servers",
   version: "0.1.0",
   min_sunbird: "2026.12.19.2012",
   author: "arprge",
)]
impl Plugin for SuppressMassMentions {
   async fn init() -> Result<(), String> {
      let guilds = load_guilds().await.unwrap_or_default();
      let has_backup = has_saved_backup(current_user());
      STATE.with_borrow_mut(|state| {
         state.action = ActionState::Idle;
         state.has_backup = has_backup;
         state.scope = Scope::All;
         state.guilds = guilds;
         define_settings(state);
      });
      let scope = Options::load().scope;
      let ready = match subscribe(0, Event::Ready.name(), Filter {
         channel: None,
         guild:   None,
         author:  None,
      }) {
         Ok(hook) => Some(hook),
         Err(err) => {
            log_write(
               Level::Warn,
               &format!("could not subscribe to READY: {}", err.name()),
            );
            None
         },
      };
      READY_HOOK.with_borrow_mut(|slot| *slot = ready);
      if scope != Scope::All {
         STATE.with_borrow_mut(|state| {
            state.scope = scope;
            define_settings(state);
         });
      }
      Ok(())
   }

   async fn gateway_event(_tag: u32, payload: &Payload) {
      let (generation, watch) =
         STATE.with_borrow(|state| (state.account_gen, state.scope == Scope::Except));
      if payload.event() != Event::Ready.name() || !watch {
         return;
      }
      if let Some(guilds) = load_guilds().await {
         let changed = STATE.with_borrow_mut(|state| {
            if state.account_gen != generation {
               return false;
            }
            let changed = state.guilds != guilds;
            state.guilds = guilds;
            changed
         });
         if changed {
            redraw();
         }
      }
   }

   async fn setting_changed(key: String, _value: SettingValue) {
      let next_scope = (key == KEY_SCOPE).then(|| Options::load().scope);
      let (generation, reload_guilds, need_redraw) = STATE.with_borrow_mut(|state| {
         state.setting_gen = state.setting_gen.wrapping_add(1);
         let mut dirty = matches!(
            state.action,
            ActionState::ConfirmApply(_) | ActionState::ConfirmUndo
         );
         if dirty {
            state.action = ActionState::Idle;
         }
         if let Some(scope) = next_scope
            && state.scope != scope
         {
            state.scope = scope;
            dirty = true;
         }
         (state.account_gen, next_scope == Some(Scope::Except), dirty)
      });
      if reload_guilds && let Some(guilds) = load_guilds().await {
         let updated = STATE.with_borrow_mut(|state| {
            if state.account_gen != generation {
               return false;
            }
            state.guilds = guilds;
            true
         });
         if updated {
            redraw();
         }
      } else if need_redraw {
         redraw();
      }
   }

   async fn account_switched(user: u64) {
      let has_backup = has_saved_backup(Some(user));
      let generation = STATE.with_borrow_mut(|state| {
         state.account_gen = state.account_gen.wrapping_add(1);
         state.action = ActionState::Idle;
         state.has_backup = has_backup;
         state.guilds.clear();
         define_settings(state);
         state.account_gen
      });
      let guilds = load_guilds().await.unwrap_or_default();
      let updated = STATE.with_borrow_mut(|state| {
         if state.account_gen != generation {
            return false;
         }
         state.guilds = guilds;
         true
      });
      if updated {
         redraw();
      }
   }

   async fn setting_pressed(key: String) {
      match key.as_str() {
         KEY_APPLY => handle_apply_press().await,
         KEY_UNDO => handle_undo_press().await,
         _ => {},
      }
   }
}

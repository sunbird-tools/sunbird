//! Linux screen-share audio isolation through `PipeWire`'s command line tools.

use std::{
   collections::{
      BTreeSet,
      HashMap,
   },
   fmt,
   fs,
   io::{
      Read,
      Write,
   },
   path::{
      Path,
      PathBuf,
   },
   process::{
      Child,
      Command,
      Stdio,
   },
   sync::{
      LazyLock,
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use serde::Deserialize;

const SINK_NAME: &str = "Sunbird_Stream_Sink";
const SINK_DESCRIPTION: &str = "Sunbird Stream Sink";
/// How often the pipe graph is checked while an application is isolated.
const RECONCILE_EVERY: Duration = Duration::from_secs(1);
/// How long a new share waits for Discord's soundshare capture to appear.
const CAPTURE_WAIT: Duration = Duration::from_secs(60);
/// How often a new share checks for its capture before it appears.
const CAPTURE_POLL: Duration = Duration::from_millis(250);
/// Longest any `PipeWire` tool or the sink keeper may block its caller.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
/// Reconcile attempts before a persistent failure releases the sink.
const MAX_FAILURES: u32 = 5;

#[derive(Clone, Copy)]
struct SinkIdentity {
   id:     u32,
   serial: Option<u32>,
}

impl SinkIdentity {
   fn matches(self, node: &Node) -> bool {
      node.id == self.id
         && node.is_owned_sink()
         && self
            .serial
            .is_none_or(|serial| node.serial() == Some(serial))
   }
}

#[derive(Clone, Copy)]
struct NodeIdentity {
   id:     u32,
   serial: u32,
}

impl NodeIdentity {
   fn of(node: &Node) -> Option<Self> {
      Some(Self {
         id:     node.id,
         serial: node.serial()?,
      })
   }

   fn matches(self, node: &Node) -> bool {
      node.id == self.id && node.serial() == Some(self.serial)
   }
}

struct Manager {
   target:            Vec<String>,
   /// The saved selection could not be read, so no selected applications are
   /// known until the user chooses. Keeps soundshare captures muted.
   restrict_unknown:  bool,
   /// Failure handling disconnected soundshare captures and an explicit
   /// selection must restore them.
   captures_muted:    bool,
   sink:              Option<SinkIdentity>,
   capture_id:        u32,
   active:            bool,
   capture_deadline:  Option<Instant>,
   original_monitors: HashMap<u64, NodeIdentity>,
   last_error:        Option<String>,
}

static MANAGER: LazyLock<Mutex<Manager>> = LazyLock::new(|| {
   Mutex::new(Manager {
      target:            Vec::new(),
      restrict_unknown:  false,
      captures_muted:    false,
      sink:              None,
      capture_id:        0,
      active:            false,
      capture_deadline:  None,
      original_monitors: HashMap::new(),
      last_error:        None,
   })
});
static WORKER: AtomicBool = AtomicBool::new(false);
/// The latest share start, carried through selection commits so a dialog from
/// an older share cannot change the current share's audio or saved selection.
static SHARE_SESSION: AtomicU64 = AtomicU64::new(0);
/// Sunbird's folder, where the selection is saved.
static HOME: OnceLock<PathBuf> = OnceLock::new();
/// The saved selection, a JSON array of application names.
const SAVED: &str = "stream-audio.json";
/// Our `pw-cli` child, which owns the sink and dies with this process.
static KEEPER_PID: AtomicU32 = AtomicU32::new(0);
/// This process, as the pid and `/proc` start time identifying its sink.
static OWNER: LazyLock<(u32, u64)> = LazyLock::new(|| {
   let pid = std::process::id();
   (pid, process_start_time(pid).unwrap_or(0))
});

fn own_owner() -> (u32, u64) {
   *OWNER
}

fn process_start_time(pid: u32) -> Option<u64> {
   let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
   let rest = stat.get(stat.rfind(')')? + 1..)?;
   rest.split_whitespace().nth(19)?.parse().ok()
}

fn owner_alive((pid, start): (u32, u64)) -> bool {
   process_start_time(pid).map_or_else(
      || Path::new("/proc").join(pid.to_string()).exists(),
      |actual| start == 0 || actual == start,
   )
}

fn sink_properties() -> String {
   let (pid, start) = own_owner();
   format!(
      "{{ factory.name=support.null-audio-sink node.name={SINK_NAME} \
       node.description=\"{SINK_DESCRIPTION}\" media.class=Audio/Sink node.virtual=true \
       sunbird.owner.pid={pid} sunbird.owner.start={start} audio.channels=2 audio.position=[FL \
       FR] channel_map=[FL FR] priority.session=0 priority.driver=0 }}"
   )
}

/// One active application audio stream a screen share can isolate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSource {
   pub node_id:  u32,
   pub app_name: String,
   pub label:    String,
}

/// Why a stream audio operation failed.
#[derive(Debug)]
pub struct StreamAudioError(String);

impl fmt::Display for StreamAudioError {
   fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
      formatter.write_str(&self.0)
   }
}

/// Why a selection change failed: applying it, or saving it for the next run.
#[derive(Debug)]
pub enum SetSourceError {
   Apply(StreamAudioError),
   Save(StreamAudioError),
}

impl fmt::Display for SetSourceError {
   fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
      match self {
         Self::Apply(err) | Self::Save(err) => err.fmt(formatter),
      }
   }
}

/// Whether a selection change belonged to the current share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetSourceOutcome {
   Applied,
   Stale,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(message: impl Into<String>) -> StreamAudioError {
   StreamAudioError(message.into())
}

/// Removes a sink left by a dead process and loads the saved selection for
/// the next share. Our own sink goes away with its `pw-cli` child at exit.
pub fn prepare(home: &Path) {
   let _ = HOME.set(home.to_owned());
   match dump() {
      Ok(snapshot) => {
         for node in snapshot
            .nodes
            .iter()
            .filter(|node| node.is_sunbird_sink() && !node.owner().is_some_and(owner_alive))
         {
            if let Err(err) = destroy_sink(node.id) {
               log::warn!(
                  "stream audio: could not remove stale sink {}: {err}",
                  node.id
               );
            }
         }
      },
      Err(err) => log::warn!("stream audio: could not inspect the audio graph at startup: {err}"),
   }
   let mut manager = lock(&MANAGER);
   match saved() {
      Ok(Some(target)) => manager.target = target,
      Ok(None) => manager.target = Vec::new(),
      Err(err) => {
         log::warn!("stream audio: {err}; share audio stays muted until a selection is chosen");
         manager.restrict_unknown = true;
      },
   }
}

/// Advances the share session without waiting on filesystem work.
pub fn begin_share() -> u64 {
   SHARE_SESSION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

/// The latest share session.
pub fn current_share() -> u64 {
   SHARE_SESSION.load(Ordering::Acquire)
}

/// Tells isolation that a share started, so the sink lives just for it.
pub fn start_share() -> Result<(), StreamAudioError> {
   let mut manager = lock(&MANAGER);
   manager.active = true;
   manager.capture_deadline = Some(Instant::now() + CAPTURE_WAIT);
   if !should_isolate(&manager) {
      return Ok(());
   }
   let _ = sync(&mut manager);
   if manager.active && should_isolate(&manager) {
      ensure_worker()?;
   }
   drop(manager);
   Ok(())
}

/// The selection saved by an earlier run, or `None` when none was saved.
fn saved() -> Result<Option<Vec<String>>, StreamAudioError> {
   let Some(home) = HOME.get() else {
      return Ok(None);
   };
   let path = home.join(SAVED);
   let bytes = match fs::read(&path) {
      Ok(bytes) => bytes,
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
      Err(err) => {
         return Err(failed(format!(
            "could not read the saved stream audio selection {}: {err}",
            path.display()
         )));
      },
   };
   serde_json::from_slice(&bytes).map(Some).map_err(|err| {
      failed(format!(
         "the saved stream audio selection {} is invalid: {err}",
         path.display()
      ))
   })
}

/// Writes `target` beside the saved selection so committing it is a quick
/// rename that does not hold a session lock across file I/O.
fn stage_save(target: &[String]) -> Result<(PathBuf, PathBuf), StreamAudioError> {
   let home = HOME.get().ok_or_else(|| {
      failed("could not save the stream audio selection: Sunbird's home is not ready")
   })?;
   let bytes = serde_json::to_vec(target)
      .map_err(|err| failed(format!("could not save the stream audio selection: {err}")))?;
   let path = home.join(SAVED);
   // Written aside under a process-unique name and moved, so a failed write
   // never truncates the previous selection and concurrent instances do not
   // rename each other's temporary file.
   let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
   fs::write(&tmp, bytes).map_err(|err| {
      failed(format!(
         "could not save the stream audio selection to {}: {err}",
         path.display()
      ))
   })?;
   Ok((tmp, path))
}

/// Moves a staged selection into place.
fn commit_save((tmp, path): &(PathBuf, PathBuf)) -> Result<(), StreamAudioError> {
   fs::rename(tmp, path).map_err(|err| {
      failed(format!(
         "could not save the stream audio selection to {}: {err}",
         path.display()
      ))
   })
}

/// Puts the earlier selection back after a stale commit raced a new share.
fn revert_saved(target: &[String]) {
   match stage_save(target).and_then(|staged| commit_save(&staged)) {
      Ok(()) => {},
      Err(err) => {
         log::warn!(
            "stream audio: could not restore the saved selection after a stale change: {err}"
         );
      },
   }
}

/// Active application audio streams, leaving out Discord Phoenix and our sink.
pub fn sources() -> Result<Vec<AudioSource>, StreamAudioError> {
   let snapshot = dump()?;
   let own_pid = std::process::id();
   let mut found = snapshot
      .nodes
      .iter()
      .filter(|node| node.props.media_class.as_deref() == Some("Stream/Output/Audio"))
      .filter(|node| !node.is_sunbird_sink() && !is_phoenix(&snapshot, node, own_pid))
      .filter_map(|node| {
         let app_name = app_name(node)?.to_owned();
         let label = node
            .props
            .node_description
            .as_deref()
            .filter(|label| !label.trim().is_empty())
            .unwrap_or(&app_name)
            .to_owned();
         Some(AudioSource {
            node_id: node.id,
            app_name,
            label,
         })
      })
      .collect::<Vec<_>>();
   found.sort_by(|left, right| {
      left
         .label
         .to_ascii_lowercase()
         .cmp(&right.label.to_ascii_lowercase())
         .then_with(|| left.node_id.cmp(&right.node_id))
   });
   Ok(found)
}

/// Isolates screen-share audio to `apps`, mixed together, or restores full
/// desktop audio for an empty list. Rejects a change from an older share.
pub fn set_source(session: u64, apps: Vec<String>) -> Result<SetSourceOutcome, SetSourceError> {
   let mut next: Vec<String> = Vec::new();
   for app in apps {
      if !app.trim().is_empty() && !next.contains(&app) {
         next.push(app);
      }
   }
   let mut manager = lock(&MANAGER);
   if current_share() != session {
      return Ok(SetSourceOutcome::Stale);
   }
   let previous = std::mem::replace(&mut manager.target, next);
   let previous_restrict = std::mem::replace(&mut manager.restrict_unknown, false);
   let previous_active = manager.active;
   let previous_deadline = manager.capture_deadline;
   if !manager.target.is_empty() {
      manager.active = true;
      manager.capture_deadline = Some(Instant::now() + CAPTURE_WAIT);
   }
   if let Err(err) = sync(&mut manager) {
      let stale = current_share() != session;
      restore_selection(
         &mut manager,
         previous,
         previous_restrict,
         previous_active,
         previous_deadline,
      );
      return if stale {
         Ok(SetSourceOutcome::Stale)
      } else {
         Err(SetSourceError::Apply(err))
      };
   }
   if current_share() != session {
      restore_selection(
         &mut manager,
         previous,
         previous_restrict,
         previous_active,
         previous_deadline,
      );
      return Ok(SetSourceOutcome::Stale);
   }
   if needs_work(&manager)
      && let Err(err) = ensure_worker()
   {
      restore_selection(
         &mut manager,
         previous,
         previous_restrict,
         previous_active,
         previous_deadline,
      );
      return Err(SetSourceError::Apply(err));
   }
   let staged = match stage_save(&manager.target) {
      Ok(staged) => staged,
      Err(err) => {
         drop(manager);
         return Err(SetSourceError::Save(err));
      },
   };
   let mut stale = current_share() != session;
   let mut saved = Ok(());
   if stale {
      let _ = fs::remove_file(&staged.0);
   } else {
      match commit_save(&staged) {
         Ok(()) => {
            if current_share() != session {
               // A new share started while the file moved; put the earlier
               // selection back so this stale choice is not kept.
               revert_saved(&previous);
               stale = true;
            }
         },
         Err(err) => {
            if current_share() == session {
               saved = Err(err);
            } else {
               stale = true;
            }
         },
      }
   }
   if stale {
      restore_selection(
         &mut manager,
         previous,
         previous_restrict,
         previous_active,
         previous_deadline,
      );
   }
   drop(manager);
   if stale {
      Ok(SetSourceOutcome::Stale)
   } else {
      saved
         .map(|()| SetSourceOutcome::Applied)
         .map_err(SetSourceError::Save)
   }
}

/// Restores the selection state of a failed or stale selection change.
fn restore_selection(
   manager: &mut Manager,
   target: Vec<String>,
   restrict_unknown: bool,
   active: bool,
   deadline: Option<Instant>,
) {
   manager.target = target;
   manager.restrict_unknown = restrict_unknown;
   manager.active = active;
   manager.capture_deadline = deadline;
   let _ = sync(manager);
   if needs_work(manager)
      && let Err(err) = ensure_worker()
   {
      log::warn!("stream audio: {err}");
   }
}

/// The applications screen-share audio is isolated to, in set order.
pub fn source() -> Vec<String> {
   lock(&MANAGER).target.clone()
}

/// Whether a saved selection existed but could not be read, leaving share
/// audio muted until the user picks one.
pub fn selection_invalid() -> bool {
   lock(&MANAGER).restrict_unknown
}

const fn should_isolate(manager: &Manager) -> bool {
   !manager.target.is_empty() || manager.restrict_unknown
}

fn has_resources(manager: &Manager) -> bool {
   manager.sink.is_some() || manager.capture_id != 0 || KEEPER_PID.load(Ordering::Acquire) != 0
}

fn needs_work(manager: &Manager) -> bool {
   (manager.active && should_isolate(manager)) || has_resources(manager)
}

fn ensure_worker() -> Result<(), StreamAudioError> {
   if WORKER.swap(true, Ordering::AcqRel) {
      return Ok(());
   }
   if let Err(err) = thread::Builder::new()
      .name("sunbird-stream-audio".to_owned())
      .spawn(worker)
   {
      WORKER.store(false, Ordering::Release);
      return Err(failed(format!("could not start reconcile thread: {err}")));
   }
   Ok(())
}

const fn poll_interval(manager: &Manager) -> Duration {
   if manager.capture_deadline.is_some() {
      CAPTURE_POLL
   } else {
      RECONCILE_EVERY
   }
}

fn worker() {
   let mut failures = 0u32;
   let mut wait = poll_interval(&lock(&MANAGER));
   loop {
      thread::sleep(wait);
      let mut manager = lock(&MANAGER);
      if !needs_work(&manager) {
         WORKER.store(false, Ordering::Release);
         return;
      }
      match sync(&mut manager) {
         Ok(()) => {
            failures = 0;
            wait = poll_interval(&manager);
            if !needs_work(&manager) {
               WORKER.store(false, Ordering::Release);
               return;
            }
         },
         Err(err) => {
            failures += 1;
            if failures >= MAX_FAILURES {
               log::warn!("stream audio: stopping after {failures} attempts: {err}");
               abandon(&mut manager);
               WORKER.store(false, Ordering::Release);
               drop(manager);
               phoenix_ui_desktop::toast(
                  "Screen share audio isolation stopped; see the console for details.",
               );
               return;
            }
            wait = RECONCILE_EVERY.saturating_mul(1 << failures.min(3));
         },
      }
   }
}

/// Mutes the soundshare captures before releasing isolation resources, so a
/// failed share never falls back to unselected desktop audio.
fn release_silently(manager: &mut Manager) -> Result<(), StreamAudioError> {
   let snapshot = dump()?;
   let own_pid = std::process::id();
   for capture in snapshot
      .nodes
      .iter()
      .filter(|node| is_soundshare_capture(&snapshot, node, own_pid))
   {
      for link in snapshot
         .links
         .iter()
         .filter(|link| link.input_node == capture.id)
      {
         manager.captures_muted = true;
         unlink_ports(link.output_port, link.input_port)?;
      }
   }
   let mut sinks = snapshot
      .nodes
      .iter()
      .filter(|node| node.is_owned_sink())
      .map(|node| node.id)
      .collect::<BTreeSet<_>>();
   if let Some(identity) = manager.sink
      && let Some(node) = snapshot.node(identity.id)
      && identity.matches(node)
   {
      sinks.insert(identity.id);
   }
   restore_captures(manager, &snapshot, &sinks)?;
   for &id in &sinks {
      destroy_sink(id)
         .map_err(|err| failed(format!("could not remove stream sink {id}: {err}")))?;
   }
   stop_keeper();
   manager.sink = None;
   manager.capture_id = 0;
   manager.original_monitors.clear();
   Ok(())
}

/// Tries once more to mute captures and release isolation, then drops lifecycle
/// state; if that fails, the sink stays alive instead of leaking audio.
fn abandon(manager: &mut Manager) {
   if let Err(err) = release_silently(manager) {
      log::warn!("stream audio: could not release isolation safely, keeping the sink: {err}");
      manager.active = false;
      manager.capture_deadline = None;
      return;
   }
   manager.active = false;
   manager.capture_deadline = None;
}

fn sync(manager: &mut Manager) -> Result<(), StreamAudioError> {
   let result = if should_isolate(manager) {
      reconcile(manager)
   } else {
      cleanup(manager)
   };
   match &result {
      Ok(()) => {
         if manager.last_error.take().is_some() {
            log::info!("stream audio: isolation is applying again");
         }
      },
      Err(err) => {
         let message = err.to_string();
         if manager.last_error.as_deref() != Some(message.as_str()) {
            log::warn!("stream audio: {message}");
            manager.last_error = Some(message);
         }
      },
   }
   result
}

fn reconcile(manager: &mut Manager) -> Result<(), StreamAudioError> {
   if !should_isolate(manager) {
      return Ok(());
   }
   let targets = manager.target.clone();
   let mut snapshot = dump()?;
   let own_pid = std::process::id();
   let capturing = snapshot
      .nodes
      .iter()
      .any(|node| is_soundshare_capture(&snapshot, node, own_pid));
   if !capturing {
      if manager.active
         && manager
            .capture_deadline
            .is_some_and(|deadline| Instant::now() < deadline)
      {
         return if has_resources(manager) {
            cleanup(manager)
         } else {
            Ok(())
         };
      }
      manager.active = false;
      manager.capture_deadline = None;
      return cleanup(manager);
   }
   manager.active = true;
   manager.capture_deadline = None;
   let sink_id = ensure_sink(manager, &mut snapshot)?;
   let sink_ports = snapshot
      .ports
      .iter()
      .filter(|port| port.node_id == sink_id)
      .collect::<Vec<_>>();
   let playback = sink_ports
      .iter()
      .copied()
      .filter(|port| port.direction == Direction::Input)
      .collect::<Vec<_>>();
   let monitors = sink_ports
      .iter()
      .copied()
      .filter(|port| port.direction == Direction::Output)
      .collect::<Vec<_>>();
   sync_target_links(&snapshot, sink_id, &targets, &playback)?;
   sync_captures(manager, sink_id, &snapshot, &monitors)?;
   Ok(())
}

/// Points Discord's share audio capture at our sink's monitor. Discord's
/// soundshare opens one record stream per playback stream; keep one of them
/// on the mix and unsubscribe the rest so only the selected applications
/// reach the share.
fn sync_captures(
   manager: &mut Manager,
   sink_id: u32,
   snapshot: &Snapshot,
   monitors: &[&Port],
) -> Result<(), StreamAudioError> {
   let own_pid = std::process::id();
   let captures = snapshot
      .nodes
      .iter()
      .filter(|node| is_soundshare_capture(snapshot, node, own_pid))
      .collect::<Vec<_>>();
   if captures.is_empty() {
      manager.capture_id = 0;
   } else {
      let targets = manager.target.clone();
      let current = captures
         .iter()
         .copied()
         .find(|node| node.id == manager.capture_id);
      let preferred = captures
         .iter()
         .copied()
         .find(|node| capture_target_selected(snapshot, node, &targets));
      let primary = current
         .filter(|node| capture_target_selected(snapshot, node, &targets))
         .or(preferred)
         .or(current)
         .unwrap_or(captures[0]);
      manager.capture_id = primary.id;
      for capture in captures {
         set_capture_links(snapshot, capture, monitors, capture.id == primary.id)?;
      }
   }
   let mut monitor_keys = BTreeSet::new();
   for capture in snapshot
      .nodes
      .iter()
      .filter(|node| is_monitor_capture(snapshot, node, own_pid))
   {
      let key = capture.key();
      monitor_keys.insert(key);
      if !manager.original_monitors.contains_key(&key)
         && let Some(origin) = snapshot
            .links
            .iter()
            .filter(|link| link.input_node == capture.id && link.output_node != sink_id)
            .find_map(|link| {
               let node = snapshot.node(link.output_node)?;
               let monitor = snapshot
                  .ports
                  .iter()
                  .find(|port| port.id == link.output_port)
                  .is_some_and(|port| port.monitor || port.name.starts_with("monitor"));
               let sink = node.props.media_class.as_deref() == Some("Audio/Sink");
               (monitor || sink).then_some(node).and_then(NodeIdentity::of)
            })
      {
         manager.original_monitors.insert(key, origin);
      }
      if !monitors.is_empty() {
         sync_capture_links(snapshot, capture, monitors)?;
      }
   }
   manager.original_monitors.retain(|key, _| {
      monitor_keys.contains(key)
         || snapshot.nodes.iter().any(|node| {
            node.key() == *key
               && snapshot
                  .links
                  .iter()
                  .all(|link| link.input_node != node.id || is_monitor_source(snapshot, link))
         })
   });
   Ok(())
}

fn capture_target_selected(snapshot: &Snapshot, capture: &Node, targets: &[String]) -> bool {
   target_playback(snapshot, capture)
      .is_some_and(|node| app_name(node).is_some_and(|name| targets.iter().any(|t| t == name)))
}

/// The playback stream a capture names, by object serial or node name.
fn target_playback<'a>(snapshot: &'a Snapshot, capture: &Node) -> Option<&'a Node> {
   let target = capture.props.target_object.as_ref()?;
   if let Some(serial) = target.u32() {
      return snapshot.nodes.iter().find(|node| {
         node.props.media_class.as_deref() == Some("Stream/Output/Audio")
            && node.props.object_serial.as_ref().and_then(Scalar::u32) == Some(serial)
      });
   }
   match target {
      Scalar::Text(name) => {
         snapshot.nodes.iter().find(|node| {
            node.props.media_class.as_deref() == Some("Stream/Output/Audio")
               && node.props.node_name.as_deref() == Some(name.as_str())
         })
      },
      Scalar::Bool(_) | Scalar::Float(_) | Scalar::Integer(_) => None,
   }
}

fn set_capture_links(
   snapshot: &Snapshot,
   capture: &Node,
   monitors: &[&Port],
   enabled: bool,
) -> Result<(), StreamAudioError> {
   // With no sink monitor ports yet, unlink the capture instead of leaving it
   // on its original source, so unchecked audio stays out of the share.
   let inputs = snapshot
      .ports
      .iter()
      .filter(|port| port.node_id == capture.id && port.direction == Direction::Input)
      .collect::<Vec<_>>();
   let inputs = stereo_ports(&inputs);
   let desired = if enabled {
      pair_ports(&inputs, monitors)
         .into_iter()
         .map(|(input, output)| (output, input))
         .collect::<BTreeSet<_>>()
   } else {
      BTreeSet::new()
   };
   let incoming = snapshot
      .links
      .iter()
      .filter(|link| link.input_node == capture.id)
      .collect::<Vec<_>>();
   for link in &incoming {
      if !desired.contains(&(link.output_port, link.input_port)) {
         unlink_ports(link.output_port, link.input_port)?;
      }
   }
   let have = incoming
      .iter()
      .map(|link| (link.output_port, link.input_port))
      .collect::<BTreeSet<_>>();
   for (output, input) in desired {
      if !have.contains(&(output, input)) {
         link_ports(output, input)?;
      }
   }
   Ok(())
}

fn ensure_sink(manager: &mut Manager, snapshot: &mut Snapshot) -> Result<u32, StreamAudioError> {
   let owned = snapshot
      .nodes
      .iter()
      .filter(|node| node.is_owned_sink())
      .map(|node| {
         SinkIdentity {
            id:     node.id,
            serial: node.serial(),
         }
      })
      .collect::<Vec<_>>();
   if let Some(&first) = owned.first() {
      for extra in &owned[1..] {
         let _ = destroy_sink(extra.id);
      }
      manager.sink = Some(first);
      return Ok(first.id);
   }
   create_sink()?;
   let deadline = Instant::now() + COMMAND_TIMEOUT;
   loop {
      *snapshot = dump()?;
      if let Some(node) = snapshot.nodes.iter().find(|node| node.is_owned_sink()) {
         let identity = SinkIdentity {
            id:     node.id,
            serial: node.serial(),
         };
         manager.sink = Some(identity);
         return Ok(identity.id);
      }
      if Instant::now() >= deadline {
         return Err(failed("pw-cli did not create the stream sink"));
      }
      thread::sleep(Duration::from_millis(25));
   }
}

fn cleanup(manager: &mut Manager) -> Result<(), StreamAudioError> {
   if !has_resources(manager) && !manager.captures_muted {
      manager.original_monitors.clear();
      return Ok(());
   }
   let snapshot = dump()?;
   let mut sinks = snapshot
      .nodes
      .iter()
      .filter(|node| node.is_owned_sink())
      .map(|node| node.id)
      .collect::<BTreeSet<_>>();
   if let Some(identity) = manager.sink
      && let Some(node) = snapshot.node(identity.id)
      && identity.matches(node)
   {
      sinks.insert(identity.id);
   }
   restore_soundshare_captures(&snapshot)?;
   manager.captures_muted = false;
   restore_captures(manager, &snapshot, &sinks)?;
   for &id in &sinks {
      destroy_sink(id)
         .map_err(|err| failed(format!("could not remove stream sink {id}: {err}")))?;
   }
   stop_keeper();
   manager.sink = None;
   manager.capture_id = 0;
   manager.original_monitors.clear();
   Ok(())
}

/// Puts soundshare capture streams back on the playback streams they name
/// before the sink goes away.
fn restore_soundshare_captures(snapshot: &Snapshot) -> Result<(), StreamAudioError> {
   let own_pid = std::process::id();
   for capture in snapshot
      .nodes
      .iter()
      .filter(|node| is_soundshare_capture(snapshot, node, own_pid))
   {
      let Some(target) = target_playback(snapshot, capture) else {
         continue;
      };
      let outputs = snapshot
         .ports
         .iter()
         .filter(|port| port.node_id == target.id && port.direction == Direction::Output)
         .collect::<Vec<_>>();
      let outputs = stereo_ports(&outputs);
      let inputs = snapshot
         .ports
         .iter()
         .filter(|port| port.node_id == capture.id && port.direction == Direction::Input)
         .collect::<Vec<_>>();
      let inputs = stereo_ports(&inputs);
      if outputs.is_empty() || inputs.is_empty() {
         return Err(failed(
            "restoring a soundshare capture: required audio ports are not available",
         ));
      }
      for (output, input) in pair_ports(&outputs, &inputs) {
         let already = snapshot
            .links
            .iter()
            .any(|link| link.output_port == output && link.input_port == input);
         if !already {
            link_ports(output, input)
               .map_err(|err| failed(format!("restoring a soundshare capture link: {err}")))?;
         }
      }
   }
   Ok(())
}

/// Puts own monitor captures back on the sink they listened to before sharing
/// replaced it with ours.
fn restore_captures(
   manager: &Manager,
   snapshot: &Snapshot,
   sinks: &BTreeSet<u32>,
) -> Result<(), StreamAudioError> {
   let own_pid = std::process::id();
   for port in snapshot
      .ports
      .iter()
      .filter(|port| port.direction == Direction::Input)
   {
      let Some(node) = snapshot.node(port.node_id) else {
         continue;
      };
      if node.props.media_class.as_deref() != Some("Stream/Input/Audio")
         || !is_own_phoenix(snapshot, node, own_pid)
         || is_soundshare_capture(snapshot, node, own_pid)
      {
         continue;
      }
      let key = node.key();
      let from_sink = snapshot
         .links
         .iter()
         .any(|link| link.input_port == port.id && sinks.contains(&link.output_node));
      // A failed move may have removed the capture's link to the sink before
      // it could attach the replacement; the recorded origin still lets us
      // restore it.
      if !from_sink && !manager.original_monitors.contains_key(&key) {
         continue;
      }
      let origin = manager
         .original_monitors
         .get(&key)
         .copied()
         .and_then(|identity| {
            snapshot
               .node(identity.id)
               .filter(|origin| identity.matches(origin))
         })
         .filter(|origin| {
            origin.props.media_class.as_deref() == Some("Audio/Sink") && !origin.is_sunbird_sink()
         })
         .or_else(|| default_sink(snapshot))
         .ok_or_else(|| {
            failed("the capture's original sink is unknown, keeping the stream sink")
         })?;
      let monitors = snapshot
         .ports
         .iter()
         .filter(|port| {
            port.node_id == origin.id
               && port.direction == Direction::Output
               && (port.monitor || port.name.starts_with("monitor"))
         })
         .collect::<Vec<_>>();
      let target = channel_port(&monitors, port.channel.as_deref())
         .ok_or_else(|| failed("the capture's original sink has no matching monitor port"))?;
      let already = snapshot
         .links
         .iter()
         .any(|link| link.output_port == target.id && link.input_port == port.id);
      if !already {
         link_ports(target.id, port.id)
            .map_err(|err| failed(format!("restoring a capture link: {err}")))?;
      }
   }
   Ok(())
}

fn sync_target_links(
   snapshot: &Snapshot,
   sink_id: u32,
   targets: &[String],
   playback: &[&Port],
) -> Result<(), StreamAudioError> {
   let own_pid = std::process::id();
   let mut desired = BTreeSet::new();
   for node in &snapshot.nodes {
      if node.props.media_class.as_deref() != Some("Stream/Output/Audio")
         || node.is_sunbird_sink()
         || is_phoenix(snapshot, node, own_pid)
         || !targets
            .iter()
            .any(|target| app_name(node) == Some(target.as_str()))
      {
         continue;
      }
      let outputs = snapshot
         .ports
         .iter()
         .filter(|port| port.node_id == node.id && port.direction == Direction::Output)
         .collect::<Vec<_>>();
      let outputs = stereo_ports(&outputs);
      for (output, input) in pair_ports(&outputs, playback) {
         desired.insert((output, input));
      }
   }
   let existing = snapshot
      .links
      .iter()
      .filter(|link| link.input_node == sink_id)
      .collect::<Vec<_>>();
   for link in &existing {
      if !desired.contains(&(link.output_port, link.input_port)) {
         unlink_ports(link.output_port, link.input_port)?;
      }
   }
   let have = existing
      .iter()
      .map(|link| (link.output_port, link.input_port))
      .collect::<BTreeSet<_>>();
   for (output, input) in desired {
      if !have.contains(&(output, input)) {
         link_ports(output, input)?;
      }
   }
   Ok(())
}

fn sync_capture_links(
   snapshot: &Snapshot,
   capture: &Node,
   monitors: &[&Port],
) -> Result<(), StreamAudioError> {
   let inputs = snapshot
      .ports
      .iter()
      .filter(|port| port.node_id == capture.id && port.direction == Direction::Input)
      .collect::<Vec<_>>();
   let inputs = stereo_ports(&inputs);
   let desired = pair_ports(&inputs, monitors)
      .into_iter()
      .map(|(input, output)| (output, input))
      .collect::<BTreeSet<_>>();
   let incoming = snapshot
      .links
      .iter()
      .filter(|link| link.input_node == capture.id)
      .collect::<Vec<_>>();
   for link in &incoming {
      if desired.contains(&(link.output_port, link.input_port)) {
         continue;
      }
      let monitor = snapshot
         .ports
         .iter()
         .find(|port| port.id == link.output_port)
         .is_some_and(|port| port.monitor || port.name.starts_with("monitor"))
         || snapshot
            .nodes
            .iter()
            .find(|node| node.id == link.output_node)
            .is_some_and(|node| node.props.media_class.as_deref() == Some("Audio/Sink"));
      if monitor {
         unlink_ports(link.output_port, link.input_port)?;
      }
   }
   let have = incoming
      .iter()
      .map(|link| (link.output_port, link.input_port))
      .collect::<BTreeSet<_>>();
   for (output, input) in desired {
      if !have.contains(&(output, input)) {
         link_ports(output, input)?;
      }
   }
   Ok(())
}

fn is_soundshare_capture(snapshot: &Snapshot, node: &Node, own_pid: u32) -> bool {
   node.props.media_class.as_deref() == Some("Stream/Input/Audio")
      && is_own_phoenix(snapshot, node, own_pid)
      && (node.props.application_name.as_deref() == Some("discord_capture")
         || node.props.node_name.as_deref() == Some("discord_capture")
         || node.props.media_name.as_deref() == Some("game capture"))
}

/// Whether a link comes from a sink monitor feed.
fn is_monitor_source(snapshot: &Snapshot, link: &Link) -> bool {
   let monitor_port = snapshot
      .ports
      .iter()
      .find(|port| port.id == link.output_port)
      .is_some_and(|port| port.monitor || port.name.starts_with("monitor"));
   let sink_node = snapshot
      .nodes
      .iter()
      .find(|source| source.id == link.output_node)
      .is_some_and(|source| source.props.media_class.as_deref() == Some("Audio/Sink"));
   monitor_port || sink_node
}

fn is_monitor_capture(snapshot: &Snapshot, node: &Node, own_pid: u32) -> bool {
   if node.props.media_class.as_deref() != Some("Stream/Input/Audio")
      || !is_own_phoenix(snapshot, node, own_pid)
      || is_soundshare_capture(snapshot, node, own_pid)
   {
      return false;
   }
   let incoming = snapshot
      .links
      .iter()
      .filter(|link| link.input_node == node.id)
      .collect::<Vec<_>>();
   let mut monitor_link = false;
   for link in &incoming {
      if is_monitor_source(snapshot, link) {
         monitor_link = true;
      } else {
         return false;
      }
   }
   if monitor_link {
      return true;
   }
   if node.props.capture_sink.as_ref().is_some_and(Scalar::flag) {
      return true;
   }
   if let Some(target) = &node.props.target_object {
      let sink_target = match target {
         Scalar::Text(text) => {
            text.ends_with(".monitor")
               || snapshot.nodes.iter().any(|candidate| {
                  candidate.props.media_class.as_deref() == Some("Audio/Sink")
                     && candidate.props.node_name.as_deref() == Some(text)
               })
         },
         _ => {
            target.u32().is_some_and(|id| {
               snapshot.nodes.iter().any(|candidate| {
                  candidate.id == id && candidate.props.media_class.as_deref() == Some("Audio/Sink")
               })
            })
         },
      };
      if sink_target {
         return true;
      }
   }
   node
      .props
      .driver_id
      .as_ref()
      .and_then(Scalar::u32)
      .is_some_and(|id| {
         snapshot.nodes.iter().any(|candidate| {
            candidate.id == id && candidate.props.media_class.as_deref() == Some("Audio/Sink")
         })
      })
}

/// Whether `node` is this Phoenix process's own audio stream. Falls back to
/// the Phoenix-wide check only when `PipeWire` reports no process id.
fn is_own_phoenix(snapshot: &Snapshot, node: &Node, own_pid: u32) -> bool {
   process_id(snapshot, node)
      .map_or_else(|| is_phoenix(snapshot, node, own_pid), |pid| pid == own_pid)
}

fn is_phoenix(snapshot: &Snapshot, node: &Node, own_pid: u32) -> bool {
   if process_id(snapshot, node) == Some(own_pid) {
      return true;
   }
   if let Some(client) = client_of(snapshot, node)
      && (client.props.process_binary.as_deref() == Some("discord-phoenix")
         || client.props.application_name.as_deref() == Some("discord-phoenix"))
   {
      return true;
   }
   node.props.application_name.as_deref() == Some("Discord")
      && node
         .props
         .node_name
         .as_deref()
         .is_some_and(|name| name.starts_with("discord-"))
}

fn process_id(snapshot: &Snapshot, node: &Node) -> Option<u32> {
   if let Some(pid) = node.props.process_id.as_ref().and_then(Scalar::u32) {
      return Some(pid);
   }
   let client = client_of(snapshot, node)?;
   client
      .props
      .process_id
      .as_ref()
      .and_then(Scalar::u32)
      .or_else(|| client.props.sec_pid.as_ref().and_then(Scalar::u32))
}

fn client_of<'a>(snapshot: &'a Snapshot, node: &Node) -> Option<&'a Client> {
   let id = node.props.client_id.as_ref().and_then(Scalar::u32)?;
   snapshot.clients.iter().find(|client| client.id == id)
}

fn app_name(node: &Node) -> Option<&str> {
   node
      .props
      .application_name
      .as_deref()
      .or(node.props.node_name.as_deref())
      .or(node.props.node_description.as_deref())
      .filter(|name| !name.trim().is_empty())
}

fn default_sink(snapshot: &Snapshot) -> Option<&Node> {
   let name = snapshot.default_sink.as_deref()?;
   snapshot.nodes.iter().find(|node| {
      node.props.media_class.as_deref() == Some("Audio/Sink")
         && !node.is_sunbird_sink()
         && node.props.node_name.as_deref() == Some(name)
   })
}

fn channel_port<'a>(ports: &'a [&'a Port], channel: Option<&str>) -> Option<&'a Port> {
   if let Some(channel) = channel
      && let Some(port) = ports
         .iter()
         .find(|port| port.channel.as_deref() == Some(channel))
   {
      return Some(port);
   }
   ports
      .iter()
      .find(|port| port.channel.is_none())
      .copied()
      .or_else(|| ports.first().copied())
}

fn stereo_ports<'a>(ports: &[&'a Port]) -> Vec<&'a Port> {
   let named = ports
      .iter()
      .copied()
      .filter(|port| matches!(port.channel.as_deref(), Some("FL" | "FR")))
      .collect::<Vec<_>>();
   if named.is_empty() {
      ports.iter().copied().take(2).collect()
   } else {
      named
   }
}

fn pair_ports(resource: &[&Port], sink: &[&Port]) -> Vec<(u32, u32)> {
   let mut used = BTreeSet::new();
   let mut pairs = Vec::with_capacity(resource.len());
   for port in resource {
      let matched = port
         .channel
         .as_deref()
         .and_then(|channel| {
            sink.iter().find(|sink_port| {
               sink_port.channel.as_deref() == Some(channel) && !used.contains(&sink_port.id)
            })
         })
         .or_else(|| sink.iter().find(|sink_port| !used.contains(&sink_port.id)));
      if let Some(sink_port) = matched
         && used.insert(sink_port.id)
      {
         pairs.push((port.id, sink_port.id));
      }
   }
   pairs
}

fn dump() -> Result<Snapshot, StreamAudioError> {
   let bytes = command("pw-dump", &[])?;
   let objects = serde_json::from_slice::<Vec<Object>>(&bytes)
      .map_err(|err| failed(format!("pw-dump: {err}")))?;
   let mut snapshot = Snapshot::default();
   for object in objects {
      match object.kind.as_str() {
         "PipeWire:Interface:Node" => {
            if let Some(info) = object.info {
               snapshot.nodes.push(Node {
                  id:    object.id,
                  props: info.props,
               });
            }
         },
         "PipeWire:Interface:Port" => {
            let Some(info) = object.info else {
               continue;
            };
            let Some(node_id) = info.props.port_node_id.as_ref().and_then(Scalar::u32) else {
               continue;
            };
            let Some(direction) = info.direction.as_deref().and_then(|value| {
               match value {
                  "input" => Some(Direction::Input),
                  "output" => Some(Direction::Output),
                  _ => None,
               }
            }) else {
               continue;
            };
            let name = info.props.port_name.unwrap_or_default();
            let channel = info
               .props
               .audio_channel
               .or_else(|| name.rsplit_once('_').map(|(_, suffix)| suffix.to_owned()))
               .map(|channel| channel.to_ascii_uppercase());
            snapshot.ports.push(Port {
               id: object.id,
               node_id,
               name,
               channel,
               direction,
               monitor: info.props.monitor.as_ref().is_some_and(Scalar::flag),
            });
         },
         "PipeWire:Interface:Link" => {
            let Some(info) = object.info else {
               continue;
            };
            let (Some(output_node), Some(output_port), Some(input_node), Some(input_port)) = (
               info.output_node_id,
               info.output_port_id,
               info.input_node_id,
               info.input_port_id,
            ) else {
               continue;
            };
            snapshot.links.push(Link {
               output_node,
               output_port,
               input_node,
               input_port,
            });
         },
         "PipeWire:Interface:Client" => {
            if let Some(info) = object.info {
               snapshot.clients.push(Client {
                  id:    object.id,
                  props: info.props,
               });
            }
         },
         "PipeWire:Interface:Metadata"
            if object.props.metadata_name.as_deref() == Some("default") =>
         {
            for entry in object.metadata {
               if entry.key == "default.audio.sink" {
                  snapshot.default_sink = match entry.value {
                     MetaValue::Named { name } => name,
                     MetaValue::Text(name) => Some(name),
                     MetaValue::Other(value) => {
                        let _ = value;
                        None
                     },
                  };
               }
            }
         },
         _ => {},
      }
   }
   Ok(snapshot)
}

enum KeeperCommand {
   Create {
      reply: mpsc::Sender<Result<(), String>>,
   },
   Stop {
      reply: mpsc::Sender<()>,
   },
}

static KEEPER: Mutex<Option<mpsc::Sender<KeeperCommand>>> = Mutex::new(None);

fn keeper_sender() -> Result<mpsc::Sender<KeeperCommand>, StreamAudioError> {
   let mut slot = lock(&KEEPER);
   if let Some(sender) = slot.as_ref() {
      return Ok(sender.clone());
   }
   let (tx, rx) = mpsc::channel();
   thread::Builder::new()
      .name("sunbird-stream-sink".to_owned())
      .spawn(move || keeper(&rx))
      .map_err(|err| failed(format!("could not start sink keeper: {err}")))?;
   *slot = Some(tx.clone());
   drop(slot);
   Ok(tx)
}

/// Holds the sink inside an interactive `pw-cli` child. The child dies with
/// this process, taking the non-lingering sink with it even on a crash.
fn keeper(rx: &mpsc::Receiver<KeeperCommand>) {
   let mut child: Option<Child> = None;
   while let Ok(command) = rx.recv() {
      match command {
         KeeperCommand::Create { reply } => {
            let result = spawn_keeper_child(&mut child).map_err(|err| err.to_string());
            let _ = reply.send(result);
         },
         KeeperCommand::Stop { reply } => {
            stop_child(&mut child);
            let _ = reply.send(());
         },
      }
   }
   stop_child(&mut child);
}

fn spawn_keeper_child(child: &mut Option<Child>) -> Result<(), StreamAudioError> {
   stop_child(child);
   let mut command = Command::new("pw-cli");
   command
      .stdin(Stdio::piped())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
   #[cfg(target_os = "linux")]
   {
      use std::os::unix::process::CommandExt;
      let parent = std::process::id() as libc::pid_t;
      // SAFETY: the closure runs in the forked child before exec and only
      // calls async-signal-safe prctl and getppid.
      unsafe {
         command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
               return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
               return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
         });
      }
   }
   let mut spawned = command
      .spawn()
      .map_err(|err| failed(format!("pw-cli: {err}")))?;
   let Some(stdin) = spawned.stdin.as_mut() else {
      let _ = spawned.kill();
      let _ = spawned.wait();
      return Err(failed("pw-cli has no stdin"));
   };
   let command = format!("create-node adapter {}\n", sink_properties());
   if let Err(err) = stdin
      .write_all(command.as_bytes())
      .and_then(|()| stdin.flush())
   {
      let _ = spawned.kill();
      let _ = spawned.wait();
      return Err(failed(format!("pw-cli: {err}")));
   }
   KEEPER_PID.store(spawned.id(), Ordering::Release);
   *child = Some(spawned);
   Ok(())
}

fn stop_child(child: &mut Option<Child>) {
   if let Some(mut process) = child.take() {
      KEEPER_PID.store(0, Ordering::Release);
      let _ = process.kill();
      let deadline = Instant::now() + COMMAND_TIMEOUT;
      while Instant::now() < deadline {
         match process.try_wait() {
            Ok(Some(_)) => return,
            Err(_) => break,
            Ok(None) => thread::sleep(Duration::from_millis(5)),
         }
      }
      let _ = process.wait();
   }
}

fn create_sink() -> Result<(), StreamAudioError> {
   let keeper = keeper_sender()?;
   let (reply, done) = mpsc::channel();
   if let Err(err) = keeper.send(KeeperCommand::Create { reply }) {
      *lock(&KEEPER) = None;
      return Err(failed(format!("sink keeper: {err}")));
   }
   match done.recv_timeout(COMMAND_TIMEOUT) {
      Ok(Ok(())) => Ok(()),
      Ok(Err(err)) => Err(failed(err)),
      Err(mpsc::RecvTimeoutError::Timeout) => Err(failed("sink keeper timed out")),
      Err(mpsc::RecvTimeoutError::Disconnected) => Err(failed("sink keeper stopped")),
   }
}

fn stop_keeper() {
   let Some(keeper) = lock(&KEEPER).clone() else {
      return;
   };
   let (reply, done) = mpsc::channel();
   let stopped = keeper.send(KeeperCommand::Stop { reply }).is_ok()
      && done.recv_timeout(COMMAND_TIMEOUT).is_ok();
   if !stopped {
      *lock(&KEEPER) = None;
   }
}

fn destroy_sink(id: u32) -> Result<(), StreamAudioError> {
   command("pw-cli", &["destroy", &id.to_string()])?;
   Ok(())
}

fn link_ports(output: u32, input: u32) -> Result<(), StreamAudioError> {
   command("pw-link", &[&output.to_string(), &input.to_string()])?;
   Ok(())
}

fn unlink_ports(output: u32, input: u32) -> Result<(), StreamAudioError> {
   command("pw-link", &["-d", &output.to_string(), &input.to_string()])?;
   Ok(())
}

fn command(program: &str, args: &[&str]) -> Result<Vec<u8>, StreamAudioError> {
   let mut child = Command::new(program)
      .args(args)
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()
      .map_err(|err| failed(format!("{program}: {err}")))?;
   let stdout = child
      .stdout
      .take()
      .map(|pipe| thread::spawn(move || read_pipe(pipe)));
   let stderr = child
      .stderr
      .take()
      .map(|pipe| thread::spawn(move || read_pipe(pipe)));
   let deadline = Instant::now() + COMMAND_TIMEOUT;
   let status = loop {
      match child.try_wait() {
         Ok(Some(status)) => break status,
         Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
         Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout.map(thread::JoinHandle::join);
            let _ = stderr.map(thread::JoinHandle::join);
            return Err(failed(format!("{program} timed out")));
         },
         Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout.map(thread::JoinHandle::join);
            let _ = stderr.map(thread::JoinHandle::join);
            return Err(failed(format!("{program}: {err}")));
         },
      }
   };
   let out = stdout
      .and_then(|handle| handle.join().ok())
      .unwrap_or_default();
   let err = stderr
      .and_then(|handle| handle.join().ok())
      .unwrap_or_default();
   if !status.success() {
      let stderr = String::from_utf8_lossy(&err);
      let detail = stderr.trim();
      return Err(failed(if detail.is_empty() {
         format!("{program} failed")
      } else {
         format!("{program}: {detail}")
      }));
   }
   Ok(out)
}

fn read_pipe(mut pipe: impl Read) -> Vec<u8> {
   let mut bytes = Vec::new();
   let _ = pipe.read_to_end(&mut bytes);
   bytes
}

#[derive(Default)]
struct Snapshot {
   nodes:        Vec<Node>,
   ports:        Vec<Port>,
   links:        Vec<Link>,
   clients:      Vec<Client>,
   default_sink: Option<String>,
}

impl Snapshot {
   fn node(&self, id: u32) -> Option<&Node> {
      self.nodes.iter().find(|node| node.id == id)
   }
}

struct Node {
   id:    u32,
   props: Props,
}

impl Node {
   fn is_sunbird_sink(&self) -> bool {
      self.props.node_name.as_deref() == Some(SINK_NAME)
         || self.props.node_description.as_deref() == Some(SINK_DESCRIPTION)
   }

   fn owner(&self) -> Option<(u32, u64)> {
      let pid = self.props.owner_pid.as_ref()?.u32()?;
      let start = self.props.owner_start.as_ref()?.u64()?;
      Some((pid, start))
   }

   fn is_owned_sink(&self) -> bool {
      self.is_sunbird_sink() && self.owner() == Some(own_owner())
   }

   fn serial(&self) -> Option<u32> {
      self.props.object_serial.as_ref().and_then(Scalar::u32)
   }

   fn key(&self) -> u64 {
      self
         .props
         .object_serial
         .as_ref()
         .and_then(Scalar::u32)
         .map_or_else(|| u64::from(self.id), u64::from)
   }
}

struct Client {
   id:    u32,
   props: Props,
}

struct Port {
   id:        u32,
   node_id:   u32,
   name:      String,
   channel:   Option<String>,
   direction: Direction,
   monitor:   bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
   Input,
   Output,
}

struct Link {
   output_node: u32,
   output_port: u32,
   input_node:  u32,
   input_port:  u32,
}

#[derive(Deserialize)]
struct Object {
   id:       u32,
   #[serde(rename = "type")]
   kind:     String,
   #[serde(default)]
   info:     Option<Info>,
   #[serde(default)]
   props:    Props,
   #[serde(default)]
   metadata: Vec<MetadataEntry>,
}

#[derive(Default, Deserialize)]
struct Info {
   #[serde(default)]
   props:          Props,
   #[serde(default)]
   direction:      Option<String>,
   #[serde(rename = "output-node-id", default)]
   output_node_id: Option<u32>,
   #[serde(rename = "output-port-id", default)]
   output_port_id: Option<u32>,
   #[serde(rename = "input-node-id", default)]
   input_node_id:  Option<u32>,
   #[serde(rename = "input-port-id", default)]
   input_port_id:  Option<u32>,
}

#[derive(Default, Deserialize)]
struct Props {
   #[serde(rename = "media.class", default)]
   media_class:      Option<String>,
   #[serde(rename = "application.name", default)]
   application_name: Option<String>,
   #[serde(rename = "application.process.binary", default)]
   process_binary:   Option<String>,
   #[serde(rename = "application.process.id", default)]
   process_id:       Option<Scalar>,
   #[serde(rename = "client.id", default)]
   client_id:        Option<Scalar>,
   #[serde(rename = "node.description", default)]
   node_description: Option<String>,
   #[serde(rename = "node.name", default)]
   node_name:        Option<String>,
   #[serde(rename = "media.name", default)]
   media_name:       Option<String>,
   #[serde(rename = "object.serial", default)]
   object_serial:    Option<Scalar>,
   #[serde(rename = "sunbird.owner.pid", default)]
   owner_pid:        Option<Scalar>,
   #[serde(rename = "sunbird.owner.start", default)]
   owner_start:      Option<Scalar>,
   #[serde(rename = "node.driver-id", default)]
   driver_id:        Option<Scalar>,
   #[serde(rename = "node.id", default)]
   port_node_id:     Option<Scalar>,
   #[serde(rename = "port.name", default)]
   port_name:        Option<String>,
   #[serde(rename = "audio.channel", default)]
   audio_channel:    Option<String>,
   #[serde(rename = "port.monitor", default)]
   monitor:          Option<Scalar>,
   #[serde(rename = "stream.capture.sink", default)]
   capture_sink:     Option<Scalar>,
   #[serde(rename = "target.object", default)]
   target_object:    Option<Scalar>,
   #[serde(rename = "metadata.name", default)]
   metadata_name:    Option<String>,
   #[serde(rename = "pipewire.sec.pid", default)]
   sec_pid:          Option<Scalar>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Scalar {
   Text(String),
   Bool(bool),
   Integer(i64),
   Float(f64),
}

impl Scalar {
   fn u32(&self) -> Option<u32> {
      match self {
         Self::Text(text) => text.trim().parse().ok(),
         Self::Bool(_) | Self::Float(_) => None,
         Self::Integer(value) => u32::try_from(*value).ok(),
      }
   }

   fn u64(&self) -> Option<u64> {
      match self {
         Self::Text(text) => text.trim().parse().ok(),
         Self::Bool(_) | Self::Float(_) => None,
         Self::Integer(value) => u64::try_from(*value).ok(),
      }
   }

   fn flag(&self) -> bool {
      match self {
         Self::Text(text) => text == "true" || text == "1",
         Self::Bool(value) => *value,
         Self::Integer(value) => *value != 0,
         Self::Float(value) => *value != 0.0,
      }
   }
}

#[derive(Deserialize)]
struct MetadataEntry {
   key:   String,
   value: MetaValue,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MetaValue {
   Text(String),
   Named {
      #[serde(default)]
      name: Option<String>,
   },
   Other(serde_json::Value),
}

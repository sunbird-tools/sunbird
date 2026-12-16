//! Native participant voice and stream volume on Windows x64.

mod menu_cache;

use std::{
   cell::Cell,
   ffi::c_void,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU8,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::native_scale as scale;
use phoenix_sigs::locate::voice_native;

use crate::located::LazyIndex;

type Menu = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize) -> usize;
type Scalar = unsafe extern "C" fn(f32) -> f32;
type Slider = unsafe extern "C" fn(*mut u8, f32, f32, f32) -> *mut u8;
type Writer = unsafe extern "C" fn(usize, u8, usize, f32);

static MENU: OnceLock<Menu> = OnceLock::new();
static INVERSE: OnceLock<Scalar> = OnceLock::new();
static SLIDER: OnceLock<Slider> = OnceLock::new();
static FORWARD: OnceLock<Scalar> = OnceLock::new();
static WRITER: OnceLock<Writer> = OnceLock::new();
static STREAM_WRITER: OnceLock<Writer> = OnceLock::new();
static AUDIO_CONVERTER: OnceLock<Scalar> = OnceLock::new();
const PLUGIN: &str = "volume-booster";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
   Dormant,
   WaitingForAudio,
   Ready,
   Failed,
   Recovered,
}

impl Phase {
   fn accepts(self, owner: &str) -> bool {
      owner == PLUGIN && matches!(self, Self::Dormant | Self::WaitingForAudio | Self::Ready)
   }
}

struct Lifecycle {
   phase:           Phase,
   host_started:    bool,
   requested:       bool,
   requested_limit: Option<scale::VolumeLimit>,
}

impl Lifecycle {
   const fn may_prepare(&self) -> bool {
      matches!(self.phase, Phase::WaitingForAudio)
         && (self.requested_limit.is_some() || (!self.host_started && !self.requested))
   }

   const fn effective_limit(&self) -> scale::VolumeLimit {
      match (self.phase, self.requested_limit) {
         (Phase::Ready, Some(limit)) => limit,
         _ => scale::VolumeLimit::STOCK,
      }
   }

   const fn set_requested(&mut self, requested: Option<scale::VolumeLimit>) -> scale::VolumeLimit {
      if requested.is_some() {
         self.requested = true;
      }
      self.requested_limit = requested;
      self.effective_limit()
   }

   fn apply_holds(&mut self, requested: Option<scale::VolumeLimit>, protect: bool) -> bool {
      // Start protecting uploads before raising the limit, and lower it before
      // release.
      if protect {
         crate::voice_sync::enable(true);
      }
      let changed = store_limit(self.set_requested(requested));
      if !protect {
         crate::voice_sync::enable(false);
      }
      changed
   }

   fn finish_install(
      &mut self,
      safe_mode: bool,
      install: impl FnOnce() -> Phase,
   ) -> (Phase, scale::VolumeLimit) {
      if safe_mode || !self.may_prepare() {
         if self.phase == Phase::WaitingForAudio {
            self.phase = Phase::Dormant;
         }
         return (Phase::Dormant, scale::VolumeLimit::STOCK);
      }
      self.phase = install();
      (self.phase, self.effective_limit())
   }

   fn finish_and_apply(
      &mut self,
      safe_mode: bool,
      install: impl FnOnce() -> Phase,
   ) -> (Phase, bool) {
      let (phase, limit) = self.finish_install(safe_mode, install);
      (phase, store_limit(limit))
   }

   const fn mark_dormant(&mut self) -> bool {
      if matches!(self.phase, Phase::WaitingForAudio) {
         self.phase = Phase::Dormant;
         return self.requested_limit.is_some();
      }
      false
   }

   const fn fail_audio(&mut self) -> bool {
      if matches!(self.phase, Phase::WaitingForAudio | Phase::Ready | Phase::Failed) {
         self.phase = Phase::Failed;
         return self.host_started;
      }
      false
   }

   const fn claim_recovery(&mut self) -> bool {
      if self.host_started && matches!(self.phase, Phase::Failed) {
         self.phase = Phase::Recovered;
         return true;
      }
      false
   }
}

fn lifecycle() -> MutexGuard<'static, Lifecycle> {
   static STATE: Mutex<Lifecycle> = Mutex::new(Lifecycle {
      phase:           Phase::Dormant,
      host_started:    false,
      requested:       false,
      requested_limit: None,
   });
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

static LIMIT: AtomicU8 = AtomicU8::new(scale::VolumeLimit::STOCK.steps());

thread_local! {
   static VOLUME_MENU: Cell<bool> = const { Cell::new(false) };
}

fn current_scale() -> Option<scale::VolumeLimit> {
   scale::VolumeLimit::from_steps(LIMIT.load(Ordering::Acquire))
      .filter(|limit| *limit != scale::VolumeLimit::STOCK)
}

pub fn needs_restart() -> bool {
   lifecycle().phase == Phase::Dormant
}

// Closing all of Settings skips the sidebar page change that offers queued
// restarts.
pub fn offer_restart() {
   restart_notice("Restart Discord to enable VolumeBooster");
}

fn restart_notice(title: &str) {
   use crate::notices::{
      self,
      Notice,
      NoticeAction,
   };

   let mut notice = Notice::plain(PLUGIN, title, None);
   notice.duration = None;
   notice.actions = vec![
      NoticeAction::new("Restart Now", true, crate::restart_after_update),
      NoticeAction::new("Later", false, || {}),
   ];
   notices::remove_plugin(PLUGIN);
   if notices::show(notice).is_none() {
      phoenix_runtime::request_restart(PLUGIN);
   }
}

pub fn cancel_restart() {
   crate::notices::remove_plugin(PLUGIN);
   phoenix_runtime::cancel_restart(PLUGIN);
}

pub fn can_take(owner: &str) -> bool {
   let phase = lifecycle().phase;
   phase.accepts(owner) && !phoenix_runtime::safe_mode() && crate::voice_sync::available()
}

pub fn protect_settings(owner: &str) -> Option<u64> {
   if !can_take(owner) {
      return None;
   }
   crate::holds::take(owner, crate::holds::Hold::PreserveVoiceVolume)
}

fn store_limit(limit: scale::VolumeLimit) -> bool {
   let steps = limit.steps();
   LIMIT.swap(steps, Ordering::AcqRel) != steps
}

fn notify_limit_changed() {
   menu_cache::invalidate();
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Overlays]);
}

pub fn sync_holds(requested: Option<scale::VolumeLimit>, preserve_sync: bool) {
   let protect = requested.is_some() || preserve_sync;
   if lifecycle().apply_holds(requested, protect) {
      notify_limit_changed();
   }
}

pub fn prepare(home: &std::path::Path, image: &Image<'static>, ix: &LazyIndex<'_>) {
   if crate::safe_mode::pending(home) || !phoenix_runtime::wasm::opted_in(home, PLUGIN) {
      return;
   }
   if !crate::voice_sync::available() {
      log::warn!("native voice: settings synchronization unavailable, skipping preparation");
      return;
   }
   crate::voice_sync::prepare(home);
   crate::health::feature("native_voice", || {
      if install(image, ix).is_none() {
         lifecycle().phase = Phase::Failed;
      }
   });
}

pub fn started() {
   lifecycle().host_started = true;
   crate::voice_sync::started();
   recover_if_failed();
}

// Either initialization may finish first. Release the lock before calling the
// host.
fn recover_if_failed() {
   let recover = lifecycle().claim_recovery();
   if !recover {
      return;
   }
   if plugin_on() {
      phoenix_runtime::set_enabled(PLUGIN, false);
      restart_notice("VolumeBooster failed to start. Restart Discord to restore stock audio.");
   }
}

fn plugin_on() -> bool {
   phoenix_runtime::plugins()
      .iter()
      .any(|p| p.name == PLUGIN && p.state.is_on())
}

fn install_controls(image: &Image<'static>, found: &voice_native::VoiceNative) -> Option<()> {
   // Each original must have the same signature as its replacement.
   macro_rules! bind {
      ($hook:ident, $site:ident, $detour:ident, $ty:ty, $slot:ident) => {{
         let replacement: $ty = $detour;
         let site = found.$site;
         let name = concat!("native voice ", stringify!($detour));
         // SAFETY: the locator validates these exact entries and calls
         // before worker startup. The typed replacement and slot agree on ABI.
         let original =
            unsafe { crate::$hook::<$ty>(image, site, replacement as *const () as usize, name) }?;
         $slot.set(original).ok()?;
      }};
   }

   bind!(hook, menu, menu, Menu, MENU);
   menu_cache::install(image, found)?;
   bind!(hook_call, inverse_call, inverse, Scalar, INVERSE);
   bind!(hook_call, slider_constructor_call, slider, Slider, SLIDER);
   bind!(hook_call, forward_call, forward, Scalar, FORWARD);
   // Both arms of the volume task share an ABI but write distinct maps.
   bind!(hook, writer, writer, Writer, WRITER);
   bind!(hook, stream_writer, stream_writer, Writer, STREAM_WRITER);
   Some(())
}

// Each located volume ceiling differs only in its register operand.
struct Clamp(usize, u8);

impl Clamp {
   const fn stock(&self) -> [u8; 4] {
      [0xF3, 0x0F, 0x5D, self.1]
   }

   fn matches(&self, image: &Image<'_>) -> bool {
      image.read(self.0, 4) == Some(&self.stock())
   }
}

fn restore(image: &Image<'static>, limits: &[Clamp]) {
   for limit in limits.iter().rev() {
      // SAFETY: only sites verified and changed in this installation phase
      // reach rollback, before the corresponding audio path is published.
      if let Err(err) = unsafe { image.write_code(limit.0, &limit.stock()) } {
         log::error!("native voice: could not restore limit: {err}");
      }
   }
}

fn apply_limits(image: &Image<'static>, limits: &[Clamp]) -> bool {
   for (index, limit) in limits.iter().enumerate() {
      let replacement = [0x0F, 0x28, limit.1, 0x90];
      // SAFETY: UI writes precede main, media writes precede interface lookup.
      // No participant or media commands can execute during these writes.
      if let Err(err) = unsafe { image.write_code(limit.0, &replacement) } {
         log::warn!("native voice: volume limit failed: {err}");
         restore(image, &limits[..index]);
         return false;
      }
   }
   true
}

fn install(image: &Image<'static>, ix: &LazyIndex<'_>) -> Option<()> {
   let found = match crate::located::get("voice_native::participant_volumes_v5", || {
      voice_native::locate(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("native voice: {err}");
         return None;
      },
   };
   let limits = [
      Clamp(found.writer_clamp, 0xF0),
      Clamp(found.stream_writer_clamp, 0xF0),
      Clamp(found.driver_clamp, 0xF1),
   ];
   if !limits.iter().all(|limit| limit.matches(image)) {
      log::warn!("native voice: writer or driver clamp differs");
      return None;
   }
   install_loader(image, &found)?;
   install_controls(image, &found)?;
   apply_limits(image, &limits).then_some(())?;
   lifecycle().phase = Phase::WaitingForAudio;
   Some(())
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn GetModuleHandleExW(flags: u32, name: *const u16, result: *mut *mut c_void) -> i32;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
   fn GetLastError() -> u32;
   fn SetLastError(error: u32);
}

fn install_loader(image: &Image<'static>, found: &voice_native::VoiceNative) -> Option<()> {
   let kernel = "kernel32.dll".encode_utf16().chain([0]).collect::<Vec<_>>();
   // SAFETY: the name is terminated and kernel32 stays mapped.
   let kernel = unsafe { GetModuleHandleW(kernel.as_ptr()) };
   if kernel.is_null() {
      return None;
   }
   // SAFETY: both names are terminated and kernel32 is live.
   let (expected, lookup) = unsafe {
      (
         GetProcAddress(kernel, c"LoadLibraryExW".as_ptr().cast()),
         GetProcAddress(kernel, c"GetProcAddress".as_ptr().cast()),
      )
   };
   if lookup.is_null() || image.read_usize(found.interface_slot) != Some(lookup as usize) {
      log::warn!("native voice: unexpected media interface import");
      return None;
   }
   let site = found.media_load_call;
   // SAFETY: the unique media call has this Windows ABI. Only that call
   // is redirected, before Phoenix enters main, after checking its import.
   unsafe { image.hook_import_call(site, expected as usize, media_load as *const () as usize) }
      .map_err(|err| log::warn!("native voice: media load site: {err}"))
      .ok()?;
   Some(())
}

const MEDIA: &str = "discord_media_core.dll";

struct LoadGate {
   in_flight: usize,
   done:      bool,
}

impl LoadGate {
   const fn new() -> Self {
      Self { in_flight: 0, done: false }
   }
}

struct LoadGuard<'a> {
   gate:     &'a Mutex<LoadGate>,
   finished: bool,
}

impl<'a> LoadGuard<'a> {
   fn enter(gate: &'a Mutex<LoadGate>, already_mapped: impl FnOnce() -> bool) -> Option<Self> {
      let mut state = gate.lock().unwrap_or_else(PoisonError::into_inner);
      if state.done {
         return None;
      }
      if state.in_flight == 0 && already_mapped() {
         state.done = true;
         drop(state);
         log::warn!("native voice: {MEDIA} was already mapped before media_load");
         return None;
      }
      state.in_flight += 1;
      drop(state);
      Some(Self { gate, finished: false })
   }

   fn finish(mut self) {
      self.finished = true;
   }
}

impl Drop for LoadGuard<'_> {
   fn drop(&mut self) {
      // Only successful entries create a guard. A failed load permits a retry.
      let mut state = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
      state.in_flight -= 1;
      state.done |= self.finished;
   }
}

fn media_already_mapped() -> bool {
   let name = MEDIA.encode_utf16().chain([0]).collect::<Vec<_>>();
   // SAFETY: the name is terminated. Never patch a previously mapped DLL.
   !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
}

unsafe extern "system" fn media_load(
   name: *const u16,
   file: *mut c_void,
   flags: u32,
) -> *mut c_void {
   static FINISHED: OnceLock<()> = OnceLock::new();
   static GATE: Mutex<LoadGate> = Mutex::new(LoadGate::new());
   // SAFETY: preserve the caller's thread-local error across our checks.
   let before = unsafe { GetLastError() };
   let attempt = std::panic::catch_unwind(|| {
      let state = lifecycle();
      if state.phase != Phase::WaitingForAudio || phoenix_runtime::safe_mode() {
         return None;
      }
      drop(state);
      Candidate::open(&std::env::current_exe().ok()?, &GATE)
   })
   .ok()
   .flatten();
   // SAFETY: forward the untouched Phoenix arguments exactly once.
   let module = unsafe {
      SetLastError(before);
      LoadLibraryExW(name, file, flags)
   };
   // SAFETY: preserve the Windows result across validation.
   let error = unsafe { GetLastError() };
   if module.is_null() {
      drop(attempt);
      // SAFETY: forward the original load failure.
      unsafe { SetLastError(error) };
      return module;
   }
   let (candidate, guard) = attempt.unzip();
   // Concurrent successful callers cannot obtain the interface mid-write.
   // Never hold this gate across LoadLibraryExW.
   FINISHED.get_or_init(|| {
      let phase =
         std::panic::catch_unwind(|| finish_media(candidate, module)).unwrap_or(Phase::Failed);
      let (name, action): (&str, fn()) = match phase {
         Phase::Failed => {
            let mut state = lifecycle();
            let started = state.fail_audio();
            let _ = store_limit(state.effective_limit());
            drop(state);
            crate::health::record(
               "native_voice",
               crate::health::Kind::Feature,
               Err("failed to initialize voice controls in the media module".to_owned()),
            );
            if !started {
               return;
            }
            ("sunbird-voice-recover", recover_if_failed)
         },
         Phase::Dormant if lifecycle().mark_dormant() => {
            ("sunbird-voice-restart", crate::holds::offer_voice_restart_if_needed)
         },
         _ => return,
      };
      // Host callbacks must not run inside Phoenix's media initialization.
      if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(action) {
         log::error!("native voice: failed to spawn {name} ({err}), queuing restart for {PLUGIN}");
         phoenix_runtime::request_restart(PLUGIN);
      }
   });
   if let Some(guard) = guard {
      guard.finish();
   }
   // SAFETY: restore the thread-local result for Phoenix.
   unsafe { SetLastError(error) };
   module
}

fn finish_media(candidate: Option<Candidate>, module: *mut c_void) -> Phase {
   let Some(candidate) = candidate else {
      return Phase::Dormant;
   };
   let media = match candidate.retain(module) {
      Ok(media) => media,
      Err(reason) => {
         log::warn!("native voice: {reason}");
         return Phase::Failed;
      },
   };
   let found = match voice_native::locate_audio(&media) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("native voice: media audio locate failed: {err}");
         return Phase::Failed;
      },
   };
   // Before the first request, prepare at stock gain under the same saved
   // opt-in as the controls. Only a live hold can raise the limit. Once
   // released, that request cannot fall back to the startup permission.
   let (phase, changed) =
      lifecycle().finish_and_apply(phoenix_runtime::safe_mode(), || install_audio(&media, &found));
   if changed {
      notify_limit_changed();
   }
   phase
}

struct Candidate {
   path: Vec<u16>,
}

impl Candidate {
   fn open<'a>(
      exe: &std::path::Path,
      gate: &'a Mutex<LoadGate>,
   ) -> Option<(Self, LoadGuard<'a>)> {
      let guard = LoadGuard::enter(gate, media_already_mapped)?;
      Some((Self::for_exe(exe), guard))
   }

   fn for_exe(exe: &std::path::Path) -> Self {
      use std::os::windows::ffi::OsStrExt;
      let path = exe.with_file_name(MEDIA);
      Self {
         path: path.as_os_str().encode_wide().chain([0]).collect(),
      }
   }

   fn retain(self, module: *mut c_void) -> Result<Image<'static>, &'static str> {
      // SAFETY: compare the full companion path with the actual load result.
      if module.is_null() || unsafe { GetModuleHandleW(self.path.as_ptr()) } != module {
         return Err("loaded media module does not match companion discord_media_core.dll");
      }
      let mut retained = std::ptr::null_mut();
      // SAFETY: acquire a process-lifetime reference before installing detours.
      if unsafe { GetModuleHandleExW(0, self.path.as_ptr(), &raw mut retained) } == 0
         || retained != module
      {
         return Err("could not retain companion discord_media_core.dll");
      }
      // SAFETY: the retained module stays mapped through validation and use.
      unsafe { Image::retained_module(retained) }
         .ok_or("could not inspect retained discord_media_core.dll")
   }
}

fn install_audio(media: &Image<'static>, found: &voice_native::VoiceAudio) -> Phase {
   let limits = [
      Clamp(found.participant_clamp, 0xF0),
      Clamp(found.reapply_clamp, 0xC8),
   ];
   if !limits.iter().all(|limit| limit.matches(media)) {
      log::warn!("native voice: media participant clamps differ");
      return Phase::Failed;
   }
   // SAFETY: the located call passes a native raw f32 to the stock
   // converter. The detour returns a normalized f32 to the same call.
   let Some(original) = (unsafe {
      crate::hook_call::<Scalar>(
         media,
         found.converter_call,
         audio_converter as *const () as usize,
         "native voice audio converter",
      )
   }) else {
      return Phase::Failed;
   };
   let _ = AUDIO_CONVERTER.set(original);
   if !apply_limits(media, &limits) {
      return Phase::Failed;
   }
   log::info!("native voice: participant audio path installed");
   Phase::Ready
}

extern "C" fn audio_converter(raw: f32) -> f32 {
   playback_gain(raw, current_scale(), |value| {
      // SAFETY: the original stock converter receives the unchanged raw value.
      unsafe { AUDIO_CONVERTER.wait()(value) }
   })
}

fn playback_gain(
   raw: f32,
   limit: Option<scale::VolumeLimit>,
   stock: impl FnOnce(f32) -> f32,
) -> f32 {
   if raw > scale::STOCK_RAW_CAP
      && raw.is_finite()
      && let Some(limit) = limit
   {
      raw.min(limit.max_raw()) / scale::RAW_PER_GAIN
   } else {
      stock(raw)
   }
}

extern "C" fn menu(
   out: usize,
   window: usize,
   stream: usize,
   flag: usize,
   arg5: usize,
   arg6: usize,
   arg7: usize,
) -> usize {
   // Only the low byte is defined for the native boolean argument.
   let enabled =
      stream & 0xFF <= 1 && matches!(lifecycle().phase, Phase::WaitingForAudio | Phase::Ready);
   let previous = VOLUME_MENU.replace(enabled);
   // SAFETY: the original menu function receives its unchanged seven arguments.
   let result = unsafe { MENU.wait()(out, window, stream, flag, arg5, arg6, arg7) };
   VOLUME_MENU.set(previous);
   result
}

extern "C" fn inverse(raw: f32) -> f32 {
   if VOLUME_MENU.get() && raw > scale::STOCK_RAW_CAP {
      return current_scale()
         .and_then(|scale| scale.decode_extended(raw.min(scale.max_raw())))
         .map_or(scale::STOCK_PERCENT, f32::round);
   }
   // SAFETY: the stock inverse receives the original input.
   unsafe { INVERSE.wait()(raw) }
}

extern "C" fn slider(out: *mut u8, min: f32, max: f32, value: f32) -> *mut u8 {
   let max = if VOLUME_MENU.get()
      && let Some(scale) = current_scale()
      && min == 0.0
      && max == scale::STOCK_PERCENT
   {
      scale.max_percent()
   } else {
      max
   };
   // SAFETY: the original constructor receives its original ABI.
   unsafe { SLIDER.wait()(out, min, max, value) }
}

extern "C" fn forward(percent: f32) -> f32 {
   slider_raw(percent, current_scale(), |value| {
      // SAFETY: the stock forward takes a single percentage and returns raw
      // volume.
      unsafe { FORWARD.wait()(value) }
   })
}

fn slider_raw(
   percent: f32,
   limit: Option<scale::VolumeLimit>,
   stock: impl FnOnce(f32) -> f32,
) -> f32 {
   if !percent.is_finite() {
      return 0.0;
   }
   if percent <= scale::STOCK_PERCENT {
      return stock(percent);
   }
   // The menu that produced this event may still have the previous ceiling.
   if let Some(limit) = limit
      && let Some(raw) = limit.encode_extended(percent.round().min(limit.max_percent()))
   {
      return raw;
   }
   stock(scale::STOCK_PERCENT)
}

fn bounded_volume(raw: f32, limit: Option<scale::VolumeLimit>) -> f32 {
   let cap = limit.map_or(scale::STOCK_RAW_CAP, scale::VolumeLimit::max_raw);
   if raw.is_finite() {
      raw.clamp(0.0, cap)
   } else {
      0.0
   }
}

extern "C" fn writer(client: usize, flag: u8, participant: usize, raw: f32) {
   let raw = bounded_volume(raw, current_scale());
   // SAFETY: the original writer receives the same client and participant,
   // with a finite raw value bounded to the selected native range.
   unsafe { WRITER.wait()(client, flag, participant, raw) };
}

extern "C" fn stream_writer(client: usize, flag: u8, participant: usize, raw: f32) {
   let raw = bounded_volume(raw, current_scale());
   // SAFETY: preserve the stream writer's client, flag and participant from
   // this call.
   unsafe { STREAM_WRITER.wait()(client, flag, participant, raw) };
}

#[cfg(test)]
mod tests {
   use std::sync::{
      Mutex,
      OnceLock,
      atomic::Ordering,
   };

   use phoenix_runtime::native_scale as scale;
   use phoenix_sigs::locate::voice_native;

   use super::{
      Candidate,
      LIMIT,
      Lifecycle,
      LoadGate,
      LoadGuard,
      LoadLibraryExW,
      Phase,
      audio_converter,
      bounded_volume,
      install_audio,
      playback_gain,
      slider_raw,
   };

   #[test]
   #[ignore = "run alone in a fresh process with a pinned Windows Phoenix package"]
   fn isolated_media_install() {
      let exe = std::path::PathBuf::from(std::env::var_os("SUNBIRD_TEST_PHOENIX_EXE").unwrap());
      assert!(exe.is_absolute());
      let gate = Mutex::new(LoadGate::new());
      let (candidate, guard) = Candidate::open(&exe, &gate).unwrap();
      // SAFETY: this opt-in test requires a trusted local Phoenix package.
      let module = unsafe { LoadLibraryExW(candidate.path.as_ptr(), std::ptr::null_mut(), 0x1100) };
      let media = candidate.retain(module).unwrap();
      let found = voice_native::locate_audio(&media).unwrap();
      assert_eq!(install_audio(&media, &found), Phase::Ready);
      guard.finish();
      assert_eq!(
         media.read(found.participant_clamp, 4),
         Some(&[0x0F, 0x28, 0xF0, 0x90][..])
      );
      assert_eq!(
         media.read(found.reapply_clamp, 4),
         Some(&[0x0F, 0x28, 0xC8, 0x90][..])
      );
      assert!((audio_converter(100.0) - 1.0).abs() < f32::EPSILON);
      assert!((audio_converter(400.0) - 2.0).abs() < f32::EPSILON);
      LIMIT.store(scale::VolumeLimit::DEFAULT.steps(), Ordering::Release);
      assert!((audio_converter(350.0) - 3.5).abs() < 0.001);
      LIMIT.store(scale::VolumeLimit::STOCK.steps(), Ordering::Release);
      assert!(Candidate::open(&exe, &gate).is_none());
      assert!(Candidate::open(&exe, &Mutex::new(LoadGate::new())).is_none());
   }

   #[test]
   fn old_menu_respects_the_current_limit_before_conversion() {
      let limit = scale::VolumeLimit::DEFAULT;
      let stock = |value| value;
      assert_eq!(slider_raw(200.0, Some(limit), stock), 200.0);
      assert_eq!(slider_raw(600.0, None, stock), scale::STOCK_PERCENT);
   }

   #[test]
   fn every_slider_step_reaches_playback_with_the_same_ceiling() {
      let unexpected = |value: f32| panic!("unexpected stock conversion of {value}");
      for steps in 3..=10 {
         let limit = scale::VolumeLimit::from_steps(steps).unwrap();
         let active = Some(limit);
         for percent in 201_u16..=1000 {
            let percent = f32::from(percent);
            let expected = percent.min(limit.max_percent());
            let raw = slider_raw(percent, active, unexpected);
            let saved = bounded_volume(raw, active);
            assert_eq!(limit.decode_extended(saved).unwrap().round(), expected);
            let gain = playback_gain(saved, active, unexpected);
            let expected_gain = (expected / 400.0) * 3.990_524_5;
            assert!((gain - expected_gain).abs() < 0.000_01);
         }
      }
   }

   #[test]
   fn reapplying_a_saved_level_obeys_the_new_ceiling_without_rescaling_it() {
      let stock = |raw: f32| raw.min(200.0) / 100.0;
      let saved = scale::VolumeLimit::MAX.encode_extended(600.0).unwrap();
      for (limit, expected) in [
         (Some(scale::VolumeLimit::MAX), 5.985_787),
         (Some(scale::VolumeLimit::DEFAULT), 3.990_524_5),
         (None, 2.0),
         (Some(scale::VolumeLimit::MAX), 5.985_787),
      ] {
         assert!((playback_gain(saved, limit, stock) - expected).abs() < 0.000_01);
      }
   }

   fn waiting(host_started: bool) -> Lifecycle {
      Lifecycle {
         phase: Phase::WaitingForAudio,
         host_started,
         requested: false,
         requested_limit: None,
      }
   }

   fn active_request() -> Lifecycle {
      let mut state = waiting(true);
      state.set_requested(Some(scale::VolumeLimit::DEFAULT));
      state
   }

   #[test]
   fn media_can_arrive_before_init_but_release_ends_startup_permission() {
      let mut state = waiting(false);
      assert!(state.may_prepare());
      assert_eq!(
         state.set_requested(Some(scale::VolumeLimit::DEFAULT)),
         scale::VolumeLimit::STOCK
      );
      assert!(state.may_prepare());
      assert_eq!(state.set_requested(None), scale::VolumeLimit::STOCK);
      assert!(!state.may_prepare());
      state.requested = false;
      state.host_started = true;
      assert!(!state.may_prepare());
      assert_eq!(
         state.set_requested(Some(scale::VolumeLimit::DEFAULT)),
         scale::VolumeLimit::STOCK
      );
      assert!(state.may_prepare());
      state.phase = Phase::Dormant;
      assert!(!state.may_prepare());
   }

   #[test]
   fn media_install_raises_live_limit_and_stays_stock_on_disable_or_failure() {
      let mut state = waiting(true);
      assert_eq!(
         state.set_requested(Some(scale::VolumeLimit::DEFAULT)),
         scale::VolumeLimit::STOCK
      );
      assert_eq!(
         state.finish_install(false, || Phase::Ready),
         (Phase::Ready, scale::VolumeLimit::DEFAULT)
      );
      assert_eq!(state.set_requested(None), scale::VolumeLimit::STOCK);
      assert_eq!(state.set_requested(Some(scale::VolumeLimit::MAX)), scale::VolumeLimit::MAX);

      let mut early = waiting(false);
      assert_eq!(
         early.finish_install(false, || Phase::Ready),
         (Phase::Ready, scale::VolumeLimit::STOCK)
      );
      assert_eq!(
         early.set_requested(Some(scale::VolumeLimit::DEFAULT)),
         scale::VolumeLimit::DEFAULT
      );

      let mut disabled = waiting(false);
      disabled.set_requested(Some(scale::VolumeLimit::DEFAULT));
      disabled.set_requested(None);
      assert_eq!(
         disabled.finish_install(false, || panic!("disabled plugin must not install audio")),
         (Phase::Dormant, scale::VolumeLimit::STOCK)
      );
      assert_eq!(disabled.phase, Phase::Dormant);

      let mut safe = Lifecycle { host_started: false, ..active_request() };
      assert_eq!(
         safe.finish_install(true, || panic!("safe mode must not install audio")),
         (Phase::Dormant, scale::VolumeLimit::STOCK)
      );
      assert_eq!(safe.phase, Phase::Dormant);

      let mut failed = active_request();
      assert_eq!(
         failed.finish_install(false, || Phase::Failed),
         (Phase::Failed, scale::VolumeLimit::STOCK)
      );
      assert_eq!(failed.set_requested(Some(scale::VolumeLimit::MAX)), scale::VolumeLimit::STOCK);
   }

   #[test]
   fn recovery_waits_for_both_failure_and_startup_and_runs_once() {
      for host_first in [true, false] {
         let mut state = waiting(host_first);
         if !host_first {
            state.phase = Phase::Failed;
         }
         assert!(!state.claim_recovery());
         state.phase = Phase::Failed;
         state.host_started = true;
         assert!(state.claim_recovery());
         assert!(!state.claim_recovery());
      }
   }

   #[test]
   fn only_volume_booster_can_request_the_ceiling() {
      for phase in [Phase::Dormant, Phase::WaitingForAudio, Phase::Ready] {
         assert!(phase.accepts("volume-booster"));
         let mut state = Lifecycle { phase, ..waiting(true) };
         assert!(!state.claim_recovery());
         assert!(!phase.accepts("other"));
      }
      for phase in [Phase::Failed, Phase::Recovered] {
         assert!(!phase.accepts("volume-booster"));
      }
   }

   fn snapshot(gate: &Mutex<LoadGate>) -> (usize, bool) {
      let state = gate.lock().unwrap();
      (state.in_flight, state.done)
   }

   #[test]
   fn load_gate_refuses_permanently_when_already_mapped() {
      let gate = Mutex::new(LoadGate::new());
      assert!(LoadGuard::enter(&gate, || true).is_none());
      assert_eq!(snapshot(&gate), (0, true));
      assert!(LoadGuard::enter(&gate, || panic!("must not re-check mapping")).is_none());
   }

   #[test]
   fn load_gate_rolls_back_in_flight_on_failed_load() {
      let gate = Mutex::new(LoadGate::new());
      let first = LoadGuard::enter(&gate, || false).expect("fresh load enters");
      assert_eq!(snapshot(&gate), (1, false));
      drop(first);
      assert_eq!(snapshot(&gate), (0, false));

      let second = LoadGuard::enter(&gate, || false).expect("retry after null load enters");
      second.finish();
      assert_eq!(snapshot(&gate), (0, true));
      assert!(LoadGuard::enter(&gate, || panic!("finished gate must not re-check")).is_none());

      let mapped_after_retry = Mutex::new(LoadGate::new());
      let failed = LoadGuard::enter(&mapped_after_retry, || false).expect("fresh load enters");
      drop(failed);
      assert!(LoadGuard::enter(&mapped_after_retry, || true).is_none());
      assert_eq!(snapshot(&mapped_after_retry), (0, true));
   }

   #[test]
   fn load_gate_allows_concurrent_two_thread_load_without_poisoning() {
      let gate = Mutex::new(LoadGate::new());
      let finished = OnceLock::<bool>::new();
      let first = LoadGuard::enter(&gate, || false).unwrap();
      // The DLL is visible, but the first caller has not published the result.
      std::thread::scope(|scope| {
         scope.spawn(|| {
            let second = LoadGuard::enter(&gate, || true).unwrap();
            assert_eq!(snapshot(&gate), (2, false));
            finished.get_or_init(|| true);
            second.finish();
         });
      });
      assert_eq!(snapshot(&gate), (1, true));
      // Refusing a late caller must not release the first caller's guard.
      assert!(LoadGuard::enter(&gate, || false).is_none());
      assert_eq!(snapshot(&gate), (1, true));
      assert!(*finished.get_or_init(|| false));
      first.finish();
      assert_eq!(snapshot(&gate), (0, true));
      assert!(LoadGuard::enter(&gate, || false).is_none());
   }

   #[test]
   fn fail_audio_tracks_host_startup_and_never_clobbers_recovery() {
      let mut before_start = waiting(false);
      assert!(!before_start.fail_audio());
      assert_eq!(before_start.phase, Phase::Failed);

      let mut after_start = active_request();
      assert!(after_start.fail_audio());
      assert_eq!(after_start.phase, Phase::Failed);
      assert!(after_start.claim_recovery());
      assert_eq!(after_start.phase, Phase::Recovered);
      assert!(!after_start.fail_audio());
      assert_eq!(after_start.phase, Phase::Recovered);

      let mut dormant = Lifecycle { phase: Phase::Dormant, ..waiting(true) };
      assert!(!dormant.fail_audio());
      assert_eq!(dormant.phase, Phase::Dormant);
   }

   #[test]
   fn mark_dormant_requests_restart_only_when_waiting_with_active_hold() {
      let mut waiting_with_hold = active_request();
      assert!(waiting_with_hold.mark_dormant());
      assert_eq!(waiting_with_hold.phase, Phase::Dormant);
      assert!(!waiting_with_hold.mark_dormant());
      assert_eq!(waiting_with_hold.phase, Phase::Dormant);

      let mut waiting_without_hold = waiting(true);
      assert!(!waiting_without_hold.mark_dormant());
      assert_eq!(waiting_without_hold.phase, Phase::Dormant);

      for phase in [Phase::Dormant, Phase::Ready, Phase::Failed, Phase::Recovered] {
         let mut state = Lifecycle { phase, ..active_request() };
         assert!(!state.mark_dormant());
         assert_eq!(state.phase, phase);
      }
   }
}

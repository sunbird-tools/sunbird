//! What Discord plays, for background shaders to move with: how loud it is
//! and how that splits between low, middle and high sounds. It is read from
//! the samples Discord hands to WASAPI, so the voices of a call, a stream and
//! Discord's own sounds all count. Nothing is hooked or read until a theme's
//! shader names `sunbird.audio`.
//!
//! The hooks go on `IAudioClient`'s `Initialize` and `GetService`, to learn
//! the sample format of each stream Discord opens, and on
//! `IAudioRenderClient`'s `GetBuffer` and `ReleaseBuffer`, to read what it
//! writes. All four are AudioSes.dll's, found through a client of our own.
//! A stream opened before the hooks went in, like a call already running
//! when the theme is applied, is first read in the output's mix format. If
//! its blocks don't read as float it is read as 16-bit stereo, what Discord's
//! voice engine writes.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   ffi::c_void,
   ptr::NonNull,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicPtr,
         AtomicU32,
         AtomicU64,
         Ordering,
      },
   },
   time::Instant,
};

type Obj = *mut c_void;
type GetBufferFn = unsafe extern "system" fn(Obj, u32, *mut *mut u8) -> i32;
type ReleaseBufferFn = unsafe extern "system" fn(Obj, u32, u32) -> i32;
type DefaultFn = unsafe extern "system" fn(Obj, u32, u32, *mut Obj) -> i32;
type ActivateFn = unsafe extern "system" fn(Obj, *const Guid, u32, Obj, *mut Obj) -> i32;
type MixFn = unsafe extern "system" fn(Obj, *mut *mut u8) -> i32;
type InitFn = unsafe extern "system" fn(Obj, u32, u32, i64, i64, *const u8, Obj) -> i32;
type ServiceFn = unsafe extern "system" fn(Obj, *const Guid, *mut Obj) -> i32;

#[repr(C)]
#[derive(PartialEq, Eq)]
struct Guid {
   data1: u32,
   data2: u16,
   data3: u16,
   data4: [u8; 8],
}

static CLSID_DEVICE_ENUMERATOR: Guid = Guid {
   data1: 0xBCDE_0395,
   data2: 0xE52F,
   data3: 0x467C,
   data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
static IID_DEVICE_ENUMERATOR: Guid = Guid {
   data1: 0xA956_64D2,
   data2: 0x9614,
   data3: 0x4F35,
   data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
static IID_AUDIO_CLIENT: Guid = Guid {
   data1: 0x1CB9_AD4C,
   data2: 0xDBFA,
   data3: 0x4C32,
   data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
static IID_RENDER_CLIENT: Guid = Guid {
   data1: 0xF294_ACFC,
   data2: 0x3146,
   data3: 0x4483,
   data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
};

/// Vtable slots, in the order of `mmdeviceapi.h` and `audioclient.h`.
const RELEASE: usize = 2;
const GET_DEFAULT_ENDPOINT: usize = 4;
const ACTIVATE: usize = 3;
const INITIALIZE: usize = 3;
const GET_MIX_FORMAT: usize = 8;
const GET_SERVICE: usize = 14;
const GET_BUFFER: usize = 3;
const RELEASE_BUFFER: usize = 4;

#[link(name = "ole32")]
unsafe extern "system" {
   fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
   fn CoUninitialize();
   fn CoCreateInstance(
      class: *const Guid,
      outer: Obj,
      context: u32,
      iid: *const Guid,
      out: *mut Obj,
   ) -> i32;
   fn CoTaskMemFree(memory: *mut c_void);
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetCurrentProcess() -> *mut c_void;
   fn ReadProcessMemory(
      process: *mut c_void,
      from: *const c_void,
      to: *mut c_void,
      size: usize,
      read: *mut usize,
   ) -> i32;
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

/// How a stream stores its samples.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sample {
   Float,
   Int16,
   Int32,
}

impl Sample {
   /// Bytes in one sample.
   const fn width(self) -> usize {
      match self {
         Self::Int16 => 2,
         Self::Float | Self::Int32 => 4,
      }
   }

   const fn name(self) -> &'static str {
      match self {
         Self::Float => "float",
         Self::Int16 => "16-bit",
         Self::Int32 => "32-bit",
      }
   }

   /// A sample from its little-endian bytes, 1 at full scale. `None` for a
   /// float that can't be sound.
   #[expect(
      clippy::cast_precision_loss,
      reason = "a level doesn't need the low bits"
   )]
   fn read(self, bytes: &[u8]) -> Option<f32> {
      match self {
         Self::Float => {
            let sample = f32::from_le_bytes(bytes.try_into().ok()?);
            (sample.is_finite() && sample.abs() <= 64.0).then_some(sample)
         },
         Self::Int16 => Some(f32::from(i16::from_le_bytes(bytes.try_into().ok()?)) / 32_768.0),
         Self::Int32 => Some(i32::from_le_bytes(bytes.try_into().ok()?) as f32 / 2_147_483_648.0),
      }
   }
}

/// A stream's format, as far as reading samples goes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Format {
   sample:    Sample,
   channels:  usize,
   rate:      u32,
   /// One-pole low-pass coefficients for the edges between lows and mids,
   /// and between mids and highs, at the stream's rate.
   low_edge:  f32,
   high_edge: f32,
}

/// Where the lows end and the highs start, in hertz.
const LOW_EDGE_HZ: f32 = 250.0;
const HIGH_EDGE_HZ: f32 = 2500.0;
/// Seconds a level takes to fall to about a third once the sound stops.
const RELEASE_SECS: f32 = 0.15;
/// The quietest sound that still counts, and how many decibels above it a
/// level reaches 1.
const FLOOR_DB: f32 = -60.0;
const RANGE_DB: f32 = 50.0;
/// Blocks in a row a stream may fail to read as its samples before it's
/// left out.
const BAD_LIMIT: u32 = 50;
/// Blocks in a row a stream opened before the hooks may fail to read as
/// float before it's read as 16-bit stereo.
const GUESS_LIMIT: u32 = 3;
/// Formats remembered per table, the oldest forgotten first.
const KEPT: usize = 32;
/// Channels of a stream that are measured, enough for 7.1. Any past them
/// are left out.
const MEASURED: usize = 8;

/// Objects' addresses with the format they were opened with, or why it
/// can't be read.
type Table = Mutex<Vec<(usize, Result<Format, String>)>>;

/// The output's mix format, for streams opened before the hooks.
static MIX: OnceLock<Format> = OnceLock::new();
/// What each audio client was initialized with, then each render client
/// `GetService` handed out.
static CLIENTS: Table = Mutex::new(Vec::new());
static RENDERERS: Table = Mutex::new(Vec::new());
static LISTENING: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static ORIG_INIT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_SERVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_GET: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ORIG_RELEASE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// The four levels as `f32` bits, and when they were last raised in
/// microseconds after [`EPOCH`].
static LEVELS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static RAISED: AtomicU64 = AtomicU64::new(0);
/// Held to raise or read the levels, so they go with when they were raised.
static RAISING: Mutex<()> = Mutex::new(());
static EPOCH: OnceLock<Instant> = OnceLock::new();

/// A channel's low-passes, at the edges between lows and mids and between
/// mids and highs.
#[derive(Clone, Copy)]
struct Filters {
   low:   f32,
   lower: f32,
}

/// A stream's format and each channel's filters, and whether it reads as it
/// should.
struct Stream {
   client:   usize,
   format:   Format,
   channels: [Filters; MEASURED],
   bad:      u32,
}

impl Stream {
   const fn new(client: usize, format: Format) -> Self {
      Self {
         client,
         format,
         channels: [Filters {
            low:   0.0,
            lower: 0.0,
         }; MEASURED],
         bad: 0,
      }
   }
}

/// Render clients that can hold a buffer at once on one thread, past which
/// the oldest buffer is forgotten.
const HELD: usize = 4;

/// A buffer `GetBuffer` handed out and `ReleaseBuffer` didn't take back
/// yet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Pending {
   client: usize,
   at:     usize,
   frames: u32,
}

thread_local! {
   /// The buffers render clients hold on this thread, one for each client
   /// and the oldest first.
   static PENDING: Cell<[Option<Pending>; HELD]> = const { Cell::new([None; HELD]) };
   /// The streams rendered on this thread.
   static STREAMS: RefCell<Vec<Stream>> = const { RefCell::new(Vec::new()) };
}

/// Notes the buffer `GetBuffer` just handed out, in place of one its render
/// client held before.
fn hold(buffer: Pending) {
   take_held(buffer.client);
   let mut held = PENDING.get();
   // With every slot taken, the oldest is likely one whose client went away
   // without releasing it.
   let free = held.iter().position(Option::is_none).unwrap_or_else(|| {
      held.rotate_left(1);
      HELD - 1
   });
   held[free] = Some(buffer);
   PENDING.set(held);
}

/// Takes back the buffer render client `client` holds on this thread.
fn take_held(client: usize) -> Option<Pending> {
   let mut held = PENDING.get();
   let index = held
      .iter()
      .position(|slot| slot.is_some_and(|buffer| buffer.client == client))?;
   held[index..].rotate_left(1);
   let buffer = held[HELD - 1].take();
   PENDING.set(held);
   buffer
}

/// Starts or stops reading Discord's sound for a shader that uses it. The
/// hooks go in the first time and stay, passing calls through while off.
pub fn listen(on: bool) {
   LISTENING.store(on, Ordering::Release);
   if !on || STARTED.swap(true, Ordering::AcqRel) {
      return;
   }
   let spawned = std::thread::Builder::new()
      .name("sunbird-theme-audio".to_owned())
      .spawn(|| {
         if let Err(err) = install() {
            log::warn!("theme shader: {err}, sunbird.audio stays at 0");
            // As when no output was there at the start: the next shader that
            // reads the sound tries again.
            #[cfg(windows)]
            if !attached() {
               STARTED.store(false, Ordering::Release);
            }
         }
      });
   if let Err(err) = spawned {
      log::warn!("theme shader: starting the audio thread: {err}");
   }
}

/// This moment's levels, falling since the last sound.
pub fn levels() -> [f32; 4] {
   if !LISTENING.load(Ordering::Acquire) {
      return [0.0; 4];
   }
   let _raising = RAISING.lock().unwrap_or_else(PoisonError::into_inner);
   let fall = fall_since(RAISED.load(Ordering::Acquire));
   LEVELS
      .each_ref()
      .map(|level| f32::from_bits(level.load(Ordering::Acquire)) * fall)
}

fn micros() -> u64 {
   let epoch = EPOCH.get_or_init(Instant::now);
   u64::try_from(epoch.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// How much of a level is left since it was raised at `raised`.
#[expect(
   clippy::cast_precision_loss,
   reason = "the fall only needs about a millisecond"
)]
fn fall_since(raised: u64) -> f32 {
   let seconds = micros().saturating_sub(raised) as f32 / 1.0e6;
   (-seconds / RELEASE_SECS).exp()
}

/// Mean squares to a level from 0 to 1, on a decibel scale.
fn level(mean_square: f32) -> f32 {
   let db = 10.0 * (mean_square + 1.0e-12).log10();
   ((db - FLOOR_DB) / RANGE_DB).clamp(0.0, 1.0)
}

/// Raises the levels to a block's, keeping what is left of louder ones.
fn publish(mean_squares: [f32; 4]) {
   // Two streams can play on threads of their own, and a quiet block must not
   // write over what a loud one raised in between.
   let _raising = RAISING.lock().unwrap_or_else(PoisonError::into_inner);
   let now = micros();
   let fall = fall_since(RAISED.load(Ordering::Acquire));
   for (slot, mean_square) in LEVELS.iter().zip(mean_squares) {
      let kept = f32::from_bits(slot.load(Ordering::Acquire)) * fall;
      slot.store(level(mean_square).max(kept).to_bits(), Ordering::Release);
   }
   RAISED.store(now, Ordering::Release);
}

fn lock(table: &Table) -> MutexGuard<'_, Vec<(usize, Result<Format, String>)>> {
   table.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes the format of the object at `at`, replacing what an object there
/// before had.
fn note(table: &Table, at: usize, format: Result<Format, String>) {
   let mut table = lock(table);
   table.retain(|(known, _)| *known != at);
   if table.len() >= KEPT {
      drop(table.remove(0));
   }
   table.push((at, format));
}

/// The format of render client `render`: the one it was opened with, or the
/// mix format for one opened before the hooks, then `true` for a guess.
/// `None` when it can't be read.
fn format_of(render: usize) -> Option<(Format, bool)> {
   let table = lock(&RENDERERS);
   match table.iter().find(|(known, _)| *known == render) {
      Some((_, format)) => format.as_ref().ok().map(|format| (*format, false)),
      None => MIX.get().map(|format| (*format, true)),
   }
}

/// Releases the COM object it holds when dropped.
struct Com(Obj);

impl Drop for Com {
   fn drop(&mut self) {
      if !self.0.is_null() {
         // SAFETY: `self.0` is a COM object this code holds one reference to.
         unsafe { method::<unsafe extern "system" fn(Obj) -> u32>(self.0, RELEASE)(self.0) };
      }
   }
}

/// Reads vtable slot `index` of the COM object `obj` as `F`.
///
/// # Safety
///
/// `obj` is a live COM object whose vtable has `index` and whose method there
/// has the signature `F`.
unsafe fn method<F: Copy>(obj: Obj, index: usize) -> F {
   const { assert!(size_of::<F>() == size_of::<usize>()) };
   // SAFETY: forwarded from the caller.
   unsafe {
      let vtbl = *obj.cast::<*const usize>();
      std::mem::transmute_copy(&*vtbl.add(index))
   }
}

fn check(hr: i32, what: &str) -> Result<(), String> {
   if hr < 0 {
      return Err(format!("{what} failed ({:#010x})", hr.cast_unsigned()));
   }
   Ok(())
}

/// Finds the methods to hook through a client of our own on the default
/// output, notes its mix format and hooks them.
fn install() -> Result<(), String> {
   const MULTITHREADED: u32 = 0;
   // SAFETY: a thread of our own, not in COM yet.
   let joined = unsafe { CoInitializeEx(std::ptr::null_mut(), MULTITHREADED) } >= 0;
   let found = find();
   if joined {
      // SAFETY: balances the successful CoInitializeEx above.
      unsafe { CoUninitialize() };
   }
   let (mix, methods) = found?;
   let audioses = "audioses.dll"
      .encode_utf16()
      .chain([0])
      .collect::<Vec<u16>>();
   // SAFETY: NUL-terminated UTF-16 name, looked up without loading.
   let module = unsafe { GetModuleHandleW(audioses.as_ptr()) }.addr();
   let inside = |addr: usize| super::d3d11::module_at(addr) == Some(module);
   if module == 0 || !methods.into_iter().all(inside) {
      return Err("the audio client's methods aren't AudioSes.dll's".to_owned());
   }
   match mix {
      Ok(format) => {
         let _ = MIX.set(format);
      },
      Err(err) => {
         log::info!("theme shader: the output mixes {err}, streams already open are left out");
      },
   }
   let [initialize, get_service, get_buffer, release_buffer] = methods;
   // A hook already in when a later one fails stays: taking it out while a
   // Discord thread may be inside isn't safe, and it only passes calls on.
   // The next try only adds the ones missing.
   attach(
      initialize,
      initialize_detour as InitFn as *const (),
      &ORIG_INIT,
   )?;
   attach(
      get_service,
      get_service_detour as ServiceFn as *const (),
      &ORIG_SERVICE,
   )?;
   attach(
      get_buffer,
      get_buffer_detour as GetBufferFn as *const (),
      &ORIG_GET,
   )?;
   attach(
      release_buffer,
      release_buffer_detour as ReleaseBufferFn as *const (),
      &ORIG_RELEASE,
   )?;
   log::info!("theme shader: reading Discord's sound");
   Ok(())
}

/// Whether every hook went in, after which [`install`] isn't tried again.
fn attached() -> bool {
   [&ORIG_INIT, &ORIG_SERVICE, &ORIG_GET, &ORIG_RELEASE]
      .iter()
      .all(|orig| !orig.load(Ordering::Acquire).is_null())
}

fn attach(
   method: usize,
   detour: *const (),
   orig: &'static AtomicPtr<c_void>,
) -> Result<(), String> {
   // In since an earlier try.
   if !orig.load(Ordering::Acquire).is_null() {
      return Ok(());
   }
   let target = NonNull::new(method as *mut c_void).ok_or("no method")?;
   let detour = NonNull::new(detour.cast_mut().cast()).ok_or("no detour")?;
   // SAFETY: `method` is AudioSes's method the detour has the signature of,
   // and the detour reads the original from `orig`, which sunhook fills
   // before the jump goes in.
   unsafe { phoenix_hook::Inline::attach_into(target, detour, orig) }
      .map(drop)
      .map_err(|err| format!("hooking the audio client: {err}"))
}

/// The mix format of the default output, then the audio client's
/// `Initialize` and `GetService` and the render client's `GetBuffer` and
/// `ReleaseBuffer`.
fn find() -> Result<(Result<Format, String>, [usize; 4]), String> {
   const CLSCTX_ALL: u32 = 0x17;
   const RENDER: u32 = 0;
   const CONSOLE: u32 = 0;
   const SHARED: u32 = 0;
   const BUFFER_100NS: i64 = 1_000_000;
   let mut out: Obj = std::ptr::null_mut();
   // SAFETY: each call gets the arguments its documented signature takes,
   // each object comes from the call before and is released by its guard,
   // and the format is read within the size it says and freed once.
   unsafe {
      check(
         CoCreateInstance(
            &raw const CLSID_DEVICE_ENUMERATOR,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &raw const IID_DEVICE_ENUMERATOR,
            &raw mut out,
         ),
         "creating the device enumerator",
      )?;
      let devices = Com(out);
      let default = method::<DefaultFn>(devices.0, GET_DEFAULT_ENDPOINT);
      check(
         default(devices.0, RENDER, CONSOLE, &raw mut out),
         "finding the sound output",
      )?;
      let device = Com(out);
      let activate = method::<ActivateFn>(device.0, ACTIVATE);
      check(
         activate(
            device.0,
            &raw const IID_AUDIO_CLIENT,
            CLSCTX_ALL,
            std::ptr::null_mut(),
            &raw mut out,
         ),
         "opening the sound output",
      )?;
      let client = Com(out);
      let mut mix: *mut u8 = std::ptr::null_mut();
      check(
         method::<MixFn>(client.0, GET_MIX_FORMAT)(client.0, &raw mut mix),
         "reading the mix format",
      )?;
      let format = parse_format(mix);
      let init = method::<InitFn>(client.0, INITIALIZE)(
         client.0,
         SHARED,
         0,
         BUFFER_100NS,
         0,
         mix,
         std::ptr::null_mut(),
      );
      CoTaskMemFree(mix.cast());
      check(init, "opening a stream")?;
      let service = method::<ServiceFn>(client.0, GET_SERVICE);
      check(
         service(client.0, &raw const IID_RENDER_CLIENT, &raw mut out),
         "getting a render client",
      )?;
      let render = Com(out);
      let client_vtbl = *client.0.cast::<*const usize>();
      let render_vtbl = *render.0.cast::<*const usize>();
      Ok((format, [
         *client_vtbl.add(INITIALIZE),
         *client_vtbl.add(GET_SERVICE),
         *render_vtbl.add(GET_BUFFER),
         *render_vtbl.add(RELEASE_BUFFER),
      ]))
   }
}

/// Reads a `WAVEFORMATEX`, or a `WAVEFORMATEXTENSIBLE` after it.
///
/// # Safety
///
/// `format` is a format WASAPI returned or took, as long as its `cbSize`
/// says.
#[expect(
   clippy::cast_possible_truncation,
   reason = "filter coefficients are between 0 and 1"
)]
unsafe fn parse_format(format: *const u8) -> Result<Format, String> {
   const PCM: u16 = 1;
   const IEEE_FLOAT: u16 = 3;
   const EXTENSIBLE: u16 = 0xFFFE;
   // SAFETY: a WAVEFORMATEX is 18 bytes, and an extensible one 40 with its
   // sub-format GUID at 24, whose first word is the format tag.
   let read = |at: usize, len: usize| unsafe { std::slice::from_raw_parts(format.add(at), len) };
   let word = |at: usize| u16::from_le_bytes([read(at, 2)[0], read(at, 2)[1]]);
   let mut tag = word(0);
   if tag == EXTENSIBLE && word(16) >= 22 {
      tag = word(24);
   }
   let channels = word(2);
   let rate = u32::from_le_bytes(read(4, 4).try_into().unwrap_or_default());
   let bits = word(14);
   let sample = match (tag, bits) {
      (IEEE_FLOAT, 32) => Sample::Float,
      (PCM, 16) => Sample::Int16,
      (PCM, 32) => Sample::Int32,
      _ => return Err(format!("{bits}-bit samples (format {tag:#x})")),
   };
   if channels == 0 || channels > 32 || rate == 0 {
      return Err(format!("{channels} channels at {rate} Hz"));
   }
   let edge =
      |hz: f32| (1.0 - (-std::f64::consts::TAU * f64::from(hz) / f64::from(rate)).exp()) as f32;
   Ok(Format {
      sample,
      channels: usize::from(channels),
      rate,
      low_edge: edge(LOW_EDGE_HZ),
      high_edge: edge(HIGH_EDGE_HZ),
   })
}

unsafe extern "system" fn initialize_detour(
   client: Obj,
   mode: u32,
   flags: u32,
   duration: i64,
   period: i64,
   format: *const u8,
   session: Obj,
) -> i32 {
   let entry = ORIG_INIT.load(Ordering::Acquire);
   // SAFETY: sunhook stores the original's entry before the jump goes in.
   let orig = unsafe { std::mem::transmute::<*mut c_void, InitFn>(entry) };
   // SAFETY: forwarding the caller's own arguments.
   let hr = unsafe { orig(client, mode, flags, duration, period, format, session) };
   if hr >= 0 && !format.is_null() {
      // SAFETY: WASAPI just took it as the stream's format.
      note(&CLIENTS, client.addr(), unsafe { parse_format(format) });
   }
   hr
}

unsafe extern "system" fn get_service_detour(client: Obj, iid: *const Guid, out: *mut Obj) -> i32 {
   let entry = ORIG_SERVICE.load(Ordering::Acquire);
   // SAFETY: sunhook stores the original's entry before the jump goes in.
   let orig = unsafe { std::mem::transmute::<*mut c_void, ServiceFn>(entry) };
   // SAFETY: forwarding the caller's own arguments.
   let hr = unsafe { orig(client, iid, out) };
   // SAFETY: the caller passes the interface it wants, and on success WASAPI
   // wrote the service where the caller asked.
   if hr < 0 || iid.is_null() || out.is_null() || unsafe { *iid != IID_RENDER_CLIENT } {
      return hr;
   }
   // SAFETY: as above.
   let render = unsafe { *out }.addr();
   let known = lock(&CLIENTS)
      .iter()
      .find(|(known, _)| *known == client.addr())
      .map(|(_, format)| format.clone());
   let format = match known {
      Some(Ok(format)) => {
         log::info!(
            "theme shader: Discord opened a sound stream, {} channels of {} samples at {} Hz",
            format.channels,
            format.sample.name(),
            format.rate,
         );
         Ok(format)
      },
      Some(Err(err)) => {
         log::info!("theme shader: Discord opened a sound stream of {err}, left out");
         Err(err)
      },
      // Opened before the hooks: left out here, so its format is guessed from
      // the mix and can still turn out to be 16-bit.
      None => {
         lock(&RENDERERS).retain(|(at, _)| *at != render);
         return hr;
      },
   };
   note(&RENDERERS, render, format);
   hr
}

unsafe extern "system" fn get_buffer_detour(client: Obj, frames: u32, data: *mut *mut u8) -> i32 {
   let entry = ORIG_GET.load(Ordering::Acquire);
   // SAFETY: sunhook stores the original's entry before the jump goes in.
   let orig = unsafe { std::mem::transmute::<*mut c_void, GetBufferFn>(entry) };
   // SAFETY: forwarding the caller's own arguments.
   let hr = unsafe { orig(client, frames, data) };
   // Asked for no frames, WASAPI leaves `*data` as it was.
   if hr >= 0 && frames > 0 && !data.is_null() && LISTENING.load(Ordering::Relaxed) {
      // SAFETY: on success WASAPI wrote the buffer's address there.
      let at = unsafe { *data };
      hold(Pending {
         client: client.addr(),
         at: at.addr(),
         frames,
      });
   }
   hr
}

unsafe extern "system" fn release_buffer_detour(client: Obj, frames: u32, flags: u32) -> i32 {
   if let Some(buffer) = take_held(client.addr()) {
      if frames > buffer.frames {
         // WASAPI turns the count down, so the buffer may still be out for a
         // release that follows.
         hold(buffer);
      } else if LISTENING.load(Ordering::Relaxed) {
         measure(buffer.client, buffer.at, frames, flags);
      }
   }
   let entry = ORIG_RELEASE.load(Ordering::Acquire);
   // SAFETY: sunhook stores the original's entry before the jump goes in.
   let orig = unsafe { std::mem::transmute::<*mut c_void, ReleaseBufferFn>(entry) };
   // SAFETY: forwarding the caller's own arguments.
   unsafe { orig(client, frames, flags) }
}

/// Measures the `frames` Discord wrote at `at` for render client `client`.
fn measure(client: usize, at: usize, frames: u32, flags: u32) {
   const SILENT: u32 = 2;
   let Some((format, guessed)) = format_of(client) else {
      return;
   };
   // A thread on its way out has no streams left, where `with` would panic
   // inside the hooked call.
   let _ = STREAMS.try_with(|cell| {
      let Ok(mut streams) = cell.try_borrow_mut() else {
         return;
      };
      let found = streams.iter().position(|stream| stream.client == client);
      let index = match found {
         Some(index) if streams[index].format == format => index,
         _ => {
            // A new stream, or a new one where an old one was.
            if let Some(index) = found {
               streams.remove(index);
            }
            if streams.len() >= 8 {
               streams.remove(0);
            }
            streams.push(Stream::new(client, format));
            streams.len() - 1
         },
      };
      let stream = &mut streams[index];
      if stream.bad >= BAD_LIMIT || frames == 0 {
         return;
      }
      if flags & SILENT != 0 {
         publish([0.0; 4]);
         return;
      }
      if let Some(mean_squares) = analyze(stream, at, frames) {
         stream.bad = 0;
         publish(mean_squares);
      } else {
         stream.bad += 1;
         if guessed && stream.bad == GUESS_LIMIT {
            log::info!(
               "theme shader: a sound stream opened before the hooks reads as 16-bit stereo"
            );
            let voices = Format {
               sample: Sample::Int16,
               channels: 2,
               ..format
            };
            note(&RENDERERS, client, Ok(voices));
         } else if stream.bad == BAD_LIMIT {
            log::info!(
               "theme shader: a sound stream doesn't read as {} samples, left out",
               format.sample.name()
            );
         }
      }
   });
}

/// The mean squares of a block: all of it, its lows, mids and highs, each
/// channel's averaged. `None` when it doesn't read as the stream's samples.
#[expect(
   clippy::cast_precision_loss,
   reason = "samples in one block are far below 2^24"
)]
#[expect(
   clippy::suboptimal_flops,
   reason = "without FMA, mul_add is a libm call per sample on Discord's audio thread"
)]
fn analyze(stream: &mut Stream, at: usize, frames: u32) -> Option<[f32; 4]> {
   const CHUNK: usize = 2048;
   let format = stream.format;
   let width = format.sample.width();
   let frame_bytes = format.channels * width;
   if frame_bytes == 0 || frame_bytes > CHUNK {
      return None;
   }
   let total = usize::try_from(frames).ok()? * frame_bytes;
   let per_chunk = CHUNK / frame_bytes * frame_bytes;
   let mut bytes = [0u8; CHUNK];
   let mut sums = [0.0f32; 4];
   let mut done = 0;
   while done < total {
      let count = per_chunk.min(total - done);
      let mut read = 0;
      // SAFETY: `bytes` holds `CHUNK` bytes, and ReadProcessMemory checks the
      // source range instead of faulting.
      let ok = unsafe {
         ReadProcessMemory(
            GetCurrentProcess(),
            std::ptr::without_provenance::<c_void>(at + done),
            bytes.as_mut_ptr().cast(),
            count,
            &raw mut read,
         )
      };
      if ok == 0 || read != count {
         return None;
      }
      for frame in bytes[..count].chunks_exact(frame_bytes) {
         // Channels are measured apart: two that cancel out when added both
         // still play.
         for (sample, filters) in frame.chunks_exact(width).zip(&mut stream.channels) {
            let sample = format.sample.read(sample)?;
            filters.low += format.low_edge * (sample - filters.low);
            filters.lower += format.high_edge * (sample - filters.lower);
            let mid = filters.lower - filters.low;
            let high = sample - filters.lower;
            sums[0] += sample * sample;
            sums[1] += filters.low * filters.low;
            sums[2] += mid * mid;
            sums[3] += high * high;
         }
      }
      done += count;
   }
   // At most `total` samples, which didn't overflow.
   let samples = (total / frame_bytes * format.channels.min(MEASURED)) as f32;
   Some(sums.map(|sum| sum / samples))
}

#[cfg(test)]
mod tests {
   use super::*;

   const RATE: u32 = 48_000;

   fn tone(hz: f32, frames: usize) -> impl Iterator<Item = f32> {
      (0..frames).flat_map(move |i| {
         #[expect(clippy::cast_precision_loss, reason = "test frame counts are small")]
         let s = 0.5 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin();
         [s, s]
      })
   }

   /// A WAVEFORMATEX for stereo at 48 kHz.
   fn wave_format(tag: u16, bits: u16) -> [u8; 18] {
      let mut format = [0u8; 18];
      format[0..2].copy_from_slice(&tag.to_le_bytes());
      format[2..4].copy_from_slice(&2u16.to_le_bytes());
      format[4..8].copy_from_slice(&RATE.to_le_bytes());
      format[14..16].copy_from_slice(&bits.to_le_bytes());
      format
   }

   fn stream(tag: u16, bits: u16) -> Stream {
      let format = wave_format(tag, bits);
      // SAFETY: a whole WAVEFORMATEX with no extra bytes.
      Stream::new(
         1,
         unsafe { parse_format(format.as_ptr()) }.expect("readable"),
      )
   }

   /// The mean squares of `bytes`, once the filters settled on a first pass
   /// as a stream's would have.
   fn measured(stream: &mut Stream, bytes: &[u8]) -> Option<[f32; 4]> {
      let frame_bytes = stream.format.channels * stream.format.sample.width();
      let frames = u32::try_from(bytes.len() / frame_bytes).expect("small");
      analyze(stream, bytes.as_ptr().addr(), frames)?;
      analyze(stream, bytes.as_ptr().addr(), frames)
   }

   fn bands(hz: f32) -> [f32; 4] {
      let bytes = tone(hz, 4800)
         .flat_map(f32::to_le_bytes)
         .collect::<Vec<u8>>();
      measured(&mut stream(3, 32), &bytes).expect("floats")
   }

   #[test]
   fn a_tone_lands_in_its_band() {
      let low = bands(80.0);
      assert!(low[1] > low[2] && low[1] > low[3], "{low:?}");
      let mid = bands(900.0);
      assert!(mid[2] > mid[1] && mid[2] > mid[3], "{mid:?}");
      let high = bands(9000.0);
      assert!(high[3] > high[1] && high[3] > high[2], "{high:?}");
      // A sine of amplitude 0.5 has a mean square of 0.125.
      assert!((mid[0] - 0.125).abs() < 0.01, "{mid:?}");
   }

   #[test]
   fn channels_in_opposite_phase_still_sound() {
      // The right channel is the left one turned over, silent once added.
      let bytes = tone(900.0, 4800)
         .enumerate()
         .flat_map(|(i, s)| if i % 2 == 0 { s } else { -s }.to_le_bytes())
         .collect::<Vec<u8>>();
      let mid = measured(&mut stream(3, 32), &bytes).expect("floats");
      assert!((mid[0] - 0.125).abs() < 0.01, "{mid:?}");
      assert!(mid[2] > mid[1] && mid[2] > mid[3], "{mid:?}");
   }

   #[test]
   fn integer_samples_read_like_float_ones() {
      #[expect(clippy::cast_possible_truncation, reason = "the tone stays within 0.5")]
      let bytes = tone(900.0, 4800)
         .flat_map(|s| ((s * 32_768.0) as i16).to_le_bytes())
         .collect::<Vec<u8>>();
      let mid = measured(&mut stream(1, 16), &bytes).expect("16-bit");
      assert!((mid[0] - 0.125).abs() < 0.01, "{mid:?}");
      assert!(mid[2] > mid[1] && mid[2] > mid[3], "{mid:?}");
   }

   #[test]
   fn formats_are_read_from_their_tags() {
      let read = |tag, bits| {
         let format = wave_format(tag, bits);
         // SAFETY: a whole WAVEFORMATEX with no extra bytes.
         unsafe { parse_format(format.as_ptr()) }.map(|format| format.sample)
      };
      assert_eq!(read(3, 32), Ok(Sample::Float));
      assert_eq!(read(1, 16), Ok(Sample::Int16));
      assert_eq!(read(1, 32), Ok(Sample::Int32));
      assert!(read(1, 24).is_err());
      assert!(
         read(0xFFFE, 32).is_err(),
         "an extensible format without its sub-format"
      );
   }

   #[test]
   fn levels_span_the_decibel_range() {
      assert_eq!(level(0.0), 0.0);
      assert_eq!(level(1.0), 1.0);
      let speech = level(10.0f32.powf(-2.5));
      assert!((0.6..0.8).contains(&speech), "{speech}");
   }

   #[test]
   fn a_call_running_before_the_hooks_reads_as_16_bit() {
      // The mix format is float stereo, the voices 16-bit stereo. Twice the
      // block is there, as a ring buffer would have, since reading it as
      // float reads twice the bytes.
      let _ = MIX.set(stream(3, 32).format);
      #[expect(clippy::cast_possible_truncation, reason = "the tone stays within 0.5")]
      let bytes = tone(900.0, 9600)
         .flat_map(|s| ((s * 32_768.0) as i16).to_le_bytes())
         .collect::<Vec<u8>>();
      let client = bytes.as_ptr().addr();
      for _ in 0..=GUESS_LIMIT {
         measure(client, client, 4800, 0);
      }
      let (format, guessed) = format_of(client).expect("a format");
      assert_eq!(
         (format.sample, format.channels, guessed),
         (Sample::Int16, 2, false)
      );
      let mut voices = Stream::new(client, format);
      let mid = measured(&mut voices, &bytes[..4800 * 4]).expect("16-bit");
      assert!((mid[0] - 0.125).abs() < 0.01, "{mid:?}");
   }

   #[test]
   fn garbage_is_not_read_as_sound() {
      let bytes = [f32::NAN, 0.0, 1.0e9, 0.0]
         .into_iter()
         .flat_map(f32::to_le_bytes)
         .collect::<Vec<u8>>();
      assert!(measured(&mut stream(3, 32), &bytes).is_none());
   }

   #[test]
   fn overlapping_buffers_are_released_each_to_its_client() {
      let buffer = |client| {
         Pending {
            client,
            at: client * 0x1000,
            frames: 480,
         }
      };
      hold(Pending { at: 0, ..buffer(1) });
      // A client's next buffer takes the place of its last.
      hold(buffer(1));
      hold(buffer(2));
      assert_eq!(take_held(1), Some(buffer(1)));
      assert_eq!(take_held(1), None);
      assert_eq!(take_held(2), Some(buffer(2)));
      // Past what a thread holds at once, the oldest buffer is forgotten.
      for client in 1..=HELD + 1 {
         hold(buffer(client));
      }
      assert_eq!(take_held(1), None);
      for client in 2..=HELD + 1 {
         assert_eq!(take_held(client), Some(buffer(client)));
      }
   }
}

//! Theme background shaders (`@shader background { ... }`), drawn behind
//! GPUI's whole scene, on Windows, Linux and Apple silicon Macs. The WGSL
//! goes through naga to HLSL for D3D11 on Windows, to SPIR-V for Vulkan on
//! Linux, where GPUI's renderer draws, and to Metal Shading Language on
//! macOS.
//!
//! GPUI clears its target before it draws a frame. On Windows and Linux,
//! while a theme has a background shader, the renderer draw hook marks its
//! thread, and the GPU side ([`d3d11`](super::d3d11) or
//! [`vulkan`](super::vulkan)) makes the window's clear opaque in the theme's
//! base color and replaces it with the shader, so the UI lands on top. On
//! macOS, [`metal`](super::metal) draws the shader in a layer of its own
//! under GPUI's and makes GPUI's clear transparent. Themes let it show
//! through translucent background tokens. On Windows and Linux, where the
//! shader returns an alpha below 1 the desktop shows through Discord,
//! blurred with `@backdrop blur` on Windows and where the Wayland compositor
//! blurs on Linux. A shader that fails to compile or draw leaves the opaque
//! clear alone, so a broken theme never shows the desktop.

use phoenix_themes::Color;

/// Opaque clear color standing in for a shader that can't draw.
#[must_use]
pub fn fallback_color(color: Color) -> [f32; 4] {
   [
      f32::from(color.r) / 255.0,
      f32::from(color.g) / 255.0,
      f32::from(color.b) / 255.0,
      1.0,
   ]
}

#[cfg(any(windows, target_os = "linux"))]
pub use imp::{
   Frame,
   install,
};
#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
pub use imp::{
   reread_picture,
   set,
   shows,
};

#[cfg(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos")))]
pub(super) mod imp {
   use std::{
      sync::{
         Arc,
         Mutex,
         OnceLock,
         PoisonError,
         atomic::{
            AtomicBool,
            AtomicU64,
            Ordering,
         },
      },
      time::{
         Duration,
         Instant,
      },
   };

   use phoenix_themes::{
      Backdrop,
      ShaderSource,
   };

   #[cfg(any(windows, target_os = "linux"))]
   pub use self::frames::{
      Frame,
      install,
   };
   use crate::{
      gpui_theme::{
         events,
         picture::{
            self,
            Picture,
         },
         shader::{
            self,
            Bytecode,
         },
      },
      mana_theme::TurnedOff,
      notices::{
         self,
         Notice,
      },
   };

   /// What the clear hook draws for the current theme.
   #[derive(Clone)]
   pub enum Program {
      /// Still compiling: keep the clear opaque.
      Pending,
      Ready(Arc<Bytecode>),
      /// Logged once: keep the clear opaque.
      Failed,
   }

   struct Shared {
      /// Bumped on every new source so a slow compile can't publish over a
      /// newer theme, and so the render thread rebuilds its pipeline.
      generation: u64,
      source:     Option<ShaderSource>,
      /// The percent of the window's size the shader draws at.
      resolution: u8,
      /// What the theme's `@image` names.
      image:      Option<String>,
      program:    Program,
      fallback:   [f32; 4],
      started:    Instant,
   }

   static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
   /// Whether a theme declares a background shader, so draws are armed to
   /// make the window's clear opaque.
   static ACTIVE: AtomicBool = AtomicBool::new(false);
   /// Why backgrounds can't draw on this Discord, once known.
   static UNDRAWABLE: OnceLock<String> = OnceLock::new();
   /// The last generation `turn_off` turned off, so each shader is turned
   /// off and told about once.
   static TURNED_OFF: AtomicU64 = AtomicU64::new(0);
   /// Whether that shader compiled and draws, so it needs frames of its own.
   /// Only changed under the `SHARED` lock.
   static READY: AtomicBool = AtomicBool::new(false);
   /// Whether that theme asks for `@backdrop blur`. Only changed under the
   /// `SHARED` lock, with the theme it comes from.
   static BLUR: AtomicBool = AtomicBool::new(false);
   /// Set by a reload asked for by hand, so the next [`set`] reads the
   /// theme's picture again even when it names the same file.
   static REREAD: AtomicBool = AtomicBool::new(false);

   /// One frame's worth of what the clear hook needs.
   pub struct Job {
      pub generation: u64,
      pub program:    Program,
      pub fallback:   [f32; 4],
      pub time:       f32,
   }

   /// Says why backgrounds can't draw on this Discord. Where a theme with a
   /// shader leaves the window clear it would show what is behind it, so
   /// that theme is turned off and the user told why.
   pub fn cannot_draw(reason: &str) {
      if UNDRAWABLE.set(reason.to_owned()).is_ok() {
         log::warn!("theme shader: backgrounds can't draw here: {reason}");
      }
      turn_off();
   }

   /// Stops the shader of `generation` after the GPU gave up on it, and turns
   /// its theme off so it doesn't do that again on the next start.
   #[cfg(any(windows, all(arm64_desktop, target_os = "macos")))]
   pub fn hung(generation: u64) {
      log::warn!("theme shader: the GPU gave up on the shader, turning its theme off");
      publish(generation, Program::Failed);
      turn_off_because(
         Some(generation),
         "It made the GPU stop responding.".to_owned(),
      );
   }

   /// [`turn_off_because`] backgrounds can't draw on this Discord.
   fn turn_off() {
      turn_off_because(None, UNDRAWABLE.get().cloned().unwrap_or_default());
   }

   /// Stops drawing the current shader, when of `only`, then turns off the
   /// theme it came from and tells the user why, once per shader. Runs on a
   /// thread of its own since `set` is called with the theme state locked.
   fn turn_off_because(only: Option<u64>, reason: String) {
      let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
      let Some(current) = shared
         .as_mut()
         .filter(|s| s.source.is_some() && only.is_none_or(|only| only == s.generation))
      else {
         return;
      };
      let generation = current.generation;
      current.program = Program::Failed;
      READY.store(false, Ordering::Release);
      listen(None);
      // Where the clear can still be made opaque it stays so, for tokens that
      // count on a background behind them, as quick CSS's do while they stay.
      if UNDRAWABLE.get().is_some() {
         ACTIVE.store(false, Ordering::Release);
      }
      // Claimed with the generation still checked, so an older claim can't
      // land after a newer one.
      let claimed = TURNED_OFF.swap(generation, Ordering::AcqRel) != generation;
      drop(shared);
      changed();
      if !claimed {
         return;
      }
      let spawned = std::thread::Builder::new()
         .name("sunbird-theme-off".to_owned())
         .spawn(move || {
            match crate::mana_theme::turn_off_showing(generation) {
               TurnedOff::Nothing => {},
               TurnedOff::QuickCss => tell(None, &reason),
               TurnedOff::Theme { name, kept: false } => tell(Some(&name), &reason),
               TurnedOff::Theme { name, kept: true } => {
                  tell(
                     Some(&name),
                     &format!(
                        "{reason} Saving that failed, so it comes back when Discord restarts."
                     ),
                  );
               },
            }
         });
      if let Err(err) = spawned {
         log::warn!("theme shader: starting the thread that turns the theme off: {err}");
         // The theme stays saved, so this shader failing again retries.
         let _ = TURNED_OFF.compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire);
      }
   }

   /// Tells the user `theme` was turned off, or that the shader in quick CSS
   /// draws nothing for `None`, in a banner once Discord shows them.
   fn tell(theme: Option<&str>, reason: &str) {
      /// Discord's warning yellow.
      const WARNING: u32 = 0xFFF0_B232;
      /// How often, and how many times, to look whether banners show yet.
      const WAIT: Duration = Duration::from_millis(500);
      const TRIES: u32 = 60;
      let (title, body) = theme.map_or_else(
         || {
            (
               "Background shader off",
               format!("The background shader in quick CSS can't draw here. {reason}"),
            )
         },
         |theme| {
            (
               "Theme turned off",
               format!(
                  "The background shader of {theme} can't draw here, so Sunbird turned the theme \
                   off. {reason}"
               ),
            )
         },
      );
      log::warn!("theme shader: {title}: {body}");
      for _ in 0..TRIES {
         let notice = Notice {
            source:    "Sunbird".to_owned(),
            title:     title.to_owned(),
            body:      Some(body.clone()),
            accent:    Some(WARNING),
            duration:  None,
            pressable: false,
            picture:   None,
         };
         if notices::show(notice).is_some() {
            return;
         }
         std::thread::sleep(WAIT);
      }
      phoenix_ui_desktop::notify(title, Some(&body));
   }

   /// Shows `source` behind Discord, or nothing for `None`, drawn at
   /// `resolution` percent of the window's size and reading the picture
   /// `image` names. `fallback` is the opaque clear used while it compiles
   /// or when it fails, and `backdrop` what shows where it is transparent.
   pub fn set(
      source: Option<&ShaderSource>,
      resolution: u8,
      image: Option<&str>,
      fallback: [f32; 4],
      backdrop: Backdrop,
   ) {
      let reread = REREAD.swap(false, Ordering::AcqRel) && image.is_some();
      let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
      BLUR.store(backdrop == Backdrop::Blur, Ordering::Release);
      if let Some(current) = shared.as_mut()
         && current.source.as_ref() == source
         && current.resolution == resolution
         && current.image.as_deref() == image
         && !reread
      {
         current.fallback = fallback;
         // Applied again, a drawing shader retries inputs that failed to
         // start, such as the audio hooks.
         if matches!(current.program, Program::Ready(_)) {
            listen(current.source.as_ref());
         }
         return;
      }
      let generation = shared.as_ref().map_or(1, |s| s.generation + 1);
      *shared = Some(Shared {
         generation,
         source: source.cloned(),
         resolution,
         image: image.map(str::to_owned),
         program: Program::Pending,
         fallback,
         started: Instant::now(),
      });
      READY.store(false, Ordering::Release);
      let active = source.is_some() && drawable();
      ACTIVE.store(active, Ordering::Release);
      // Until it compiles.
      listen(None);
      drop(shared);
      changed();
      if source.is_some() && UNDRAWABLE.get().is_some() {
         turn_off();
      }
      let Some(source) = source.filter(|_| active).cloned() else {
         return;
      };
      let image = image.map(str::to_owned);
      // naga recurses once for each declaration another one waits on, which a
      // 64 KB shader can chain thousands deep, and a stack overflow ends
      // Discord. Only the pages the thread touches are committed.
      let spawned = std::thread::Builder::new()
         .name("sunbird-theme-shader".to_owned())
         .stack_size(64 << 20)
         .spawn(move || build(generation, &source, resolution, image.as_deref()));
      if let Err(err) = spawned {
         log::warn!("theme shader: starting the compiler thread: {err}");
         publish(generation, Program::Failed);
      }
   }

   fn build(generation: u64, source: &ShaderSource, resolution: u8, image: Option<&str>) {
      let built = std::panic::catch_unwind(|| {
         let mut bytecode = shader::build(source, resolution)?;
         if shader::reads_image(source) {
            bytecode.image = Some(load_picture(image));
         }
         Ok::<_, String>(bytecode)
      });
      let program = match built {
         Ok(Ok(bytecode)) => Program::Ready(Arc::new(bytecode)),
         Ok(Err(err)) => {
            log::warn!("theme shader: {err}, drawing the plain background");
            Program::Failed
         },
         Err(_) => {
            log::warn!("theme shader: compiling panicked, drawing the plain background");
            Program::Failed
         },
      };
      store(generation, program, true);
   }

   /// The picture a shader reading `sunbird_image` gets: what the theme's
   /// `@image` names, or one black pixel when it names none or that can't be
   /// read.
   fn load_picture(image: Option<&str>) -> Picture {
      let Some(image) = image else {
         log::warn!("theme shader: the shader reads sunbird_image but the theme has no @image");
         return Picture::missing();
      };
      // Before the runtime starts, only the theme state knows the folder.
      let dir = crate::mana_theme::themes_dir().unwrap_or_else(crate::looks::themes_dir);
      match picture::load(image, &dir) {
         Ok(picture) => {
            log::info!(
               "theme shader: read a {}x{} picture",
               picture.width,
               picture.height
            );
            picture
         },
         Err(err) => {
            let named = if image.starts_with("data:") {
               "the data: URL"
            } else {
               image
            };
            log::warn!("theme shader: @image {named}: {err}, reading black instead");
            Picture::missing()
         },
      }
   }

   /// Hands `program` to the clear hook, unless a newer theme came since.
   fn publish(generation: u64, program: Program) {
      store(generation, program, false);
   }

   /// [`publish`], or with `compiled` only while that shader still waits for
   /// its compiler, so one stopped while it compiled stays stopped.
   fn store(generation: u64, program: Program, compiled: bool) {
      let ready = matches!(program, Program::Ready(_));
      let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
      let Some(current) = shared.as_mut().filter(|s| {
         s.generation == generation && (!compiled || matches!(s.program, Program::Pending))
      }) else {
         return;
      };
      current.program = program;
      current.started = Instant::now();
      READY.store(ready, Ordering::Release);
      listen(current.source.as_ref().filter(|_| ready));
      drop(shared);
      changed();
      crate::modal::force_redraw();
   }

   /// Lets the inputs `source` reads listen, or none for `None`, so nothing
   /// is parsed or measured for a shader that doesn't draw.
   fn listen(source: Option<&ShaderSource>) {
      events::listen(source.is_some());
      #[cfg(any(windows, target_os = "linux"))]
      crate::gpui_theme::audio::listen(source.is_some_and(shader::reads_audio));
   }

   /// Whether the shader of `generation` is still the one to show, for
   /// turning off only the theme it came from.
   pub fn shows(generation: u64) -> bool {
      SHARED
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .as_ref()
         .is_some_and(|current| current.generation == generation)
   }

   /// Makes the next [`set`] read the theme's picture again, for a reload
   /// asked for by hand after its file may have changed.
   pub fn reread_picture() {
      REREAD.store(true, Ordering::Release);
   }

   /// Drops the shader of `generation` after it failed to draw, leaving the
   /// opaque clear.
   pub fn fail(generation: u64, err: &str) {
      log::warn!("theme shader: {err}, drawing the plain background");
      publish(generation, Program::Failed);
   }

   /// What to draw this frame, or `None` when no theme has a shader.
   pub fn job() -> Option<Job> {
      let shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
      let job = shared
         .as_ref()
         .filter(|s| s.source.is_some())
         .map(|current| {
            Job {
               generation: current.generation,
               program:    current.program.clone(),
               fallback:   current.fallback,
               time:       current.started.elapsed().as_secs_f32(),
            }
         });
      drop(shared);
      job
   }

   /// Whether a theme's shader is to be drawn, for the render thread that
   /// draws it on its own.
   #[cfg(all(arm64_desktop, target_os = "macos"))]
   pub fn active() -> bool {
      ACTIVE.load(Ordering::Acquire)
   }

   /// Whether backgrounds can draw on this Discord. macOS draws them in a
   /// layer of its own, which needs nothing located.
   fn drawable() -> bool {
      #[cfg(any(windows, target_os = "linux"))]
      let found = frames::found();
      #[cfg(all(arm64_desktop, target_os = "macos"))]
      let found = true;
      found && UNDRAWABLE.get().is_none()
   }

   /// Tells what draws the background that the shader changed.
   fn changed() {
      #[cfg(any(windows, target_os = "linux"))]
      frames::changed();
      #[cfg(all(arm64_desktop, target_os = "macos"))]
      if ACTIVE.load(Ordering::Acquire) {
         crate::gpui_theme::metal::start();
      }
   }

   /// What draws the background inside GPUI's own frames on Windows and
   /// Linux: located in `prepare`, armed around each renderer draw, and
   /// given frames of its own through `Window::present`.
   #[cfg(any(windows, target_os = "linux"))]
   mod frames {
      use std::{
         cell::Cell,
         ffi::c_void,
         ptr::NonNull,
         sync::{
            Mutex,
            OnceLock,
            PoisonError,
            atomic::{
               AtomicBool,
               AtomicPtr,
               AtomicU8,
               Ordering,
            },
         },
         time::Duration,
      };
      #[cfg(windows)]
      use std::{
         sync::atomic::AtomicU64,
         time::Instant,
      };

      use phoenix_sigs::locate::mana_theme::ThemeBackground;

      use super::{
         ACTIVE,
         BLUR,
         READY,
         cannot_draw,
      };
      #[cfg(target_os = "linux")]
      use crate::gpui_theme::{
         blur,
         input,
         vulkan as gpu,
      };
      #[cfg(windows)]
      use crate::gpui_theme::{
         d3d11 as gpu,
         window,
      };
      use crate::os::{
         DesktopOs,
         Os,
      };

      /// What the renderer draw needs, located once in `prepare`.
      static FOUND: OnceLock<ThemeBackground> = OnceLock::new();
      static PUMPING: AtomicBool = AtomicBool::new(false);
      /// What Phoenix's damage switch held before a shader turned it off.
      static DAMAGE_BEFORE: Mutex<Option<u8>> = Mutex::new(None);
      /// The entry that runs `gpui::Window::present`, once hooked.
      static PRESENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

      /// How often the frame thread looks, about 60 times a second.
      const TICK: Duration = Duration::from_millis(16);
      /// How long GPUI's own frames may leave the background still before the
      /// frame thread asks for one, in milliseconds. GPUI presents at least 30
      /// times a second while `needs_present` is armed, even without focus.
      #[cfg(windows)]
      const STALLED_MS: u64 = 100;
      /// After this long without a drawn background, in milliseconds, Discord
      /// is minimized or hidden and draws nothing however often it's asked, so
      /// the frame thread only looks every [`IDLE_TICK`].
      #[cfg(windows)]
      const IDLE_MS: u64 = 2000;
      #[cfg(windows)]
      const IDLE_TICK: Duration = Duration::from_millis(250);
      /// When a present last drew the background, in milliseconds since
      /// `EPOCH`.
      #[cfg(windows)]
      static DRAWN_AT: AtomicU64 = AtomicU64::new(0);
      #[cfg(windows)]
      static EPOCH: OnceLock<Instant> = OnceLock::new();
      /// Where an `Rc`'s value starts, after its strong and weak counts.
      const RC_VALUE: usize = 2 * size_of::<usize>();

      type PresentFn = unsafe extern "C" fn(usize);

      /// Keeps what drawing a background takes on this build, or says why it
      /// can't be drawn.
      pub fn install(ix: &crate::located::LazyIndex<'_>) {
         match crate::located::THEME_BACKGROUND.get(ix) {
            Ok(found) => {
               let _ = FOUND.set(found);
               #[cfg(target_os = "linux")]
               gpu::enable();
            },
            Err(err) => {
               log::warn!("theme shader: backgrounds disabled: {err}");
               cannot_draw("Sunbird can't find how this Discord build draws its window.");
            },
         }
      }

      /// Whether what drawing a background takes was found.
      pub(super) fn found() -> bool {
         FOUND.get().is_some()
      }

      /// Puts the damage switch and the frame thread in step with the shader.
      pub(super) fn changed() {
         sync_damage_tracking();
         if READY.load(Ordering::Acquire) {
            start_pump();
         }
      }

      thread_local! {
         /// Renderer draws running on this thread, more than one when a draw
         /// renders part of its scene into a texture of its own.
         static DEPTH: Cell<usize> = const { Cell::new(0) };
      }

      /// Marks the renderer draw running on this thread for the clear hook.
      pub struct Frame {
         armed: bool,
      }

      impl Frame {
         /// Arms the clear hook for this draw of `renderer`, unless it runs
         /// inside another draw, into a texture the window draw then shows.
         ///
         /// # Safety
         ///
         /// `renderer` is GPUI's renderer about to draw on this thread.
         #[must_use]
         pub unsafe fn enter(renderer: usize) -> Self {
            // The one value that leaves, so its drop undoes this count once.
            let mut frame = Self { armed: false };
            let outer = DEPTH.replace(DEPTH.get() + 1) == 0;
            let Some(found) = FOUND.get().filter(|_| outer) else {
               return frame;
            };
            let active = ACTIVE.load(Ordering::Acquire);
            #[cfg(windows)]
            window::sync_blur(renderer, active && BLUR.load(Ordering::Acquire));
            #[cfg(target_os = "linux")]
            blur::sync(gpu::main_window(), active && BLUR.load(Ordering::Acquire));
            if !active {
               gpu::drop_pipeline();
               return frame;
            }
            // SAFETY: forwarded from the caller.
            frame.armed = unsafe { gpu::arm(renderer, found) };
            frame
         }
      }

      impl Drop for Frame {
         fn drop(&mut self) {
            DEPTH.set(DEPTH.get() - 1);
            if self.armed {
               gpu::disarm();
            }
         }
      }

      /// Discord's GPUI tracks damage: it redraws only what changed and skips
      /// the frames where nothing did, which would freeze an animated
      /// background between UI changes. While a shader draws, this sets
      /// Phoenix's `DISCORD_GPUI_DAMAGE` switch to `off`, as if Discord had
      /// started with it, and puts the old value back once none does.
      fn sync_damage_tracking() {
         /// The switch once `off` was read.
         const OFF: u8 = 1;
         /// The highest value it holds, for `verify`.
         const VERIFY: u8 = 3;
         static TOLD: AtomicBool = AtomicBool::new(false);
         let Some(found) = FOUND.get() else {
            return;
         };
         // SAFETY: `damage_switch` is the byte the locator found Phoenix's
         // switch in, which lives as long as Discord and is only ever accessed
         // atomically.
         let switch = unsafe {
            AtomicU8::from_ptr(std::ptr::with_exposed_provenance_mut(found.damage_switch))
         };
         let mut before = DAMAGE_BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
         if !READY.load(Ordering::Acquire) {
            if let Some(old) = before.take() {
               let _ = switch.compare_exchange(OFF, old, Ordering::Relaxed, Ordering::Relaxed);
            }
            return;
         }
         if before.is_some() {
            return;
         }
         let old = switch.load(Ordering::Relaxed);
         if old > VERIFY {
            if !TOLD.swap(true, Ordering::Relaxed) {
               log::warn!(
                  "theme shader: Phoenix's damage switch holds {old}, the background only moves \
                   when Discord redraws"
               );
            }
            return;
         }
         switch.store(OFF, Ordering::Relaxed);
         *before = Some(old);
      }

      /// Hooks GPUI's `Window::present`, which draws a window's last scene
      /// again without laying anything out, so that an animated background can
      /// move on its own without Discord rebuilding its whole UI every frame.
      /// Only done once a theme's shader draws.
      fn hook_present() -> bool {
         static HOOKED: OnceLock<bool> = OnceLock::new();
         *HOOKED.get_or_init(|| {
            let Some(found) = FOUND.get() else {
               return false;
            };
            let target = NonNull::new(std::ptr::with_exposed_provenance_mut::<c_void>(
               found.present,
            ));
            let detour = NonNull::new((present_detour as *const ()).cast_mut().cast());
            let (Some(target), Some(detour)) = (target, detour) else {
               return false;
            };
            // SAFETY: `found.present` is `Window::present(&self)`, whose
            // signature the detour has, and the detour reads the original from
            // the slot sunhook fills before the jump.
            match unsafe { phoenix_hook::Inline::attach_into(target, detour, &PRESENT) } {
               Ok(_) => {
                  log::info!(
                     "theme shader: hooked Window::present @ {:#x}",
                     found.present
                  );
                  true
               },
               Err(err) => {
                  log::warn!(
                     "theme shader: hooking Window::present: {err}, backgrounds only move when \
                      Discord redraws"
                  );
                  false
               },
            }
         })
      }

      /// Presents the window, then asks GPUI to present it again on its next
      /// frame request when the background was drawn under it.
      unsafe extern "C" fn present_detour(window: usize) {
         let entry = PRESENT.load(Ordering::Acquire);
         // SAFETY: sunhook stores the original's entry before the jump goes in.
         let orig = unsafe { std::mem::transmute::<*mut c_void, PresentFn>(entry) };
         let _ = gpu::take_drawn();
         // SAFETY: forwarding `&self`.
         unsafe { orig(window) };
         if !gpu::take_drawn() || !READY.load(Ordering::Acquire) {
            return;
         }
         let Some(found) = FOUND.get() else {
            return;
         };
         let Some(flag) = needs_present(window, found.needs_present) else {
            return;
         };
         // SAFETY: `flag` is the value of the window's `Rc<Cell<bool>>`, which
         // read as one, alive while it presents, and GPUI only reads or sets
         // it on this thread, the one presenting.
         unsafe { std::ptr::with_exposed_provenance_mut::<u8>(flag).write(1) };
         #[cfg(windows)]
         DRAWN_AT.store(now_ms(), Ordering::Relaxed);
         // A timer drifts against the display, which shows as a hitch every so
         // often in what follows the mouse, and caps fast displays at 60 Hz.
         // While Discord has focus, the next frame follows this one at the
         // display's pace; the pump only restarts that chain.
         #[cfg(target_os = "linux")]
         if gpu::main_window().is_none_or(|main| input::read(main).focused) {
            Os::frame_again();
         }
      }

      /// Where the `bool` of `window`'s `needs_present` sits, when the word at
      /// `offset` in it reads as an `Rc<Cell<bool>>`: an aligned pointer to
      /// counts that hold it and a value that is a `bool`.
      fn needs_present(window: usize, offset: usize) -> Option<usize> {
         let word = |bytes: &[u8]| Some(usize::from_ne_bytes(bytes.try_into().ok()?));
         let slot = window.checked_add(offset)?;
         let rc = word(&Os::read_memory(slot, size_of::<usize>())?)?;
         if rc == 0 || !rc.is_multiple_of(align_of::<usize>()) {
            return None;
         }
         let rc_box = Os::read_memory(rc, RC_VALUE + 1)?;
         let (counts, value) = rc_box.split_at_checked(RC_VALUE)?;
         let (strong, weak) = counts.split_at_checked(size_of::<usize>())?;
         // The window holds it, and every `Rc` keeps one weak count.
         let held = word(strong)? > 0 && word(weak)? > 0;
         (held && value.first().is_some_and(|&flag| flag <= 1)).then(|| rc + RC_VALUE)
      }

      #[cfg(windows)]
      fn now_ms() -> u64 {
         u64::try_from(EPOCH.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
      }

      /// An animated background needs frames of its own. Each one presents the
      /// last scene again through `needs_present`, which costs the draw alone,
      /// and GPUI's own frames carry them at the display's pace: on Windows it
      /// asks every window for a frame on each refresh, and on Wayland the
      /// frames chain on the compositor's callbacks while Discord has focus.
      /// This thread only starts them again when they stop. Asking on a timer
      /// on top of them drifts against the display: on Windows a quarter of
      /// the frames landed in a refresh that already had one and some refreshes
      /// got none, a hitch in anything that moves.
      fn start_pump() {
         // READY was set before: see the frame thread's fence.
         std::sync::atomic::fence(Ordering::SeqCst);
         if !hook_present() || PUMPING.swap(true, Ordering::AcqRel) {
            return;
         }
         let spawned = std::thread::Builder::new()
            .name("sunbird-theme-frames".to_owned())
            .spawn(|| {
               loop {
                  if !READY.load(Ordering::Acquire) {
                     PUMPING.store(false, Ordering::Release);
                     // With the one in `start_pump`: either this sees READY set
                     // again, or that sees PUMPING cleared and starts a thread.
                     std::sync::atomic::fence(Ordering::SeqCst);
                     if !READY.load(Ordering::Acquire) || PUMPING.swap(true, Ordering::AcqRel) {
                        return;
                     }
                  }
                  // Wayland requests while frames chain change nothing.
                  #[cfg(windows)]
                  let still = now_ms().saturating_sub(DRAWN_AT.load(Ordering::Relaxed));
                  #[cfg(windows)]
                  let (stalled, tick) = (
                     still >= STALLED_MS,
                     if still >= IDLE_MS { IDLE_TICK } else { TICK },
                  );
                  #[cfg(not(windows))]
                  let (stalled, tick) = (true, TICK);
                  if stalled {
                     Os::request_frames();
                  }
                  std::thread::sleep(tick);
               }
            });
         if let Err(err) = spawned {
            PUMPING.store(false, Ordering::Release);
            log::warn!("theme shader: starting the frame thread: {err}");
         }
      }
   }
}

#[cfg(not(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos"))))]
pub fn set(
   source: Option<&phoenix_themes::ShaderSource>,
   _resolution: u8,
   _image: Option<&str>,
   _fallback: [f32; 4],
   _backdrop: phoenix_themes::Backdrop,
) {
   use std::sync::atomic::{
      AtomicBool,
      Ordering,
   };
   static TOLD: AtomicBool = AtomicBool::new(false);
   if source.is_some() && !TOLD.swap(true, Ordering::Relaxed) {
      log::info!("theme shader: background shaders don't draw on this platform yet");
   }
}

#[cfg(not(any(windows, target_os = "linux", all(arm64_desktop, target_os = "macos"))))]
pub const fn reread_picture() {}

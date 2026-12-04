//! The pointer and keyboard focus over Discord's windows on Linux, for the
//! `sunbird` uniforms a background shader reads. Windows asks the OS where
//! the cursor is, but Wayland only tells the window under the pointer, so
//! this reads the events GPUI gets through the hooks `shortcuts::linux` puts
//! on libwayland-client and libxcb. The Vulkan layer says which window is
//! the main one.

use std::{
   ffi::{
      CStr,
      c_int,
      c_void,
   },
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

/// libwayland-client's `wl_dispatcher_func_t`, with `union wl_argument` read
/// as the 8-byte words it is.
pub type Dispatcher =
   unsafe extern "C" fn(*const c_void, *mut c_void, u32, *const c_void, *const u64) -> c_int;

/// A window GPUI draws into: a `wl_surface` proxy's address, or an `X11`
/// window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Window {
   Wayland(usize),
   X11(u32),
}

/// What a shader reads of the pointer and focus over one window.
pub struct Input {
   /// The pointer's last place over the window, in its pixels.
   pub mouse:   Option<[f32; 2]>,
   /// Whether the left button is held over it.
   pub down:    bool,
   pub focused: bool,
   /// Its pixels per logical pixel.
   pub scale:   f32,
}

impl Default for Input {
   /// What shaders read when the window is unknown: the pointer in the
   /// middle and the window focused.
   fn default() -> Self {
      Self {
         mouse:   None,
         down:    false,
         focused: true,
         scale:   1.0,
      }
   }
}

/// Windows remembered at once: the main one, and popups.
const REMEMBERED: usize = 8;

#[derive(Default)]
struct State {
   /// The window the pointer is over.
   over:          Option<Window>,
   /// Whether the left button is held, as the window under it saw.
   down:          bool,
   /// The pointer's last place over each window, in its coordinates:
   /// logical on Wayland, pixels on `X11`.
   places:        Vec<(Window, [f32; 2])>,
   /// Whether any focus event came, before which windows count as focused.
   focus_seen:    bool,
   /// The window with keyboard focus.
   focus:         Option<Window>,
   /// The last `wp_fractional_scale_v1` scale, in 120ths, 0 for none.
   fractional:    u32,
   /// `wl_surface.preferred_buffer_scale` by surface.
   buffer_scales: Vec<(usize, i32)>,
}

impl State {
   fn moved(&mut self, window: Window, at: [f32; 2]) {
      self.places.retain(|(known, _)| *known != window);
      if self.places.len() >= REMEMBERED {
         self.places.remove(0);
      }
      self.places.push((window, at));
   }

   const fn focused(&mut self, window: Option<Window>) {
      self.focus_seen = true;
      self.focus = window;
   }
}

static STATE: Mutex<State> = Mutex::new(State {
   over:          None,
   down:          false,
   places:        Vec::new(),
   focus_seen:    false,
   focus:         None,
   fractional:    0,
   buffer_scales: Vec::new(),
});
/// wayland-backend's dispatcher, which every proxy shares.
static DISPATCHER: OnceLock<Dispatcher> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pointer and focus as `window` last saw them.
pub fn read(window: Window) -> Input {
   static TOLD: AtomicBool = AtomicBool::new(false);
   let state = state();
   let scale = match window {
      Window::Wayland(_) if state.fractional > 0 => {
         u16::try_from(state.fractional).map_or(1.0, |scale| f32::from(scale) / 120.0)
      },
      Window::Wayland(surface) => {
         state
            .buffer_scales
            .iter()
            .find(|(known, _)| *known == surface)
            .and_then(|(_, factor)| i16::try_from(*factor).ok())
            .map_or(1.0, f32::from)
      },
      // `X11` events come in pixels already.
      Window::X11(_) => 1.0,
   };
   let mouse = state
      .places
      .iter()
      .find(|(known, _)| *known == window)
      .map(|(_, [x, y])| [x * scale, y * scale]);
   if mouse.is_some() && !TOLD.swap(true, Ordering::Relaxed) {
      log::info!("theme shader: the pointer reaches shaders over {window:?}, scale {scale}");
   }
   Input {
      mouse,
      down: state.down && state.over == Some(window),
      focused: !state.focus_seen || state.focus == Some(window),
      scale,
   }
}

/// Notes which surface has keyboard focus, from `wl_keyboard` events.
pub fn keyboard_focus(surface: Option<usize>) {
   state().focused(surface.filter(|surface| *surface != 0).map(Window::Wayland));
}

/// The dispatcher to give a new proxy of `class` in place of `dispatcher`,
/// for the classes this reads.
pub fn wayland_detour(class: &CStr, dispatcher: Dispatcher) -> Option<Dispatcher> {
   let detour: Dispatcher = match class.to_bytes() {
      b"wl_pointer" => pointer_detour,
      b"wl_surface" => surface_detour,
      b"wp_fractional_scale_v1" => fractional_detour,
      _ => return None,
   };
   std::ptr::fn_addr_eq(*DISPATCHER.get_or_init(|| dispatcher), dispatcher).then_some(detour)
}

/// A `wl_fixed_t`, 24.8 fixed point.
#[expect(
   clippy::cast_precision_loss,
   reason = "surface coordinates are far below 2^24"
)]
fn fixed(word: u64) -> f32 {
   word_i32(word) as f32 / 256.0
}

/// The `int32_t` or `uint32_t` in a `wl_argument`'s low half.
#[expect(
   clippy::cast_possible_truncation,
   reason = "a 32-bit argument fills the word's low half"
)]
const fn word_i32(word: u64) -> i32 {
   (word as u32).cast_signed()
}

/// Forwards an event to wayland-backend's dispatcher.
///
/// # Safety
///
/// The arguments are libwayland's, for a proxy given that dispatcher.
unsafe fn forward(
   implementation: *const c_void,
   proxy: *mut c_void,
   opcode: u32,
   message: *const c_void,
   args: *const u64,
) -> c_int {
   let Some(dispatcher) = DISPATCHER.get() else {
      return 0;
   };
   // SAFETY: forwarded from the caller.
   unsafe { dispatcher(implementation, proxy, opcode, message, args) }
}

/// Tracks `wl_pointer` `enter(serial, surface, x, y)`, `leave(serial,
/// surface)`, `motion(time, x, y)` and `button(serial, time, button,
/// state)`.
unsafe extern "C" fn pointer_detour(
   implementation: *const c_void,
   proxy: *mut c_void,
   opcode: u32,
   message: *const c_void,
   args: *const u64,
) -> c_int {
   const ENTER: u32 = 0;
   const LEAVE: u32 = 1;
   const MOTION: u32 = 2;
   const BUTTON: u32 = 3;
   const BTN_LEFT: i32 = 0x110;

   // SAFETY: libwayland passes as many words as the event has arguments,
   // and each arm reads only those.
   let word = |at: usize| unsafe { args.add(at).read() };
   {
      let mut state = state();
      match opcode {
         ENTER => {
            let surface = usize::try_from(word(1)).unwrap_or(0);
            state.over = (surface != 0).then_some(Window::Wayland(surface));
            state.down = false;
            if let Some(window) = state.over {
               state.moved(window, [fixed(word(2)), fixed(word(3))]);
            }
         },
         LEAVE => {
            state.over = None;
            state.down = false;
         },
         MOTION => {
            if let Some(window) = state.over {
               state.moved(window, [fixed(word(1)), fixed(word(2))]);
            }
         },
         BUTTON if word_i32(word(2)) == BTN_LEFT => state.down = word_i32(word(3)) == 1,
         _ => {},
      }
   }
   // SAFETY: forwarding the event to the dispatcher it was meant for.
   unsafe { forward(implementation, proxy, opcode, message, args) }
}

/// Tracks `wl_surface.preferred_buffer_scale(factor)`.
unsafe extern "C" fn surface_detour(
   implementation: *const c_void,
   proxy: *mut c_void,
   opcode: u32,
   message: *const c_void,
   args: *const u64,
) -> c_int {
   const PREFERRED_BUFFER_SCALE: u32 = 2;

   if opcode == PREFERRED_BUFFER_SCALE {
      // SAFETY: the event has one argument.
      let factor = word_i32(unsafe { args.read() });
      let mut state = state();
      let surface = proxy.addr();
      state.buffer_scales.retain(|(known, _)| *known != surface);
      if state.buffer_scales.len() >= REMEMBERED {
         state.buffer_scales.remove(0);
      }
      state.buffer_scales.push((surface, factor));
   }
   // SAFETY: forwarding the event to the dispatcher it was meant for.
   unsafe { forward(implementation, proxy, opcode, message, args) }
}

/// Tracks `wp_fractional_scale_v1.preferred_scale(scale)`. It doesn't say
/// which surface it is for, but every surface on one output gets the same.
unsafe extern "C" fn fractional_detour(
   implementation: *const c_void,
   proxy: *mut c_void,
   opcode: u32,
   message: *const c_void,
   args: *const u64,
) -> c_int {
   const PREFERRED_SCALE: u32 = 0;

   if opcode == PREFERRED_SCALE {
      // SAFETY: the event has one argument.
      let scale = word_i32(unsafe { args.read() });
      state().fractional = u32::try_from(scale).unwrap_or(0);
   }
   // SAFETY: forwarding the event to the dispatcher it was meant for.
   unsafe { forward(implementation, proxy, opcode, message, args) }
}

/// Tracks the pointer and focus events among xcb's, core or `XInput` 2,
/// which GPUI selects for its pointer.
///
/// # Safety
///
/// `event` is an event xcb returned: 32 bytes, and for a generic event 4
/// more for its full sequence and the 4-byte words its length counts.
pub unsafe fn x11_event(event: *const u8) {
   const BUTTON_PRESS: u8 = 4;
   const BUTTON_RELEASE: u8 = 5;
   const MOTION: u8 = 6;
   const ENTER: u8 = 7;
   const LEAVE: u8 = 8;
   const FOCUS_IN: u8 = 9;
   const FOCUS_OUT: u8 = 10;
   const GENERIC: u8 = 35;
   const LEFT: u32 = 1;
   /// The detail of focus events the pointer's window gets, not the focus.
   const NOTIFY_POINTER: u8 = 5;

   // SAFETY: forwarded from the caller; each kind below reads only within
   // its own size.
   let read_u8 = |at: usize| unsafe { *event.add(at) };
   // SAFETY: as above.
   let read_u16 = |at: usize| unsafe { event.add(at).cast::<u16>().read_unaligned() };
   // SAFETY: as above.
   let read_u32 = |at: usize| unsafe { event.add(at).cast::<u32>().read_unaligned() };
   let kind = read_u8(0) & 0x7F;
   // Core events: the event window at 12 and its coordinates as `i16`s at
   // 24 and 26, or the window at 4 for focus events. XInput 2 events have
   // the same numbers as a generic event's type, its window at 24 and
   // 16.16 fixed coordinates at 44 and 48, after the full sequence xcb puts
   // at 32. Its button is a `u32` at 16, and the focus detail is at 19.
   let (ty, window, at, detail) = match kind {
      BUTTON_PRESS..=LEAVE => {
         let x = f32::from(read_u16(24).cast_signed());
         let y = f32::from(read_u16(26).cast_signed());
         (kind, read_u32(12), [x, y], u32::from(read_u8(1)))
      },
      FOCUS_IN | FOCUS_OUT => (kind, read_u32(4), [0.0; 2], u32::from(read_u8(1))),
      // Its 16 bytes past 36 hold the coordinates.
      GENERIC if read_u32(4) >= 4 => {
         let ty = read_u16(8);
         let Ok(ty @ BUTTON_PRESS..=FOCUS_OUT) = u8::try_from(ty) else {
            return;
         };
         // Whole pixels: GPUI's window has no fractional ones on `X11`.
         let x = i16::try_from(read_u32(44).cast_signed() >> 16).map_or(0.0, f32::from);
         let y = i16::try_from(read_u32(48).cast_signed() >> 16).map_or(0.0, f32::from);
         let detail = if matches!(ty, FOCUS_IN | FOCUS_OUT) {
            u32::from(read_u8(19))
         } else {
            read_u32(16)
         };
         (ty, read_u32(24), [x, y], detail)
      },
      _ => return,
   };
   let window = Window::X11(window);
   let mut state = state();
   match ty {
      BUTTON_PRESS | BUTTON_RELEASE => {
         state.over = Some(window);
         state.moved(window, at);
         if detail == LEFT {
            state.down = ty == BUTTON_PRESS;
         }
      },
      MOTION | ENTER => {
         state.over = Some(window);
         state.moved(window, at);
      },
      LEAVE if state.over == Some(window) => {
         state.over = None;
         state.down = false;
      },
      FOCUS_IN if detail != u32::from(NOTIFY_POINTER) => state.focused(Some(window)),
      FOCUS_OUT if detail != u32::from(NOTIFY_POINTER) && state.focus == Some(window) => {
         state.focused(None);
      },
      _ => {},
   }
}

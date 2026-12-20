//! Each frame Phoenix's gateway sends, through `phoenix.gateway.onSend` and
//! the wasm `gateway-send` hooks. As on Desktop (`runtime-desktop`'s
//! `gateway_send.rs`), `libdiscord_gateway`'s `SocketSink::start_send` vtable
//! slot is swapped: the guest hands the frames to Java through a host call no
//! sink sees, so the bridge never does. Android arm64 only.
//!
//! A frame's text is rewritten with libc's allocator, which the hook first
//! checks `start_send` frees it with. The trampolines are static code, since an
//! app may not map memory that is both writable and executable.

use phoenix_hook::image::Image;

/// Locates the sink off the thread that waits on startup, then hooks it.
pub fn start(image: &'static Image<'static>) {
   #[cfg(target_arch = "aarch64")]
   std::thread::spawn(move || imp::install(image));
   #[cfg(not(target_arch = "aarch64"))]
   let _ = image;
}

#[cfg(target_arch = "aarch64")]
mod imp {
   use std::{
      ffi::c_void,
      panic::{
         self,
         AssertUnwindSafe,
      },
      ptr,
      slice,
      sync::OnceLock,
   };

   use phoenix_hook::image::Image;
   use phoenix_runtime::gateway::{
      SendAction,
      observe_frame,
   };
   use phoenix_sigs::locate::gateway::{
      self,
      WS_MESSAGE_TEXT_TAG,
   };

   /// `WsMessage::Text(String)`, the string as `{cap, ptr, len}`.
   #[repr(C)]
   struct WsMessage {
      tag: u64,
      cap: usize,
      ptr: *mut u8,
      len: usize,
   }

   struct Installed {
      start_send: usize,
      ok_tag:     u64,
   }

   static INSTALLED: OnceLock<Installed> = OnceLock::new();

   pub fn install(image: &'static Image<'static>) {
      let found = match crate::located::get("gateway_send", image, false, gateway::send) {
         Ok(found) => found,
         Err(err) => {
            log::warn!("gateway send: {err}, phoenix.gateway.onSend inactive");
            return;
         },
      };
      let free = libc::free as *const () as usize;
      // SAFETY: each import slot is in the library's relocated, read-only
      // GOT, mapped for as long as the library is.
      let frees_with_libc =
         found.imports.iter().any(|&slot| unsafe { (slot as *const usize).read() } == free);
      if !frees_with_libc {
         log::warn!("gateway send: start_send frees with no libc free, left unhooked");
         return;
      }
      let _ = INSTALLED.set(Installed {
         start_send: found.start_send_fn,
         ok_tag:     found.ok_tag,
      });
      let writes = found
         .start_send_slots
         .iter()
         .map(|&slot| (slot, entry as *const () as usize))
         .collect::<Vec<_>>();
      // SAFETY: each slot is a vtable slot holding `start_send`, which `entry`
      // takes the place of with the same arguments.
      match unsafe { image.swap_words(&writes) } {
         Ok(_) => log::info!("gateway send: hooked {} SocketSink::start_send slots", writes.len()),
         Err(err) => log::error!("gateway send: failed to swap vtable slots: {err}"),
      }
   }

   /// `start_send(self, item)` returns its `Result` through `x8`, which Rust
   /// code may clobber, so it moves to the third argument first.
   #[unsafe(naked)]
   unsafe extern "C" fn entry() {
      core::arch::naked_asm!("mov x2, x8", "b {detour}", detour = sym detour);
   }

   /// Calls `start_send` with its return slot back in `x8`.
   #[unsafe(naked)]
   unsafe extern "C" fn call_start_send(
      start_send: usize,
      this: *mut c_void,
      item: *mut WsMessage,
      ret: *mut u64,
   ) {
      // `br x16` lands on a `bti c` the target may open with.
      core::arch::naked_asm!("mov x8, x3", "mov x16, x0", "mov x0, x1", "mov x1, x2", "br x16");
   }

   unsafe extern "C" fn detour(this: *mut c_void, item: *mut WsMessage, ret: *mut u64) {
      let installed = INSTALLED.get().expect("set before the slots are swapped");
      // SAFETY: `item` is the owned `WsMessage` Discord passes `start_send`.
      let dropped = !item.is_null()
         && panic::catch_unwind(AssertUnwindSafe(|| unsafe { rewrite(&mut *item) }))
            .unwrap_or_else(|_| {
               log::error!("gateway send: a hook panicked, the frame went out as it was");
               false
            });
      if dropped {
         // SAFETY: `ret` is the caller's `Result<(), _>`, whose `Ok(())` is
         // this tag.
         unsafe { ret.write(installed.ok_tag) };
         return;
      }
      // SAFETY: Discord's own arguments, the frame at most rewritten.
      unsafe { call_start_send(installed.start_send, this, item, ret) };
   }

   /// Runs a text frame through the send hooks: whether to drop it.
   ///
   /// # Safety
   /// `msg` is a `WsMessage` whose text libc's allocator holds, which
   /// `install` checked `start_send` frees it with.
   unsafe fn rewrite(msg: &mut WsMessage) -> bool {
      if msg.tag != WS_MESSAGE_TEXT_TAG || msg.ptr.is_null() || msg.len == 0 || msg.len > msg.cap {
         return false;
      }
      // SAFETY: the string's first `len` bytes are initialized.
      let bytes = unsafe { slice::from_raw_parts(msg.ptr, msg.len) };
      match observe_frame(bytes) {
         None | Some(SendAction::Pass) => false,
         Some(SendAction::Drop) => {
            // SAFETY: `start_send` would have freed it, and is not called.
            unsafe { libc::free(msg.ptr.cast()) };
            true
         },
         Some(SendAction::Replace(frame)) => {
            // SAFETY: a fresh block of the frame's length, which `start_send`
            // frees as it frees Discord's own.
            let new = unsafe { libc::malloc(frame.len()) }.cast::<u8>();
            if new.is_null() {
               return false;
            }
            // SAFETY: `new` holds `frame.len()` bytes, and the old string is
            // Discord's, from libc's allocator.
            unsafe {
               ptr::copy_nonoverlapping(frame.as_ptr(), new, frame.len());
               libc::free(msg.ptr.cast());
            }
            msg.ptr = new;
            msg.cap = frame.len();
            msg.len = frame.len();
            false
         },
      }
   }
}

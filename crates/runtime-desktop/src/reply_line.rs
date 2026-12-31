//! `message-reply` decorations, at the end of the line above a reply that
//! shows the message it answers.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_runtime::Decoration;

/// [`phoenix_sigs::locate::reply_line::reply_line`].
type ReplyLineFn = unsafe extern "C" fn(
   *mut c_void,
   *const c_void,
   u64,
   *const c_void,
   usize,
   usize,
   usize,
   usize,
   usize,
) -> *mut c_void;

static ORIG: OnceLock<ReplyLineFn> = OnceLock::new();

/// Whether decorations can be drawn there on this build.
pub fn installed() -> bool {
   ORIG.get().is_some() && crate::headers::draws_text()
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let build = match crate::located::REPLY_LINE.get(ix) {
      Ok(Some(build)) => build,
      Ok(None) => return,
      Err(err) => {
         log::warn!("reply line: {err}");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads; the locator checked
   // that the builder takes no more than the nine arguments the detour passes
   // on. One taking seven leaves the last two alone, in its caller's frame.
   if let Some(orig) = unsafe {
      crate::hook::<ReplyLineFn>(
         image,
         build,
         reply_line_detour as *const () as usize,
         "reply line: hook failed",
      )
   } {
      let _ = ORIG.set(orig);
      log::info!("reply line: hooked @ {build:#x}");
   }
}

unsafe extern "C" fn reply_line_detour(
   node: *mut c_void,
   reply: *const c_void,
   message: u64,
   colors: *const c_void,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
   a8: usize,
) -> *mut c_void {
   // SAFETY: forwards the builder's own arguments.
   let line = unsafe { (ORIG.wait())(node, reply, message, colors, a4, a5, a6, a7, a8) };
   if line.is_null() || !phoenix_runtime::wasm_decorates(Decoration::MessageReply) {
      return line;
   }
   std::panic::catch_unwind(|| crate::accessories::cached_reply(message))
      .unwrap_or_default()
      .iter()
      // SAFETY: on the render thread inside the builder, whose node is live.
      .fold(line, |line, (text, color)| unsafe {
         crate::headers::append_note(line, text, *color)
      })
}

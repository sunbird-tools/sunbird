//! The reply a message box holds, asked of the client whose box it is. The
//! draft store on disk hears of a change two seconds later.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_runtime::{
   DraftReply,
   PendingReply,
};

/// `Option<PendingReply>` as the client returns it, `None` with a tag of all
/// ones.
#[repr(C)]
#[derive(Default)]
struct Returned {
   tag:     u64,
   /// The media the reply is about, when it is about one.
   media:   [u64; 3],
   message: u64,
   author:  u64,
   pings:   u8,
   rest:    [u8; 7],
}

type ReadFn =
   unsafe extern "C" fn(out: *mut Returned, client: *const c_void, channel: u64) -> *mut Returned;

/// The located reader, callable x86-style through an arm64 `sret` thunk.
static READ: OnceLock<usize> = OnceLock::new();

pub(super) fn install(ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::get("chat::pending_reply", || {
      phoenix_sigs::locate::chat::pending_reply(ix)
   });
   match found.and_then(|read| crate::sret_wrap(read).map_err(str::to_owned)) {
      Ok(read) => {
         let _ = READ.set(read);
      },
      Err(err) => log::warn!("composer reply: {err}, the draft store tells it later"),
   }
}

/// The reply in `channel`'s message box, which the pane at `pane` draws. Run on
/// GPUI's thread, where Discord asks for it too.
pub(super) fn waiting(pane: usize, channel: u64) -> DraftReply {
   let Some((&read, client)) = READ.get().zip(crate::clients::pane_client(pane)) else {
      return DraftReply::Stored;
   };
   let mut out = Returned::default();
   // SAFETY: `read` is the located `Client::pending_reply`, wrapped as
   // x86-style sret on arm64, which writes the 56 bytes of `out`. `client` is
   // one of the `Arc`s `clients` keeps alive, passed as the one-word `&Client`
   // Discord's own callers use.
   unsafe {
      std::mem::transmute::<usize, ReadFn>(read)(&raw mut out, (&raw const client).cast(), channel);
   }
   if out.tag == u64::MAX {
      return DraftReply::None;
   }
   DraftReply::To(PendingReply {
      message_id:     out.message.to_string(),
      author_id:      out.author.to_string(),
      should_mention: out.pings != 0,
   })
}

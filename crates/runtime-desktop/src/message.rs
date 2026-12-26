//! A message's JSON from Discord's own memory, written by the
//! `<Message as Serialize>` Phoenix stores it with, so a plugin sees the
//! message it clicked even when Phoenix has not cached it yet.

use std::{
   ffi::c_void,
   hash::{
      DefaultHasher,
      Hasher,
   },
   ptr,
   slice,
   sync::OnceLock,
};

use phoenix_hook::x86;

#[repr(C)]
struct RawVec {
   cap: usize,
   ptr: *mut u8,
   len: usize,
}

type SerializeFn = unsafe extern "C" fn(*const u8, *mut *mut RawVec) -> *mut c_void;

struct Writer {
   serialize: SerializeFn,
   id:        usize,
   fields:    Option<usize>,
}

static WRITER: OnceLock<Writer> = OnceLock::new();

/// Locates the serializer from `prepare`.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("message::message_writer", || {
      phoenix_sigs::locate::message::message_writer(ix)
   }) {
      Ok(found) => {
         let _ = WRITER.set(Writer {
            // SAFETY: shape-checked by `sigs`, with these Rust-ABI
            // signatures, which take their pointers in the C ABI's registers.
            serialize: unsafe { std::mem::transmute::<usize, SerializeFn>(found.serialize) },
            id:        found.message_id,
            fields:    found.fields,
         });
         log::info!("message json: {found:x?}");
      },
      Err(err) => log::warn!("message json: {err}, message actions read the cache"),
   }
}

/// Whether the serializer was found, so [`json`] can write a message.
#[cfg(x86_desktop)]
pub fn ready() -> bool {
   WRITER.get().is_some()
}

/// A hash of what the `Message` at `message` holds of its texts, lists and edit
/// time, which tells it from what it was before Phoenix changed it in place.
/// Zero for each where this build doesn't tell how far they reach.
///
/// # Safety
///
/// `message` points to a live `Message` for the whole call.
pub unsafe fn held(message: *const u8) -> u64 {
   let fields = WRITER.get().and_then(|writer| writer.fields).unwrap_or(0);
   let mut hasher = DefaultHasher::new();
   for at in (0..fields).step_by(size_of::<u64>()) {
      let word = ptr::with_exposed_provenance::<u64>(message.expose_provenance() + at);
      // SAFETY: a `Message` is aligned for its ids, and the field at the end
      // of these words is in it. Volatile, since padding lies between fields.
      hasher.write_u64(unsafe { word.read_volatile() });
   }
   hasher.finish()
}

/// The JSON of the `Message` at `message`, whose id is `id`.
///
/// # Safety
///
/// `message` points to a live `Message` for the whole call.
pub unsafe fn json(message: *const u8, id: u64) -> Option<String> {
   let &Writer {
      serialize,
      id: id_at,
      ..
   } = WRITER.get()?;
   let (_, Some(dealloc)) = crate::discord::host_allocator() else {
      return None;
   };
   let held = x86::read_memory(message.addr() + id_at, 8)?;
   if held.as_slice() != id.to_le_bytes() {
      return None;
   }
   let mut out = RawVec {
      cap: 0,
      ptr: ptr::dangling_mut(),
      len: 0,
   };
   let mut serializer = &raw mut out;
   // SAFETY: `message` is live, and the serializer is a `&mut Vec<u8>`
   // that Discord's allocator grows.
   let error = unsafe { serialize(message, &raw mut serializer) };
   let json = (error.is_null() && out.len <= out.cap)
      // SAFETY: `out` holds `len` bytes the serializer wrote.
      .then(|| unsafe { slice::from_raw_parts(out.ptr, out.len) })
      .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok());
   if out.cap > 0 {
      // SAFETY: frees the buffer with the allocator that grew it.
      unsafe { dealloc(out.ptr, out.cap, 1) };
   }
   // ponytail: a boxed error leaks, a message that fails to serialize is
   // rare.
   json.filter(|json| json.starts_with(&format!("{{\"id\":\"{id}\"")))
}

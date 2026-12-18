//! Workaround for AMD/AMF DX11 Go Live corruption (`AMF: submit failed with
//! picture transfer on from Init`) by refusing `amfrt64.dll` in
//! `discord_media_core.dll` so Discord falls back to `wmf-dx11`.

use std::{
   ffi::{
      CStr,
      c_char,
      c_void,
   },
   ptr,
   slice,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::swap_words;

use crate::health::{
   self,
   Kind,
};

const ERROR_MOD_NOT_FOUND: u32 = 126;
const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;
const LDR_DLL_NOTIFICATION_REASON_LOADED: u32 = 1;
const PE_DOS_MAGIC: u16 = 0x5A4D;
const PE_NT_MAGIC: u32 = 0x0000_4550;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const SIZE_OF_IMAGE_OFFSET: usize = 24 + 56;
const IMPORT_DIR_OFFSET: usize = 24 + 120;
const IMPORT_DESCRIPTOR_SIZE: usize = 20;
const ORDINAL_FLAG_64: u64 = 1 << 63;

static BLOCKED: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
static NOTIFY_REGISTERED: AtomicBool = AtomicBool::new(false);
static LOGGED_BLOCK: AtomicBool = AtomicBool::new(false);
static PATCH_LOCK: Mutex<()> = Mutex::new(());
static NOTIFY_LOCK: Mutex<()> = Mutex::new(());

#[repr(C)]
struct UnicodeString {
   length:         u16,
   maximum_length: u16,
   buffer:         *const u16,
}

#[repr(C)]
struct LdrDllLoadedNotificationData {
   flags:         u32,
   full_dll_name: *const UnicodeString,
   base_dll_name: *const UnicodeString,
   dll_base:      *mut c_void,
   size_of_image: u32,
}

type LdrDllNotification =
   unsafe extern "system" fn(u32, *const LdrDllLoadedNotificationData, *mut c_void);

type LdrRegisterDllNotificationFn =
   unsafe extern "system" fn(u32, LdrDllNotification, *mut c_void, *mut *mut c_void) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   fn LoadLibraryA(name: *const c_char) -> *mut c_void;
   fn LoadLibraryW(name: *const u16) -> *mut c_void;
   fn LoadLibraryExA(name: *const c_char, file: *mut c_void, flags: u32) -> *mut c_void;
   fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
   fn SetLastError(code: u32);
}

/// Enables the AMD AMF bypass at startup when configured on.
pub fn install() {
   set_blocked(true);
}

/// Updates whether `amfrt64.dll` loads are blocked, lazily hooking on first enable.
pub fn set_blocked(blocked: bool) {
   BLOCKED.store(blocked, Ordering::Release);
   if blocked {
      ensure_hooked();
   }
}

fn pinned_media_core() -> Option<usize> {
   let media_core = "discord_media_core.dll\0".encode_utf16().collect::<Vec<u16>>();
   let mut handle: *mut c_void = ptr::null_mut();
   // SAFETY: `media_core` is NUL-terminated UTF-16 and `handle` is a valid out-pointer.
   let ok = unsafe {
      GetModuleHandleExW(
         GET_MODULE_HANDLE_EX_FLAG_PIN,
         media_core.as_ptr(),
         &raw mut handle,
      )
   };
   (ok != 0 && !handle.is_null()).then(|| handle.addr())
}

fn ensure_hooked() {
   if HOOKED.load(Ordering::Acquire) {
      return;
   }
   if let Some(base) = pinned_media_core() {
      hook_media_core(base, None);
      return;
   }
   if register_dll_notification()
      && BLOCKED.load(Ordering::Acquire)
      && let Some(base) = pinned_media_core()
   {
      hook_media_core(base, None);
   }
}

fn register_dll_notification() -> bool {
   let _guard = NOTIFY_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
   if NOTIFY_REGISTERED.load(Ordering::Acquire) {
      return true;
   }
   let ntdll_name = "ntdll.dll\0".encode_utf16().collect::<Vec<u16>>();
   // SAFETY: NUL-terminated UTF-16 module name.
   let ntdll = unsafe { GetModuleHandleW(ntdll_name.as_ptr()) };
   if ntdll.is_null() {
      health::record("amd_amf", Kind::Feature, Err("ntdll.dll handle unavailable".to_owned()));
      return false;
   }
   // SAFETY: `ntdll` is a valid module handle and the proc name is NUL-terminated.
   let proc = unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) };
   if proc.is_null() {
      health::record(
         "amd_amf",
         Kind::Feature,
         Err("LdrRegisterDllNotification unavailable".to_owned()),
      );
      return false;
   }
   // SAFETY: `LdrRegisterDllNotification` has the documented ntdll signature.
   let register: LdrRegisterDllNotificationFn = unsafe { std::mem::transmute(proc) };
   let mut cookie: *mut c_void = ptr::null_mut();
   // SAFETY: `dll_notification` is a static callback valid for the process lifetime.
   let status = unsafe { register(0, dll_notification, ptr::null_mut(), &raw mut cookie) };
   if status == 0 {
      NOTIFY_REGISTERED.store(true, Ordering::Release);
      true
   } else {
      health::record(
         "amd_amf",
         Kind::Feature,
         Err(format!("LdrRegisterDllNotification failed with NTSTATUS {status:#x}")),
      );
      false
   }
}

unsafe extern "system" fn dll_notification(
   reason: u32,
   data: *const LdrDllLoadedNotificationData,
   _context: *mut c_void,
) {
   if reason != LDR_DLL_NOTIFICATION_REASON_LOADED
      || data.is_null()
      || !BLOCKED.load(Ordering::Acquire)
   {
      return;
   }
   // SAFETY: `data` is provided by ntdll for a DLL load event.
   let loaded = unsafe { &*data };
   if loaded.base_dll_name.is_null() || loaded.dll_base.is_null() {
      return;
   }
   // SAFETY: `base_dll_name` points to a valid `UNICODE_STRING` from ntdll.
   let name = unsafe { &*loaded.base_dll_name };
   if name.buffer.is_null() || name.length == 0 {
      return;
   }
   let units = usize::from(name.length) / 2;
   // SAFETY: `name.buffer` holds `units` UTF-16 code units.
   let slice = unsafe { slice::from_raw_parts(name.buffer, units) };
   if eq_ascii_wide(slice, b"discord_media_core.dll") {
      hook_media_core(loaded.dll_base.addr(), Some(loaded.size_of_image as usize));
   }
}

fn hook_media_core(base: usize, known_size: Option<usize>) {
   let _guard = PATCH_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
   if HOOKED.load(Ordering::Acquire) || !BLOCKED.load(Ordering::Acquire) {
      return;
   }
   // SAFETY: `base` is the mapped PE32+ image base of `discord_media_core.dll`.
   let slots = match unsafe { find_load_library_iat_slots(base, known_size) } {
      Ok(slots) => slots,
      Err(err) => {
         health::record("amd_amf", Kind::Feature, Err(err));
         return;
      },
   };
   // SAFETY: each slot is an aligned IAT entry in `discord_media_core.dll` replaced
   // with a detour of matching `extern "system"` ABI.
   match unsafe { swap_words(&slots) } {
      Ok(_) => {
         HOOKED.store(true, Ordering::Release);
         health::record("amd_amf", Kind::Feature, Ok(()));
         log::info!(
            "amd-amf: hooked {} LoadLibrary IAT slot(s) in discord_media_core.dll",
            slots.len()
         );
      },
      Err(err) => health::record("amd_amf", Kind::Feature, Err(format!("failed to patch IAT: {err}"))),
   }
}

const fn in_bounds(rva: usize, len: usize, image_size: usize) -> bool {
   matches!(rva.checked_add(len), Some(end) if end <= image_size)
}

/// Walks the PE32+ import directory of a mapped module at `base` and returns
/// aligned `(slot_addr, detour_addr)` pairs for `LoadLibrary{A,W,ExA,ExW}`.
///
/// # Safety
///
/// `base` must point to a valid, mapped 64-bit PE image.
unsafe fn find_load_library_iat_slots(
   base: usize,
   known_size: Option<usize>,
) -> Result<Vec<(usize, usize)>, String> {
   let mut slots = Vec::new();
   // SAFETY: `base` is the mapped DOS header.
   let dos_magic = unsafe { (base as *const u16).read_unaligned() };
   if dos_magic != PE_DOS_MAGIC {
      return Err("invalid DOS magic".to_owned());
   }
   // SAFETY: `e_lfanew` sits at offset 0x3C in the DOS header.
   let e_lfanew = unsafe { ((base + 0x3C) as *const u32).read_unaligned() } as usize;
   if !(0x40..=0x10_000).contains(&e_lfanew) {
      return Err(format!("implausible e_lfanew {e_lfanew:#x}"));
   }
   let nt = base
      .checked_add(e_lfanew)
      .ok_or_else(|| "NT header address overflow".to_owned())?;
   // SAFETY: NT header signature and PE32+ optional header magic.
   if unsafe { (nt as *const u32).read_unaligned() } != PE_NT_MAGIC
      || unsafe { ((nt + 24) as *const u16).read_unaligned() } != PE32_PLUS_MAGIC
   {
      return Err("not a PE32+ image".to_owned());
   }
   // SAFETY: `SizeOfImage` sits in the PE32+ optional header.
   let header_size = unsafe { ((nt + SIZE_OF_IMAGE_OFFSET) as *const u32).read_unaligned() } as usize;
   let image_size = known_size.map_or(header_size, |known| known.min(header_size));
   if !in_bounds(e_lfanew, IMPORT_DIR_OFFSET + 8, image_size) {
      return Err("import directory header out of image bounds".to_owned());
   }
   // SAFETY: Import table RVA sits in DataDirectory[1].
   let imp_rva = unsafe { ((nt + IMPORT_DIR_OFFSET) as *const u32).read_unaligned() } as usize;
   if imp_rva == 0 {
      return Err("missing import directory".to_owned());
   }

   let mut desc_rva = imp_rva;
   while in_bounds(desc_rva, IMPORT_DESCRIPTOR_SIZE, image_size) {
      let Some(desc) = base.checked_add(desc_rva) else {
         break;
      };
      // SAFETY: `IMAGE_IMPORT_DESCRIPTOR` is bounds-checked within `image_size`.
      let orig_first = unsafe { (desc as *const u32).read_unaligned() } as usize;
      let name_rva = unsafe { ((desc + 12) as *const u32).read_unaligned() } as usize;
      let first_thunk = unsafe { ((desc + 16) as *const u32).read_unaligned() } as usize;
      if name_rva == 0 && first_thunk == 0 {
         break;
      }
      if orig_first != 0 && first_thunk != 0 {
         let mut lookup_rva = orig_first;
         let mut thunk_rva = first_thunk;
         while in_bounds(lookup_rva, size_of::<u64>(), image_size)
            && in_bounds(thunk_rva, size_of::<u64>(), image_size)
         {
            let (Some(lookup_addr), Some(slot_addr)) =
               (base.checked_add(lookup_rva), base.checked_add(thunk_rva))
            else {
               break;
            };
            // SAFETY: 64-bit thunk entries are bounds-checked within `image_size`.
            let entry = unsafe { (lookup_addr as *const u64).read_unaligned() };
            if entry == 0 {
               break;
            }
            if entry & ORDINAL_FLAG_64 == 0
               && slot_addr.is_multiple_of(size_of::<usize>())
               && let Ok(entry_rva) = usize::try_from(entry)
               && let Some(sym_rva) = entry_rva.checked_add(2)
               && sym_rva < image_size
               && let Some(sym_addr) = base.checked_add(sym_rva)
            {
               let max_len = (image_size - sym_rva).min(64);
               // SAFETY: `[sym_addr, sym_addr + max_len)` lies within `image_size`.
               let raw = unsafe { slice::from_raw_parts(sym_addr as *const u8, max_len) };
               if let Some(nul) = raw.iter().position(|&b| b == 0) {
                  let detour = match &raw[..nul] {
                     b"LoadLibraryExW" => Some(detour_load_library_ex_w as *const () as usize),
                     b"LoadLibraryW" => Some(detour_load_library_w as *const () as usize),
                     b"LoadLibraryExA" => Some(detour_load_library_ex_a as *const () as usize),
                     b"LoadLibraryA" => Some(detour_load_library_a as *const () as usize),
                     _ => None,
                  };
                  if let Some(detour) = detour {
                     slots.push((slot_addr, detour));
                  }
               }
            }
            lookup_rva += size_of::<u64>();
            thunk_rva += size_of::<u64>();
         }
      }
      desc_rva += IMPORT_DESCRIPTOR_SIZE;
   }
   if slots.is_empty() {
      return Err("discord_media_core.dll has no aligned LoadLibrary IAT slots".to_owned());
   }
   Ok(slots)
}

fn note_blocked() {
   if !LOGGED_BLOCK.swap(true, Ordering::AcqRel) {
      log::info!("amd-amf: blocked amfrt64.dll load so Discord falls back to wmf-dx11");
   }
   // SAFETY: Win32 thread-local error code setter.
   unsafe { SetLastError(ERROR_MOD_NOT_FOUND) };
}

unsafe extern "system" fn detour_load_library_ex_w(
   name: *const u16,
   file: *mut c_void,
   flags: u32,
) -> *mut c_void {
   if BLOCKED.load(Ordering::Acquire) && !name.is_null() {
      // SAFETY: caller passed a NUL-terminated UTF-16 string.
      let slice = unsafe { wide_slice(name) };
      if is_amf_runtime_w(slice) {
         note_blocked();
         return ptr::null_mut();
      }
   }
   // SAFETY: forwarding caller arguments to kernel32.
   unsafe { LoadLibraryExW(name, file, flags) }
}

unsafe extern "system" fn detour_load_library_w(name: *const u16) -> *mut c_void {
   if BLOCKED.load(Ordering::Acquire) && !name.is_null() {
      // SAFETY: caller passed a NUL-terminated UTF-16 string.
      let slice = unsafe { wide_slice(name) };
      if is_amf_runtime_w(slice) {
         note_blocked();
         return ptr::null_mut();
      }
   }
   // SAFETY: forwarding caller arguments to kernel32.
   unsafe { LoadLibraryW(name) }
}

unsafe extern "system" fn detour_load_library_ex_a(
   name: *const c_char,
   file: *mut c_void,
   flags: u32,
) -> *mut c_void {
   if BLOCKED.load(Ordering::Acquire) && !name.is_null() {
      // SAFETY: caller passed a NUL-terminated ANSI string.
      let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
      if is_amf_runtime_a(bytes) {
         note_blocked();
         return ptr::null_mut();
      }
   }
   // SAFETY: forwarding caller arguments to kernel32.
   unsafe { LoadLibraryExA(name, file, flags) }
}

unsafe extern "system" fn detour_load_library_a(name: *const c_char) -> *mut c_void {
   if BLOCKED.load(Ordering::Acquire) && !name.is_null() {
      // SAFETY: caller passed a NUL-terminated ANSI string.
      let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
      if is_amf_runtime_a(bytes) {
         note_blocked();
         return ptr::null_mut();
      }
   }
   // SAFETY: forwarding caller arguments to kernel32.
   unsafe { LoadLibraryA(name) }
}

/// # Safety
///
/// `ptr` must point to a NUL-terminated UTF-16 string.
const unsafe fn wide_slice<'a>(ptr: *const u16) -> &'a [u16] {
   let mut len = 0;
   // SAFETY: advancing until the terminating NUL unit.
   while unsafe { *ptr.add(len) } != 0 {
      len += 1;
   }
   // SAFETY: `len` units precede the NUL terminator.
   unsafe { slice::from_raw_parts(ptr, len) }
}

fn eq_ascii_wide(slice: &[u16], ascii: &[u8]) -> bool {
   slice.len() == ascii.len()
      && slice
         .iter()
         .zip(ascii.iter())
         .all(|(&unit, &byte)| u8::try_from(unit).is_ok_and(|c| c.eq_ignore_ascii_case(&byte)))
}

fn is_amf_runtime_w(path: &[u16]) -> bool {
   let base = path
      .iter()
      .rposition(|&c| c == u16::from(b'\\') || c == u16::from(b'/'))
      .map_or(path, |sep| &path[sep + 1..]);
   eq_ascii_wide(base, b"amfrt64.dll") || eq_ascii_wide(base, b"amfrt64")
}

fn is_amf_runtime_a(path: &[u8]) -> bool {
   let base = path
      .iter()
      .rposition(|&c| c == b'\\' || c == b'/')
      .map_or(path, |sep| &path[sep + 1..]);
   base.eq_ignore_ascii_case(b"amfrt64.dll") || base.eq_ignore_ascii_case(b"amfrt64")
}

#[cfg(test)]
mod tests {
   use super::{
      eq_ascii_wide,
      is_amf_runtime_a,
      is_amf_runtime_w,
   };

   fn w(s: &str) -> Vec<u16> {
      s.encode_utf16().collect()
   }

   #[test]
   fn matches_amf_runtime_names_and_paths() {
      assert!(is_amf_runtime_w(&w("amfrt64.dll")));
      assert!(is_amf_runtime_w(&w("amfrt64")));
      assert!(is_amf_runtime_w(&w("AMFRT64.DLL")));
      assert!(is_amf_runtime_w(&w(r"C:\Windows\System32\amfrt64.dll")));
      assert!(is_amf_runtime_w(&w("C:/Windows/System32/AmfRt64")));
      assert!(!is_amf_runtime_w(&w("amfrt32.dll")));
      assert!(!is_amf_runtime_w(&w("mfplat.dll")));

      assert!(is_amf_runtime_a(b"amfrt64.dll"));
      assert!(is_amf_runtime_a(b"AMFRT64"));
      assert!(is_amf_runtime_a(br"C:\Windows\System32\AMFRT64.DLL"));
      assert!(!is_amf_runtime_a(b"nvEncodeAPI64.dll"));

      assert!(eq_ascii_wide(&w("discord_media_core.dll"), b"discord_media_core.dll"));
      assert!(eq_ascii_wide(&w("DISCORD_MEDIA_CORE.DLL"), b"discord_media_core.dll"));
      assert!(!eq_ascii_wide(&w("discord_wer.dll"), b"discord_media_core.dll"));
   }
}

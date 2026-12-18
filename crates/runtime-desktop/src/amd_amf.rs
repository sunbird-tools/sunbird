//! Optional AMD AMF hardware encoder bypass on Windows.
//!
//! Discord Phoenix's `amd_media_encoding_incubator` inside
//! `discord_media_core.dll` can fail with `AMF: submit failed with picture
//! transfer on from Init` on affected AMD GPUs/drivers and emit corrupted
//! green-striped H.265/H.264 frames while local preview remains unaffected.
//!
//! Blocking `amfrt64.dll` loads from `discord_media_core.dll`'s import table
//! makes `amd-dx11` report AMF unavailable so Discord falls back cleanly to the
//! next encoder in its chain (`wmf-dx11` hardware encoding).

use std::{
   ffi::{
      CStr,
      c_char,
      c_void,
   },
   ptr,
   slice,
   sync::atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::swap_words;

const ERROR_MOD_NOT_FOUND: u32 = 126;
const LDR_DLL_NOTIFICATION_REASON_LOADED: u32 = 1;
const PE_DOS_MAGIC: u16 = 0x5A4D;
const PE_NT_MAGIC: u32 = 0x0000_4550;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const IMPORT_DIR_OFFSET: usize = 24 + 120;
const IMPORT_DESCRIPTOR_SIZE: usize = 20;
const ORDINAL_FLAG_64: u64 = 1 << 63;

/// Whether `amfrt64.dll` loads from `discord_media_core.dll` are currently
/// blocked.
static BLOCKED: AtomicBool = AtomicBool::new(false);

/// Whether `discord_media_core.dll`'s import table has been hooked.
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Log the first blocked `amfrt64.dll` load once per session.
static LOGGED_BLOCK: AtomicBool = AtomicBool::new(false);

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
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   fn LoadLibraryA(name: *const c_char) -> *mut c_void;
   fn LoadLibraryW(name: *const u16) -> *mut c_void;
   fn LoadLibraryExA(name: *const c_char, file: *mut c_void, flags: u32) -> *mut c_void;
   fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
   fn SetLastError(code: u32);
}

/// Installs the `discord_media_core.dll` IAT hook (immediately if already
/// mapped, otherwise as soon as the Windows loader maps it).
pub fn install(blocked: bool) {
   set_blocked(blocked);
   let media_core: Vec<u16> = "discord_media_core.dll\0".encode_utf16().collect();
   // SAFETY: NUL-terminated UTF-16 module name.
   let handle = unsafe { GetModuleHandleW(media_core.as_ptr()) };
   if !handle.is_null() {
      hook_media_core(handle.addr());
      return;
   }
   register_dll_notification();
}

/// Updates whether `amfrt64.dll` loads from `discord_media_core.dll` are
/// blocked.
pub fn set_blocked(blocked: bool) {
   BLOCKED.store(blocked, Ordering::Release);
}

fn register_dll_notification() {
   let ntdll_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
   // SAFETY: NUL-terminated UTF-16 module name.
   let ntdll = unsafe { GetModuleHandleW(ntdll_name.as_ptr()) };
   if ntdll.is_null() {
      log::warn!("amd-amf: ntdll.dll handle unavailable");
      return;
   }
   // SAFETY: `ntdll` is a valid module handle and the proc name is NUL-terminated.
   let proc = unsafe { GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) };
   if proc.is_null() {
      log::warn!("amd-amf: LdrRegisterDllNotification unavailable");
      return;
   }
   // SAFETY: `LdrRegisterDllNotification` has the documented ntdll signature.
   let register: LdrRegisterDllNotificationFn = unsafe { std::mem::transmute(proc) };
   let mut cookie: *mut c_void = ptr::null_mut();
   // SAFETY: `dll_notification` is a static `extern "system"` callback that
   // lives for the process lifetime.
   let status = unsafe { register(0, dll_notification, ptr::null_mut(), &raw mut cookie) };
   if status != 0 {
      log::warn!("amd-amf: LdrRegisterDllNotification failed with NTSTATUS {status:#x}");
   }
}

unsafe extern "system" fn dll_notification(
   reason: u32,
   data: *const LdrDllLoadedNotificationData,
   _context: *mut c_void,
) {
   if reason != LDR_DLL_NOTIFICATION_REASON_LOADED || data.is_null() {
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
   if is_media_core_w(slice) {
      hook_media_core(loaded.dll_base.addr());
   }
}

fn hook_media_core(base: usize) {
   if HOOKED.swap(true, Ordering::AcqRel) {
      return;
   }
   // SAFETY: `base` is the mapped PE32+ image base of `discord_media_core.dll`.
   let slots = unsafe { find_load_library_iat_slots(base) };
   if slots.is_empty() {
      log::warn!("amd-amf: discord_media_core.dll has no LoadLibrary IAT slots");
      return;
   }
   // SAFETY: each slot is an IAT entry in `discord_media_core.dll` replaced
   // with a detour of matching `extern "system"` ABI.
   match unsafe { swap_words(&slots) } {
      Ok(_) => log::info!(
         "amd-amf: hooked {} LoadLibrary IAT slot(s) in discord_media_core.dll",
         slots.len()
      ),
      Err(err) => log::warn!("amd-amf: failed to patch IAT: {err}"),
   }
}

/// Walks the PE32+ import directory of a mapped module at `base` and returns
/// `(slot_addr, detour_addr)` pairs for `LoadLibrary{A,W,ExA,ExW}`.
///
/// # Safety
///
/// `base` must point to a valid, mapped 64-bit PE image.
unsafe fn find_load_library_iat_slots(base: usize) -> Vec<(usize, usize)> {
   let mut slots = Vec::new();
   // SAFETY: `base` is the mapped DOS header.
   let dos_magic = unsafe { (base as *const u16).read_unaligned() };
   if dos_magic != PE_DOS_MAGIC {
      return slots;
   }
   // SAFETY: `e_lfanew` sits at offset 0x3C in the DOS header.
   let e_lfanew = unsafe { ((base + 0x3C) as *const u32).read_unaligned() } as usize;
   let nt = base + e_lfanew;
   // SAFETY: NT header signature and PE32+ optional header magic.
   if unsafe { (nt as *const u32).read_unaligned() } != PE_NT_MAGIC
      || unsafe { ((nt + 24) as *const u16).read_unaligned() } != PE32_PLUS_MAGIC
   {
      return slots;
   }
   // SAFETY: Import table RVA sits in DataDirectory[1].
   let imp_rva = unsafe { ((nt + IMPORT_DIR_OFFSET) as *const u32).read_unaligned() } as usize;
   if imp_rva == 0 {
      return slots;
   }

   let mut desc = base + imp_rva;
   loop {
      // SAFETY: `IMAGE_IMPORT_DESCRIPTOR` is five `u32` fields.
      let orig_first = unsafe { (desc as *const u32).read_unaligned() } as usize;
      let name_rva = unsafe { ((desc + 12) as *const u32).read_unaligned() } as usize;
      let first_thunk = unsafe { ((desc + 16) as *const u32).read_unaligned() } as usize;
      if name_rva == 0 && first_thunk == 0 {
         break;
      }
      if orig_first != 0 && first_thunk != 0 {
         let mut ilt = base + orig_first;
         let mut iat = base + first_thunk;
         loop {
            // SAFETY: 64-bit thunk entries are NUL-terminated.
            let entry = unsafe { (ilt as *const u64).read_unaligned() };
            if entry == 0 {
               break;
            }
            if entry & ORDINAL_FLAG_64 == 0 {
               let name_ptr = (base + usize::try_from(entry).unwrap_or(0) + 2) as *const c_char;
               // SAFETY: `IMAGE_IMPORT_BY_NAME::Name` is NUL-terminated ASCII.
               let name = unsafe { CStr::from_ptr(name_ptr) }.to_bytes();
               let detour = match name {
                  b"LoadLibraryExW" => Some(detour_load_library_ex_w as *const () as usize),
                  b"LoadLibraryW" => Some(detour_load_library_w as *const () as usize),
                  b"LoadLibraryExA" => Some(detour_load_library_ex_a as *const () as usize),
                  b"LoadLibraryA" => Some(detour_load_library_a as *const () as usize),
                  _ => None,
               };
               if let Some(detour) = detour {
                  slots.push((iat, detour));
               }
            }
            ilt += size_of::<u64>();
            iat += size_of::<u64>();
         }
      }
      desc += IMPORT_DESCRIPTOR_SIZE;
   }
   slots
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

fn is_media_core_w(slice: &[u16]) -> bool {
   eq_ascii_wide(slice, b"discord_media_core.dll")
}

fn is_amf_runtime_w(path: &[u16]) -> bool {
   let base = path
      .iter()
      .rposition(|&c| c == u16::from(b'\\') || c == u16::from(b'/'))
      .map_or(path, |sep| &path[sep + 1..]);
   eq_ascii_wide(base, b"amfrt64.dll")
}

fn is_amf_runtime_a(path: &[u8]) -> bool {
   let base = path
      .iter()
      .rposition(|&c| c == b'\\' || c == b'/')
      .map_or(path, |sep| &path[sep + 1..]);
   base.eq_ignore_ascii_case(b"amfrt64.dll")
}

#[cfg(test)]
mod tests {
   use super::{
      is_amf_runtime_a,
      is_amf_runtime_w,
      is_media_core_w,
   };

   fn w(s: &str) -> Vec<u16> {
      s.encode_utf16().collect()
   }

   #[test]
   fn matches_amf_runtime_names_and_paths() {
      assert!(is_amf_runtime_w(&w("amfrt64.dll")));
      assert!(is_amf_runtime_w(&w("AMFRT64.DLL")));
      assert!(is_amf_runtime_w(&w(r"C:\Windows\System32\amfrt64.dll")));
      assert!(is_amf_runtime_w(&w("C:/Windows/System32/AmfRt64.dll")));
      assert!(!is_amf_runtime_w(&w("amfrt32.dll")));
      assert!(!is_amf_runtime_w(&w("mfplat.dll")));

      assert!(is_amf_runtime_a(b"amfrt64.dll"));
      assert!(is_amf_runtime_a(br"C:\Windows\System32\AMFRT64.DLL"));
      assert!(!is_amf_runtime_a(b"nvEncodeAPI64.dll"));

      assert!(is_media_core_w(&w("discord_media_core.dll")));
      assert!(is_media_core_w(&w("DISCORD_MEDIA_CORE.DLL")));
      assert!(!is_media_core_w(&w("discord_wer.dll")));
   }
}

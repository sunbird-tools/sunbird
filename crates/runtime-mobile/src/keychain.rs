//! Plugins' secrets on iOS, as generic passwords in the app's keychain.

use std::{
   ffi::c_void,
   ptr,
   slice,
   sync::{
      Mutex,
      PoisonError,
   },
};

use crate::{
   foundation::{
      string,
      text,
   },
   objc::{
      Id,
      class,
      objc_autoreleasePoolPop,
      objc_autoreleasePoolPush,
      send,
   },
};

const NOT_FOUND: i32 = -25300;
const MISSING_ENTITLEMENT: i32 = -34018;

/// Held for each write, so that two first ones don't both add the item.
static STORE: Mutex<()> = Mutex::new(());

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
   static kSecClass: Id;
   static kSecClassGenericPassword: Id;
   static kSecAttrService: Id;
   static kSecAttrAccount: Id;
   static kSecAttrAccessible: Id;
   static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: Id;
   static kSecValueData: Id;
   static kSecReturnData: Id;

   fn SecItemAdd(attributes: Id, result: *mut Id) -> i32;
   fn SecItemCopyMatching(query: Id, result: *mut Id) -> i32;
   fn SecItemUpdate(query: Id, changes: Id) -> i32;
   fn SecItemDelete(query: Id) -> i32;
   fn SecCopyErrorMessageString(status: i32, reserved: *mut c_void) -> Id;
}

pub fn get(plugin: &str, name: &str) -> Result<Option<String>, String> {
   pooled(|| {
      let query = item(plugin, name);
      let yes = send!(class(c"NSNumber"), "numberWithBool:", 1 => i8; Id);
      let mut data = ptr::null_mut();
      // SAFETY: `query` is live until the pool pops, and `data` takes a
      // retained `CFData`, which is an `NSData`.
      let status = unsafe {
         put(query, kSecReturnData, yes);
         SecItemCopyMatching(query, &raw mut data)
      };
      if status == NOT_FOUND {
         return Ok(None);
      }
      checked(status)?;
      let len = send!(data, "length"; usize);
      let bytes = send!(data, "bytes"; *const u8);
      let kept = if len == 0 {
         Vec::new()
      } else {
         // SAFETY: `NSData` holds `len` bytes there until it is released.
         unsafe { slice::from_raw_parts(bytes, len) }.to_vec()
      };
      send!(data, "release"; ());
      String::from_utf8(kept)
         .map(Some)
         .map_err(|err| err.to_string())
   })
}

pub fn set(plugin: &str, name: &str, value: Option<&str>) -> Result<(), String> {
   let _held = STORE.lock().unwrap_or_else(PoisonError::into_inner);
   pooled(|| {
      let item = item(plugin, name);
      let Some(value) = value else {
         // SAFETY: `item` is live until the pool pops.
         return match unsafe { SecItemDelete(item) } {
            NOT_FOUND => Ok(()),
            status => checked(status),
         };
      };
      let kept = send!(class(c"NSMutableDictionary"), "dictionary"; Id);
      let data = send!(
         class(c"NSData"),
         "dataWithBytes:length:",
         value.as_ptr() => *const u8,
         value.len() => usize;
         Id
      );
      // SAFETY: both dictionaries are live until the pool pops.
      let updated = unsafe {
         put(kept, kSecValueData, data);
         // Plugins also run while the screen is locked, and the item stays out
         // of iCloud and of a backup restored to another device.
         put(
            kept,
            kSecAttrAccessible,
            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
         );
         SecItemUpdate(item, kept)
      };
      if updated != NOT_FOUND {
         return checked(updated);
      }
      send!(item, "addEntriesFromDictionary:", kept => Id; ());
      // SAFETY: as above, and no result is asked for.
      checked(unsafe { SecItemAdd(item, ptr::null_mut()) })
   })
}

/// An autoreleased dictionary that names the item `plugin` keeps as `name`.
fn item(plugin: &str, name: &str) -> Id {
   let item = send!(class(c"NSMutableDictionary"), "dictionary"; Id);
   let service = string(&format!("Sunbird plugin {plugin}"));
   // SAFETY: the constants are strings that live as long as the process.
   unsafe {
      put(item, kSecClass, kSecClassGenericPassword);
      put(item, kSecAttrService, service);
      put(item, kSecAttrAccount, string(name));
   }
   item
}

fn put(dictionary: Id, key: Id, value: Id) {
   send!(dictionary, "setObject:forKey:", value => Id, key => Id; ());
}

fn checked(status: i32) -> Result<(), String> {
   match status {
      0 => Ok(()),
      MISSING_ENTITLEMENT => {
         Err(
            "Discord is signed without keychain access, so sign it with a profile that has a \
             keychain access group"
               .to_owned(),
         )
      },
      _ => {
         // SAFETY: any status is fine, and the string is retained, or null.
         let message = unsafe { SecCopyErrorMessageString(status, ptr::null_mut()) };
         let why = text(message);
         send!(message, "release"; ());
         Err(format!("the keychain answered {status}: {why}"))
      },
   }
}

/// Runs `work` in an autorelease pool, which a runtime thread has none of.
fn pooled<R>(work: impl FnOnce() -> R) -> R {
   // SAFETY: popped below on the same thread.
   let pool = unsafe { objc_autoreleasePoolPush() };
   let result = work();
   // SAFETY: the pool pushed above.
   unsafe { objc_autoreleasePoolPop(pool) };
   result
}

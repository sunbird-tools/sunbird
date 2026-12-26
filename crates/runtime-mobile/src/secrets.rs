//! Plugins' secrets, in files encrypted with a key that stays in the Android
//! Keystore.

use std::{
   ffi::CStr,
   fs,
   io::ErrorKind,
   path::PathBuf,
   ptr,
   sync::{
      Mutex,
      PoisonError,
   },
};

use jni_sys::{
   JNIEnv,
   jint,
   jobject,
   jvalue,
};
use phoenix_runtime::atomic_file;

use crate::jvm::{
   Class,
   STRING,
   class,
   env,
   jni,
   method,
   new_bytes,
   on_thread_stack,
   read_bytes,
   signature,
   static_method,
   take_exception,
};

const KEY_STORE: Class = class!(java::security::KeyStore);
const LOAD_PARAMETER: Class = class!(java::security::KeyStore.LoadStoreParameter);
const PROTECTION: Class = class!(java::security::KeyStore.ProtectionParameter);
const ENTRY: Class = class!(java::security::KeyStore.Entry);
const SECRET_KEY_ENTRY: Class = class!(java::security::KeyStore.SecretKeyEntry);
const KEY: Class = class!(java::security::Key);
const PARAMETERS: Class = class!(java::security::spec::AlgorithmParameterSpec);
const SECRET_KEY: Class = class!(javax::crypto::SecretKey);
const KEY_GENERATOR: Class = class!(javax::crypto::KeyGenerator);
const CIPHER: Class = class!(javax::crypto::Cipher);
const GCM_PARAMETERS: Class = class!(javax::crypto::spec::GCMParameterSpec);
const KEY_SPEC: Class = class!(android::security::keystore::KeyGenParameterSpec);
const KEY_SPEC_BUILDER: Class = class!(android::security::keystore::KeyGenParameterSpec.Builder);

const PROVIDER: &CStr = c"AndroidKeyStore";
const ALIAS: &CStr = c"sunbird.secrets";
/// `KeyProperties.PURPOSE_ENCRYPT | PURPOSE_DECRYPT`.
const PURPOSES: jint = 1 | 2;
/// `Cipher.ENCRYPT_MODE` and `DECRYPT_MODE`.
const ENCRYPT: jint = 1;
const DECRYPT: jint = 2;
/// What the Keystore picks for GCM, in bytes.
const IV: usize = 12;
const TAG_BITS: jint = 128;

/// Held for each call, so that two first ones don't make two keys.
static STORE: Mutex<()> = Mutex::new(());

fn path(plugin: &str, name: &str) -> Result<PathBuf, String> {
   let state = phoenix_runtime::state().ok_or("the runtime has not started")?;
   Ok(state.home.join("secrets").join(plugin).join(name))
}

pub fn get(plugin: &str, name: &str) -> Result<Option<String>, String> {
   let path = path(plugin, name)?;
   let _held = STORE.lock().unwrap_or_else(PoisonError::into_inner);
   let kept = match fs::read(&path) {
      Ok(kept) => kept,
      Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
      Err(err) => return Err(err.to_string()),
   };
   let (iv, sealed) = kept.split_at_checked(IV).ok_or("the secret's file is cut off")?;
   let text = in_java(|java| {
      // SAFETY: `in_java` gives this thread's env inside a local frame.
      unsafe {
         let key = java.key()?.ok_or("its key is gone from the Keystore")?;
         let iv = java.bytes(iv)?;
         let parameters = java.make(GCM_PARAMETERS, signature!((int, [byte]) -> void), &[
            jvalue { i: TAG_BITS },
            jvalue { l: iv },
         ])?;
         let cipher = java.cipher()?;
         java.run(
            CIPHER,
            cipher,
            c"init",
            signature!((int, KEY, PARAMETERS) -> void),
            &[jvalue { i: DECRYPT }, jvalue { l: key }, jvalue {
               l: parameters,
            }],
         )?;
         java.finish(cipher, sealed)
      }
   })?;
   String::from_utf8(text).map(Some).map_err(|err| err.to_string())
}

pub fn set(plugin: &str, name: &str, value: Option<&str>) -> Result<(), String> {
   let path = path(plugin, name)?;
   let _held = STORE.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(value) = value else {
      return match fs::remove_file(&path) {
         Err(err) if err.kind() != ErrorKind::NotFound => Err(err.to_string()),
         _ => Ok(()),
      };
   };
   let kept = in_java(|java| {
      // SAFETY: as in `get`.
      unsafe {
         let key = match java.key()? {
            Some(key) => key,
            None => java.new_key()?,
         };
         let cipher = java.cipher()?;
         java.run(CIPHER, cipher, c"init", signature!((int, KEY) -> void), &[
            jvalue { i: ENCRYPT },
            jvalue { l: key },
         ])?;
         let iv = java.call(CIPHER, cipher, c"getIV", signature!(() -> [byte]), &[])?;
         let mut kept = read_bytes(java.0, iv, None);
         if kept.len() != IV {
            return Err("the Keystore gave an IV of another size".to_owned());
         }
         kept.extend(java.finish(cipher, value.as_bytes())?);
         Ok(kept)
      }
   })?;
   atomic_file::replace(&path, &kept).map_err(|err| err.to_string())
}

fn in_java<R: Send>(work: impl FnOnce(&Java) -> Result<R, String> + Send) -> Result<R, String> {
   on_thread_stack(|| {
      let java = Java(env().ok_or("no JNI env")?);
      // SAFETY: the env is this thread's, and what `work` makes is local to
      // the frame popped here.
      unsafe {
         if jni!(java.0, PushLocalFrame, 32) != 0 {
            return Err(java.failure());
         }
         let result = work(&java);
         jni!(java.0, PopLocalFrame, ptr::null_mut());
         result
      }
   })
   .unwrap_or_else(|| Err("a Java call panicked".to_owned()))
}

/// A thread's env inside a local frame. Each call below checks for an
/// exception before its result is used.
struct Java(*mut JNIEnv);

/// # Safety
///
/// For every method: the env is the current thread's, inside a local frame,
/// and objects and arguments match the class and signature named.
impl Java {
   /// The key made by [`Self::new_key`], `None` before the first secret.
   unsafe fn key(&self) -> Result<Option<jobject>, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let store = self.call_static(
            KEY_STORE,
            c"getInstance",
            signature!((STRING) -> KEY_STORE),
            &[self.string(PROVIDER)],
         )?;
         let null = jvalue { l: ptr::null_mut() };
         self.run(KEY_STORE, store, c"load", signature!((LOAD_PARAMETER) -> void), &[null])?;
         let entry = self.call(
            KEY_STORE,
            store,
            c"getEntry",
            signature!((STRING, PROTECTION) -> ENTRY),
            &[self.string(ALIAS), null],
         )?;
         if entry.is_null() {
            return Ok(None);
         }
         let get = signature!(() -> SECRET_KEY);
         self.call(SECRET_KEY_ENTRY, entry, c"getSecretKey", get, &[]).map(Some)
      }
   }

   unsafe fn new_key(&self) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let builder = self.make(KEY_SPEC_BUILDER, signature!((STRING, int) -> void), &[
            self.string(ALIAS),
            jvalue { i: PURPOSES },
         ])?;
         let strings = signature!(([STRING]) -> KEY_SPEC_BUILDER);
         for (setter, value) in [
            (c"setBlockModes", c"GCM"),
            (c"setEncryptionPaddings", c"NoPadding"),
         ] {
            let array = self.strings(value)?;
            self.call(KEY_SPEC_BUILDER, builder, setter, strings, &[jvalue { l: array }])?;
         }
         self.call(
            KEY_SPEC_BUILDER,
            builder,
            c"setKeySize",
            signature!((int) -> KEY_SPEC_BUILDER),
            &[jvalue { i: 256 }],
         )?;
         let spec =
            self.call(KEY_SPEC_BUILDER, builder, c"build", signature!(() -> KEY_SPEC), &[])?;
         let generator = self.call_static(
            KEY_GENERATOR,
            c"getInstance",
            signature!((STRING, STRING) -> KEY_GENERATOR),
            &[self.string(c"AES"), self.string(PROVIDER)],
         )?;
         self.run(KEY_GENERATOR, generator, c"init", signature!((PARAMETERS) -> void), &[
            jvalue { l: spec },
         ])?;
         self.call(KEY_GENERATOR, generator, c"generateKey", signature!(() -> SECRET_KEY), &[])
      }
   }

   unsafe fn cipher(&self) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         self.call_static(CIPHER, c"getInstance", signature!((STRING) -> CIPHER), &[
            self.string(c"AES/GCM/NoPadding"),
         ])
      }
   }

   unsafe fn finish(&self, cipher: jobject, input: &[u8]) -> Result<Vec<u8>, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let input = self.bytes(input)?;
         let output = self.call(CIPHER, cipher, c"doFinal", signature!(([byte]) -> [byte]), &[
            jvalue { l: input },
         ])?;
         Ok(read_bytes(self.0, output, None))
      }
   }

   unsafe fn string(&self, text: &CStr) -> jvalue {
      jvalue {
         // SAFETY: forwarded from the caller, and `text` is NUL-terminated.
         l: unsafe { jni!(self.0, NewStringUTF, text.as_ptr()) },
      }
   }

   /// A `String[]` of `text` alone.
   unsafe fn strings(&self, text: &CStr) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let class = STRING.find(self.0)?;
         let first = self.string(text).l;
         self.checked(jni!(self.0, NewObjectArray, 1, class, first))
      }
   }

   unsafe fn bytes(&self, bytes: &[u8]) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      let array = unsafe { new_bytes(self.0, bytes) };
      array.map(|(array, _)| array).ok_or_else(|| "out of Java memory".to_owned())
   }

   unsafe fn make(
      &self,
      class: Class,
      signature: &CStr,
      args: &[jvalue],
   ) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let class = class.find(self.0)?;
         let init = method(self.0, class, c"<init>", signature)?;
         self.checked(jni!(self.0, NewObjectA, class, init, args.as_ptr()))
      }
   }

   unsafe fn call_static(
      &self,
      class: Class,
      name: &CStr,
      signature: &CStr,
      args: &[jvalue],
   ) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let class = class.find(self.0)?;
         let id = static_method(self.0, class, name, signature)?;
         self.checked(jni!(self.0, CallStaticObjectMethodA, class, id, args.as_ptr()))
      }
   }

   unsafe fn call(
      &self,
      class: Class,
      object: jobject,
      name: &CStr,
      signature: &CStr,
      args: &[jvalue],
   ) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let id = method(self.0, class.find(self.0)?, name, signature)?;
         self.checked(jni!(self.0, CallObjectMethodA, object, id, args.as_ptr()))
      }
   }

   unsafe fn run(
      &self,
      class: Class,
      object: jobject,
      name: &CStr,
      signature: &CStr,
      args: &[jvalue],
   ) -> Result<(), String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         let id = method(self.0, class.find(self.0)?, name, signature)?;
         jni!(self.0, CallVoidMethodA, object, id, args.as_ptr());
         self.checked(ptr::null_mut()).map(drop)
      }
   }

   /// `value`, unless the call that gave it threw.
   unsafe fn checked(&self, value: jobject) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         if jni!(self.0, ExceptionCheck) {
            return Err(self.failure());
         }
      }
      Ok(value)
   }

   unsafe fn failure(&self) -> String {
      // SAFETY: forwarded from the caller.
      unsafe { take_exception(self.0) }.unwrap_or_else(|| "a Java call failed".to_owned())
   }
}

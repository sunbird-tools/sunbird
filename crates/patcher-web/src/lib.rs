//! The patcher for the site, run in a worker. Each split is copied into wasm
//! memory once, and the APK comes back as views of that memory wherever it
//! reuses input bytes, so the page must turn them into a `Blob` before calling
//! in again.

use std::{
   borrow::Cow,
   cell::RefCell,
   collections::{
      BTreeMap,
      BTreeSet,
   },
   ops::Range,
};

use js_sys::{
   Array,
   Function,
   Uint8Array,
};
use patcher::{
   Bundled,
   Error,
   Frida,
   Gate,
   Icon,
   Library,
   MergePart,
   PackageName,
   Payload,
   Prepared,
   Runtime,
   SigningCredentials,
   ios::Part,
   keystore::{
      GeneratedKeystore,
      KeyAlgorithm,
      create_pkcs12_from_pkcs8,
      generate_pkcs12 as rust_generate_pkcs12,
      inspect_pkcs12 as rust_inspect_pkcs12,
      load_pkcs12,
   },
   zip::Source,
};
use wasm_bindgen::{
   JsError,
   JsValue,
   prelude::wasm_bindgen,
};
use web_sys::{
   Blob,
   BlobPropertyBag,
   FileReaderSync,
};
use zeroize::Zeroizing;

/// Small owned parts (like 60-byte local headers) stay as `Uint8Array`s in the
/// output `Blob` sequence instead of registering a separate browser `Blob` for
/// each of the ~11,000 entries. Large parts (patched DEX / host `.so` /
/// resources) become `Blob`s immediately so wasm memory can be reused.
const INLINE_PART_LIMIT: usize = 64 * 1024;
/// Sequential read-ahead window for [`PageBlob`], avoiding one synchronous
/// `FileReaderSync` IPC per tiny ZIP entry.
const READ_WINDOW: usize = 1 << 20;

#[wasm_bindgen]
#[derive(Default)]
pub struct Build {
   apks:      Vec<Vec<u8>>,
   blobs:     Vec<Blob>,
   selected:  BTreeSet<String>,
   libraries: Vec<Library>,
   plugins:   BTreeMap<String, Bundled>,
   scripts:   Vec<(String, String)>,
   frida:     Option<Frida>,
   gate:      Gate,
   icon:      Option<Icon>,
   signing:   SigningCredentials,
   prepared:  Option<Prepared>,
}

#[wasm_bindgen]
impl Build {
   #[wasm_bindgen(constructor)]
   #[must_use]
   pub fn new() -> Self {
      Self::default()
   }

   /// A split of any kind, told apart by its contents.
   #[wasm_bindgen(js_name = addApk)]
   pub fn add_apk(&mut self, bytes: Vec<u8>) {
      self.apks.push(bytes);
   }

   /// A split backed by a browser `Blob`, streamed on demand by [`Self::merge_blobs`].
   #[wasm_bindgen(js_name = addApkBlob)]
   pub fn add_apk_blob(&mut self, apk: Blob) {
      self.blobs.push(apk);
   }

   /// A library for the plugin runtime, the loader under `patcher::LOADER`.
   /// Without any, only the access patches go in.
   #[wasm_bindgen(js_name = addLibrary)]
   pub fn add_library(&mut self, name: String, bytes: Vec<u8>) -> Result<(), JsError> {
      self.libraries.push(Library::new(name, bytes)?);
      Ok(())
   }

   #[wasm_bindgen(js_name = addPlugin)]
   pub fn add_plugin(&mut self, name: String, source: String) {
      self.plugins.insert(name, Bundled::Js(source));
   }

   /// A wasm component plugin, `plugins/<name>.wasm` on the site.
   #[wasm_bindgen(js_name = addWasmPlugin)]
   pub fn add_wasm_plugin(&mut self, name: String, bytes: Vec<u8>) {
      self.plugins.insert(name, Bundled::Wasm(bytes));
   }

   /// Leaves Discord as it ships, only merged and signed: no access patches,
   /// and no libraries, plugins or Frida, which the merge then refuses.
   #[wasm_bindgen(js_name = keepStock)]
   #[expect(
      clippy::missing_const_for_fn,
      reason = "wasm-bindgen exports plain functions"
   )]
   pub fn keep_stock(&mut self) {
      self.gate = Gate::Stock;
   }

   #[wasm_bindgen(js_name = selectPlugin)]
   pub fn select_plugin(&mut self, name: String) {
      self.selected.insert(name);
   }

   #[wasm_bindgen(js_name = addFridaScript)]
   pub fn add_frida_script(&mut self, name: String, code: String) {
      self.scripts.push((name, code));
   }

   /// Embeds frida-gadget, gzipped or not, running `bootstrap` with the
   /// scripts added so far.
   #[wasm_bindgen(js_name = setFrida)]
   pub fn set_frida(&mut self, gadget: Vec<u8>, bootstrap: &str) -> Result<(), JsError> {
      let script = patcher::frida::script(&self.scripts, bootstrap);
      self.frida = Some(Frida::new(gadget, script)?);
      Ok(())
   }

   /// A PNG to show as the launcher icon instead of Discord's.
   #[wasm_bindgen(js_name = setIcon)]
   pub fn set_icon(&mut self, png: Vec<u8>) -> Result<(), JsError> {
      self.icon = Some(Icon::from_png(png)?);
      Ok(())
   }

   /// Uses a user-owned PKCS#12 keystore to sign the output APK instead of
   /// Sunbird's shared key. Returns the selected alias metadata as JSON.
   #[expect(
      clippy::needless_pass_by_value,
      reason = "wasm-bindgen hands buffers and strings over owned"
   )]
   #[wasm_bindgen(js_name = setPkcs12)]
   pub fn set_pkcs12(
      &mut self,
      data: Vec<u8>,
      password: String,
      alias: Option<String>,
   ) -> Result<String, JsError> {
      let data = Zeroizing::new(data);
      let password = Zeroizing::new(password);
      let (credentials, info) =
         load_pkcs12(&data, &password, alias.as_deref(), Some(now_unix_secs()))?;
      self.signing = credentials;
      serde_json::to_string(&info).map_err(|err| JsError::new(&err.to_string()))
   }

   /// Patches and merges the splits into one signed APK. `log` gets each
   /// step. The returned views stay valid until the next call into wasm.
   #[expect(
      clippy::needless_pass_by_value,
      reason = "wasm-bindgen hands strings over owned"
   )]
   pub fn merge(
      &mut self,
      package: Option<String>,
      label: Option<String>,
      log: &Function,
   ) -> Result<Array, JsError> {
      let (package, prepared) = self.prepare_merge(package)?;
      let prepared = self.prepared.insert(prepared);
      let mut log = |line: &str| {
         let _ = log.call1(&JsValue::NULL, &JsValue::from_str(line));
      };
      let apk = patcher::merge_with(
         &mut self.apks,
         prepared,
         &package,
         label.as_deref(),
         self.icon.as_ref(),
         &self.signing,
         &mut log,
      )?;
      Ok(apk
         .into_parts()
         .into_iter()
         .map(|part| {
            match part {
               // SAFETY: the bytes belong to `self`, and the caller copies the
               // view before calling into wasm again, which could grow memory.
               Cow::Borrowed(bytes) => unsafe { Uint8Array::view(bytes) },
               Cow::Owned(bytes) => Uint8Array::from(&bytes[..]),
            }
         })
         .collect())
   }

   /// Patches, merges and signs the splits added through [`Self::add_apk_blob`]
   /// directly into an APK `Blob`. Reads each split on demand with
   /// `FileReaderSync` (worker-only) and reuses unchanged slices of the input
   /// `Blob`s, keeping peak wasm memory to one patched file at a time.
   #[expect(
      clippy::needless_pass_by_value,
      reason = "wasm-bindgen hands strings over owned"
   )]
   #[wasm_bindgen(js_name = mergeBlobs)]
   pub fn merge_blobs(
      &mut self,
      package: Option<String>,
      label: Option<String>,
      log: &Function,
   ) -> Result<Blob, JsError> {
      let (package, prepared) = self.prepare_merge(package)?;
      let blobs = std::mem::take(&mut self.blobs);
      let reader = FileReaderSync::new().map_err(|err| page_error("FileReaderSync", &err))?;
      let pages = blobs
         .iter()
         .map(|blob| PageBlob::new(blob, reader.clone()))
         .collect::<Result<Vec<_>, _>>()?;
      let sources = pages.iter().map(|page| page as &dyn Source).collect::<Vec<_>>();

      let mut log = |line: &str| {
         let _ = log.call1(&JsValue::NULL, &JsValue::from_str(line));
      };
      let parts = Array::new();
      patcher::merge_stream_with(
         &sources,
         &prepared,
         &package,
         label.as_deref(),
         self.icon.as_ref(),
         &self.signing,
         &mut log,
         |part| {
            match part {
               MergePart::Copy { source, range } => {
                  let slice = pages[source].slice(range)?;
                  parts.push(&slice);
               },
               MergePart::Bytes(bytes) => {
                  push_bytes(&parts, &bytes, "building the APK")?;
               },
            }
            Ok(())
         },
      )?;

      let options = BlobPropertyBag::new();
      options.set_type("application/vnd.android.package-archive");
      Ok(Blob::new_with_blob_sequence_and_options(&parts, &options)
         .map_err(|err| page_error("building the APK", &err))?)
   }
}

impl Build {
   fn prepare_merge(&mut self, package: Option<String>) -> Result<(PackageName, Prepared), Error> {
      let package = match package {
         Some(name) => name.parse::<PackageName>()?,
         None => PackageName::default(),
      };
      let runtime = (!self.libraries.is_empty()).then(|| {
         Runtime {
            libraries: std::mem::take(&mut self.libraries),
            plugins:   std::mem::take(&mut self.plugins),
         }
      });
      let payload = Payload {
         runtime,
         frida: self.frida.take(),
         gate: self.gate,
      };
      let mut prepared = payload.prepare()?;
      prepared.select_plugins(&self.selected)?;
      Ok((package, prepared))
   }
}

/// A decrypted IPA to patch, with the iOS loader and the plugins to bundle.
#[wasm_bindgen]
#[derive(Default)]
pub struct IpaBuild {
   loader:  Vec<u8>,
   plugins: BTreeMap<String, Bundled>,
   icon:    Option<Icon>,
}

#[wasm_bindgen]
impl IpaBuild {
   #[wasm_bindgen(constructor)]
   #[must_use]
   pub fn new() -> Self {
      Self::default()
   }

   #[wasm_bindgen(js_name = setLoader)]
   pub fn set_loader(&mut self, bytes: Vec<u8>) {
      self.loader = bytes;
   }

   #[wasm_bindgen(js_name = addPlugin)]
   pub fn add_plugin(&mut self, name: String, source: String) {
      self.plugins.insert(name, Bundled::Js(source));
   }

   #[wasm_bindgen(js_name = addWasmPlugin)]
   pub fn add_wasm_plugin(&mut self, name: String, bytes: Vec<u8>) {
      self.plugins.insert(name, Bundled::Wasm(bytes));
   }

   /// A PNG to show as the app's icon instead of Discord's.
   #[wasm_bindgen(js_name = setIcon)]
   pub fn set_icon(&mut self, png: Vec<u8>) -> Result<(), JsError> {
      self.icon = Some(Icon::from_png(png)?);
      Ok(())
   }

   /// Opens the access gate, offers the Phoenix switch and adds the loader and
   /// plugins. Reads `ipa` in pieces with `FileReaderSync`, so it runs only in
   /// a worker, and the returned `Blob` reuses `ipa`'s unchanged slices.
   pub fn patch(&self, ipa: &Blob) -> Result<Blob, JsError> {
      if self.loader.is_empty() {
         return Err(JsError::new("no iOS loader set"));
      }
      let reader = FileReaderSync::new().map_err(|err| page_error("FileReaderSync", &err))?;
      let source = PageBlob::new(ipa, reader)?;

      let parts = Array::new();
      patcher::ios::build_patched_ipa(
         &source,
         &self.loader,
         &self.plugins,
         self.icon.as_ref(),
         |part| {
            match part {
               Part::Copy(range) => {
                  let slice = source.slice(range)?;
                  parts.push(&slice);
               },
               Part::Bytes(bytes) => {
                  push_bytes(&parts, &bytes, "building the IPA")?;
               },
            }
            Ok(())
         },
      )?;

      let options = BlobPropertyBag::new();
      options.set_type("application/octet-stream");
      Ok(Blob::new_with_blob_sequence_and_options(&parts, &options)
         .map_err(|err| page_error("building the IPA", &err))?)
   }
}

fn push_bytes(parts: &Array, bytes: &[u8], context: &str) -> Result<(), Error> {
   if bytes.len() <= INLINE_PART_LIMIT {
      parts.push(&Uint8Array::from(bytes));
      return Ok(());
   }
   // SAFETY: the Blob constructor copies the view before wasm runs again, which
   // could grow memory.
   let view = unsafe { Uint8Array::view(bytes) };
   let blob = Blob::new_with_u8_array_sequence(&Array::of1(&view))
      .map_err(|err| page_error(context, &err))?;
   parts.push(&blob);
   Ok(())
}

#[derive(Default)]
struct ReadWindow {
   start: usize,
   bytes: Vec<u8>,
}

/// An archive `Blob` the page passed in, read as the patcher needs it with a
/// 1 MiB sequential read-ahead window.
struct PageBlob<'a> {
   blob:   &'a Blob,
   size:   usize,
   reader: FileReaderSync,
   window: RefCell<ReadWindow>,
}

impl<'a> PageBlob<'a> {
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_sign_loss,
      reason = "a Blob's size is a whole number of bytes, and zip32 caps it at 4 GiB"
   )]
   fn new(blob: &'a Blob, reader: FileReaderSync) -> Result<Self, Error> {
      let size = blob.size();
      if size > f64::from(u32::MAX) {
         return Err(Error::Overflow);
      }
      Ok(Self {
         blob,
         size: size as usize,
         reader,
         window: RefCell::new(ReadWindow::default()),
      })
   }

   fn slice(&self, range: Range<usize>) -> Result<Blob, Error> {
      let offset = |at: usize| {
         u32::try_from(at)
            .map(f64::from)
            .map_err(|_| Error::Overflow)
      };
      self
         .blob
         .slice_with_f64_and_f64(offset(range.start)?, offset(range.end)?)
         .map_err(|err| page_error("slicing the archive", &err))
   }

   fn read_exact(&self, range: Range<usize>) -> Result<Vec<u8>, Error> {
      let buffer = self
         .reader
         .read_as_array_buffer(&self.slice(range)?)
         .map_err(|err| page_error("reading the archive", &err))?;
      Ok(Uint8Array::new(&buffer).to_vec())
   }
}

impl Source for PageBlob<'_> {
   fn size(&self) -> usize {
      self.size
   }

   fn read(&self, range: Range<usize>) -> Result<Cow<'_, [u8]>, Error> {
      let Some(len) = range
         .end
         .checked_sub(range.start)
         .filter(|_| range.end <= self.size)
      else {
         return Err(Error::Truncated);
      };
      if len == 0 {
         return Ok(Cow::Borrowed(&[]));
      }
      if len >= READ_WINDOW {
         return Ok(Cow::Owned(self.read_exact(range)?));
      }
      let mut window = self.window.borrow_mut();
      let cached_end = window.start.saturating_add(window.bytes.len());
      if range.start < window.start || range.end > cached_end {
         let fetch_end = range.start.saturating_add(READ_WINDOW).min(self.size);
         window.bytes = self.read_exact(range.start..fetch_end)?;
         window.start = range.start;
      }
      let offset = range.start - window.start;
      Ok(Cow::Owned(window.bytes[offset..offset + len].to_vec()))
   }
}

fn page_error(what: &str, err: &JsValue) -> Error {
   Error::Input(format!("{what}: {err:?}"))
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "epoch seconds fit comfortably in u64"
)]
fn now_unix_secs() -> u64 {
   (js_sys::Date::now() / 1000.0).max(0.0) as u64
}

/// Generated PKCS#12 bytes and public certificate metadata JSON.
#[wasm_bindgen]
pub struct GeneratedPkcs12 {
   p12:  Vec<u8>,
   info: String,
}

#[wasm_bindgen]
impl GeneratedPkcs12 {
   #[wasm_bindgen(js_name = takeP12)]
   pub fn take_p12(&mut self) -> Vec<u8> {
      std::mem::take(&mut self.p12)
   }

   #[wasm_bindgen(getter)]
   #[must_use]
   pub fn info(&self) -> String {
      self.info.clone()
   }
}

/// Inspects a PKCS#12 keystore and returns alias metadata JSON (never secrets).
#[expect(
   clippy::needless_pass_by_value,
   reason = "wasm-bindgen hands buffers and strings over owned"
)]
#[wasm_bindgen(js_name = inspectPkcs12)]
pub fn inspect_pkcs12(data: Vec<u8>, password: String) -> Result<String, JsError> {
   let data = Zeroizing::new(data);
   let password = Zeroizing::new(password);
   let inspection = rust_inspect_pkcs12(&data, &password, Some(now_unix_secs()))?;
   serde_json::to_string(&inspection).map_err(|err| JsError::new(&err.to_string()))
}

fn generated_output(generated: GeneratedKeystore) -> Result<GeneratedPkcs12, JsError> {
   let info = serde_json::to_string(&generated.info).map_err(|err| JsError::new(&err.to_string()))?;
   Ok(GeneratedPkcs12 {
      p12: generated.p12,
      info,
   })
}

/// Wraps a PKCS#8 private key (for example generated via WebCrypto) in a
/// self-signed X.509 v3 certificate and password-protected PKCS#12 keystore.
#[expect(
   clippy::needless_pass_by_value,
   reason = "wasm-bindgen hands buffers and strings over owned"
)]
#[wasm_bindgen(js_name = createPkcs12FromPkcs8)]
pub fn create_pkcs12_from_pkcs8_wasm(
   pkcs8: Vec<u8>,
   password: String,
   alias: String,
   common_name: String,
) -> Result<GeneratedPkcs12, JsError> {
   let pkcs8 = Zeroizing::new(pkcs8);
   let password = Zeroizing::new(password);
   let generated =
      create_pkcs12_from_pkcs8(&pkcs8, &password, &alias, &common_name, now_unix_secs())?;
   generated_output(generated)
}

/// Generates a new signing key pair in Rust and exports a password-protected
/// PKCS#12 keystore. Used when WebCrypto key generation is unavailable.
#[expect(
   clippy::needless_pass_by_value,
   reason = "wasm-bindgen hands strings over owned"
)]
#[wasm_bindgen(js_name = generatePkcs12)]
pub fn generate_pkcs12_wasm(
   algorithm: String,
   password: String,
   alias: String,
   common_name: String,
) -> Result<GeneratedPkcs12, JsError> {
   let password = Zeroizing::new(password);
   let algorithm = algorithm.parse::<KeyAlgorithm>()?;
   let generated = rust_generate_pkcs12(algorithm, &password, &alias, &common_name, now_unix_secs())?;
   generated_output(generated)
}

//! `patcher --out <dir> [--loader <libphoenix.so> [--lib
//! [<name>=]<extra.so>]... [--plugin <name.js|name.wasm>]...] [--frida
//! <gadget.so[.gz]> --frida-bootstrap <bootstrap.js> [--frida-script
//! <x.js>]...] <split.apk>...`
//!
//! Writes the signed splits to `<dir>`, for `adb install-multiple <dir>/*.apk`.
//! With `--merge`, `--out` names one APK merged from the splits instead, which
//! `--package` and `--label` install next to Discord and `--icon` gives a PNG
//! as its launcher icon. Without `--loader` only the access patches go in, and
//! `--stock` leaves those out too: Discord as it ships, merged and signed.
//!
//! `patcher --swap --loader <libphoenix.so> --out <file.apk> <patched.apk>`
//! replaces the loader in an APK this patcher merged, such as the one installed
//! on a phone (`adb shell pm path com.discord`), and signs it again, so a new
//! loader installs over it without the splits it was made from.
//!
//! `patcher --check-host <base.apk>` fails unless the APK's host name table
//! numbers every host call, event and field the runtime uses, which CI checks
//! before a Discord build is offered as an update.

use std::{
   collections::BTreeMap,
   env,
   fs::{
      self,
      File,
   },
   io::{
      BufWriter,
      Write,
   },
   path::{
      Path,
      PathBuf,
   },
};
#[cfg(feature = "keystore")]
use std::{
   io::{
      self,
      Read,
   },
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use misstep::{
   OptionExt,
   ResultExt,
   bail,
   ensure,
};
use patcher::{
   Apk,
   Bundled,
   Frida,
   Gate,
   Icon,
   LOADER,
   Library,
   PackageName,
   Payload,
   Runtime,
   SigningCredentials,
};

const USAGE: &str = "usage: patcher --out <dir or file.apk> [--merge [--package <name>] [--label \
                     <name>] [--icon <image.png>]] [--p12 <keystore.p12> [--p12-alias <alias>] \
                     [--p12-pass-env <VAR> | --p12-pass-stdin]] [--stock | --loader \
                     <libphoenix.so> [--lib [<name>=]<extra.so>]... [--plugin \
                     <name.js|name.wasm>]...] [--frida <gadget.so[.gz]> --frida-bootstrap \
                     <bootstrap.js> [--frida-script <x.js>]...] <split.apk>...\n       patcher \
                     --swap --loader <libphoenix.so> [--p12 <keystore.p12> [--p12-alias <alias>] \
                     [--p12-pass-env <VAR> | --p12-pass-stdin]] --out <file.apk> <patched.apk>\n       \
                     patcher --generate-key <out.p12> [--key-alg rsa4096|rsa2048|p256] \
                     [--key-alias <alias>] [--key-cn <name>] [--p12-pass-env <VAR> | \
                     --p12-pass-stdin]\n       patcher --check-host <base.apk>";

#[derive(Default)]
struct Args {
   out:          Option<PathBuf>,
   merge:        bool,
   swap:         bool,
   check:        bool,
   generate_key: Option<PathBuf>,
   key_alg:      Option<String>,
   key_alias:    Option<String>,
   key_cn:       Option<String>,
   p12:          Option<PathBuf>,
   p12_alias:    Option<String>,
   p12_pass_env: Option<String>,
   p12_pass_in:  bool,
   gate:         Gate,
   package:      Option<String>,
   label:        Option<String>,
   icon:         Option<PathBuf>,
   loader:       Option<PathBuf>,
   libraries:    Vec<PathBuf>,
   plugins:      Vec<PathBuf>,
   gadget:       Option<PathBuf>,
   bootstrap:    Option<PathBuf>,
   scripts:      Vec<PathBuf>,
   apks:         Vec<PathBuf>,
}

impl Args {
   fn parse() -> misstep::Result<Self> {
      let mut parsed = Self::default();
      let mut args = env::args_os().skip(1);
      while let Some(arg) = args.next() {
         let mut value = || args.next().map(PathBuf::from).context(USAGE);
         match arg.to_str() {
            Some("--out") => parsed.out = Some(value()?),
            Some("--merge") => parsed.merge = true,
            Some("--swap") => parsed.swap = true,
            Some("--check-host") => parsed.check = true,
            Some("--generate-key") => parsed.generate_key = Some(value()?),
            Some("--key-alg") => parsed.key_alg = Some(text(value()?)?),
            Some("--key-alias") => parsed.key_alias = Some(text(value()?)?),
            Some("--key-cn") => parsed.key_cn = Some(text(value()?)?),
            Some("--p12") => parsed.p12 = Some(value()?),
            Some("--p12-alias") => parsed.p12_alias = Some(text(value()?)?),
            Some("--p12-pass-env") => parsed.p12_pass_env = Some(text(value()?)?),
            Some("--p12-pass-stdin") => parsed.p12_pass_in = true,
            Some("--stock") => parsed.gate = Gate::Stock,
            Some("--package") => parsed.package = Some(text(value()?)?),
            Some("--label") => parsed.label = Some(text(value()?)?),
            Some("--icon") => parsed.icon = Some(value()?),
            Some("--loader") => parsed.loader = Some(value()?),
            Some("--lib") => parsed.libraries.push(value()?),
            Some("--plugin") => parsed.plugins.push(value()?),
            Some("--frida") => parsed.gadget = Some(value()?),
            Some("--frida-bootstrap") => parsed.bootstrap = Some(value()?),
            Some("--frida-script") => parsed.scripts.push(value()?),
            Some(flag) if flag.starts_with("--") => bail!("unknown flag {flag}\n{USAGE}"),
            _ => parsed.apks.push(PathBuf::from(arg)),
         }
      }
      ensure!(
         !(parsed.p12_pass_env.is_some() && parsed.p12_pass_in),
         "use only one of --p12-pass-env or --p12-pass-stdin\n{USAGE}"
      );
      if parsed.generate_key.is_some() {
         ensure!(
            parsed.apks.is_empty(),
            "--generate-key takes no APK arguments\n{USAGE}"
         );
         ensure!(
            parsed.p12.is_none(),
            "--generate-key cannot be combined with --p12\n{USAGE}"
         );
         return Ok(parsed);
      }
      if parsed.check {
         ensure!(
            parsed.apks.len() == 1,
            "--check-host takes one base APK\n{USAGE}"
         );
         return Ok(parsed);
      }
      ensure!(!parsed.apks.is_empty() && parsed.out.is_some(), "{USAGE}");
      ensure!(
         parsed.merge
            || (parsed.package.is_none() && parsed.label.is_none() && parsed.icon.is_none()),
         "--package, --label and --icon need --merge"
      );
      ensure!(
         !parsed.swap || (parsed.loader.is_some() && parsed.apks.len() == 1 && !parsed.merge),
         "--swap takes --loader and one patched APK\n{USAGE}"
      );
      Ok(parsed)
   }

   #[cfg(feature = "keystore")]
   fn password(&self) -> misstep::Result<zeroize::Zeroizing<String>> {
      if let Some(var) = &self.p12_pass_env {
         return Ok(zeroize::Zeroizing::new(
            env::var(var)
               .with_context(|| format!("reading keystore password from env var {var}"))?,
         ));
      }
      if self.p12_pass_in {
         let mut buf = zeroize::Zeroizing::new(String::new());
         io::stdin()
            .read_to_string(&mut buf)
            .context("reading keystore password from stdin")?;
         let len = buf.trim_end_matches(['\r', '\n']).len();
         buf.truncate(len);
         return Ok(buf);
      }
      Ok(zeroize::Zeroizing::new(String::new()))
   }

   fn credentials(&self) -> misstep::Result<SigningCredentials> {
      #[cfg(feature = "keystore")]
      {
         let Some(path) = &self.p12 else {
            return Ok(SigningCredentials::Sunbird);
         };
         let data = zeroize::Zeroizing::new(read(path)?);
         let password = self.password()?;
         let (credentials, info) = patcher::keystore::load_pkcs12(
            &data,
            &password,
            self.p12_alias.as_deref(),
            Some(now()),
         )?;
         println!(
            "signing with alias {} ({}, SHA-256: {})",
            info.alias, info.algorithm, info.sha256_fingerprint
         );
         Ok(credentials)
      }
      #[cfg(not(feature = "keystore"))]
      {
         ensure!(
            self.p12.is_none(),
            "this build was compiled without the keystore feature"
         );
         Ok(SigningCredentials::Sunbird)
      }
   }

   fn payload(&self) -> misstep::Result<Payload> {
      let runtime = self
         .loader
         .as_ref()
         .map(|loader| -> misstep::Result<Runtime> {
            let mut libraries = vec![Library::new(LOADER, read(loader)?)?];
            for arg in &self.libraries {
               let text = arg.to_str().context("--lib is not UTF-8")?;
               let (name, path) = match text.split_once('=') {
                  Some((name, path)) => (name.to_owned(), Path::new(path)),
                  None => (file_name(arg)?, arg.as_path()),
               };
               libraries.push(Library::new(name, read(path)?)?);
            }
            let mut plugins = BTreeMap::new();
            for path in &self.plugins {
               let name = path
                  .file_stem()
                  .and_then(|stem| stem.to_str())
                  .context("plugin path has no UTF-8 file name")?;
               let plugin = if path.extension().is_some_and(|ext| ext == "wasm") {
                  Bundled::Wasm(read(path)?)
               } else {
                  Bundled::Js(read_text(path)?)
               };
               plugins.insert(name.to_owned(), plugin);
            }
            Ok(Runtime { libraries, plugins })
         })
         .transpose()?;

      let frida = self
         .gadget
         .as_ref()
         .map(|gadget| -> misstep::Result<Frida> {
            let bootstrap = self
               .bootstrap
               .as_ref()
               .context("--frida needs --frida-bootstrap")?;
            let scripts = self
               .scripts
               .iter()
               .map(|path| Ok((file_name(path)?, read_text(path)?)))
               .collect::<misstep::Result<Vec<(String, String)>>>()?;
            let script = patcher::frida::script(&scripts, &read_text(bootstrap)?);
            Ok(Frida::new(read(gadget)?, script)?)
         })
         .transpose()?;
      Ok(Payload {
         runtime,
         frida,
         gate: self.gate,
      })
   }
}

#[cfg(feature = "keystore")]
fn now() -> u64 {
   SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |duration| duration.as_secs())
}

fn text(path: PathBuf) -> misstep::Result<String> {
   path
      .into_os_string()
      .into_string()
      .ok()
      .context("argument is not UTF-8")
}

fn file_name(path: &Path) -> misstep::Result<String> {
   Ok(path
      .file_name()
      .and_then(|name| name.to_str())
      .context("path has no UTF-8 file name")?
      .to_owned())
}

fn read(path: &Path) -> misstep::Result<Vec<u8>> {
   Ok(fs::read(path).with_context(|| format!("reading {}", path.display()))?)
}

fn read_text(path: &Path) -> misstep::Result<String> {
   Ok(fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?)
}

fn main() -> misstep::Result<()> {
   misstep::install_panic_hook();
   let args = Args::parse()?;
   if let Some(path) = &args.generate_key {
      #[cfg(feature = "keystore")]
      {
         let algorithm = match args.key_alg.as_deref() {
            Some(value) => value.parse::<patcher::keystore::KeyAlgorithm>()?,
            None => patcher::keystore::KeyAlgorithm::default(),
         };
         let password = args.password()?;
         let generated = patcher::keystore::generate_pkcs12(
            algorithm,
            &password,
            args.key_alias.as_deref().unwrap_or("sunbird"),
            args.key_cn.as_deref().unwrap_or("Sunbird User"),
            now(),
         )?;
         fs::write(path, &generated.p12)
            .with_context(|| format!("writing {}", path.display()))?;
         println!(
            "wrote {} (alias: {}, {}, SHA-256: {})",
            path.display(),
            generated.info.alias,
            generated.info.algorithm,
            generated.info.sha256_fingerprint
         );
         return Ok(());
      }
      #[cfg(not(feature = "keystore"))]
      {
         let _ = path;
         bail!("this build was compiled without the keystore feature");
      }
   }
   if args.check {
      return check_host(&args.apks[0]);
   }
   let out = args.out.as_deref().context(USAGE)?;
   let credentials = args.credentials()?;
   if args.swap {
      let loader = Library::new(LOADER, read(args.loader.as_deref().context(USAGE)?)?)?;
      let apk = read(&args.apks[0])?;
      save(out, &patcher::swap_loader_with(&apk, &loader, &credentials)?)?;
      println!("wrote {}", out.display());
      return Ok(());
   }
   let prepared = args.payload()?.prepare()?;
   let mut log = |line: &str| println!("{line}");

   if args.merge {
      let package = match &args.package {
         Some(name) => name.parse::<PackageName>()?,
         None => PackageName::default(),
      };
      let icon = match &args.icon {
         Some(path) => Some(Icon::from_png(read(path)?)?),
         None => None,
      };
      let mut apks = args
         .apks
         .iter()
         .map(|path| read(path))
         .collect::<misstep::Result<Vec<Vec<u8>>>>()?;
      let apk = patcher::merge_with(
         &mut apks,
         &prepared,
         &package,
         args.label.as_deref(),
         icon.as_ref(),
         &credentials,
         &mut log,
      )?;
      save(out, &apk)?;
      println!("wrote {}", out.display());
      return Ok(());
   }

   let mut apks = args
      .apks
      .iter()
      .map(|path| Ok((file_name(path)?, read(path)?)))
      .collect::<misstep::Result<Vec<(String, Vec<u8>)>>>()?;
   let signed = patcher::splits_with(&mut apks, &prepared, &credentials, &mut log)?;
   fs::create_dir_all(out)?;
   for (name, apk) in signed {
      save(&out.join(name), &apk)?;
   }
   Ok(())
}

/// Fails unless `apk` numbers every name in [`phoenix_wire::names::all`].
fn check_host(apk: &Path) -> misstep::Result<()> {
   let names = phoenix_wire::names::all();
   let numbers = patcher::host_names(&read(apk)?, &names)?;
   let missing = names
      .iter()
      .zip(&numbers)
      .filter(|(_, number)| number.is_none())
      .map(|(name, _)| *name)
      .collect::<Vec<_>>();
   ensure!(
      missing.is_empty(),
      "{} has no host number for {}",
      apk.display(),
      missing.join(", ")
   );
   println!("{}: all {} host names numbered", apk.display(), names.len());
   Ok(())
}

fn save(path: &Path, apk: &Apk<'_>) -> misstep::Result<()> {
   let mut file =
      BufWriter::new(File::create(path).with_context(|| format!("writing {}", path.display()))?);
   for part in apk.parts() {
      file.write_all(part)?;
   }
   file.flush()?;
   Ok(())
}

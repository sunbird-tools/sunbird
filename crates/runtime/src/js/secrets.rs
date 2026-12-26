//! `phoenix.secrets`, small values in the system's own secret store.

use std::{
   fmt::Write as _,
   sync::atomic::{
      AtomicUsize,
      Ordering,
   },
};

use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
};

use crate::{
   js::background::{
      Settlement,
      in_background,
   },
   platform::{
      Platform,
      SecretError,
   },
   repos::plugin_name,
};

/// The most bytes a value takes, which every store below holds.
const MAX: usize = 1024;

/// Whether every store holds `value`.
pub fn holds(value: &str) -> bool {
   (1..=MAX).contains(&value.len()) && !value.contains('\0')
}

type Kept = Result<Option<String>, SecretError>;

/// How many calls run at once, for all plugins. Each holds a thread, on
/// desktop also a process, for as long as the system waits for the user.
const MOST_RUNNING: usize = 16;
static RUNNING: AtomicUsize = AtomicUsize::new(0);

pub struct Running;

impl Running {
   pub fn start() -> Option<Self> {
      // Dropped again, and so counted back, when there are too many.
      let running = Self;
      (RUNNING.fetch_add(1, Ordering::AcqRel) < MOST_RUNNING).then_some(running)
   }
}

impl Drop for Running {
   fn drop(&mut self) {
      RUNNING.fetch_sub(1, Ordering::AcqRel);
   }
}

/// `plugin` as the stores take it, in paths and command lines. A local plugin
/// is named after its file, which may hold any character.
pub fn owner_of(plugin: &str) -> String {
   plugin.bytes().fold(String::with_capacity(plugin.len()), |mut owner, byte| {
      if byte.is_ascii_alphanumeric() || byte == b'-' {
         owner.push(char::from(byte));
      } else {
         let _ = write!(owner, "_{byte:02x}");
      }
      owner
   })
}

/// `phoenix.secrets`, where each plugin reaches only its own.
pub fn secrets_object<'js>(ctx: &Ctx<'js>, plugin: &str) -> rquickjs::Result<Object<'js>> {
   let secrets = Object::new(ctx.clone())?;
   let owner = plugin.to_owned();
   secrets.set(
      "get",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
         run(&ctx, &owner, name, |platform, plugin, name| platform.secret(plugin, name))
      })?,
   )?;
   let owner = plugin.to_owned();
   secrets.set(
      "set",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String, value: String| {
         if !holds(&value) {
            return Err(Exception::throw_range(
               &ctx,
               &format!("a secret is 1 to {MAX} bytes of text without NUL"),
            ));
         }
         run(&ctx, &owner, name, move |platform, plugin, name| {
            platform.set_secret(plugin, name, Some(&value)).map(|()| None)
         })
      })?,
   )?;
   let owner = plugin.to_owned();
   secrets.set(
      "delete",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, name: String| {
         run(&ctx, &owner, name, |platform, plugin, name| {
            platform.set_secret(plugin, name, None).map(|()| None)
         })
      })?,
   )?;
   Ok(secrets)
}

/// Runs `work` on its own thread, since a store may ask the user to unlock it.
fn run<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   name: String,
   work: impl FnOnce(&dyn Platform, &str, &str) -> Kept + Send + 'static,
) -> rquickjs::Result<rquickjs::Promise<'js>> {
   // Stores take it as it is, like `owner_of` gives the plugin.
   if !plugin_name(&name) {
      return Err(Exception::throw_type(
         ctx,
         "a secret's name is up to 64 letters, digits, - and _",
      ));
   }
   let running = Running::start()
      .ok_or_else(|| Exception::throw_message(ctx, "too many secrets calls at once"))?;
   let owner = owner_of(plugin);
   in_background(ctx, plugin, move || {
      let _running = running;
      Settlement::Secret(
         crate::platform()
            .ok_or(SecretError::NotOnThisPlatform)
            .and_then(|platform| work(platform, &owner, &name)),
      )
   })
}

#[cfg(test)]
mod tests {
   use phoenix_sigs::registry::GatewayRegistry;
   use rquickjs::Function;

   use super::*;
   use crate::js::Engine;

   #[test]
   fn takes_only_names_and_values_every_store_holds() {
      let engine = Engine::new(&GatewayRegistry::default()).unwrap();
      engine.with(|ctx| {
         let secrets = secrets_object(&ctx, "a.plugin").unwrap();
         let throws = |code: &str| {
            let check = format!("(s) => {{ try {{ {code}; return false }} catch {{ return true }} }}");
            let check = ctx.eval::<Function<'_>, _>(check).unwrap();
            check.call::<_, bool>((secrets.clone(),)).unwrap()
         };
         assert!(!throws("s.set('code', 'x'.repeat(1024))"));
         for code in [
            "s.set('code', 'x'.repeat(1025))",
            "s.set('code', '')",
            "s.set('code', 'a\\0b')",
            "s.set('a \"b', 'x')",
            "s.get('../code')",
            "s.delete('')",
         ] {
            assert!(throws(code), "{code}");
         }
      });
   }

   #[test]
   fn plugins_keep_apart_under_safe_names() {
      assert_eq!(owner_of("quick-notes"), "quick-notes");
      assert_eq!(owner_of("my.plugin"), "my_2eplugin");
      assert_ne!(owner_of("my_2eplugin"), owner_of("my.plugin"));
      assert_eq!(owner_of("../a \"b"), "_2e_2e_2fa_20_22b");
   }
}

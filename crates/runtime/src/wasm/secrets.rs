//! Small values in the system's own secret store, the ones `phoenix.secrets`
//! gives JS plugins.

use wasmtime::component::{
   Accessor,
   HasSelf,
};

use super::{
   Guest,
   bindings::sunbird::plugin::secrets::{
      self,
      SecretError as Error,
   },
   imports::owner,
   session::off_thread,
};
use crate::{
   js::secrets::{
      Running,
      holds,
      owner_of,
   },
   platform::{
      Platform,
      SecretError,
   },
   repos::plugin_name,
};

impl secrets::Host for Guest {}

impl<T: Send> secrets::HostWithStore<T> for HasSelf<Guest> {
   async fn get(accessor: &Accessor<T, Self>, name: String) -> Result<Option<String>, Error> {
      ask(accessor, name, |platform, plugin, name| platform.secret(plugin, name)).await
   }

   async fn set(accessor: &Accessor<T, Self>, name: String, value: String) -> Result<(), Error> {
      if !holds(&value) {
         return Err(Error::BadValue);
      }
      ask(accessor, name, move |platform, plugin, name| {
         platform.set_secret(plugin, name, Some(&value))
      })
      .await
   }

   async fn delete(accessor: &Accessor<T, Self>, name: String) -> Result<(), Error> {
      ask(accessor, name, |platform, plugin, name| platform.set_secret(plugin, name, None)).await
   }
}

/// Runs `work` off the plugin's thread, since a store may ask the user to
/// unlock it.
async fn ask<T: Send, R: Send + 'static>(
   accessor: &Accessor<T, HasSelf<Guest>>,
   name: String,
   work: impl FnOnce(&dyn Platform, &str, &str) -> Result<R, SecretError> + Send + 'static,
) -> Result<R, Error> {
   if !plugin_name(&name) {
      return Err(Error::BadName);
   }
   // Discord would stand still for as long as the user takes to unlock it.
   if accessor.with(|mut access| access.get().blocking) {
      return Err(Error::Refused);
   }
   let running = Running::start().ok_or(Error::Busy)?;
   let plugin = owner(accessor);
   let platform = crate::platform().ok_or(Error::NotOnThisPlatform)?;
   let kept = owner_of(&plugin.name);
   let done = off_thread(&plugin, move || {
      let _running = running;
      work(platform, &kept, &name)
   })
   .await
   .ok_or(Error::Refused)?;
   done.map_err(|err| match err {
      SecretError::NotOnThisPlatform => Error::NotOnThisPlatform,
      SecretError::Failed(why) => {
         log::warn!("[{}] secrets: {why}", plugin.name);
         Error::Refused
      },
   })
}

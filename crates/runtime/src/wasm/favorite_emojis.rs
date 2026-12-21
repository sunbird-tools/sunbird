//! `ui.set-favorite-emojis`: emoji plugins put first in the message box's `:`
//! autocomplete.

use wasmtime::component::Resource;

use crate::{
   WasmFavoriteEmojis,
   wasm::{
      Guest,
      bindings::sunbird::plugin::ui,
      imports::{
         next_id,
         refusal,
      },
   },
};

/// A plugin's favorite emoji, taken down when dropped.
pub struct FavoriteEmojis(u64);

impl Drop for FavoriteEmojis {
   fn drop(&mut self) {
      if let Some(platform) = crate::platform() {
         platform.favorite_emojis_removed(self.0);
      }
   }
}

impl ui::HostFavoriteEmojis for Guest {
   fn drop(&mut self, held: Resource<FavoriteEmojis>) -> wasmtime::Result<()> {
      self.table.delete(held)?;
      Ok(())
   }
}

impl Guest {
   pub(crate) fn set_favorite_emojis(
      &mut self,
      emojis: Vec<String>,
   ) -> Result<Resource<FavoriteEmojis>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      if emojis.len() > 1024
         || emojis
            .iter()
            .any(|emoji| emoji.is_empty() || emoji.len() > 256)
      {
         return Err(ui::UiError::Refused);
      }
      let id = next_id();
      let favorites = WasmFavoriteEmojis {
         id,
         plugin: self.plugin.name.clone(),
         emojis,
      };
      platform.favorite_emojis_set(favorites).map_err(refusal)?;
      self
         .table
         .push(FavoriteEmojis(id))
         .map_err(|_| ui::UiError::Failed)
   }
}

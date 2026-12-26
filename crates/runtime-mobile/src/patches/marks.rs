//! The marks a new message leaves on its channel and the row it is saved in,
//! hooked so one only this device has leaves none ([`phoenix_runtime::marks`]).

use phoenix_sigs::locate::marks;

pub fn install() {
   let Some(state) = phoenix_runtime::state() else {
      return;
   };
   let found = crate::located::get("channel_marks", &state.image, true, |ix| {
      let handler = phoenix_runtime::gateway::original_handler("MESSAGE_CREATE")
         .ok_or("no MESSAGE_CREATE handler")?;
      marks::marks(ix, handler)
   });
   match found {
      // SAFETY: `found` is of the running client, and `attach` returns the
      // trampoline, which stays since dropping a hook leaves it in place.
      Ok(found) => unsafe { phoenix_runtime::marks::install(found, super::attach) },
      Err(err) => log::warn!("channel marks: {err}, messages can't be previewed"),
   }
   match crate::located::get("saved_message_row", &state.image, true, marks::row) {
      // SAFETY: as above.
      Ok(found) => unsafe { phoenix_runtime::marks::install_row(found, super::attach) },
      Err(err) => log::warn!("saved messages: {err}, messages can't be previewed"),
   }
}

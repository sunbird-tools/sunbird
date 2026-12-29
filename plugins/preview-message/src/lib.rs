use std::cell::{
   Cell,
   RefCell,
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   host::current_user,
   messages::{
      LocalMessage,
      PreviewError,
      composer_draft_in,
      composer_visible,
      sent_as,
      show_local,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      mount,
      toast,
   },
};
use sunbird_sdk::Slot;

// A speech bubble with an eye cut out of it, filling the chat bar's 20px box.
const GLYPH: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" "##,
   r##"fill-rule="evenodd" d=""##,
   "M4 3h16a2.5 2.5 0 0 1 2.5 2.5v10A2.5 2.5 0 0 1 20 18h-7.1l-4.7 3.6A.75.75 0 0 1 7 21v-3H4a2.5 ",
   "2.5 0 0 1-2.5-2.5v-10A2.5 2.5 0 0 1 4 3Z",
   "M12 6.25c-3.1 0-5.5 2-6.5 4.25 1 2.25 3.4 4.25 6.5 4.25s5.5-2 6.5-4.25c-1-2.25-3.4-4.25-6.5-4.25Z",
   "M12 12.75a2.25 2.25 0 1 0 0-4.5 2.25 2.25 0 0 0 0 4.5Z",
   r##""/></svg>"##,
);

thread_local! {
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static PRESS: Cell<u64> = const { Cell::new(0) };
   static PREVIEW: RefCell<Option<LocalMessage>> = const { RefCell::new(None) };
}

/// Shows `text` as a made-up bot's message, for builds where Discord would hear
/// of one of the user's own. A bot's never counts as read by them. `current`
/// says whether the press still counts, which slow hooks can outlast.
async fn as_a_bot(
   place: Place,
   text: String,
   current: impl Fn() -> bool,
) -> Result<LocalMessage, PreviewError> {
   if !current() {
      return Err(PreviewError::Unavailable);
   }
   let sent = sent_as(place, text).await.ok_or(PreviewError::KeptBack)?;
   if !current() {
      return Err(PreviewError::Unavailable);
   }
   show_local(place, &sent, "Preview").ok_or(PreviewError::Unavailable)
}

struct PreviewMessage;

#[sunbird_sdk::plugin(
   grants: [messages],
   description: "Adds a button that shows how the message you are typing will look, as your other plugins would send it",
   version: "1.1.0",
   min_sunbird: "2026.12.27.1930",
   author: "DarkPhilosophy",
)]
impl Plugin for PreviewMessage {
   async fn init() -> Result<(), String> {
      let button = Node::create(
         0,
         &Component::Button(Button {
            label:    "Preview message".to_owned(),
            icon:     Some(Icon::Svg(GLYPH.to_owned())),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      )?;
      let mounted = mount(Slot::ComposerActions.name(), &button)
         .map_err(|err| format!("no composer button: {}", err.name()))?;
      BUTTON.set(Some((button, mounted)));
      Ok(())
   }

   async fn ui_event(_tag: u32, event: Event, place: Place) {
      if !matches!(event, Event::Press) {
         return;
      }
      let user = current_user();
      let press = PRESS.get().wrapping_add(1);
      PRESS.set(press);
      drop(PREVIEW.take());
      let Some(draft) = place.channel.and_then(composer_draft_in) else {
         toast("No message box to preview");
         return;
      };
      if draft.text().trim().is_empty() {
         toast(match draft.has_files() {
            Some(true) => "Files can't be previewed",
            Some(false) => "Nothing to preview yet",
            None => "No text to preview, and files can't be",
         });
         return;
      }
      let visible = || place.channel.is_some_and(composer_visible);
      if !visible() {
         toast("Could not confirm the message box is still open");
         return;
      }
      let current = || PRESS.get() == press && current_user() == user && visible();
      // The draft keeps its own channel and account, whatever is open by then.
      let preview = match draft.preview().await {
         Err(PreviewError::Unavailable) => as_a_bot(place, draft.text(), current).await,
         preview => preview,
      };
      // Slow hooks can finish after a newer press, which has its own preview.
      if PRESS.get() != press {
         return;
      }
      match preview {
         Ok(message) => {
            PREVIEW.set(Some(message));
            match draft.has_files() {
               Some(true) => toast("Previewed without your files"),
               Some(false) => {},
               None => toast("Any files you added aren't in the preview"),
            }
         },
         Err(PreviewError::KeptBack) => {
            toast("A plugin would keep this message from being sent");
         },
         Err(PreviewError::NoMessage) => {
            toast(if draft.text().trim_start().starts_with('/') {
               "Commands can't be previewed"
            } else {
               "Can't preview this, it wouldn't be sent as a message"
            });
         },
         Err(PreviewError::Unavailable) => toast("Could not preview here"),
      }
   }
}

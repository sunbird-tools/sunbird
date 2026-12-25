use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashMap,
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   entities::Message,
   host::{
      now,
      running_on,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   types::{
      Icon,
      Place,
      Platform,
   },
   ui::{
      Action,
      Align,
      Button,
      ButtonStyle,
      Choice,
      Component,
      Decorator,
      Dialog,
      DialogSize,
      Input,
      InputStyle,
      MessageAction,
      Mounted,
      Node,
      Piece,
      Rendered,
      Space,
      Stack,
      Text,
      TextStyle,
      add_message_action,
      current_place,
      decorate,
      mount,
      open_dialog,
      toast,
   },
};
use sunbird_sdk::{
   Decoration,
   Slot,
};

use crate::{
   blob_to_stream,
   decrypt_steg,
   embed_stream_at,
   escape_markup,
   has_secret,
   seal_secret,
};

const max_content: usize = 2000;
const password_key: &str = "password";
const lock_svg: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z"/></svg>"#;
const paper_lock: &str = "PaperLock";

const composer_button: u32 = 0;
const message_action: u32 = 1;
const reveal: u32 = 2;
const compose_root: u32 = 3;
const compose_cover: u32 = 4;
const compose_secret: u32 = 5;
const compose_password: u32 = 6;
const compose_send: u32 = 7;
const compose_close: u32 = 8;
const unlock_root: u32 = 9;
const unlock_password: u32 = 10;
const unlock_send: u32 = 11;
const unlock_cancel: u32 = 12;

thread_local! {
   static held: RefCell<Option<Held>> = const { RefCell::new(None) };
   static dialog: RefCell<Option<Active>> = const { RefCell::new(None) };
   static revealed: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
   static active_channel: Cell<Option<u64>> = const { Cell::new(None) };
   static seed: Cell<u64> = const { Cell::new(0) };
   static dialog_epoch: Cell<u64> = const { Cell::new(0) };
}

struct Held {
   _button: Mounted,
   _action: Action,
   _reveal: Decorator,
}

struct Compose {
   _mounted: Mounted,
   cover:    String,
   secret:   String,
   password: String,
}

struct Unlock {
   _mounted: Mounted,
   message:  u64,
   content:  String,
   password: String,
}

enum ActiveKind {
   Compose(Compose),
   Unlock(Unlock),
}

struct Active {
   epoch: u64,
   kind:  ActiveKind,
}

impl Active {
   fn matches(&self, epoch: u64) -> bool {
      self.epoch == epoch
   }
}

fn is_desktop() -> bool {
   matches!(
      running_on(),
      Platform::Windows | Platform::Linux | Platform::Macos
   )
}

fn next_epoch() -> u64 {
   dialog_epoch.with(|counter| {
      let next = counter.get().wrapping_add(1);
      counter.set(next);
      next
   })
}

fn close_epoch(epoch: u64) {
   dialog.with_borrow_mut(|current| {
      if current.as_ref().is_some_and(|active| active.matches(epoch)) {
         *current = None;
      }
   });
}

fn composer_icon() -> Icon {
   if is_desktop() {
      Icon::Svg(lock_svg.to_owned())
   } else {
      Icon::Mana(paper_lock.to_owned())
   }
}

fn text(value: &str, style: TextStyle) -> Component {
   Component::Text(Text {
      value: value.to_owned(),
      style,
      color: None,
   })
}

fn input(tag: u32, initial: &str, multiline: bool) -> Result<Node, String> {
   Node::create(
      tag,
      &Component::Input(Input {
         initial: initial.to_owned(),
         placeholder: String::new(),
         style: InputStyle::Plain,
         multiline,
      }),
   )
   .map_err(String::from)
}

fn column(gap: Space) -> Stack {
   Stack {
      gap,
      align: Align::Stretch,
      wrap: false,
   }
}

fn footer_buttons(tag: u32, buttons: &[(u32, &str, ButtonStyle)]) -> Result<Node, String> {
   let footer = Node::create(
      tag,
      &Component::Row(Stack {
         gap:   Space::Sm,
         align: Align::Center,
         wrap:  false,
      }),
   )?;
   for &(tag, label, style) in buttons {
      let button = Node::create(
         tag,
         &Component::Button(Button {
            label: label.to_owned(),
            icon: None,
            style,
            active: false,
            disabled: false,
         }),
      )?;
      footer.insert(&button, None);
   }
   Ok(footer)
}

fn field(
   root: &Node,
   tag: u32,
   title: &str,
   description: &str,
   initial: &str,
   multiline: bool,
) -> Result<(), String> {
   root.insert(
      &Node::create(compose_root, &text(title, TextStyle::Label))?,
      None,
   );
   root.insert(
      &Node::create(compose_root, &text(description, TextStyle::Muted))?,
      None,
   );
   root.insert(&input(tag, initial, multiline)?, None);
   Ok(())
}

fn stored_password() -> String {
   storage::get(password_key)
      .and_then(|json| Value::parse(&json).and_then(|value| value.text()))
      .unwrap_or_default()
}

fn save_password(password: &str) {
   if password.is_empty() {
      return;
   }
   if let Err(err) = storage::set(password_key, &password.to_json()) {
      write(Level::Warn, &format!("saving: {}", err.name()));
   }
}

fn open_compose() -> Result<(), String> {
   let password = stored_password();
   let root = Node::create(compose_root, &Component::Column(column(Space::Sm)))?;
   root.insert(
      &Node::create(
         compose_root,
         &text(
            "Everyone sees the cover message. No one can see the secret message unless \
             they have the correct password to it.",
            TextStyle::Body,
         ),
      )?,
      None,
   );
   field(
      &root,
      compose_cover,
      "Cover Message",
      "This is what everyone else without the password sees",
      "",
      false,
   )?;
   field(
      &root,
      compose_secret,
      "Secret Message",
      "The hidden message that people with the password and the plugin can see",
      "",
      true,
   )?;
   field(
      &root,
      compose_password,
      "Password",
      "Saved automatically for next use",
      &password,
      false,
   )?;

   let footer = footer_buttons(compose_root, &[
      (compose_send, "Send", ButtonStyle::Primary),
      (compose_close, "Exit", ButtonStyle::Secondary),
   ])?;
   let mounted = open_dialog(
      &Dialog {
         title:    "Secret Messages".to_owned(),
         subtitle: None,
         size:     DialogSize::Medium,
      },
      &root,
      Some(&footer),
   )?;
   let epoch = next_epoch();
   dialog.set(Some(Active {
      epoch,
      kind: ActiveKind::Compose(Compose {
         _mounted: mounted,
         cover: String::new(),
         secret: String::new(),
         password,
      }),
   }));
   Ok(())
}

fn open_unlock(message: u64, content: &str) -> Result<(), String> {
   let root = Node::create(unlock_root, &Component::Column(column(Space::Sm)))?;
   root.insert(
      &Node::create(
         unlock_root,
         &text("Enter the password for this secret message", TextStyle::Body),
      )?,
      None,
   );
   root.insert(
      &Node::create(unlock_root, &text("Password:", TextStyle::Label))?,
      None,
   );
   root.insert(&input(unlock_password, "", false)?, None);
   let footer = footer_buttons(unlock_root, &[
      (unlock_send, "Unlock", ButtonStyle::Primary),
      (unlock_cancel, "Cancel", ButtonStyle::Secondary),
   ])?;
   let mounted = open_dialog(
      &Dialog {
         title:    "Secret Message:".to_owned(),
         subtitle: None,
         size:     DialogSize::Medium,
      },
      &root,
      Some(&footer),
   )?;
   let epoch = next_epoch();
   dialog.set(Some(Active {
      epoch,
      kind: ActiveKind::Unlock(Unlock {
         _mounted: mounted,
         message,
         content: content.to_owned(),
         password: String::new(),
      }),
   }));
   Ok(())
}

struct ComposeValues {
   epoch:    u64,
   cover:    String,
   secret:   String,
   password: String,
}

struct UnlockValues {
   epoch:    u64,
   message:  u64,
   content:  String,
   password: String,
}

fn compose_values() -> Option<ComposeValues> {
   dialog.with_borrow(|current| {
      match current {
         Some(Active {
            kind: ActiveKind::Compose(compose),
            epoch,
         }) => {
            Some(ComposeValues {
               epoch:    *epoch,
               cover:    compose.cover.clone(),
               secret:   compose.secret.clone(),
               password: compose.password.clone(),
            })
         },
         _ => None,
      }
   })
}

fn unlock_values() -> Option<UnlockValues> {
   dialog.with_borrow(|current| {
      match current {
         Some(Active {
            kind: ActiveKind::Unlock(unlock),
            epoch,
         }) => {
            Some(UnlockValues {
               epoch:    *epoch,
               message:  unlock.message,
               content:  unlock.content.clone(),
               password: unlock.password.clone(),
            })
         },
         _ => None,
      }
   })
}

fn update_compose(tag: u32, value: &str) {
   dialog.with_borrow_mut(|current| {
      let Some(Active {
         kind: ActiveKind::Compose(compose),
         ..
      }) = current.as_mut()
      else {
         return;
      };
      match tag {
         compose_cover => compose.cover = value.to_owned(),
         compose_secret => compose.secret = value.to_owned(),
         compose_password => {
            compose.password = value.to_owned();
            if !value.is_empty() {
               save_password(value);
            }
         },
         _ => {},
      }
   });
}

fn update_unlock(value: &str) {
   dialog.with_borrow_mut(|current| {
      let Some(Active {
         kind: ActiveKind::Unlock(unlock),
         ..
      }) = current.as_mut()
      else {
         return;
      };
      unlock.password = value.to_owned();
   });
}

async fn send_compose(values: ComposeValues) {
   if values.cover.is_empty() {
      toast("Write a cover message first");
      return;
   }
   if values.secret.is_empty() {
      toast("Write a secret message first");
      return;
   }
   if values.password.is_empty() {
      toast("Set a password first");
      return;
   }
   let channel = active_channel.get().or_else(|| current_place().channel);
   let Some(channel) = channel else {
      toast("Error identifying channel, try again");
      return;
   };
   let content = encrypt_secret(&values.cover, &values.secret, &values.password);
   if content.encode_utf16().count() > max_content {
      toast("Too long: the secret + cover message exceeds 2000 characters");
      return;
   }
   save_password(&values.password);
   let body = format!("{{\"content\":{}}}", content.to_json());
   let request = Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/messages"),
      body:   Some(body),
   };
   match send(request).await {
      Ok(response) if (200..300).contains(&response.status) => {
         close_epoch(values.epoch);
         toast("Secret message sent");
      },
      Ok(response) => {
         toast(&format!("Send failed with status {}", response.status));
      },
      Err(_) => toast("Send failed"),
   }
}

fn unlock_from_dialog(values: UnlockValues) {
   if values.password.is_empty() {
      toast("Enter the password");
      return;
   }
   let Some(plain) = decrypt_steg(&values.content, &values.password) else {
      toast("Wrong password");
      return;
   };
   revealed.with_borrow_mut(|map| {
      map.insert(values.message, plain);
   });
   close_epoch(values.epoch);
   held.with_borrow(|current| {
      if let Some(holder) = current {
         holder._reveal.invalidate(Some(values.message));
      }
   });
}

fn reveal_text(plain: &str) -> String {
   if is_desktop() {
      format!("# Secret Message\n>>> {}", escape_markup(plain))
   } else {
      format!("\u{1F512} {plain}")
   }
}

fn next_random() -> u64 {
   seed.with(|cell| {
      let mut state = cell.get();
      if state == 0 {
         let mut mixed = now().wrapping_add(0x9E37_79B9_7F4A_7C15);
         mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
         mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
         state = (mixed ^ (mixed >> 31)) | 1;
      }
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      cell.set(state);
      state
   })
}

fn random_nonce() -> [u8; 12] {
   let mut nonce = [0u8; 12];
   let first = next_random();
   nonce[..8].copy_from_slice(&first.to_le_bytes());
   let second = next_random();
   nonce[8..].copy_from_slice(&second.to_le_bytes()[..4]);
   nonce
}

fn embed_stream(cover: &str, stream: &str) -> String {
   let words = cover.split(' ').count();
   let index = if words >= 2 {
      let bound = u64::try_from(words - 1).unwrap_or(u64::MAX);
      usize::try_from(next_random() % bound).unwrap_or_default()
   } else {
      0
   };
   embed_stream_at(cover, stream, index)
}

fn encrypt_secret(cover: &str, secret: &str, password: &str) -> String {
   let blob = seal_secret(secret, password, random_nonce());
   let stream = blob_to_stream(&blob);
   embed_stream(cover, &stream)
}

struct SecretMessages;

#[sunbird_sdk::plugin(
   grants: [discord_write],
   description: "Send secret messages that can only be viewed by people with a password to your message",
   version: "1.0.0",
   author: "StillAdum",
)]
impl Plugin for SecretMessages {
   async fn init() -> Result<(), String> {
      let button = Node::create(
         composer_button,
         &Component::Button(Button {
            label:    "Secret Messages".to_owned(),
            icon:     Some(composer_icon()),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      )?;
      let button = mount(Slot::ComposerActions.name(), &button)?;
      let action = add_message_action(message_action, &MessageAction {
         row:         Choice {
            label:  "Secret Message".to_owned(),
            icon:   Some(Icon::Mana(paper_lock.to_owned())),
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      })?;
      let decorator = decorate(reveal, Decoration::MessageContentMarkup.name(), 0)?;
      held.set(Some(Held {
         _button: button,
         _action: action,
         _reveal: decorator,
      }));
      Ok(())
   }

   async fn ui_event(tag: u32, event: Event, place: Place) {
      match event {
         Event::Press if tag == composer_button => {
            active_channel.set(place.channel);
            if let Err(err) = open_compose() {
               toast(&format!("Could not open Secret Messages: {err}"));
            }
         },
         Event::Input(value)
            if matches!(tag, compose_cover | compose_secret | compose_password) =>
         {
            update_compose(tag, &value);
         },
         Event::Input(value) if tag == unlock_password => update_unlock(&value),
         Event::Press if tag == compose_send => {
            if let Some(values) = compose_values() {
               send_compose(values).await;
            }
         },
         Event::Press if tag == compose_close => {
            if let Some(values) = compose_values() {
               save_password(&values.password);
            }
            dialog.take();
         },
         Event::Press if tag == unlock_send => {
            if let Some(values) = unlock_values() {
               unlock_from_dialog(values);
            }
         },
         Event::Press if tag == unlock_cancel => {
            dialog.take();
         },
         Event::Dismissed if matches!(tag, compose_root | unlock_root) => {
            dialog.take();
         },
         _ => {},
      }
   }

   fn render(tag: u32, id: u64) -> Option<Rendered> {
      if tag != reveal {
         return None;
      }
      let plain = revealed.with_borrow(|map| map.get(&id).cloned())?;
      Some(Rendered {
         pieces: vec![Piece {
            text:  reveal_text(&plain),
            color: None,
            icons: Vec::new(),
         }],
         tint:   None,
      })
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      let Some(id) = message.id() else {
         toast("No secret in this message");
         return;
      };
      let content = message.content().unwrap_or_default();
      if !has_secret(&content) {
         toast("No secret in this message");
         return;
      }
      if let Err(err) = open_unlock(id, &content) {
         toast(&format!("Could not open the dialog: {err}"));
      }
   }

   async fn account_switched(_user: u64) {
      revealed.with_borrow_mut(HashMap::clear);
      active_channel.set(None);
      held.with_borrow(|current| {
         if let Some(holder) = current {
            holder._reveal.invalidate(None);
         }
      });
   }
}

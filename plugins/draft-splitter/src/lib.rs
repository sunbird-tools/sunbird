mod split;

use std::{
   cell::{
      Cell,
      RefCell,
   },
   future::poll_fn,
   task::{
      Poll,
      Waker,
   },
};

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   host::{
      current_user,
      defer,
      now,
      sleep,
   },
   messages::{
      composer_text_in,
      composer_visible,
      insert_composer_in_if_empty,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Align,
      Button,
      ButtonStyle,
      Component,
      Dialog,
      DialogSize,
      Input,
      InputStyle,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      current_place,
      mount,
      open_dialog,
      toast,
   },
};
use sunbird_sdk::Slot;

const GLYPH: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" "##,
   r##"d="M3 3h18v3H3zm0 5h12v2H3zm0 6h18v3H3zm0 5h12v2H3z"/></svg>"##,
);

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Composer,
   Dialog,
   Draft,
   Preview,
   Edit,
   Previous,
   Next,
   Insert,
   Keep,
   Discard,
}

// A press can already be queued when Next replaces the Insert button.
impl Hook {
   fn tag(self) -> u32 {
      let offset = if self == Self::Composer {
         0
      } else {
         REVISION.get()
      };
      offset + u32::from(self)
   }
}

struct Page {
   _mounted: Mounted,
   dialog:   u32,
   revision: u32,
   root:     Node,
   footer:   Node,
   content:  Node,
   actions:  Node,
   waiter:   Option<Waker>,
}

// The composer press owns the input identity until it returns. Wake it on
// every exit, including dismissal, account changes and expiry.
impl Drop for Page {
   fn drop(&mut self) {
      if let Some(waiter) = self.waiter.take() {
         waiter.wake();
      }
   }
}

enum View {
   Open(Page),
   Insert,
   Retained,
}

struct Draft {
   id:       u64,
   user:     u64,
   channel:  u64,
   updated:  u64,
   text:     String,
   parts:    Vec<String>,
   index:    usize,
   occupied: bool,
   view:     View,
}

thread_local! {
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
   static DRAFT: RefCell<Option<Draft>> = const { RefCell::new(None) };
   static PRESS: Cell<u64> = const { Cell::new(0) };
   static REVISION: Cell<u32> = const { Cell::new(0) };
}

fn group(row: bool) -> Result<Node, UiError> {
   let layout = Stack {
      gap:   Space::Sm,
      align: if row { Align::Center } else { Align::Stretch },
      wrap:  row,
   };
   Node::create(
      Hook::Dialog.tag(),
      &if row {
         Component::Row(layout)
      } else {
         Component::Column(layout)
      },
   )
}

fn label(value: String, style: TextStyle) -> Result<Node, UiError> {
   Node::create(
      Hook::Dialog.tag(),
      &Component::Text(Text {
         value,
         style,
         color: None,
      }),
   )
}

fn button(tag: Hook, label: &str, style: ButtonStyle) -> Result<Node, UiError> {
   Node::create(
      tag.tag(),
      &Component::Button(Button {
         label: label.to_owned(),
         icon: (tag == Hook::Composer).then(|| Icon::Svg(GLYPH.to_owned())),
         style,
         active: false,
         disabled: false,
      }),
   )
}

impl Draft {
   fn current(&self, channel: Option<u64>) -> bool {
      channel == Some(self.channel)
         && current_user() == Some(self.user)
         && now().abs_diff(self.updated) < 600_000
   }

   fn controls(&self) -> Result<(Node, Node), UiError> {
      let content = group(false)?;
      let actions = group(true)?;
      let action = |tag, label: &str, style| {
         actions.insert(&button(tag, label, style)?, None);
         Ok::<_, UiError>(())
      };
      if self.parts.is_empty() {
         content.insert(
            &Node::create(
               Hook::Draft.tag(),
               &Component::Input(Input {
                  initial:     self.text.clone(),
                  placeholder: "Type or paste a draft (up to 32 KiB)".to_owned(),
                  style:       InputStyle::Plain,
                  multiline:   true,
               }),
            )?,
            None,
         );
         action(Hook::Discard, "Discard", ButtonStyle::Secondary)?;
         action(Hook::Preview, "Review parts", ButtonStyle::Primary)?;
      } else {
         let part = self.parts.get(self.index).ok_or(UiError::Invalid)?;
         let number = self.index + 1;
         let count = self.parts.len();
         let units = part.encode_utf16().count();
         let position = format!("Part {number} of {count} · {units} / {}", split::LIMIT);
         content.insert(&label(position, TextStyle::Muted)?, None);
         content.insert(&label(part.clone(), TextStyle::Body)?, None);
         action(Hook::Edit, "Edit draft", ButtonStyle::Secondary)?;
         if self.index > 0 {
            action(Hook::Previous, "Previous", ButtonStyle::Secondary)?;
         }
         if number < count {
            action(Hook::Next, "Next", ButtonStyle::Secondary)?;
         }
         if self.occupied {
            content.insert(
               &label(
                  "Keep this draft and reopen it when the message box is empty.".to_owned(),
                  TextStyle::Muted,
               )?,
               None,
            );
            action(Hook::Keep, "Keep draft", ButtonStyle::Primary)?;
         } else {
            action(
               Hook::Insert,
               &format!("Insert part {number}"),
               ButtonStyle::Primary,
            )?;
         }
      }
      Ok((content, actions))
   }

   fn draw(&mut self) -> Result<(), UiError> {
      // Reserve all control tags, through the last Hook.
      let width = u32::from(Hook::Discard) + 1;
      let revision = REVISION
         .get()
         .checked_add(width)
         .filter(|&n| n <= u32::MAX - width)
         .ok_or(UiError::Failed)?;
      REVISION.set(revision);
      let (content, actions) = self.controls()?;
      if let View::Open(page) = &mut self.view {
         page.revision = revision;
         page.root.remove(&page.content);
         page.footer.remove(&page.actions);
         page.root.insert(&content, None);
         page.footer.insert(&actions, None);
         page.content = content;
         page.actions = actions;
      } else {
         let root = group(false)?;
         let footer = group(true)?;
         root.insert(&content, None);
         footer.insert(&actions, None);
         let dialog = Dialog {
            title:    "Split draft".to_owned(),
            subtitle: Some(
               "Nothing is sent. Close to discard. Unencrypted drafts expire after 10 idle \
                minutes."
                  .to_owned(),
            ),
            size:     DialogSize::Medium,
         };
         self.view = View::Open(Page {
            _mounted: open_dialog(&dialog, &root, Some(&footer))?,
            dialog: Hook::Dialog.tag(),
            revision,
            root,
            footer,
            content,
            actions,
            waiter: None,
         });
      }
      Ok(())
   }

   fn event(&mut self, tag: Hook, event: Event) -> Result<(), String> {
      self.updated = now();
      match (tag, event) {
         (Hook::Draft, Event::Input(text)) if self.parts.is_empty() => {
            self.text = text;
            return Ok(());
         },
         (Hook::Preview, Event::Press) if self.parts.is_empty() => {
            self.parts = split::split(&self.text)?;
            self.index = 0;
         },
         (Hook::Edit, Event::Press) => self.parts.clear(),
         (Hook::Previous, Event::Press) if self.index > 0 => self.index -= 1,
         (Hook::Next, Event::Press) if self.index + 1 < self.parts.len() => self.index += 1,
         (Hook::Insert, Event::Press) if !self.occupied && !self.parts.is_empty() => {
            self.view = View::Insert;
            return Ok(());
         },
         (Hook::Keep, Event::Press) if self.occupied => {
            self.view = View::Retained;
            return Ok(());
         },
         _ => return Ok(()),
      }
      if let Err(err) = self.draw() {
         // Don't leave controls for a different part active after a failed
         // redraw.
         self.view = View::Retained;
         return Err(err.into());
      }
      Ok(())
   }
}

fn check(channel: Option<u64>) -> bool {
   if DRAFT.with_borrow(|draft| draft.as_ref().is_some_and(|draft| !draft.current(channel))) {
      DRAFT.set(None);
      toast("Local draft expired or the account or channel changed.");
      return false;
   }
   true
}

async fn press(channel: Option<u64>) -> Result<(), String> {
   if DRAFT.with_borrow(|draft| {
      draft
         .as_ref()
         .is_some_and(|d| !matches!(d.view, View::Retained))
   }) {
      return Ok(());
   }
   let channel = channel
      .filter(|&id| id != 0)
      .ok_or("Open a message box first.")?;
   let user = current_user()
      .filter(|&id| id != 0)
      .ok_or("Can't confirm the active account.")?;
   if current_place().channel != Some(channel) || !composer_visible(channel) {
      return Err("Can't confirm the active message box.".to_owned());
   }
   let text = composer_text_in(channel).ok_or("Can't read this message box.")?;
   if current_user() != Some(user) {
      DRAFT.set(None);
      return Err("The active account changed.".to_owned());
   }
   let id = PRESS.get().wrapping_add(1);
   PRESS.set(id);
   DRAFT.with_borrow_mut(|state| {
      let occupied = !text.is_empty();
      let draft = state.get_or_insert_with(|| {
         Draft {
            id,
            user,
            channel,
            updated: now(),
            text,
            parts: Vec::new(),
            index: 0,
            occupied,
            view: View::Retained,
         }
      });
      draft.occupied = occupied;
      draft.id = id;
      draft.updated = now();
      defer(Hook::Dialog.into(), id);
      draft.draw()
   })?;
   let insert = poll_fn(|cx| {
      DRAFT.with_borrow_mut(|state| {
         let Some(draft) = state.as_mut().filter(|draft| draft.id == id) else {
            return Poll::Ready(false);
         };
         match &mut draft.view {
            View::Open(page) => {
               page.waiter = Some(cx.waker().clone());
               Poll::Pending
            },
            View::Insert => Poll::Ready(true),
            View::Retained => Poll::Ready(false),
         }
      })
   })
   .await;
   if !insert || !check(current_place().channel) {
      return Ok(());
   }
   DRAFT.with_borrow_mut(|state| {
      let Some(draft) = state.as_mut().filter(|draft| draft.id == id) else {
         return Ok(());
      };
      draft.view = View::Retained;
      if !composer_visible(channel) || current_user() != Some(user) {
         return Err("Can't confirm the active message box.".to_owned());
      }
      let part = draft
         .parts
         .get(draft.index)
         .ok_or("Review the draft again.")?;
      if !insert_composer_in_if_empty(channel, part) {
         return Err("Couldn't confirm insertion. Check the box before retrying.".to_owned());
      }
      if draft.index + 1 < draft.parts.len() {
         draft.index += 1;
      }
      Ok(())
   })
}

struct DraftSplitter;

#[sunbird_sdk::plugin(
   grants: [messages],
   description: "Review a long draft and insert a part into an empty message box without sending it",
   version: "1.0.0",
   min_sunbird: "2026.12.30.1158",
   platform: ["android", "ios", "linux"],
   author: "hawkff",
   enabled: false,
)]
impl Plugin for DraftSplitter {
   async fn init() -> Result<(), String> {
      let button = button(Hook::Composer, "Split draft", ButtonStyle::Icon)?;
      let mounted = mount(Slot::ComposerActions.name(), &button)?;
      BUTTON.set(Some((button, mounted)));
      Ok(())
   }

   async fn account_switched(_user: u64) {
      DRAFT.set(None);
   }

   async fn deferred(_tag: u32, id: u64) {
      loop {
         sleep(3000).await;
         if !DRAFT.with_borrow(|draft| draft.as_ref().is_some_and(|draft| draft.id == id)) {
            return;
         }
         if !check(current_place().channel) {
            return;
         }
      }
   }

   async fn ui_event(tag: u32, event: Event, place: Place) {
      if !check(place.channel) {
         return;
      }
      if tag == u32::from(Hook::Composer) && matches!(event, Event::Press) {
         if let Err(message) = press(place.channel).await {
            toast(&message);
         }
         return;
      }
      DRAFT.with_borrow_mut(|draft| {
         let Some(open) = draft.as_mut() else {
            return;
         };
         let View::Open(page) = &open.view else {
            return;
         };
         if tag == page.dialog && matches!(event, Event::Dismissed) {
            *draft = None;
            return;
         }
         let Some(action) = tag
            .checked_sub(page.revision)
            .and_then(|id| Hook::try_from(id).ok())
         else {
            return;
         };
         if action == Hook::Discard && matches!(event, Event::Press) {
            *draft = None;
         } else if let Err(message) = open.event(action, event) {
            toast(&message);
         }
      });
   }
}

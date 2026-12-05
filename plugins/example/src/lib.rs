use std::cell::RefCell;

use exports::sunbird::plugin::{
   commands_handler::Outcome,
   messages_handler::Verdict as SendVerdict,
   rewrite_handler::Verdict,
   ui_handler::Event,
};
use sunbird::plugin::{
   commands::{
      Command,
      register,
   },
   entities::Message,
   gateway::{
      Filter,
      Payload,
      Subscription,
   },
   messages::{
      SendHook,
      hook_send,
   },
   regex::{
      Pattern,
      PatternFlags,
   },
   rewrite::intercept,
   storage,
   types::{
      Icon,
      Place,
   },
   ui::{
      Action,
      Align,
      Badge,
      Button,
      ButtonStyle,
      Checkbox,
      Choice,
      Component,
      Control,
      Decorator,
      Dialog,
      DialogSize,
      Entry,
      Justify,
      Layout,
      MessageAction,
      Mounted,
      Node,
      Picker,
      Piece,
      Rendered,
      Space,
      Stack,
      Surface,
      Text,
      TextStyle,
      Width,
      add_message_action,
      add_profile_section,
      decorate,
      insert_composer,
      mount,
      open_dialog,
      toast,
   },
};
use sunbird_sdk::{
   Decoration,
   Event as GatewayEvent,
   Slot,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "shout",
      title = "Shout",
      description = "Upper-case incoming messages",
      default = true
   )]
   shout:  bool,
   #[setting(
      key = "suffix",
      title = "Suffix",
      description = "Appended to each message",
      default = "[phoenix]"
   )]
   suffix: String,
   #[setting(
      key = "every",
      title = "Every nth message",
      description = "Change 1 in this many",
      default = 1.0
   )]
   every:  f64,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Incoming,
   Header,
   Shrug,
   MessageId,
   CopyId,
   Profile,
   Echo,
   Send,
   Demo,
   Range,
   Color,
   Framed,
   Reset,
   Done,
}

/// What the plugin holds. Dropping any of it takes it back down.
struct Held {
   _incoming: Subscription,
   _header:   Option<(Node, Mounted)>,
   _shrug:    Option<(Node, Mounted)>,
   _id:       Decorator,
   _copy:     Option<Action>,
   _profile:  Option<Decorator>,
   _echo:     Option<Command>,
   _send:     SendHook,
   typo:      Pattern,
}

/// The dialog the header button opens, which shows the controls of
/// `node.create-control`.
struct Demo {
   _dialog: Mounted,
   range:   Node,
   color:   Node,
   framed:  Node,
   frame:   Node,
   bar:     Node,
   badge:   Node,
   filled:  f32,
   tint:    Option<u32>,
}

impl Demo {
   fn show(&self) {
      let _ = self.bar.update_control(&Control::Progress(self.filled));
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "0 to 100"
      )]
      let percent = (self.filled * 100.0).round() as u32;
      let _ = self.badge.update_control(&Control::Badge(Badge {
         text:  format!("{percent}%"),
         color: self.tint,
      }));
   }

   fn set_frame(&self, card: bool) {
      self.frame.set_layout(Layout {
         justify: Justify::Between,
         grow:    false,
         width:   Width::Fill,
         padding: Space::Md,
         surface: if card { Surface::Card } else { Surface::Inset },
      });
   }

   fn reset(&mut self) {
      self.filled = 0.5;
      self.tint = None;
      let _ = self.range.update_control(&ranges());
      let _ = self.color.update_control(&colors());
      let _ = self.framed.update_control(&framed());
      self.set_frame(true);
      self.show();
   }
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
   static DEMO: RefCell<Option<Demo>> = const { RefCell::new(None) };
}

const RANGES: [(&str, &str, f32); 3] = [
   ("day", "Day", 0.25),
   ("week", "Week", 0.5),
   ("month", "Month", 1.0),
];
const COLORS: [(&str, &str, u32); 3] = [
   ("blurple", "Blurple", 0x0058_65F2),
   ("green", "Green", 0x0023_A55A),
   ("red", "Red", 0x00F2_3F43),
];

fn entry(value: &str, label: &str, detail: Option<String>, disabled: bool) -> Entry {
   Entry {
      value: value.to_owned(),
      label: label.to_owned(),
      description: None,
      detail,
      icon: None,
      disabled,
   }
}

fn ranges() -> Control {
   Control::Segmented(Picker {
      entries:     RANGES
         .iter()
         .map(|&(value, label, _)| entry(value, label, None, false))
         .collect(),
      selected:    Some("week".to_owned()),
      placeholder: String::new(),
   })
}

fn colors() -> Control {
   let mut entries: Vec<Entry> = COLORS
      .iter()
      .map(|&(value, label, rgb)| entry(value, label, Some(format!("#{rgb:06X}")), false))
      .collect();
   entries.push(entry("gold", "Gold", Some("Not yet".to_owned()), true));
   Control::Select(Picker {
      entries,
      selected: None,
      placeholder: "Accent color".to_owned(),
   })
}

fn framed() -> Control {
   Control::Checkbox(Checkbox {
      label:       "Raised card".to_owned(),
      description: Some("Unchecked, the box below sinks in".to_owned()),
      checked:     true,
      disabled:    false,
   })
}

fn open_demo() -> Result<(), String> {
   let ui = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
   let stack = |row: bool| {
      let stack = Stack {
         gap:   Space::Md,
         align: if row { Align::Center } else { Align::Stretch },
         wrap:  false,
      };
      Node::create(
         Hook::Demo.into(),
         &if row {
            Component::Row(stack)
         } else {
            Component::Column(stack)
         },
      )
      .map_err(ui)
   };
   let label = |value: &str| {
      Node::create(
         Hook::Demo.into(),
         &Component::Text(Text {
            value: value.to_owned(),
            style: TextStyle::Label,
            color: None,
         }),
      )
      .map_err(ui)
   };
   let control =
      |tag: Hook, control: &Control| Node::create_control(tag.into(), control).map_err(ui);
   let button = |tag: Hook, label: &str, style: ButtonStyle| {
      Node::create(
         tag.into(),
         &Component::Button(Button {
            label: label.to_owned(),
            icon: None,
            style,
            active: false,
            disabled: false,
         }),
      )
      .map_err(ui)
   };

   let root = stack(false)?;
   root.insert(&label("Range")?, None);
   let range = control(Hook::Range, &ranges())?;
   root.insert(&range, None);
   root.insert(&label("Badge color")?, None);
   let color = control(Hook::Color, &colors())?;
   root.insert(&color, None);
   let framed = control(Hook::Framed, &framed())?;
   root.insert(&framed, None);

   let frame = stack(true)?;
   let bar = control(Hook::Demo, &Control::Progress(0.0))?;
   bar.set_layout(Layout {
      justify: Justify::Start,
      grow:    true,
      width:   Width::Fill,
      padding: Space::None,
      surface: Surface::None,
   });
   let badge = control(
      Hook::Demo,
      &Control::Badge(Badge {
         text:  String::new(),
         color: None,
      }),
   )?;
   frame.insert(&bar, None);
   frame.insert(&badge, None);
   root.insert(&frame, None);

   let footer = stack(true)?;
   footer.insert(&button(Hook::Reset, "Reset", ButtonStyle::Danger)?, None);
   footer.insert(&button(Hook::Done, "Done", ButtonStyle::Primary)?, None);
   let dialog = open_dialog(
      &Dialog {
         title:    "Controls".to_owned(),
         icon:     None,
         subtitle: Some("What node.create-control draws".to_owned()),
         size:     DialogSize::Medium,
      },
      &root,
      Some(&footer),
   )
   .map_err(ui)?;
   let mut demo = Demo {
      _dialog: dialog,
      range,
      color,
      framed,
      frame,
      bar,
      badge,
      filled: 0.5,
      tint: None,
   };
   demo.reset();
   DEMO.set(Some(demo));
   Ok(())
}

/// Answers the demo dialog's controls.
fn demo_event(tag: Hook, event: &Event) {
   if matches!(
      (tag, event),
      (Hook::Demo, Event::Dismissed) | (Hook::Done, Event::Press)
   ) {
      DEMO.take();
      return;
   }
   DEMO.with_borrow_mut(|demo| {
      let Some(demo) = demo else {
         return;
      };
      match (tag, event) {
         (Hook::Range, Event::Input(value)) => {
            if let Some(&(_, _, filled)) = RANGES.iter().find(|range| range.0 == value.as_str()) {
               demo.filled = filled;
            }
         },
         (Hook::Color, Event::Input(value)) => {
            demo.tint = COLORS
               .iter()
               .find(|color| color.0 == value.as_str())
               .map(|color| color.2);
         },
         (Hook::Framed, Event::Toggled(card)) => demo.set_frame(*card),
         (Hook::Reset, Event::Press) => demo.reset(),
         _ => return,
      }
      demo.show();
   });
}

fn button(tag: Hook, label: &str, icon: &str) -> Result<(Node, Mounted), String> {
   let node = Node::create(tag.into(), &Component::Button(Button {
      label:    label.to_owned(),
      icon:     Some(Icon::Mana(icon.to_owned())),
      style:    ButtonStyle::Icon,
      active:   false,
      disabled: false,
   }))
   .map_err(|err| err.name().to_owned())?;
   let slot = match tag {
      Hook::Header => Slot::HeaderActions.name(),
      _ => Slot::ComposerActions.name(),
   };
   let mounted = mount(slot, &node).map_err(|err| err.name().to_owned())?;
   Ok((node, mounted))
}

fn text(text: String) -> Rendered {
   Rendered {
      pieces: vec![Piece {
         text,
         color: None,
         icons: Vec::new(),
      }],
      tint:   None,
   }
}

struct Example;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [rewrite, messages],
   description: "Demo plugin covering settings, UI, gateway rewrites and slash commands",
   version: "0.3.0",
   author: "amaanq",
   enabled: false,
   unlisted: true,
)]
impl Plugin for Example {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let ui = |err: sunbird::plugin::ui::UiError| err.name().to_owned();
      let held = Held {
         _incoming: intercept(Hook::Incoming.into(), GatewayEvent::MessageCreate.name(), all)
            .map_err(|err| err.name().to_owned())?,
         _header:   button(Hook::Header, "Example", "PuzzlePiecePlus").ok(),
         _shrug:    button(Hook::Shrug, "Shrug", "AngleBrackets").ok(),
         _id:       decorate(Hook::MessageId.into(), Decoration::MessageHeader.name(), 0)
            .map_err(ui)?,
         _copy:     add_message_action(Hook::CopyId.into(), &MessageAction {
            row:         Choice {
               label:  "Copy id to chat".to_owned(),
               icon:   Some(Icon::Mana("Id".to_owned())),
               danger: false,
            },
            priority:    0,
            conditional: false,
            children:    Vec::new(),
         })
         .ok(),
         _profile:  add_profile_section(Hook::Profile.into(), "Phoenix", 0).ok(),
         _echo:     register(
            Hook::Echo.into(),
            "echo",
            "Sends its arguments back to you only",
            None,
         )
         .ok(),
         _send:     hook_send(Hook::Send.into()),
         typo:      Pattern::parse(r"\bteh\b", PatternFlags::GLOBAL)?,
      };
      HELD.set(Some(held));
      Ok(())
   }

   fn rewrite(_tag: Hook, payload: &Payload) -> Verdict {
      let Some(content) = payload.content() else {
         return Verdict::Keep;
      };
      let options = Options::load();
      let seen = storage::get("seen")
         .and_then(|json| json.parse::<u64>().ok())
         .unwrap_or(0)
         + 1;
      let _ = storage::set("seen", &seen.to_string());
      #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small count")]
      let every = options.every.round().max(1.0) as u64;
      if !seen.is_multiple_of(every) {
         return Verdict::Keep;
      }
      let content = if options.shout { content.to_uppercase() } else { content };
      let _ = sunbird::plugin::rewrite::set_content(
         payload,
         &format!("{content} {} #{seen}", options.suffix),
      );
      Verdict::Keep
   }

   async fn ui_event(tag: Hook, event: Event, place: Place) {
      demo_event(tag, &event);
      if !matches!(event, Event::Press) {
         return;
      }
      match tag {
         Hook::Header => {
            if let Err(err) = open_demo() {
               let channel = place.channel.map_or_else(String::new, |id| id.to_string());
               toast(&format!("no dialog in {channel}: {err}"));
            }
         },
         Hook::Shrug => {
            let _ = insert_composer(r"¯\_(ツ)_/¯");
         },
         _ => {},
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      match tag {
         Hook::MessageId => Some(text(format!("#{:04}", id % 10_000))),
         Hook::Profile => Some(text(format!("user {id}"))),
         _ => None,
      }
   }

   async fn message_action(_tag: Hook, _child: Option<u32>, message: &Message) {
      let author = message
         .author()
         .and_then(|author| author.username())
         .unwrap_or_else(|| "someone".to_owned());
      let id = message.id().unwrap_or(0);
      let _ = insert_composer(&format!("message {id} by {author}"));
   }

   async fn command(_tag: Hook, args: String, _place: Place) -> Outcome {
      Outcome::Reply(if args.is_empty() { "(nothing)".to_owned() } else { args })
   }

   fn send(_tag: Hook, text: String, _place: Place) -> SendVerdict {
      let fixed = HELD.with_borrow(|held| {
         held.as_ref().map(|held| held.typo.replace(&text, "the"))
      });
      match fixed {
         Some(fixed) if fixed != text => SendVerdict::Replace(fixed),
         _ => SendVerdict::Keep,
      }
   }
}

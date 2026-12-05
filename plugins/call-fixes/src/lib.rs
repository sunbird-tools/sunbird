use std::cell::RefCell;

use sunbird::plugin::{
   call_layout::{
      Anchor,
      Insets,
      Length,
      MemberOverlayAvoidance,
      MemberRowAnimation,
      Placement,
      Rectangle,
      Rule,
      Target,
      place,
   },
   log::{
      Level,
      write,
   },
   ui::UiError,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "behindThumbnails",
      title = "Use full call height",
      description = "Extend the stream behind member thumbnails and call controls. Turn off to \
                     keep it above the thumbnails or controls.",
      default = false
   )]
   full_height: bool,
}

const ZERO: Length = Length::Pixels(0.0);
const MEMBER_STRIP: Length = Length::Pixels(200.0);
const CALL_CONTROLS: Length = Length::Pixels(72.0);

fn rectangle(bottom: Length) -> Rectangle {
   Rectangle {
      relative_to:                Anchor::Call,
      inset:                      Insets {
         top: ZERO,
         right: ZERO,
         bottom,
         left: ZERO,
      },
      overlay_bottom_inset:       ZERO,
      zoom_controls_bottom_inset: None,
   }
}

fn member_row(expanded: Rectangle) -> Rule {
   Rule {
      expanded,
      when_members_collapsed: None,
      member_row_top_from_call_bottom: Some(MEMBER_STRIP),
      member_row_animation: Some(MemberRowAnimation {
         collapsed_top_from_call_bottom: Length::Pixels(120.0),
         toggle_offset_from_row_top:     Length::Pixels(8.0),
      }),
      member_overlay_avoidance: None,
   }
}

fn stream_rule(full_height: bool) -> Rule {
   if full_height {
      let mut rule = member_row(rectangle(ZERO));
      rule.expanded.overlay_bottom_inset = CALL_CONTROLS;
      rule.expanded.zoom_controls_bottom_inset = Some(ZERO);
      rule.member_overlay_avoidance = Some(MemberOverlayAvoidance {
         gap:        Length::Pixels(8.0),
         name_width: Length::Pixels(160.0),
      });
      rule
   } else {
      let mut rule = member_row(rectangle(MEMBER_STRIP));
      rule.when_members_collapsed = Some(rectangle(CALL_CONTROLS));
      rule
   }
}

struct Placements {
   stream:      Option<Placement>,
   participant: Option<Placement>,
}

impl Placements {
   fn sync(&mut self, full_height: bool) -> Result<(), UiError> {
      let participant = if full_height && self.participant.is_none() {
         Some(place(
            Target::FocusedParticipant,
            member_row(rectangle(CALL_CONTROLS)),
         )?)
      } else {
         None
      };
      let rule = stream_rule(full_height);
      if let Some(stream) = &self.stream {
         stream.update(rule)?;
      } else {
         self.stream = Some(place(Target::FocusedStream, rule)?);
      }
      if let Some(participant) = participant {
         self.participant = Some(participant);
      } else if !full_height {
         self.participant = None;
      }
      Ok(())
   }
}

thread_local! {
   static PLACEMENTS: RefCell<Placements> = const { RefCell::new(Placements {
      stream: None,
      participant: None,
   }) };
}

fn sync(options: Options) -> Result<(), String> {
   PLACEMENTS
      .with_borrow_mut(|placements| placements.sync(options.full_height))
      .map_err(|error| format!("Call Fixes could not place the focused call layout: {}", error.name()))
}

struct CallFixes;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Improves desktop calls by using your full screen to zoom into shared screens",
   version: "1.0.0",
   author: "RyanTheTechMan",
)]
impl Plugin for CallFixes {
   async fn init() -> Result<(), String> {
      sync(Options::load())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(error) = sync(options) {
         write(Level::Warn, &error);
      }
   }
}

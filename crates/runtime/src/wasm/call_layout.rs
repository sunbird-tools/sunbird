//! Plugin-owned placement rules for desktop call tiles.

use wasmtime::component::Resource;

use crate::{
   call_layout,
   wasm::{
      Guest,
      bindings::sunbird::plugin::{
         call_layout as wit,
         ui::UiError,
      },
      imports::refusal,
   },
};

pub struct Placement(u64);

impl Drop for Placement {
   fn drop(&mut self) {
      if let Some(platform) = crate::platform() {
         platform.drop_call_layout(self.0);
      }
   }
}

impl wit::Host for Guest {
   fn place(
      &mut self,
      target: wit::Target,
      rule: wit::Rule,
   ) -> Result<Resource<Placement>, UiError> {
      let platform = crate::platform().ok_or(UiError::NotOnThisPlatform)?;
      let target = match target {
         wit::Target::FocusedStream => call_layout::Target::FocusedStream,
         wit::Target::FocusedParticipant => call_layout::Target::FocusedParticipant,
      };
      let id = platform
         .place_call_layout(&self.plugin.name, target, rule.try_into()?)
         .map_err(refusal)?;
      self.table.push(Placement(id)).map_err(|_| UiError::Failed)
   }
}

impl wit::HostPlacement for Guest {
   fn update(&mut self, placement: Resource<Placement>, rule: wit::Rule) -> Result<(), UiError> {
      let placement = self.table.get(&placement).map_err(|_| UiError::Failed)?;
      let platform = crate::platform().ok_or(UiError::NotOnThisPlatform)?;
      platform
         .update_call_layout(placement.0, rule.try_into()?)
         .map_err(refusal)
   }

   fn drop(&mut self, placement: Resource<Placement>) -> wasmtime::Result<()> {
      self.table.delete(placement)?;
      Ok(())
   }
}

const fn length(value: wit::Length) -> Result<call_layout::Length, UiError> {
   match value {
      wit::Length::Pixels(v) if v.is_finite() => Ok(call_layout::Length::Pixels(v)),
      wit::Length::Fraction(v) if v.is_finite() => Ok(call_layout::Length::Fraction(v)),
      _ => Err(UiError::Invalid),
   }
}

impl TryFrom<wit::Rectangle> for call_layout::Rule {
   type Error = UiError;

   fn try_from(value: wit::Rectangle) -> Result<Self, UiError> {
      let relative_to = match value.relative_to {
         wit::Anchor::Call => call_layout::Reference::Call,
         wit::Anchor::Stage => call_layout::Reference::Stage,
      };
      let inset = value.inset;
      Ok(Self {
         relative_to,
         inset: [
            length(inset.top)?,
            length(inset.right)?,
            length(inset.bottom)?,
            length(inset.left)?,
         ],
         overlay_bottom_inset: length(value.overlay_bottom_inset)?,
         zoom_bottom_inset: value.zoom_controls_bottom_inset.map(length).transpose()?,
      })
   }
}

impl TryFrom<wit::Rule> for call_layout::Rules {
   type Error = UiError;

   fn try_from(value: wit::Rule) -> Result<Self, UiError> {
      let member_row_top_from_call_bottom = value
         .member_row_top_from_call_bottom
         .map(length)
         .transpose()?;
      let member_row_animation = value
         .member_row_animation
         .map(|animation| {
            if member_row_top_from_call_bottom.is_none() {
               return Err(UiError::Invalid);
            }
            Ok(call_layout::MemberRowAnimation {
               collapsed_top_from_call_bottom: length(animation.collapsed_top_from_call_bottom)?,
               toggle_offset_from_row_top:     length(animation.toggle_offset_from_row_top)?,
            })
         })
         .transpose()?;
      let member_overlay_avoidance = value
         .member_overlay_avoidance
         .map(|avoidance| {
            Ok(call_layout::MemberOverlayAvoidance {
               gap:        length(avoidance.gap)?,
               name_width: length(avoidance.name_width)?,
            })
         })
         .transpose()?;
      Ok(Self {
         base: value.expanded.try_into()?,
         when_members_collapsed: value
            .when_members_collapsed
            .map(TryInto::try_into)
            .transpose()?,
         member_row_top_from_call_bottom,
         member_row_animation,
         member_overlay_avoidance,
      })
   }
}

//! The desktop `phoenix.ui.layout` binding.

use std::sync::Arc;

use phoenix_runtime::js::granted;
use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
   Value,
};

use crate::layout::{
   self,
   Length,
   MemberOverlayAvoidance,
   MemberRowAnimation,
   Reference,
   Rule,
   Rules,
   Target,
};

pub(super) fn object<'js>(ctx: &Ctx<'js>, owner: &str) -> rquickjs::Result<Object<'js>> {
   let load = granted(ctx, owner);
   let name = owner.to_owned();
   object_for_load(ctx, owner, move |ctx| {
      granted(ctx, &name)
         .zip(load.as_ref())
         .is_some_and(|(current, load)| Arc::ptr_eq(&current, load))
   })
}

pub fn object_for_load<'js>(
   ctx: &Ctx<'js>,
   owner: &str,
   is_current: impl Fn(&Ctx<'js>) -> bool + 'js,
) -> rquickjs::Result<Object<'js>> {
   let owner = owner.to_owned();
   let api = Object::new(ctx.clone())?;
   api.set(
      "set",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, name: String, options: Object<'js>| {
            let Some(target) = Target::parse(&name).filter(|_| crate::focused_stream::supported()) else {
               return super::ui::noop_handle(&ctx);
            };
            let rule = parse_rules(&ctx, &options)?;
            if !is_current(&ctx) {
               return super::ui::noop_handle(&ctx);
            }
            let id = layout::set(&owner, target, rule);
            let result = make_handle(&ctx, id);
            if result.is_err() {
               layout::release(id);
            }
            result
         },
      )?,
   )?;
   Ok(api)
}

fn make_handle<'js>(ctx: &Ctx<'js>, id: u64) -> rquickjs::Result<Function<'js>> {
   let remove = Function::new(ctx.clone(), move || layout::release(id))?;
   remove.set(
      "update",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, options: Object<'js>| -> rquickjs::Result<()> {
            layout::update(id, parse_rules(&ctx, &options)?);
            Ok(())
         },
      )?,
   )?;
   Ok(remove)
}

fn parse_rules(ctx: &Ctx<'_>, options: &Object<'_>) -> rquickjs::Result<Rules> {
   let base = parse_rule(ctx, options)?;
   let when_members_collapsed = options
      .get::<_, Option<Object<'_>>>("whenMembersCollapsed")?
      .map(|rule| parse_rule(ctx, &rule))
      .transpose()?;
   let member_row_top_from_call_bottom = optional_length(ctx, options, "memberRowTopFromCallBottom")?;
   let member_row_animation = options
      .get::<_, Option<Object<'_>>>("memberRowAnimation")?
      .map(|animation| {
         if member_row_top_from_call_bottom.is_none() {
            return Err(Exception::throw_type(ctx, "memberRowAnimation requires memberRowTopFromCallBottom"));
         }
         let required_length = |key| {
            optional_length(ctx, &animation, key)?.ok_or_else(|| {
               Exception::throw_type(ctx, &format!("memberRowAnimation requires {key}"))
            })
         };
         Ok(MemberRowAnimation {
            collapsed_top_from_call_bottom: required_length("collapsedTopFromCallBottom")?,
            toggle_offset_from_row_top: required_length("toggleOffsetFromRowTop")?,
         })
      })
      .transpose()?;
   let member_overlay_avoidance = options
      .get::<_, Option<Object<'_>>>("avoidMemberOverlayOverlap")?
      .map(|avoid| {
         let gap = optional_length(ctx, &avoid, "gap")?.unwrap_or(Length::Pixels(8.0));
         let name_width = optional_length(ctx, &avoid, "nameWidth")?.unwrap_or(Length::Pixels(160.0));
         Ok::<_, rquickjs::Error>(MemberOverlayAvoidance { gap, name_width })
      })
      .transpose()?;
   Ok(Rules {
      base,
      when_members_collapsed,
      member_row_top_from_call_bottom,
      member_row_animation,
      member_overlay_avoidance,
   })
}

fn parse_rule(ctx: &Ctx<'_>, options: &Object<'_>) -> rquickjs::Result<Rule> {
   let name: String = options.get("relativeTo")?;
   let relative_to = match name.as_str() {
      "call" => Reference::Call,
      "stage" => Reference::Stage,
      _ => return Err(Exception::throw_type(ctx, "relativeTo must be call or stage")),
   };
   let mut inset = [Length::Pixels(0.0); 4];
   if let Some(edges) = options.get::<_, Option<Object<'_>>>("inset")? {
      for (edge, slot) in ["top", "right", "bottom", "left"].into_iter().zip(&mut inset) {
         let value: Value<'_> = edges.get(edge)?;
         if !value.is_undefined() {
            *slot = length(&value).ok_or_else(|| {
               Exception::throw_type(ctx, &format!("inset.{edge} must be non-negative pixels or 0% to 100%"))
            })?;
         }
      }
   }
   let overlay_bottom_inset = optional_length(ctx, options, "overlayBottomInset")?
      .unwrap_or(Length::Pixels(0.0));
   let zoom_bottom_inset = optional_length(ctx, options, "zoomControlsBottomInset")?;
   Ok(Rule { relative_to, inset, overlay_bottom_inset, zoom_bottom_inset })
}

fn optional_length(ctx: &Ctx<'_>, options: &Object<'_>, key: &str) -> rquickjs::Result<Option<Length>> {
   let value: Value<'_> = options.get(key)?;
   if value.is_undefined() {
      return Ok(None);
   }
   length(&value).map(Some).ok_or_else(|| {
      Exception::throw_type(ctx, &format!("{key} must be non-negative pixels or 0% to 100%"))
   })
}

#[expect(clippy::cast_possible_truncation, reason = "validated native logical pixel length")]
fn length(value: &Value<'_>) -> Option<Length> {
   if let Some(number) = value.as_number() {
      return (0.0..=f64::from(f32::MAX)).contains(&number).then_some(Length::Pixels(number as f32));
   }
   let text = value.as_string()?.to_string().ok()?;
   let percent = text.trim().strip_suffix('%')?.parse::<f32>().ok()?;
   (0.0..=100.0).contains(&percent).then_some(Length::Fraction(percent / 100.0))
}

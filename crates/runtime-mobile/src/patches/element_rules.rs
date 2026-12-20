//! The element rules plugins add (`add-element-rules`) that a phone applies: a
//! container's `background`, and an `svg` rule's `color` on an image's `tint`
//! or a Rive icon's `fill` binding. Selectors match the path of accessibility
//! IDs down to the node, with a level for each view without one, as Desktop's
//! match its element IDs.
//!
//! The props are rewritten as Phoenix sends them, so they never flash back,
//! and the mirror keeps Phoenix's own values to give back when the rules go.
//! A view whose worklet drives its background, like a switch's knob, takes the
//! color in the motion slots it reads instead, sprung there since a spring
//! still running on a slot would take a set value back.

use std::collections::{
   HashMap,
   HashSet,
};

use phoenix_runtime::LookError;
use phoenix_themes::{
   Color,
   ThemeSpec,
   elements::{
      props::{
         Block,
         Prop as Declared,
      },
      selector::{
         Level,
         Selector,
         Target,
      },
   },
};
use phoenix_ui_mobile::{
   Op,
   Prop,
   Props,
   ViewKind,
   get_prop,
   motion::{
      self,
      Channel,
      Command,
   },
   set_prop,
};
use phoenix_wire::Value;

use crate::patches::{
   ACTIVE,
   Patches,
   patches,
   worker::{
      Job,
      queue,
   },
};

const BACKGROUND: Prop = Prop::named("background");
const BINDINGS: Prop = Prop::named("bindings");
const WORKLET: Prop = Prop::named("worklet");
/// How far below a named view its rules look for what they paint.
const DEPTH: usize = 8;

/// One rule a phone can apply.
pub struct Rule {
   selector: Selector,
   paint:    Paint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
   Background(Color),
   Icon(Color),
}

/// Applies the rules of `css` a phone can until [`remove`] with the same `id`.
pub fn add(id: u64, css: &str) -> Result<(), LookError> {
   let rules = read(css);
   if rules.is_empty() {
      return Err(LookError::Failed(
         "phones apply only a container's background and an svg's color".to_owned(),
      ));
   }
   ACTIVE.store(true, std::sync::atomic::Ordering::Release);
   patches().element_rules.push((id, rules));
   queue(Job::RepaintElements);
   Ok(())
}

/// The rules of `css` a phone applies.
fn read(css: &str) -> Vec<Rule> {
   let elements = ThemeSpec::parse_css(css).elements();
   elements
      .dark
      .rules
      .iter()
      // A rule outside mode blocks is in both modes' sheets.
      .filter(|rule| rule.block == Block::Set && elements.light.rules.contains(rule))
      .filter(|rule| {
         // Nodes are found from the views a rule names, so it names one in full.
         let named = rule.selector.names().next().is_some();
         if !named {
            log::warn!("element rules: a phone needs an ID without `*` in each selector");
         }
         named
      })
      .filter_map(|rule| {
         let paint = rule.props.iter().rev().find_map(|prop| {
            match (rule.target(), prop) {
               (Target::Div, Declared::Background(color)) => Some(Paint::Background(*color)),
               (Target::Svg, Declared::TextColor(color)) => Some(Paint::Icon(*color)),
               _ => None,
            }
         })?;
         Some(Rule {
            selector: rule.selector.clone(),
            paint,
         })
      })
      .collect()
}

pub fn remove(id: u64) {
   let mut state = patches();
   let before = state.element_rules.len();
   state.element_rules.retain(|(known, _)| *known != id);
   let changed = state.element_rules.len() != before;
   drop(state);
   if changed {
      queue(Job::RepaintElements);
   }
}

impl Patches {
   pub(super) fn paint_of(&self, id: i32) -> Option<Paint> {
      self.painted.get(&id).copied()
   }

   /// Works out what the rules paint now: the updates painting what they
   /// newly reach, and giving Phoenix's values back to what they no longer do.
   pub(super) fn repaint_elements(&mut self) -> Vec<Op> {
      if self.element_rules.is_empty() && self.painted.is_empty() {
         return Vec::new();
      }
      let wanted = self.wanted_paints();
      let mut ops = Vec::new();
      let mut slots = HashMap::new();
      let mut sets = Vec::new();
      for (&id, &paint) in &wanted {
         let Paint::Background(color) = paint else {
            continue;
         };
         if let Some(bound) = self.background_slots(id) {
            for (slot, level) in bound.into_iter().zip(motion::argb_levels(color.to_argb_u32())) {
               slots.insert(slot, level);
               if self.painted_slots.get(&slot) != Some(&level) {
                  sets.push(Command::Spring {
                     slot,
                     target: level,
                     spring: motion::Spring::SWITCH,
                  });
               }
            }
         }
      }
      for (&id, paint) in &self.painted {
         if matches!(paint, Paint::Background(_))
            && !wanted.contains_key(&id)
            && let Some(bound) = self.background_slots(id)
         {
            let rest = self.mirror.paints(id).and_then(|props| get_prop(props, BACKGROUND));
            let argb = match rest {
               Some(Value::I64(argb)) => u32::try_from(*argb).unwrap_or_default(),
               Some(Value::I32(argb)) => argb.cast_unsigned(),
               _ => 0,
            };
            for (slot, value) in bound.into_iter().zip(motion::argb_levels(argb)) {
               sets.push(Command::Spring {
                  slot,
                  target: value,
                  spring: motion::Spring::SWITCH,
               });
            }
         }
      }
      if !sets.is_empty() {
         ops.push(Op::Motion {
            words: motion::words(&sets),
         });
      }
      for (&id, &paint) in &wanted {
         if self.painted.get(&id) != Some(&paint)
            && let Some(props) = self.mirror.paints(id)
         {
            let props = paint_props(props, paint);
            if !props.is_empty() {
               ops.push(Op::Update { id, props });
            }
         }
      }
      for (&id, &paint) in &self.painted {
         if !wanted.contains_key(&id)
            && let Some(props) = self.mirror.paints(id)
         {
            let keys: &[Prop] = match paint {
               Paint::Background(_) => &[BACKGROUND],
               Paint::Icon(_) => &[Prop::TINT, BINDINGS],
            };
            let given = props
               .iter()
               .filter(|(key, _)| keys.contains(key))
               .cloned()
               .collect::<Props>();
            if !given.is_empty() {
               ops.push(Op::Update { id, props: given });
            }
         }
      }
      self.painted = wanted;
      self.painted_slots = slots;
      ops
   }

   /// The motion slots `id`'s worklet reads its background from.
   fn background_slots(&self, id: i32) -> Option<[i32; 4]> {
      match get_prop(self.mirror.paints(id)?, WORKLET)? {
         Value::Words(words) => motion::bound_slots(words, Channel::Background),
         _ => None,
      }
   }

   /// What each node under a view the rules name gets painted, the later rule
   /// winning.
   fn wanted_paints(&self) -> HashMap<i32, Paint> {
      let rules = self.element_rules.iter().flat_map(|(_, rules)| rules).collect::<Vec<_>>();
      let names = rules
         .iter()
         .flat_map(|rule| rule.selector.names())
         .collect::<HashSet<_>>();
      let mut below = self.mirror.nodes_where(&|aid| names.contains(aid.as_bytes()));
      let mut seen = below.iter().copied().collect::<HashSet<_>>();
      let mut wanted = HashMap::new();
      for _ in 0..=DEPTH {
         for &id in &below {
            if let Some(paint) = rules.iter().rev().find_map(|rule| self.paints(id, rule)) {
               wanted.insert(id, paint);
            }
         }
         below = below
            .iter()
            .flat_map(|&id| self.mirror.kids(id).iter().copied())
            .filter(|&id| seen.insert(id))
            .collect();
      }
      wanted
   }

   /// What `rule` paints on node `id`, if it reaches it.
   fn paints(&self, id: i32, rule: &Rule) -> Option<Paint> {
      let kind = self.mirror.kind(id)?;
      let ending = match (rule.paint, kind) {
         (Paint::Icon(_), ViewKind::Image | ViewKind::Rive) => Target::Svg,
         (Paint::Background(_), ViewKind::View | ViewKind::Stack) => Target::Div,
         _ => return None,
      };
      let mut chain = vec![id];
      while let Some(parent) = chain.last().and_then(|&at| self.mirror.parent(at)) {
         chain.push(parent);
      }
      let places = chain.iter().map(|&at| {
         self.mirror.parent(at).and_then(|parent| {
            let kids = self.mirror.kids(parent);
            let index = kids.iter().position(|&kid| kid == at)?;
            Some((u32::try_from(index + 1).ok()?, u32::try_from(kids.len()).ok()?))
         })
      });
      let mut path = chain
         .iter()
         .zip(places)
         .rev()
         .map(|(&at, place)| {
            Level {
               name: self.mirror.accessibility_id(at).unwrap_or_default().as_bytes(),
               place,
               ..Level::EMPTY
            }
         })
         .collect::<Vec<_>>();
      if ending == Target::Svg {
         // The icon is what the node paints, a level of its own.
         path.push(Level {
            target: Target::Svg,
            container: false,
            ..Level::EMPTY
         });
      }
      rule.selector.matches(&path).then_some(rule.paint)
   }
}

/// The props that put `paint` on what of it `props` set. A prop Phoenix never
/// set is left alone, as there would be nothing to give back.
pub fn paint_props(props: &Props, paint: Paint) -> Props {
   let argb = |color: Color| Value::I64(i64::from(color.to_argb_u32()));
   let mut out = Props::new();
   match paint {
      Paint::Background(color) => {
         if get_prop(props, BACKGROUND).is_some() {
            set_prop(&mut out, BACKGROUND, Some(argb(color)));
         }
      },
      Paint::Icon(color) => {
         if get_prop(props, Prop::TINT).is_some() {
            set_prop(&mut out, Prop::TINT, Some(argb(color)));
         }
         let filled = get_prop(props, BINDINGS).and_then(|bindings| with_fill(bindings, color));
         if let Some(bindings) = filled {
            set_prop(&mut out, BINDINGS, Some(bindings));
         }
      },
   }
   out
}

/// A Rive icon's bindings with its `fill` color binding set to `color`.
fn with_fill(bindings: &Value, color: Color) -> Option<Value> {
   let Value::Map(entries) = bindings else {
      return None;
   };
   let mut entries = entries.clone();
   let (_, fill) = entries.iter_mut().find(|(name, _)| name == "fill")?;
   let Value::Obj(fill) = fill else {
      return None;
   };
   let key = Prop::named("value").key();
   let (_, value) = fill.iter_mut().find(|(field, _)| *field == key)?;
   let argb = color.to_argb_u32();
   *value = match value {
      Value::I32(_) => Value::I32(argb.cast_signed()),
      _ => Value::I64(i64::from(argb)),
   };
   Some(Value::Map(entries))
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::{
      Op,
      Prop,
      ViewKind,
      motion,
   };
   use phoenix_wire::Value;

   use super::*;

   const WHITE: i64 = 0xFFFF_FFFF;
   const CSS: &str = "#Deafen > div > div:last-child > div > div { background: #a855f7; }
                      #panel-mute svg { color: #a855f7; }";

   fn node(id: i32, kind: ViewKind, props: Props) -> Op {
      Op::Create { id, kind, props }
   }

   fn named(aid: &str) -> Props {
      vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))]
   }

   fn fill(argb: i64) -> Value {
      let value = Value::Obj(vec![(Prop::named("value").key(), Value::I64(argb))]);
      Value::Map(vec![("fill".to_owned(), value)])
   }

   /// The voice panel's Deafen switch, its knob's background sprung by
   /// slots 9 to 12, and the mute button's Rive icon.
   fn panel() -> Patches {
      let knob = vec![
         (BACKGROUND, Value::I64(WHITE)),
         (WORKLET, Value::Words(vec![-1_792_780_819, 1, 8, 1, 9, 10, 11, 12])),
      ];
      let ops = [
         node(1, ViewKind::View, named("Deafen")),
         node(2, ViewKind::View, Props::new()),
         node(3, ViewKind::Image, vec![(Prop::TINT, Value::I64(WHITE))]),
         node(4, ViewKind::View, Props::new()),
         node(5, ViewKind::View, Props::new()),
         node(6, ViewKind::View, knob),
         node(7, ViewKind::View, named("panel-mute")),
         node(8, ViewKind::Rive, vec![(BINDINGS, fill(WHITE))]),
         Op::Children { id: 1, ids: vec![2] },
         Op::Children { id: 2, ids: vec![3, 4] },
         Op::Children { id: 4, ids: vec![5] },
         Op::Children { id: 5, ids: vec![6] },
         Op::Children { id: 7, ids: vec![8] },
      ];
      let mut state = Patches::default();
      let _ = state.mirror.apply(&ops, false);
      state
   }

   fn updated(ops: &[Op], id: i32) -> Option<&Props> {
      ops.iter().find_map(|op| {
         match op {
            Op::Update { id: at, props } if *at == id => Some(props),
            _ => None,
         }
      })
   }

   #[test]
   fn rules_paint_what_their_path_reaches_and_give_phoenix_values_back() {
      let mut state = panel();
      state.element_rules.push((1, read(CSS)));
      let ops = state.repaint_elements();
      let purple = Value::I64(0xFFA8_55F7);
      assert_eq!(updated(&ops, 6).and_then(|props| get_prop(props, BACKGROUND)), Some(&purple));
      assert_eq!(
         updated(&ops, 8).and_then(|props| get_prop(props, BINDINGS)),
         Some(&fill(0xFFA8_55F7))
      );
      assert!(updated(&ops, 3).is_none(), "the icon is not the knob's path");
      let levels = |slot| {
         (9..13).zip(motion::argb_levels(0xFFA8_55F7)).find(|&(at, _)| at == slot)
      };
      let springs = ops.iter().find_map(|op| {
         match op {
            Op::Motion { words } => Some(words.clone()),
            _ => None,
         }
      });
      let level = |slot| levels(slot).map(|(_, level)| level);
      let purple_springs = springs.as_deref().and_then(|words| motion::retarget(words, level));
      assert_eq!(purple_springs, springs, "the knob's slots spring to purple");
      assert!(state.repaint_elements().is_empty(), "painting again changes nothing");

      let mut sent = vec![(BINDINGS, fill(WHITE)), (Prop::named("opacity"), Value::F64(1.0))];
      overlay_paint(&state, 8, &mut sent);
      let kept = get_prop(&sent, BINDINGS);
      assert_eq!(kept, Some(&fill(0xFFA8_55F7)), "Phoenix's redraw keeps it");

      state.element_rules.clear();
      let ops = state.repaint_elements();
      let background = updated(&ops, 6).and_then(|props| get_prop(props, BACKGROUND));
      assert_eq!(background, Some(&Value::I64(WHITE)));
      let bindings = updated(&ops, 8).and_then(|props| get_prop(props, BINDINGS));
      assert_eq!(bindings, Some(&fill(WHITE)));
      assert!(state.painted.is_empty() && state.painted_slots.is_empty());
      assert_eq!(read("#a { gap: 1px; }\n#b:hover { background: red; }").len(), 0);
      let scoped = ".theme-dark { #a svg { color: red; } }\n#b-* svg { color: red; }";
      assert_eq!(read(scoped).len(), 0, "mode blocks and IDs only with `*` are left out");
   }

   fn overlay_paint(state: &Patches, id: i32, props: &mut Props) {
      let paint = paint_props(props, state.paint_of(id).expect("painted"));
      crate::patches::held::overlay(props, &paint);
   }
}

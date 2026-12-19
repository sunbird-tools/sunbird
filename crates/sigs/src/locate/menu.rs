//! `MenuItem::Submenu`, which plugin message actions copy for their submenus.

#[cfg(desktop_locators)]
use std::collections::{
   HashMap,
   HashSet,
};

#[cfg(desktop_locators)] use phoenix_hook::image::Image;

use crate::{
   Found,
   index::{
      Index,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
};
#[cfg(desktop_locators)]
use crate::locate::vec_push::{
   GrowLayout,
   VecPush,
};
#[cfg(desktop_locators)]
use crate::{
   index::{
      Func,
      flow::{
         Regs,
         Val,
      },
   },
   layout,
   locate::{
      abi::{
         Abi,
         Arg::{
            Ptr,
            Scalar,
         },
      },
      arg_offset,
      clears,
      copies,
      regs_of,
      seeded_steps,
   },
   one,
   only,
};

/// `MenuItem::Submenu`, from the constructor Discord's own submenus ("Create
/// Reminder", "Apps") go through.
#[derive(
   Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct SubmenuLayout {
   pub tag:        u64,
   /// The `Rc<dyn Fn() -> Vec<MenuItem>>` that builds the items on opening,
   /// its vtable in the next word.
   pub builder:    usize,
   /// A word the constructor sets to `kind_value` past the builder.
   pub kind:       usize,
   pub kind_value: u64,
   /// `MenuItemProps`, `props_size` bytes.
   pub props:      usize,
   pub props_size: usize,
}

/// Instructions a constructor runs before its last store: its frame, the
/// label's conversion, the props copy and the variant's words.
const HEAD: usize = 40;

/// Every copy of `MenuItem::submenu(label, builder)` copies the props it built
/// to `out + props`, then stores the tag at `out`, the builder's `Rc` and
/// vtable, and the kind word. On x86-64:
///
/// ```text
/// lea rdi, [rbx + props]; ..; mov ecx, props_size; rep movsb
/// mov qword ptr [rbx], tag
/// mov [rbx + builder], rax
/// lea rax, [rip + vtable]; mov [rbx + builder + 8], rax
/// mov qword ptr [rbx + kind], kind_value
/// ```
///
/// arm64 copies through an outlined stub that loads the length before its
/// `b memcpy`. Tags 0 and 1 share this shape, and only tag 1's builders take
/// no arguments past `self`, as Sunbird's do. Every copy of the layout whose
/// builders never read one must agree.
pub fn submenu(ix: &Index<'_>) -> Found<SubmenuLayout> {
   let sp = ix.isa.sp();
   let len = ix.isa.arg(2).ok_or("ISA has no arg2 register")?;
   let shapes = ix
      .heads(HEAD, |head| shape(head, sp, |_| Some(0)).is_some())
      .iter()
      .filter_map(|func| {
         shape(&func.head(HEAD), sp, |target| {
            // The length goes to memcpy's third argument.
            ix.outlined(target, 4)?.iter().find_map(|step| {
               match step.op {
                  Op::Imm { reg, value } if reg == len => Some(value),
                  _ => None,
               }
            })
         })
      })
      .collect::<Vec<_>>();
   let builders = shapes
      .into_iter()
      .filter_map(|(layout, vtable)| Some((layout, takes_context(ix, vtable)?)))
      .collect::<Vec<_>>();
   let contextual = builders
      .iter()
      .filter(|(_, context)| *context)
      .map(|(layout, _)| *layout)
      .collect::<Vec<_>>();
   let mut found = builders
      .into_iter()
      .map(|(layout, _)| layout)
      .filter(|layout| !contextual.contains(layout))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   match found.as_slice() {
      [layout] => Ok(*layout),
      [] => Err("no MenuItem::submenu constructor".to_owned()),
      layouts => {
         Err(format!(
            "MenuItem::submenu constructors disagree: {layouts:x?}"
         ))
      },
   }
}

/// `Fn::call` in an `Rc<dyn Fn>` vtable.
const CALL: usize = 0x28;

/// Whether the builder whose vtable is `vtable` reads through an argument past
/// `self` (Discord's `Fn(&mut Window, &mut App)` builders), `None` when it is
/// no closure vtable.
fn takes_context(ix: &Index<'_>, vtable: usize) -> Option<bool> {
   let size = ix.image.read_usize(vtable + 8)?;
   let align = ix.image.read_usize(vtable + 16)?;
   let call = ix.image.read_usize(vtable + CALL)?;
   if size > 0x400 || !align.is_power_of_two() || align > 16 || !ix.image.is_code(call) {
      return None;
   }
   let steps = ix.func(call).ok()?.flat_steps();
   let this = usize::from(ix.isa.arg(0) == Some(ix.isa.sret()));
   Some((this + 1..=this + 2).any(|index| {
      ix.isa.arg(index).is_some_and(|reg| flow::dereferenced(ix.isa, &steps, reg).is_some())
   }))
}

/// What a store wrote, with constants loaded into a register first (arm64
/// stores them from one) followed through.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Word {
   Imm(u64),
   Addr(usize),
   Other,
}

struct Stored {
   /// Its place in the head.
   step:   usize,
   base:   Reg,
   offset: isize,
   word:   Word,
}

/// `(step, base, offset)`: a field's address.
type Field = (usize, Reg, isize);

const fn imm(op: Op) -> Option<u64> {
   match op {
      Op::Imm { value, .. } => Some(value),
      _ => None,
   }
}

/// The head's 8-byte stores and field addresses.
fn trace(head: &[Step]) -> (Vec<Stored>, Vec<Field>) {
   let mut regs = [Word::Other; 32];
   let mut fields: Vec<Field> = Vec::new();
   let mut stores = Vec::new();
   for (index, step) in head.iter().enumerate() {
      let word = |value: Value| {
         match value {
            Value::Imm(imm) => Word::Imm(imm),
            Value::Reg(reg) => regs.get(usize::from(reg)).copied().unwrap_or(Word::Other),
         }
      };
      match step.op {
         Op::Store {
            value,
            base,
            offset,
            size: 8,
         } => {
            stores.push(Stored {
               step: index,
               base,
               offset,
               word: word(value),
            });
         },
         Op::StorePair {
            values,
            base,
            offset,
            size: 8,
         } => {
            for (at, reg) in [offset, offset + 8].into_iter().zip(values) {
               stores.push(Stored {
                  step: index,
                  base,
                  offset: at,
                  word: word(Value::Reg(reg)),
               });
            }
         },
         _ => {},
      }
      for (reg, slot) in regs.iter_mut().enumerate() {
         if step.writes & (1 << reg) != 0 {
            *slot = Word::Other;
         }
      }
      match step.op {
         Op::Imm { reg, value } => {
            if let Some(slot) = regs.get_mut(usize::from(reg)) {
               *slot = Word::Imm(value);
            }
         },
         Op::Addr { reg, target } => {
            if let Some(slot) = regs.get_mut(usize::from(reg)) {
               *slot = Word::Addr(target);
            }
         },
         Op::Offset { base, offset, .. } => fields.push((index, base, offset)),
         _ => {},
      }
   }
   (stores, fields)
}

/// The layout and the builder's vtable. `copied` reads the length an
/// outlined copy stub at its address loads.
fn shape(
   head: &[Step],
   sp: Reg,
   copied: impl Fn(usize) -> Option<u64>,
) -> Option<(SubmenuLayout, usize)> {
   let (stores, fields) = trace(head);
   let small = |word| matches!(word, Word::Imm(imm) if imm < 0x10);
   let at = |base, offset| {
      stores
         .iter()
         .find(|store| store.base == base && store.offset == offset)
         .map(|store| store.word)
   };
   let tag = stores
      .iter()
      .find(|store| store.offset == 0 && store.base != sp && small(store.word))?;
   let base = tag.base;
   let (builder, vtable) = stores.iter().find_map(|store| {
      match at(base, store.offset + 8) {
         Some(Word::Addr(vtable))
            if store.base == base && store.offset > 0 && store.word == Word::Other =>
         {
            Some((store, vtable))
         },
         _ => None,
      }
   })?;
   let kind = stores
      .iter()
      .find(|store| store.base == base && store.offset > builder.offset + 8 && small(store.word))?;
   // The props are copied in before the variant's words go on.
   let &(field, _, props) = fields.iter().find(|&&(step, field_base, offset)| {
      step < tag.step && field_base == base && offset > kind.offset
   })?;
   let size = head.get(field + 1..tag.step)?.iter().find_map(|step| {
      match step.op {
         Op::Call(target) | Op::Jump(target) => Some(copied(target)),
         op => imm(op).map(Some),
      }
   })?;
   let word = |word| {
      match word {
         Word::Imm(imm) => Some(imm),
         Word::Addr(_) | Word::Other => None,
      }
   };
   let layout = SubmenuLayout {
      tag:        word(tag.word)?,
      builder:    usize::try_from(builder.offset).ok()?,
      kind:       usize::try_from(kind.offset).ok()?,
      kind_value: word(kind.word)?,
      props:      usize::try_from(props).ok()?,
      props_size: usize::try_from(size?).ok()?,
   };
   Some((layout, vtable))
}

/// `MenuItem` and its `Action` variant.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct MenuLayout {
   pub size:         usize,
   /// `MenuItemProps` inside `MenuItem::Action`.
   pub props:        usize,
   pub props_size:   usize,
   pub action_tag:   u64,
   /// The click handler `Rc<dyn Fn>`, and the word before it Discord zeroes.
   pub on_click:     usize,
   pub on_click_tag: usize,
}

/// What `phoenix.ui.addMessageAction` needs from `MessageContextMenu`: the
/// builder, where its input holds the message and its ids, and the
/// `MenuItem` constructors its items are made with.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct MessageMenu {
   /// Takes the input by value and returns `Vec<MenuItem>` through its
   /// return slot.
   pub build_fn:               usize,
   /// The input field holding `&Message`.
   pub message:                usize,
   pub message_id_offset:      usize,
   pub channel_id_offset:      usize,
   /// `Message::channel_id`, which the builder's permission check reads.
   pub message_channel_offset: usize,
   /// `props_new(out, &SharedString, ..)`.
   pub props_new:              usize,
   /// `with_id(out, item, ptr, len)`.
   pub with_id:                usize,
   /// `with_icon(out, item, icon)`.
   pub with_icon:              usize,
   /// `with_color(out, item, color)`, which Discord calls with 2 (danger) on
   /// destructive actions.
   pub with_color:             Option<usize>,
   pub vec_push:               VecPush,
   /// `MenuItem::Separator`'s tag, from a push of an item that is only a tag.
   pub separator_tag:          Option<u64>,
   pub layout:                 MenuLayout,
}

/// The most common value occurring at least `least` times.
#[cfg(desktop_locators)]
fn most_common(values: impl IntoIterator<Item = usize>, least: usize) -> Option<usize> {
   let mut counts = HashMap::<usize, usize>::new();
   for value in values {
      *counts.entry(value).or_default() += 1;
   }
   counts
      .into_iter()
      .filter(|&(_, count)| count >= least)
      .max_by_key(|&(value, count)| (count, std::cmp::Reverse(value)))
      .map(|(value, _)| value)
}

/// What a register or a store's value holds as a constant, the zero register
/// included.
#[cfg(desktop_locators)]
fn constant(ix: &Index<'_>, regs: &Regs, value: Value) -> Option<u64> {
   match value {
      Value::Imm(imm) => Some(imm),
      Value::Reg(reg) if Some(reg) == ix.isa.zero() => Some(0),
      Value::Reg(reg) => {
         match regs[usize::from(reg)] {
            Val::Imm(imm) => Some(imm),
            _ => None,
         }
      },
   }
}

/// Each 8-byte word a step stores, as `(base, offset, value)`.
#[cfg(desktop_locators)]
fn stored_words(ix: &Index<'_>, step: &Step) -> Vec<(Reg, isize, Value)> {
   match step.op {
      Op::Store {
         value,
         base,
         offset,
         size: 8,
      } => vec![(base, offset, value)],
      Op::StorePair {
         values: [first, second],
         base,
         offset,
         size: 8,
      } => {
         vec![
            (base, offset, Value::Reg(first)),
            (base, offset + 8, Value::Reg(second)),
         ]
      },
      _ => {
         clears(ix, step)
            .filter(|&(.., size)| size == 8)
            .map_or_else(Vec::new, |(base, offset, _)| {
               vec![(base, offset, Value::Imm(0))]
            })
      },
   }
}

/// A `MenuItem::Action` constructor core: the props constructor it calls and
/// the layout it writes, with the layout's size left 0.
#[cfg(desktop_locators)]
#[derive(Clone, Copy)]
struct ActionCore {
   props_new: usize,
   layout:    MenuLayout,
}

/// A `MenuItem::Action` constructor's core, [`ActionCore`].
///
/// It builds the props into a stack slot (`props_new`), copies them to `out +
/// props`, zeroes the word before the click handler, stores the handler's
/// `Rc` and vtable, and writes the variant's tag at `out`:
///
/// ```text
/// lea rdi, [out + props]; lea rsi, [props]; mov ecx, props_size; rep movsb
/// and qword ptr [out + on_click - 8], 0
/// mov [out + on_click], rc; lea rax, [vtable]; mov [out + on_click + 8], rax
/// mov qword ptr [out], tag
/// ```
///
/// arm64 copies through `memcpy`, stores the handler with `stp rc, vtable`
/// and the tag with `stp tag, xzr`, which zeroes the same word.
#[cfg(desktop_locators)]
fn action_core(ix: &Index<'_>, core: &Func<'_>) -> Option<ActionCore> {
   let slot = ix.isa.slot()?;
   let steps = seeded_steps(ix, core.flat_steps(), &[(slot, 0)]);
   let regs = regs_of(ix, &steps);
   let props_new = steps.iter().enumerate().find_map(|(at, step)| {
      match (step.op, regs[at][usize::from(slot)]) {
         (Op::Call(callee), value @ Val::Stack(_)) if arg_offset(value).is_none() => Some(callee),
         _ => None,
      }
   })?;
   let (props, props_size) = copies(ix, &steps, &regs).into_iter().find_map(|copy| {
      let props = arg_offset(copy.dest).filter(|&props| props > 0)?;
      Some((usize::try_from(props).ok()?, copy.len))
   })?;
   let mut words = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      for (base, offset, value) in stored_words(ix, step) {
         if let Some(into) = arg_offset(regs[at][usize::from(base)]) {
            words.push((at, into + offset, value));
         }
      }
   }
   let word = |field: isize| words.iter().find(|&&(_, at, _)| at == field);
   let &(tag_at, _, tag) = word(0)?;
   let action_tag = constant(ix, &regs[tag_at], tag).filter(|&tag| tag < 0x10)?;
   // Two handler layouts in one core leave which is the action's open.
   let mut handlers = words.iter().filter_map(|&(_, field, value)| {
      let Value::Reg(_) = value else {
         return None;
      };
      let &(vtable_at, _, vtable) = word(field + 8)?;
      let Value::Reg(vtable) = vtable else {
         return None;
      };
      let &(zero_at, _, zero) = word(field - 8)?;
      let on_click = usize::try_from(field)
         .ok()
         .filter(|&at| at >= 0x10 && at + 16 <= props)?;
      let handler = matches!(regs[vtable_at][usize::from(vtable)], Val::Addr(_))
         && constant(ix, &regs[zero_at], zero) == Some(0);
      handler.then_some(on_click)
   });
   let on_click = handlers.next()?;
   if handlers.any(|field| field != on_click) {
      return None;
   }
   Some(ActionCore {
      props_new,
      layout: MenuLayout {
         size: 0,
         props,
         props_size,
         action_tag,
         on_click,
         on_click_tag: on_click - 8,
      },
   })
}

/// The tag of the payload-less `MenuItem` other menus push: the only word
/// stored into the item's stack slot right before the call. Every such push
/// must agree.
#[cfg(desktop_locators)]
fn separator_tag(ix: &Index<'_>, vec_push: &Func<'_>, layout: &MenuLayout) -> Option<u64> {
   const BEFORE: usize = 12;
   let item = ix.isa.arg(1)?;
   let mut tags = Vec::new();
   for caller in vec_push.flat_callers() {
      let steps = caller.flat_steps();
      for (at, step) in steps.iter().enumerate() {
         if step.op != Op::Call(vec_push.start) {
            continue;
         }
         let window = &steps[at.saturating_sub(BEFORE)..=at];
         let regs = regs_of(ix, window);
         let Some(Val::Stack(slot)) = regs.last().map(|regs| regs[usize::from(item)]) else {
            continue;
         };
         let size = isize::try_from(layout.size).unwrap_or(isize::MAX);
         let stores = window
            .iter()
            .enumerate()
            .filter_map(|(index, step)| {
               let (base, offset, size_of, value) = match step.op {
                  Op::Store {
                     value,
                     base,
                     offset,
                     size,
                  } => (base, offset, size, value),
                  Op::StorePair {
                     values: [first, _],
                     base,
                     offset,
                     size,
                  } => (base, offset, size * 2, Value::Reg(first)),
                  _ => return None,
               };
               let Val::Stack(from) = regs[index][usize::from(base)] else {
                  return None;
               };
               let field = from + offset - slot;
               (0..size)
                  .contains(&field)
                  .then_some((index, field, size_of, value))
            })
            .collect::<Vec<_>>();
         if let [(index, 0, 8, value)] = stores[..]
            && let Some(tag) = constant(ix, &regs[index], value)
            && tag < 0x10
            && tag != layout.action_tag
         {
            tags.push(tag);
         }
      }
   }
   tags.sort_unstable();
   tags.dedup();
   match tags[..] {
      [tag] => Some(tag),
      _ => None,
   }
}

/// [`MessageMenu`], from the one builder that loads the bare
/// `MessageContextMenu` name.
///
/// - The builder clones the message out of its input (`&input.message` into the
///   first argument, then a call), and reads the input's channel and message
///   ids as adjacent words.
/// - A permission check the clone is passed to looks the channel up by
///   `&message.channel_id` in its second argument (100825 moved it a call
///   deeper and well past the name).
/// - Its items are built `label -> MenuItem::new::<F> -> with_id(ptr, len) ->
///   [with_icon(icon)] -> [with_color(2)] -> push`, and each
///   `MenuItem::new::<F>` reaches an `Action` core a few small calls down.
#[cfg(desktop_locators)]
pub fn message_context_menu(ix: &Index<'_>) -> Found<MessageMenu> {
   let sites = ix
      .text(b"MessageContextMenu")
      .into_iter()
      .flat_map(|hit| ix.loads_of(hit..hit + 1))
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   let mut builders = sites
      .iter()
      .filter_map(|&site| ix.function(site))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   builders.sort_unstable();
   builders.dedup();
   // 2.0.3 also loads the name from enum name tables, whose functions decode
   // no menu, so the builder is the one candidate that decodes.
   let menus = builders
      .iter()
      .filter_map(|&build| menu_from(ix, ix.func(build).ok()?).ok())
      .collect::<Vec<_>>();
   match <[MessageMenu; 1]>::try_from(menus) {
      Ok([menu]) => Ok(menu),
      Err(menus) if menus.is_empty() => {
         // The builder is the biggest loader, so its error is the one to tell.
         let biggest = builders
            .iter()
            .filter_map(|&build| ix.func(build).ok())
            .max_by_key(Func::size)
            .ok_or("MessageContextMenu builder not found")?;
         menu_from(ix, biggest)
      },
      Err(menus) => {
         Err(format!(
            "{} MessageContextMenu builders decode",
            menus.len()
         ))
      },
   }
}

#[cfg(desktop_locators)]
#[expect(clippy::too_many_lines, reason = "one pass per located part")]
fn menu_from(ix: &Index<'_>, build: Func<'_>) -> Found<MessageMenu> {
   const HEAD: usize = 64;
   let input = ix.isa.slot_arg(0).ok_or("ISA has no input register")?;
   let (Some(first), Some(second)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return Err("ISA has no argument registers".to_owned());
   };
   let (Some(value), Some(len)) = (ix.isa.slot_arg(1), ix.isa.slot_arg(2)) else {
      return Err("ISA has no setter argument registers".to_owned());
   };
   // The message's address goes to the clone after its return slot, which
   // arm64 passes in `x8`.
   let by_ref = if ix.isa.arg(0) == Some(ix.isa.sret()) {
      second
   } else {
      first
   };
   let steps = build.flat_steps();

   let head = &steps[..steps.len().min(HEAD)];
   let mut message = None;
   let mut cloned = None;
   // From build 101557 the field holds the message's address, which the
   // builder clones into a slot of its own.
   let mut into_slot = false;
   let mut loaded = Vec::new();
   let mut index = 0;
   flow::follow(ix.isa, head, input, |step, holds| {
      let at = index;
      index += 1;
      let fields = 0x20..0x400;
      let by_address = matches!(step.op, Op::Load { .. });
      match step.op {
         Op::Offset { reg, base, offset }
         | Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } if reg == (if by_address { by_ref } else { first })
            && holds(base)
            && fields.contains(&offset)
            && message.is_none() =>
         {
            cloned = head[at + 1..]
               .iter()
               .take(3)
               .position(flow::calls)
               .map(|call| at + 1 + call);
            message = cloned.map(|_| offset);
            into_slot = by_address;
         },
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if holds(base) && fields.contains(&offset) => loaded.push(offset),
         Op::LoadPair {
            base,
            offset,
            size: 8,
            ..
         } if holds(base) && fields.contains(&offset) => loaded.extend([offset, offset + 8]),
         _ => {},
      }
   });
   let message = message.ok_or("MessageContextMenu message field not found")?;
   let channel_id_offset = loaded
      .iter()
      .find_map(|&offset| {
         loaded
            .iter()
            .find(|&&other| other.abs_diff(offset) == 8)
            .map(|&other| other.min(offset))
      })
      .ok_or("MessageContextMenu id loads not found")?;

   let cloned = cloned.ok_or("MessageContextMenu message clone not found")?;
   let regs = regs_of(ix, &steps);
   let (from, holder) = if into_slot {
      moved_clone(ix, &steps, &regs, cloned)
         .ok_or("MessageContextMenu message clone's copy not found")?
   } else {
      (cloned + 1, ix.isa.ret())
   };
   let message_channel_offset = message_channel_offset(ix, &steps[from..], holder)
      .ok_or("MessageContextMenu channel_id offset not found")?;

   let calls = call_steps(&steps);
   let id_calls = calls.iter().filter_map(|&(at, callee)| {
      let named = matches!(regs[at][usize::from(value)], Val::Addr(_))
         && matches!(regs[at][usize::from(len)], Val::Imm(1..64));
      named.then_some(callee)
   });
   let with_id = most_common(id_calls, 3).ok_or("MenuItem::with_id not found")?;
   // `with_icon` keeps the icon as a `u16` first thing, from build 101557
   // after picking the item variant's slot for it, 17 steps in on macOS
   // x86-64 behind its frame pointer.
   let stores_icon = |callee: usize| {
      ix.func(callee).is_ok_and(|func| {
         func.flat_steps().iter().take(24).any(|step| {
            matches!(step.op, Op::Store {
               value: Value::Reg(stored),
               size: 2,
               ..
            } if stored == value)
         })
      })
   };
   let icon_calls = calls.iter().filter_map(|&(at, callee)| {
      matches!(regs[at][usize::from(value)], Val::Imm(_)).then_some(callee)
   });
   let mut icon_targets = icon_calls.collect::<Vec<_>>();
   icon_targets.retain(|&callee| stores_icon(callee));
   let with_icon = most_common(icon_targets, 2).ok_or("MenuItem::with_icon not found")?;
   let after_icon = calls
      .windows(2)
      .filter_map(|pair| (pair[0].1 == with_icon).then_some(pair[1].1));
   let pushed = most_common(after_icon, 3).ok_or("Vec<MenuItem>::push not found")?;
   let vec_push = VecPush::decode(ix, pushed)?;
   let size = vec_push.size();

   let with_color = with_color(ix, &build, &calls, &regs, [with_icon, with_id, pushed], value);

   let decoded = action_cores(ix, calls.iter().map(|&(_, callee)| callee).collect());
   // A constructor of another shape may decode too, so most must agree.
   let key = |found: &ActionCore| {
      (
         found.props_new,
         found.layout.props,
         found.layout.props_size,
         found.layout.action_tag,
         found.layout.on_click,
      )
   };
   let mut votes = HashMap::<_, usize>::new();
   for found in &decoded {
      *votes.entry(key(found)).or_default() += 1;
   }
   let winner = votes
      .iter()
      .max_by_key(|&(_, &count)| count)
      .filter(|&(_, &count)| count >= 2 && 2 * count > decoded.len())
      .map(|(&winner, _)| winner)
      .ok_or_else(|| {
         format!(
            "{} MenuItem::new cores decode, no majority agrees",
            decoded.len()
         )
      })?;
   let &ActionCore {
      props_new,
      layout: core,
   } = decoded
      .iter()
      .find(|found| key(found) == winner)
      .ok_or("no MenuItem::new core won")?;
   let layout = MenuLayout { size, ..core };
   let overflows = layout
      .props
      .checked_add(layout.props_size)
      .is_none_or(|end| end > layout.size);
   if overflows || layout.size > layout::SCRATCH_CAP {
      return Err(format!("MenuItem layout doesn't fit: {layout:x?}"));
   }
   Abi::plain(&[Ptr, Ptr, Scalar, Scalar]).check(ix, "MenuItem props", props_new)?;
   Abi::plain(&[Ptr, Ptr, Ptr, Scalar]).check(ix, "MenuItem::with_id", with_id)?;
   Abi::plain(&[Ptr, Ptr, Scalar]).check(ix, "MenuItem::with_icon", with_icon)?;
   if let Some(func) = with_color {
      Abi::plain(&[Ptr, Ptr, Scalar]).check(ix, "MenuItem::with_color", func)?;
   }
   Ok(MessageMenu {
      build_fn: build.start,
      message: usize::try_from(message).map_err(|err| err.to_string())?,
      message_id_offset: usize::try_from(channel_id_offset + 8).map_err(|err| err.to_string())?,
      channel_id_offset: usize::try_from(channel_id_offset).map_err(|err| err.to_string())?,
      message_channel_offset: usize::try_from(message_channel_offset)
         .map_err(|err| err.to_string())?,
      props_new,
      with_id,
      with_icon,
      with_color,
      vec_push,
      separator_tag: match vec_push {
         VecPush::Function { push, .. } => separator_tag(ix, &ix.func(push)?, &layout),
         VecPush::Inline { .. } => None,
      },
      layout,
   })
}

/// Each `MenuItem::Action` constructor core that `callees`, or what they call
/// within three calls, decode to.
#[cfg(desktop_locators)]
fn action_cores(ix: &Index<'_>, callees: Vec<usize>) -> Vec<ActionCore> {
   const SMALL: usize = 0x400;
   const DEPTH: usize = 3;
   let mut decoded = Vec::new();
   let mut seen = HashSet::new();
   let mut frontier = callees;
   for _ in 0..DEPTH {
      let mut next = Vec::new();
      for callee in frontier {
         let Some(func) = ix
            .func(callee)
            .ok()
            .filter(|func| func.size() <= SMALL && seen.insert(func.start))
         else {
            continue;
         };
         match action_core(ix, &func) {
            Some(core) => decoded.push(core),
            None => next.extend(func.calls()),
         }
      }
      frontier = next;
   }
   decoded
}

/// `MenuItem::with_color`, the small setter called with 2 (danger) within
/// two calls after `with_icon`, and with nothing else. Up to 2.0.2 the builder
/// calls it right before the push; 2.0.100825 builds the message's own
/// actions (Delete Message among them) in a helper the builder calls, and
/// runs another setter between the two there.
#[cfg(desktop_locators)]
fn with_color(
   ix: &Index<'_>,
   build: &Func<'_>,
   calls: &[(usize, usize)],
   regs: &[Regs],
   [with_icon, with_id, vec_push]: [usize; 3],
   value: Reg,
) -> Option<usize> {
   // The 2.0.2 setter is 33 bytes, a wrapper around the store.
   const SETTER: usize = 0x80;
   const AFTER: usize = 2;
   let mut setters = HashMap::<usize, bool>::new();
   let mut scan = |calls: &[(usize, usize)], regs: &[Regs]| {
      for (index, &(_, callee)) in calls.iter().enumerate() {
         if callee != with_icon {
            continue;
         }
         for &(at, setter) in calls.iter().skip(index + 1).take(AFTER) {
            if [with_icon, with_id, vec_push].contains(&setter) {
               break;
            }
            if !ix.func(setter).is_ok_and(|func| func.size() <= SETTER) {
               continue;
            }
            let danger = regs[at][usize::from(value)] == Val::Imm(2);
            *setters.entry(setter).or_insert(true) &= danger;
         }
      }
   };
   scan(calls, regs);
   let mut helpers = calls
      .iter()
      .map(|&(_, callee)| callee)
      .filter(|&callee| callee != build.start)
      .collect::<Vec<_>>();
   helpers.sort_unstable();
   helpers.dedup();
   for helper in helpers {
      let Ok(func) = ix.func(helper) else {
         continue;
      };
      if !func.calls().contains(&with_icon) {
         continue;
      }
      let steps = func.flat_steps();
      let regs = regs_of(ix, &steps);
      scan(&call_steps(&steps), &regs);
   }
   match setters
      .into_iter()
      .filter_map(|(setter, danger)| danger.then_some(setter))
      .collect::<Vec<_>>()[..]
   {
      [only] => Some(only),
      _ => None,
   }
}

/// Each call in `steps` with its step index.
#[cfg(desktop_locators)]
fn call_steps(steps: &[Step]) -> Vec<(usize, usize)> {
   steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         match step.op {
            Op::Call(callee) => Some((at, callee)),
            _ => None,
         }
      })
      .collect()
}

/// `&message.channel_id`'s offset in the message the builder cloned, which
/// `after` starts out holding in the return register: from the first call
/// passed the clone that, within a call or two, takes the field's address
/// into its second argument right at its head and calls with it, as the
/// permission check's channel lookup does.
#[cfg(desktop_locators)]
fn message_channel_offset(ix: &Index<'_>, after: &[Step], holder: Reg) -> Option<isize> {
   let mut passed = Vec::new();
   flow::follow(ix.isa, after, holder, |step, holds| {
      if let Op::Call(callee) = step.op {
         passed.extend(holding_args(ix, holds).into_iter().map(|arg| (callee, arg)));
      }
   });
   passed
      .into_iter()
      .find_map(|(callee, arg)| channel_lookup(ix, callee, arg, 2))
}

/// Where the builder copies the message it cloned into the stack slot its
/// call at `steps[cloned]` was handed: `(step, register)` with the register
/// holding the copy's address from that step on, the first argument of the
/// next call reading the slot, moved there from a callee-saved register.
#[cfg(desktop_locators)]
fn moved_clone(
   ix: &Index<'_>,
   steps: &[Step],
   regs: &[Regs],
   cloned: usize,
) -> Option<(usize, Reg)> {
   const MOVE: usize = 4;
   let (first, second) = (ix.isa.arg(0)?, ix.isa.arg(1)?);
   let Val::Stack(slot) = regs[cloned][usize::from(ix.isa.sret())] else {
      return None;
   };
   let copy = (cloned + 1..steps.len())
      .find(|&at| flow::calls(&steps[at]) && regs[at][usize::from(second)] == Val::Stack(slot))?;
   (copy.saturating_sub(MOVE)..copy).rev().find_map(|at| {
      match steps[at].op {
         Op::Move { dst, src } if dst == first && ix.isa.caller_saved() & 1 << src == 0 => {
            Some((at, src))
         },
         _ => None,
      }
   })
}

/// The argument registers `holds` says carry the value.
#[cfg(desktop_locators)]
fn holding_args(ix: &Index<'_>, holds: &dyn Fn(Reg) -> bool) -> Vec<Reg> {
   (0..4)
      .filter_map(|index| ix.isa.arg(index))
      .filter(|&arg| holds(arg))
      .collect()
}

/// The field offset `func`'s head takes from the message in `entry` into its
/// second argument, looking `depth - 1` calls deeper through the calls it
/// passes the message on to.
#[cfg(desktop_locators)]
fn channel_lookup(ix: &Index<'_>, func: usize, entry: Reg, depth: usize) -> Option<isize> {
   const CHECK: usize = 32;
   let second = ix.isa.arg(1)?;
   let mut head = ix.func(func).ok()?.flat_steps();
   head.truncate(CHECK);
   // The address goes straight into the lookup, not into a compare.
   let passed_on = |at: usize| {
      head[at + 1..]
         .iter()
         .take(3)
         .take_while(|step| step.writes & 1 << second == 0 || flow::calls(step))
         .any(flow::calls)
   };
   let moved_on = |at: usize, reg: Reg| {
      (at + 1..head.len().min(at + 4)).find(|&next| {
         head[next].op
            == Op::Move {
               dst: second,
               src: reg,
            }
      })
   };
   let mut found = None;
   let mut deeper = Vec::new();
   let mut index = 0;
   flow::follow(ix.isa, &head, entry, |step, holds| {
      let at = index;
      index += 1;
      match step.op {
         // From build 101557 one branch forms the address in another register
         // and moves it into the second argument.
         Op::Offset { reg, base, offset }
            if found.is_none()
               && base != ix.isa.sp()
               && holds(base)
               && (0x100..=0x300).contains(&offset)
               && (reg == second && passed_on(at)
                  || moved_on(at, reg).is_some_and(passed_on)) =>
         {
            found = Some(offset);
         },
         Op::Call(callee) => {
            deeper.extend(holding_args(ix, holds).into_iter().map(|arg| (callee, arg)));
         },
         _ => {},
      }
   });
   found.or_else(|| {
      (depth > 1)
         .then(|| {
            deeper
               .into_iter()
               .find_map(|(callee, arg)| channel_lookup(ix, callee, arg, depth - 1))
         })
         .flatten()
   })
}

/// A menu Discord builds for one thing, a person, a channel or a server,
/// and the step that turns its items into the menu it draws.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct TargetMenu {
   /// Takes the thing's id in the first argument after the return slot, by
   /// value.
   pub build: usize,
   /// `fn(out, &Vec<MenuItem>)`. Unlike the message menu, which hands its
   /// `Vec<MenuItem>` back to its caller, these convert it themselves, so a
   /// row has to be in the vec before the step runs. Windows compiles one
   /// step for all three menus and Linux one per menu, so the addresses
   /// repeat with the build.
   pub rows:  usize,
   /// Which argument after the return slot holds the id.
   pub id_arg: usize,
   /// `None` when the menu is built from the message menu's `MenuItem`s.
   pub items: Option<ItemMenu>,
}

/// The items 101056 rebuilt the server menu on. Each one carries a string id,
/// and the menu asks `select` for a row's click handler by that id.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ItemMenu {
   pub size:   usize,
   pub push:   VecPush,
   /// `fn(out, id: *const u8, len, label: &Text) -> out`.
   pub new:    usize,
   /// `fn(out: &mut Text, *const u8, len)`, the string type ids and labels
   /// are kept as.
   pub text:   usize,
   /// `fn(out, handler, id: &Text) -> out`, writing `action_tag` then an
   /// `Rc<dyn Fn>` to the click handler.
   pub select: usize,
   pub action_tag: u64,
}

/// The person, channel and server menus. Each is hooked on its own, since
/// 101056 rebuilt the server menu on items of another type.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TargetMenus {
   pub user:     Found<TargetMenu>,
   pub channel:  Found<TargetMenu>,
   pub group_dm: Found<TargetMenu>,
   pub guild:    Found<TargetMenu>,
}

/// The one builder that loads every one of `ids`, the ids Discord gives its
/// own rows through `with_id`. Those are the client's own analytics names, so
/// they outlive a menu being renamed.
#[cfg(desktop_locators)]
fn builder_of(ix: &Index<'_>, what: &str, ids: &[&[u8]]) -> Found<usize> {
   // 101321 on arm64 returns some ids from leaf functions that only load
   // the string and its hash, so their callers count as loading it.
   const THUNK: usize = 0x20;
   let loaders = |needle: &[u8]| {
      let mut found = ix
         .text(needle)
         .into_iter()
         .flat_map(|hit| ix.loads_of(hit..hit + 1))
         .filter_map(|(site, _)| ix.function(site))
         .flat_map(|func| {
            if func.end - func.start <= THUNK && func.calls().is_empty() {
               func.callers().iter().map(|caller| caller.start).collect()
            } else {
               vec![func.start]
            }
         })
         .collect::<Vec<_>>();
      found.sort_unstable();
      found.dedup();
      found
   };
   let (first, rest) = ids.split_first().ok_or("no ids to look for")?;
   let mut found = loaders(first);
   for needle in rest {
      let also = loaders(needle);
      found.retain(|start| also.contains(start));
   }
   if found.is_empty() {
      found = builder_through_helpers(ix, &ids.iter().map(|id| loaders(id)).collect::<Vec<_>>());
   }
   one(&format!("the {what} menu builder"), &found)
}

/// 100825 builds part of the channel menu's rows in a helper the builder
/// calls, so the builder is a function that loads each id itself or through
/// one of its direct callees. `loaders` holds each id's loaders.
#[cfg(desktop_locators)]
fn builder_through_helpers(ix: &Index<'_>, loaders: &[Vec<usize>]) -> Vec<usize> {
   let mut candidates = loaders
      .iter()
      .flatten()
      .filter_map(|&start| ix.func(start).ok())
      .flat_map(|func| {
         let callers = func
            .callers()
            .iter()
            .map(|caller| caller.start)
            .collect::<Vec<_>>();
         std::iter::once(func.start).chain(callers)
      })
      .collect::<Vec<_>>();
   candidates.sort_unstable();
   candidates.dedup();
   candidates.retain(|&start| {
      let Ok(func) = ix.func(start) else {
         return false;
      };
      let mut reach = func.calls();
      reach.push(start);
      loaders
         .iter()
         .all(|id| id.iter().any(|loader| reach.contains(loader)))
   });
   // The favorites menu embeds the channel menu, so it reaches every id too:
   // the builder is the candidate no other candidate is built around.
   let outer = candidates
      .iter()
      .copied()
      .filter(|&start| {
         ix.func(start).is_ok_and(|func| {
            func
               .calls()
               .iter()
               .any(|callee| *callee != start && candidates.contains(callee))
         })
      })
      .collect::<Vec<_>>();
   candidates.retain(|start| !outer.contains(start));
   candidates
}

/// Steps looked at before a builder starts on its items.
#[cfg(desktop_locators)]
const MENU_HEAD: usize = 64;

/// A menu built for one id, which comes in by value: nothing loads from that
/// argument, which is what tells a snowflake from a pointer.
#[cfg(desktop_locators)]
fn target_menu(ix: &Index<'_>, what: &str, ids: &[&[u8]]) -> Found<usize> {
   let id = ix.isa.slot_arg(0).ok_or("ISA has no first argument register")?;
   let build = builder_of(ix, what, ids)?;
   crate::locate::hookable(ix, build)?;
   let func = ix.func(build)?;
   if crate::locate::stack_arity(ix, &func).is_some_and(|args| args > 8) {
      return Err(format!("the {what} menu takes more than eight arguments"));
   }
   let steps = func.flat_steps();
   let head = &steps[..steps.len().min(MENU_HEAD)];
   let mut by_value = true;
   flow::follow(ix.isa, head, id, |step, holds| {
      match step.op {
         Op::Load { base, .. } | Op::LoadPair { base, .. } if holds(base) => by_value = false,
         _ => {},
      }
   });
   if by_value {
      Ok(build)
   } else {
      Err(format!("the {what} menu takes a pointer, not an id"))
   }
}

/// The step `build` ends on, reading the `Vec<MenuItem>` it filled: its
/// length at `+0x10`, over the pointer and capacity, and walking items
/// `item_size` apart. The `Vec`'s push reads the length too, and Windows on
/// arm64 calls it from the builders directly, but only the push stores it.
///
/// Windows compiles one step for all three menus. Linux compiles one per menu
/// and reaches two of them through a thunk, so a builder calling no step
/// itself is looked one call deeper, and no deeper than that, where a step
/// stops belonging to this menu alone.
#[cfg(desktop_locators)]
fn menu_rows(ix: &Index<'_>, build: usize, item_size: usize) -> Found<usize> {
   let vec = ix.isa.slot_arg(0).ok_or("ISA has no first argument register")?;
   let walks = |callee: usize| {
      crate::locate::hookable(ix, callee).is_ok()
         && ix.func(callee).is_ok_and(|func| {
            if crate::locate::stack_arity(ix, &func).is_some_and(|args| args > 8) {
               return false;
            }
            let head = func.head(MENU_HEAD);
            let reads_len = head.iter().any(|step| {
               matches!(
                  step.op,
                  Op::Load {
                     base,
                     offset: 0x10,
                     size: 8,
                     ..
                  } if base == vec
               )
            });
            // The stride reaches the decoder as the `lea` onto the next item, or
            // as the size an allocation is asked for, never as the `imul`.
            let strides = head.iter().any(|step| {
               match step.op {
                  Op::Offset { offset, .. } => {
                     usize::try_from(offset).is_ok_and(|at| at == item_size)
                  },
                  Op::Imm { value, .. } => {
                     usize::try_from(value).is_ok_and(|size| size == item_size)
                  },
                  _ => false,
               }
            });
            let mut grows = false;
            flow::follow(ix.isa, &head, vec, |step, holds| {
               if matches!(step.op, Op::Store { base, offset: 0x10, size: 8, .. } if holds(base)) {
                  grows = true;
               }
            });
            reads_len && strides && !grows
         })
   };
   let mut calls = ix.func(build)?.calls();
   calls.sort_unstable();
   calls.dedup();
   let direct = calls
      .iter()
      .copied()
      .filter(|&callee| walks(callee))
      .collect::<Vec<usize>>();
   if !direct.is_empty() {
      return only(direct, "the menu rows step");
   }
   let mut behind = Vec::new();
   for callee in calls {
      let Ok(func) = ix.func(callee) else {
         continue;
      };
      behind.extend(func.calls().into_iter().filter(|&step| walks(step)));
   }
   only(behind, "the menu rows step")
}

/// The menus on a person, a channel and a server.
///
/// One builder covers every place a person is right clicked (the member list,
/// a message's author, a voice channel, a DM) and names itself per place, so
/// the row ids are what it is found by. The server's rows are all shared with
/// a second menu drawing the same set elsewhere, which `MOVE_TO_MENU` is what
/// tells apart. `item_size` is the `MenuItem` stride from the message menu's
/// layout, which tells each menu's rows step from the other slice walks its
/// builder calls.
#[cfg(desktop_locators)]
pub fn target_menus(ix: &Index<'_>, item_size: usize) -> Found<TargetMenus> {
   if linux_arm64(ix) {
      return Err("target context menus are not on Linux arm64 yet".to_owned());
   }
   let menu = |what: &str, ids: &[&[u8]]| {
      let build = target_menu(ix, what, ids)?;
      match menu_rows(ix, build, item_size) {
         Ok(rows) => {
            Ok(TargetMenu {
               build,
               rows,
               id_arg: 0,
               items: None,
            })
         },
         Err(err) => item_menu(ix, build).map_err(|other| format!("{what} menu: {err}; {other}")),
      }
   };
   let menus = TargetMenus {
      user:     menu("user", &[b"GuildUserContextMenu", b"DMUserContextMenu"]),
      channel:  menu("channel", &[
         b"COLLAPSE_ALL_CATEGORIES",
         b"EDIT_CHANNEL",
         b"COPY_ID_CHANNEL",
      ]),
      group_dm: menu("group dm", &[b"EDIT_GDM", b"LEAVE_GROUP_DM", b"COPY_ID_CHANNEL"]),
      guild:    menu("server", &[
         b"GUILD_SERVER_LOCKDOWN_CONTEXT_MENU_LOCK",
         b"MOVE_TO_MENU",
         b"REPORT_SERVER_NO_NAME",
      ]),
   };
   match (&menus.user, &menus.channel, &menus.group_dm, &menus.guild) {
      (Err(user), Err(channel), Err(group_dm), Err(guild)) => {
         Err(format!("{user}; {channel}; {group_dm}; {guild}"))
      },
      _ => Ok(menus),
   }
}

/// Linux arm64 2498 loads the channel menu's row ids in helpers reached
/// through thunks, which [`builder_of`] does not follow.
#[cfg(desktop_locators)]
pub fn linux_arm64(ix: &Index<'_>) -> bool {
   ix.isa == crate::index::Isa::Aarch64 && ix.image.format == phoenix_hook::image::Format::Elf
}

/// The server menu since 101056: rows of another item type, pushed one call
/// at a time and found by the ids Discord's own rows use.
#[cfg(desktop_locators)]
fn item_menu(ix: &Index<'_>, build: usize) -> Found<TargetMenu> {
   let func = ix.func(build)?;
   let mut counts = HashMap::<usize, usize>::new();
   for callee in func.calls() {
      *counts.entry(callee).or_default() += 1;
   }
   let mut pushes = counts.into_iter().filter(|&(_, count)| count >= 8).collect::<Vec<_>>();
   pushes.sort_unstable_by_key(|&(callee, count)| (std::cmp::Reverse(count), callee));
   let push = pushes
      .iter()
      .find_map(|&(callee, _)| item_push(ix, callee))
      .ok_or("the server menu pushes no rows")?;
   let size = push.size();
   let rows = menu_rows(ix, build, size)?;
   let flat = func.flat_steps();
   let new = item_new(ix, &flat, b"privacy")?;
   let text = ix
      .func(new)?
      .flat_steps()
      .iter()
      .take(16)
      .find_map(|step| match step.op {
         Op::Call(target) => Some(target),
         _ => None,
      })
      .ok_or("the server menu item constructor makes no id")?;
   let id_arg = id_arg(ix, &flat[..flat.len().min(MENU_HEAD)])
      .ok_or_else(|| format!("the server menu {build:#x} takes no id"))?;
   let (select, action_tag) = item_select(ix, &func)?;
   Abi::sret(&[Ptr, Scalar, Ptr]).check(ix, "server menu item new", new)?;
   Abi::sret(&[Ptr, Scalar]).check(ix, "server menu text", text)?;
   Ok(TargetMenu {
      build,
      rows,
      id_arg,
      items: Some(ItemMenu {
         size,
         push,
         new,
         text,
         select,
         action_tag,
      }),
   })
}

/// The server menu's push when `callee` is one: `grow_one` where 2.0.101557
/// inlines it, else a push whose head copies a fixed item size. The builder's
/// most-called callee there is `_Unwind_Resume`, which neither matches.
#[cfg(desktop_locators)]
fn item_push(ix: &Index<'_>, callee: usize) -> Option<VecPush> {
   let fits = |size: &usize| (0x100..=layout::SCRATCH_CAP).contains(size);
   if let Ok(VecPush::Inline { grow, size }) = VecPush::decode(ix, callee) {
      return fits(&size).then_some(VecPush::Inline { grow, size });
   }
   let size = ix
      .func(callee)
      .ok()?
      .head(MENU_HEAD)
      .iter()
      .find_map(|step| {
         match step.op {
            Op::Imm { value, .. } => usize::try_from(value).ok(),
            _ => None,
         }
         .filter(fits)
      })?;
   Some(VecPush::Function { push: callee, size })
}

/// The constructor `steps` call with `id` and its length, the row id Discord
/// gives its own row.
#[cfg(desktop_locators)]
fn item_new(ix: &Index<'_>, steps: &[Step], id: &[u8]) -> Found<usize> {
   let (Some(ptr), Some(len)) = (ix.isa.slot_arg(0), ix.isa.slot_arg(1)) else {
      return Err("ISA has no argument registers".to_owned());
   };
   let mut addr = None;
   let mut size = None;
   let mut found = Vec::new();
   for step in steps {
      match step.op {
         Op::Addr { reg, target } if reg == ptr => addr = Some(target),
         Op::Imm { reg, value } if reg == len => size = Some(value),
         Op::Call(target) => {
            let named = addr.and_then(|at| ix.image.read(at, id.len())) == Some(id);
            if named && size == u64::try_from(id.len()).ok() {
               found.push(target);
            }
            addr = None;
            size = None;
         },
         _ => {
            if step.writes & (1 << ptr) != 0 {
               addr = None;
            }
            if step.writes & (1 << len) != 0 {
               size = None;
            }
         },
      }
   }
   found.sort_unstable();
   found.dedup();
   only(found, "the server menu item constructor")
}

/// The argument the builder spills first, which is the id: the store
/// lookups it runs take it from the stack, by reference on Linux and macOS
/// and by value on Windows, while the context stays in a register.
#[cfg(desktop_locators)]
fn id_arg(ix: &Index<'_>, head: &[Step]) -> Option<usize> {
   let sp = ix.isa.sp();
   let args = (0..3).map(|at| ix.isa.slot_arg(at)).collect::<Option<Vec<Reg>>>()?;
   let mut live = args.clone();
   let mut frames = HashSet::from([sp]);
   let mut sized = false;
   let probed = if ix.isa == crate::index::Isa::Aarch64 { 15 } else { 0 };
   for step in head {
      // Windows probes a large frame's stack with a call taking its size.
      let probe = std::mem::replace(
         &mut sized,
         matches!(step.op, Op::Imm { reg, .. } if reg == probed),
      );
      match step.op {
         Op::Offset { reg, base, .. }
         | Op::Move {
            dst: reg,
            src: base,
         } if frames.contains(&base) => {
            frames.insert(reg);
         },
         Op::Store {
            value: Value::Reg(value),
            base,
            size: 8,
            ..
         } if frames.contains(&base) => {
            if let Some(arg) = live.iter().position(|&reg| reg == value) {
               return Some(arg);
            }
         },
         Op::StorePair {
            values,
            base,
            size: 8,
            ..
         } if frames.contains(&base) => {
            if let Some(arg) = values
               .iter()
               .find_map(|&value| live.iter().position(|&reg| reg == value))
            {
               return Some(arg);
            }
         },
         Op::Call(_) if !probe => return None,
         _ => {},
      }
      for (arg, reg) in live.iter_mut().zip(&args) {
         if step.writes & (1 << *reg) != 0 {
            *arg = Reg::MAX;
         }
      }
   }
   None
}

/// The click handler the menu asks for each row's action, from the vtables
/// the builder's caller hands the menu: its `call` clears or tags the first
/// word of its return slot and stores a vtable two words on.
#[cfg(desktop_locators)]
fn item_select(ix: &Index<'_>, build: &Func<'_>) -> Found<(usize, u64)> {
   let out = ix.isa.slot().ok_or("ISA has no return slot")?;
   let mut found = Vec::new();
   for caller in build.callers().iter() {
      for step in caller.flat_steps() {
         let Op::Addr { target, .. } = step.op else {
            continue;
         };
         let words = (0..6)
            .map(|slot| ix.image.read_usize(target + slot * 8))
            .collect::<Option<Vec<usize>>>();
         let Some([_, size, align, _, _, call]) = words.as_deref() else {
            continue;
         };
         if *size > 0x100 || !align.is_power_of_two() || ix.func(*call).is_err() {
            continue;
         }
         let Ok(handler) = ix.func(*call) else {
            continue;
         };
         let mut tag = None;
         let mut vtable = false;
         let flat = handler.flat_steps();
         let head = &flat[..flat.len().min(MENU_HEAD)];
         flow::follow(ix.isa, head, out, |step, holds| {
            if let Some((base, 0, 8)) = clears(ix, step)
               && holds(base)
            {
               tag = Some(0);
            }
            match step.op {
               Op::Store {
                  value: Value::Imm(value),
                  base,
                  offset: 0,
                  size: 8,
               } if holds(base) => tag = Some(value),
               Op::Store {
                  value,
                  base,
                  offset: 0,
                  size: 8,
               } if holds(base) && ix.isa.is_zero(value) => tag = Some(0),
               Op::Store {
                  base,
                  offset: 16,
                  size: 8,
                  ..
               } if holds(base) => vtable = true,
               Op::StorePair {
                  base,
                  offset: 8 | 16,
                  size: 8,
                  ..
               } if holds(base) => vtable = true,
               _ => {},
            }
         });
         if let Some(tag) = tag.filter(|_| vtable) {
            found.push((*call, tag));
         }
      }
   }
   found.sort_unstable();
   found.dedup();
   only(found, "the server menu's click handler")
}

/// The server list menu's Mark As Read, run on `Context<Workspace>` with
/// neither an event nor a window.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum MarkRead {
   /// `(action, _, _, cx)`, which runs the menu's actions by name, so
   /// `mark-guild-read` among them, on the server id at `action + 24`.
   Action(usize),
   /// `call(&guild_id, _, _, cx)`, the row's own boxed handler.
   Row(usize),
}

impl std::fmt::Display for MarkRead {
   fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
      match self {
         Self::Action(func) => write!(out, "action {func:#x}"),
         Self::Row(func) => write!(out, "row {func:#x}"),
      }
   }
}

/// The server list menu's Mark As Read handler.
///
/// Where builds name the menu's actions, it is the one caller of the function
/// in `guild_menu.rs` matching an action against both `mark-guild-read` and
/// `mute-guild-for-`. From 2.0.101557 it compares `mark-guild-read` as two
/// overlapping immediate words, so its last eight bytes are what is found.
///
/// Before that, the server list menu builder (one of those loading "Hide
/// Muted Channels") boxes the server id beside the handler's `Fn` vtable in
/// one of the calls after the row's constructor: drop, size 8, align 8, then
/// `call_once`, `call_mut` and `call`, the last two one function.
#[cfg(desktop_locators)]
pub fn mark_read(ix: &Index<'_>) -> Found<MarkRead> {
   const ID: &[u8] = b"MARK_AS_READ";
   /// Calls past the row's constructor the boxing may sit behind.
   const AFTER: usize = 4;
   /// The last word of `mark-guild-read`.
   const TAIL: u64 = u64::from_le_bytes(*b"ild-read");
   let named = ix.literal(b"mark-guild-read");
   let actions = ix
      .literal(b"mute-guild-for-")
      .and(&ix.source("channel-list-view/src/guild_menu.rs"))
      .filter(|func| {
         named.iter().any(|them| them.start == func.start)
            || func
               .flat_steps()
               .iter()
               .any(|step| matches!(step.op, Op::Imm { value, .. } if value == TAIL))
      });
   if actions.iter().next().is_some() {
      let dispatch = actions.one("the server menu's action dispatcher")?;
      let handler = dispatch.callers().one("the server menu's action handler")?;
      return Ok(MarkRead::Action(handler.start));
   }
   let (Some(ptr), Some(len)) = (ix.isa.slot_arg(0), ix.isa.slot_arg(1)) else {
      return Err("ISA has no argument registers".to_owned());
   };
   let mut found = Vec::new();
   for builder in ix.literal(b"Hide Muted Channels").iter() {
      let calls = builder
         .flat_steps()
         .into_iter()
         .scan((None, None), |(addr, size), step| {
            let call = match step.op {
               Op::Addr { reg, target } if reg == ptr => {
                  *addr = Some(target);
                  None
               },
               Op::Imm { reg, value } if reg == len => {
                  *size = Some(value);
                  None
               },
               Op::Call(target) => {
                  let named = addr.and_then(|at| ix.image.read(at, ID.len())) == Some(ID)
                     && *size == u64::try_from(ID.len()).ok();
                  *addr = None;
                  *size = None;
                  Some((target, named))
               },
               _ => None,
            };
            Some(call)
         })
         .flatten()
         .collect::<Vec<_>>();
      let Some(row) = calls.iter().position(|&(_, named)| named) else {
         continue;
      };
      found.extend(
         calls[row + 1..]
            .iter()
            .take(AFTER)
            .find_map(|&(boxing, _)| row_handler(ix, boxing)),
      );
   }
   found.sort_unstable();
   found.dedup();
   only(found, "the server list menu's Mark As Read handler").map(MarkRead::Row)
}

/// The `call` of the first boxed `Fn` over a `u64` that `boxing` or a
/// function it calls, two calls deep, loads the vtable of.
#[cfg(desktop_locators)]
fn row_handler(ix: &Index<'_>, boxing: usize) -> Option<usize> {
   let mut level = vec![boxing];
   for _ in 0..3 {
      let mut next = Vec::new();
      for start in level {
         let Ok(func) = ix.func(start) else {
            continue;
         };
         for step in func.flat_steps() {
            let Op::Addr { target, .. } = step.op else {
               continue;
            };
            let words = (0..6)
               .map(|slot| ix.image.read_usize(target + slot * 8))
               .collect::<Option<Vec<usize>>>();
            let Some([_, 8, 8, once, call_mut, call]) = words.as_deref() else {
               continue;
            };
            if call_mut == call && ix.func(*call).is_ok() && ix.func(*once).is_ok() {
               return Some(*call);
            }
         }
         next.extend(func.calls());
      }
      level = next;
   }
   None
}

/// The menu a message search result opens: Discord's own short one (Pin,
/// Mark Unread, Copy Message Link, Delete), built on the result's message.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct SearchResultMenu {
   /// `fn(sret, &Message, ..) -> Vec<MenuItem>`, the message in the first
   /// argument after the return slot.
   pub build:             usize,
   /// `Message::id`, as Discord's `Message` serializer places it.
   pub message_id_offset: usize,
   /// `Message::channel_id`, where the serializer and the chat menu both
   /// read it.
   pub channel_id_offset: usize,
   /// The alignment both menus' pushes grow their `Vec<MenuItem>` with.
   pub item_align:        usize,
}

/// Callers the search result menu builder has, its search results view, so a
/// shared helper is never hooked.
#[cfg(desktop_locators)]
const SEARCH_CALLERS: usize = 1;

/// Steps of the search result menu's head that reach its message's ids.
#[cfg(desktop_locators)]
const SEARCH_HEAD: usize = 160;

/// The bytes one store writes: `len` of them at `base + offset`.
#[cfg(desktop_locators)]
#[derive(Clone, Copy)]
struct StoreSpan {
   base:   Reg,
   offset: isize,
   len:    usize,
}

/// The span an x86 string store such as `rep movsb` writes from `rdi`: as
/// many elements as `regs` holds in `rcx`, or with no known end.
#[cfg(desktop_locators)]
fn string_store(ix: &Index<'_>, step: &Step, regs: Option<&Regs>) -> Option<StoreSpan> {
   use iced_x86::{
      Mnemonic,
      OpKind,
   };
   const RCX: Reg = 1;
   const RDI: Reg = 7;
   let crate::index::Native::X86(mnemonic) = step.native else {
      return None;
   };
   let width: usize = match mnemonic {
      Mnemonic::Movsb | Mnemonic::Stosb => 1,
      Mnemonic::Movsw | Mnemonic::Stosw => 2,
      Mnemonic::Movsd | Mnemonic::Stosd => 4,
      Mnemonic::Movsq | Mnemonic::Stosq => 8,
      _ => return None,
   };
   let insn = crate::locate::http::x86_insn(ix.image, step)?;
   // SSE's `movsd` shares the mnemonic but writes no string.
   if !matches!(insn.op0_kind(), OpKind::MemoryESRDI | OpKind::MemoryESEDI) {
      return None;
   }
   let len = if insn.has_rep_prefix() {
      regs
         .and_then(|regs| {
            match regs[usize::from(RCX)] {
               Val::Imm(count) => usize::try_from(count).ok()?.checked_mul(width),
               _ => None,
            }
         })
         .unwrap_or(usize::MAX)
   } else {
      width
   };
   Some(StoreSpan {
      base: RDI,
      offset: 0,
      len,
   })
}

/// The span the store `step` makes, vector stores, pairs, string stores and
/// atomics included. `regs`, the registers before it, bound a `rep` store's
/// length. An atomic counts as a store whether or not it writes, as far as
/// its x86 operand reaches, or with no known end.
#[cfg(desktop_locators)]
fn store_span(ix: &Index<'_>, step: &Step, regs: Option<&Regs>) -> Option<StoreSpan> {
   if let Some(span) = string_store(ix, step, regs) {
      return Some(span);
   }
   if let Op::Atomic { base, offset } = step.op {
      let x86 = matches!(step.native, crate::index::Native::X86(_));
      let len = x86
         .then(|| crate::locate::http::x86_insn(ix.image, step))
         .flatten()
         .map(|insn| insn.memory_size().size())
         .filter(|&len| len > 0)
         .unwrap_or(usize::MAX);
      return Some(StoreSpan { base, offset, len });
   }
   if let Some(moved) = crate::locate::http::vector_move(ix.image, step)
      && !moved.load
      && moved.len > 0
   {
      return Some(StoreSpan {
         base:   moved.base,
         offset: moved.offset,
         len:    moved.len,
      });
   }
   let (base, offset, len) = match step.op {
      Op::Store {
         base, offset, size, ..
      }
      | Op::VecStore {
         base, offset, size, ..
      } => (base, offset, usize::from(size)),
      Op::StorePair {
         base, offset, size, ..
      }
      | Op::VecStorePair {
         base, offset, size, ..
      } => (base, offset, 2 * usize::from(size)),
      _ => return None,
   };
   Some(StoreSpan { base, offset, len })
}

/// `len` bytes written at `offset` of a return slot.
#[cfg(desktop_locators)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotWrite {
   offset: isize,
   len:    usize,
}

/// Every store `steps` make through the return slot in `out`, vector stores
/// included, one per store and in the order the passes find them.
#[cfg(desktop_locators)]
fn slot_stores(ix: &Index<'_>, steps: &[Step], out: Reg) -> Vec<SlotWrite> {
   use crate::locate::{
      regs_of,
      seeded_steps,
   };
   // Stores through an address derived from the slot, such as `out + 24`,
   // with the registers that bound a `rep` store's length.
   let seeded = seeded_steps(ix, steps.to_vec(), &[(out, 0)]);
   let regs = regs_of(ix, &seeded);
   let derived = seeded
      .iter()
      .zip(&regs)
      .filter_map(|(step, regs)| {
         let span = store_span(ix, step, Some(regs))?;
         let at = arg_offset(regs[usize::from(span.base)])?;
         Some((step.at, SlotWrite {
            offset: at + span.offset,
            len:    span.len,
         }))
      })
      .collect::<Vec<_>>();
   // Stores through copies and reloads of `out`. A store the seeded pass
   // found at the same offset is the same store, there with its known length.
   let mut stored = Vec::new();
   flow::follow(ix.isa, steps, out, |step, holds| {
      if let Some(span) = store_span(ix, step, None)
         && holds(span.base)
         && !derived
            .iter()
            .any(|&(at, write)| at == step.at && write.offset == span.offset)
      {
         stored.push(SlotWrite {
            offset: span.offset,
            len:    span.len,
         });
      }
   });
   stored.extend(derived.into_iter().map(|(_, write)| write));
   stored
}

/// The first store that reaches outside a `Vec`'s three words.
#[cfg(desktop_locators)]
fn past_vec(stores: &[SlotWrite]) -> Option<SlotWrite> {
   stores.iter().copied().find(|write| {
      write.offset < 0
         || isize::try_from(write.len).map_or(true, |len| write.offset.saturating_add(len) > 24)
   })
}

/// Bytes copied from the frame into the return slot.
#[cfg(desktop_locators)]
#[derive(Clone, Copy)]
struct SlotCopy {
   slot_offset:  isize,
   byte_len:     usize,
   frame_offset: isize,
}

/// Whether `copies` put each byte of the `Vec` at frame offset `local` at the
/// same offset of the slot, and nothing else.
#[cfg(desktop_locators)]
fn copies_vec(copies: &[SlotCopy], local: isize) -> bool {
   let mut covered = [false; 24];
   for copy in copies {
      if copy.frame_offset - local != copy.slot_offset {
         return false;
      }
      let Some(bytes) = usize::try_from(copy.slot_offset)
         .ok()
         .and_then(|start| covered.get_mut(start..start.checked_add(copy.byte_len)?))
      else {
         return false;
      };
      bytes.fill(true);
   }
   covered.iter().all(|&byte| byte)
}

/// The frame offset `reg` holds a word loaded from before `steps[at]`, when
/// a load in `steps[since..at]` put it there and nothing wrote `reg` since:
/// a word kept or copied from before `since` is the old `Vec`'s.
#[cfg(desktop_locators)]
fn fresh_word(
   steps: &[Step],
   states: &[crate::index::flow::Regs],
   since: usize,
   at: usize,
   reg: Reg,
) -> Option<isize> {
   use crate::index::flow::Val;
   let Val::Spilled {
      slot: from,
      bias: 0,
   } = states.get(at)?[usize::from(reg)]
   else {
      return None;
   };
   let loaded = (since..at)
      .rev()
      .find(|&index| matches!(steps[index].op, Op::Load { reg: to, size: 8, .. } if to == reg))?;
   // Nothing after the load writes `reg`, not even a move of the same word,
   // and no call clobbers it.
   steps[loaded + 1..at]
      .iter()
      .all(|step| step.writes & 1 << reg == 0 && !flow::calls(step))
      .then_some(from)
}

/// The registers a call takes arguments or a return slot in.
#[cfg(desktop_locators)]
pub(super) fn call_regs<'a>(ix: &'a Index<'_>) -> impl Iterator<Item = Reg> + 'a {
   (0..8)
      .filter_map(|index| ix.isa.arg(index))
      .chain([ix.isa.sret()])
}

/// Whether `step` hands other code its registers: a call, or a direct jump
/// out of `body`, the function's steps, which is a tail call. Indirect jumps
/// are left out: most are LLVM jump tables that stay in the function.
#[cfg(desktop_locators)]
pub(super) fn hands_off(body: &[Step], step: &Step) -> bool {
   flow::calls(step)
      || matches!(step.op, Op::Jump(target) if !body.iter().any(|step| step.at == target))
}

/// Whether `step` can hand other code its registers or leave `body`: a
/// [`hands_off`], or a jump through a register or memory, which may be a tail
/// call. For checks on what a `Vec` or return slot handed in is handed on to,
/// where a jump table that stays in the function fails closed too.
#[cfg(desktop_locators)]
pub(super) fn hands_off_or_leaves(body: &[Step], step: &Step) -> bool {
   hands_off(body, step) || flow::jumps_away(step)
}

/// The steps of the block that ends in the one return in `steps`: straight
/// from its first step, which a branch or jump lands on or which follows
/// one, to the return. Every path that returns runs all of it. `None` when
/// `steps` return in more than one place, or nowhere.
#[cfg(desktop_locators)]
fn return_block(steps: &[Step]) -> Option<std::ops::Range<usize>> {
   let mut rets = steps
      .iter()
      .enumerate()
      .filter(|(_, step)| step.op == Op::Ret)
      .map(|(index, _)| index);
   let end = rets.next()?;
   if rets.next().is_some() {
      return None;
   }
   let targets = steps
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::Branch(target) | Op::Jump(target) => Some(target),
            _ => None,
         }
      })
      .collect::<HashSet<_>>();
   let mut start = end;
   while start > 0
      && !targets.contains(&steps[start].at)
      && !matches!(steps[start - 1].op, Op::Branch(_) | Op::Jump(_))
   {
      start -= 1;
   }
   Some(start..end)
}

/// What [`track_vector`] made of a step.
#[cfg(desktop_locators)]
enum VectorStep {
   /// Not a vector step: the caller looks at it.
   Scalar,
   /// A vector load, overwrite or copy, now accounted for.
   Tracked,
   /// A vector store into the return slot of bytes from nowhere known.
   Unsourced,
}

/// The bytes `step`, one [`Op`] leaves as [`Op::Other`], can write through a
/// register `base` gives an offset for, as offsets past it: its destination
/// operand, or a string store's `rdi`. `None` when it writes through none;
/// unbounded when it can't tell how far, or can't be decoded at all.
#[cfg(desktop_locators)]
pub(super) fn written(
   ix: &Index<'_>,
   step: &Step,
   base: &dyn Fn(Reg) -> Option<isize>,
) -> Option<std::ops::Range<isize>> {
   use iced_x86::{
      OpKind,
      Register,
   };
   const ANY: std::ops::Range<isize> = isize::MIN..isize::MAX;
   if !matches!(step.native, crate::index::Native::X86(_)) {
      return Some(ANY);
   }
   let Some(insn) = crate::locate::http::x86_insn(ix.image, step) else {
      return Some(ANY);
   };
   if matches!(
      insn.mnemonic(),
      iced_x86::Mnemonic::Cmp
         | iced_x86::Mnemonic::Test
         | iced_x86::Mnemonic::Bt
         | iced_x86::Mnemonic::Push
         | iced_x86::Mnemonic::Nop
         | iced_x86::Mnemonic::Prefetchnta
         | iced_x86::Mnemonic::Prefetcht0
         | iced_x86::Mnemonic::Prefetcht1
         | iced_x86::Mnemonic::Prefetcht2
         | iced_x86::Mnemonic::Prefetchw
   ) {
      return None;
   }
   let at = |reg: Register| {
      reg.is_gpr64()
         .then(|| Reg::try_from(reg.number()).ok().and_then(base))
         .flatten()
   };
   (0..insn.op_count())
      .filter(|&op| op == 0 || insn.mnemonic() == iced_x86::Mnemonic::Xchg)
      .find_map(|op| {
         match insn.op_kind(op) {
            OpKind::Memory => {
               let from = at(insn.memory_base());
               if at(insn.memory_index()).is_some() {
                  return Some(ANY);
               }
               let start = from?;
               let len = isize::try_from(insn.memory_size().size()).unwrap_or(0);
               let disp = isize::try_from(insn.memory_displacement64().cast_signed()).ok();
               Some(match disp {
                  Some(disp) if insn.memory_index() == Register::None && len > 0 => {
                     start + disp..start + disp + len
                  },
                  _ => ANY,
               })
            },
            OpKind::MemoryESRDI | OpKind::MemoryESEDI => at(Register::RDI).map(|_| ANY),
            _ => None,
         }
      })
}

/// Follows `step` through the vector registers: `vregs` holds the frame
/// offset each was last loaded from, and a store of one into the return slot
/// joins `copies`. `frame` and `slot` give a base register's frame or slot
/// offset.
#[cfg(desktop_locators)]
fn track_vector(
   ix: &Index<'_>,
   step: &Step,
   frame: &dyn Fn(Reg) -> Option<isize>,
   slot: &dyn Fn(Reg) -> Option<isize>,
   vregs: &mut HashMap<usize, isize>,
   copies: &mut Vec<SlotCopy>,
) -> VectorStep {
   let Some(moved) = crate::locate::http::vector_move(ix.image, step) else {
      // Any other instruction the decoder doesn't model could write a vector
      // register, so none keeps the frame bytes it was loaded from, and one
      // that writes the return slot, like `movq [rdi], xmm0` or `rep movsb`,
      // isn't a copy this follows.
      if step.op == Op::Other {
         vregs.clear();
         if written(ix, step, slot).is_some() {
            return VectorStep::Unsourced;
         }
         return VectorStep::Tracked;
      }
      return VectorStep::Scalar;
   };
   if moved.len == 0 {
      vregs.remove(&moved.vreg);
   } else if moved.load {
      match frame(moved.base) {
         Some(at) => vregs.insert(moved.vreg, at + moved.offset),
         None => vregs.remove(&moved.vreg),
      };
   } else if let Some(at) = slot(moved.base) {
      let Some(&from) = vregs.get(&moved.vreg) else {
         return VectorStep::Unsourced;
      };
      copies.push(SlotCopy {
         slot_offset:  at + moved.offset,
         byte_len:     moved.len,
         frame_offset: from,
      });
   }
   VectorStep::Tracked
}

/// Whether `func` hands `appends`, a push and the `grow_one` it inlines as,
/// one local `Vec` and returns it by copying all three of its words, each to
/// the same offset of its return slot, which it writes nothing else to.
#[cfg(desktop_locators)]
fn returns_pushed_local(
   ix: &Index<'_>,
   func: &Func<'_>,
   appends: &[usize],
   layout: GrowLayout,
) -> bool {
   let body = crate::locate::seeded_steps(ix, func.flat_steps(), &[(ix.isa.sret(), 0)]);
   // A jump through a register or a table could land partway into the
   // return block, past some of the copies.
   if body.iter().any(flow::jumps_away) {
      return false;
   }
   let Some(block) = return_block(&body) else {
      return false;
   };
   let mut all_states = crate::locate::regs_of(ix, &body);
   unspill_slot(ix, &body, &mut all_states);
   // A call or tail jump handed the slot could rewrite it after the copy.
   let on_stack = stack_handed(ix, &body, &all_states, |val| arg_offset(val).is_some());
   let hands_slot = body
      .iter()
      .zip(&all_states)
      .zip(on_stack)
      .any(|((step, regs), on_stack)| {
         hands_off(&body, step)
            && (on_stack || call_regs(ix).any(|reg| arg_offset(regs[usize::from(reg)]).is_some()))
      });
   if hands_slot {
      return false;
   }
   let steps = &body[..block.end];
   let states = &all_states[..block.end];
   let mut local = None;
   // The last push or the return block's start, whichever came later: words
   // count only when loaded at or after it.
   let mut since = 0;
   // Frame offsets the vector registers were last loaded from.
   let mut vregs = HashMap::<usize, isize>::new();
   let mut copies = Vec::new();
   for (index, (step, regs)) in steps.iter().zip(states).enumerate() {
      // Only copies every returning path makes count, of words loaded on it.
      if index == block.start {
         copies.clear();
         vregs.clear();
         since = index;
      }
      let of = |reg: Reg| regs[usize::from(reg)];
      let frame = |reg: Reg| frame_of(regs, reg);
      let slot = |reg: Reg| arg_offset(of(reg));
      if matches!(step.op, Op::Call(target) if appends.contains(&target)) {
         match (local, ix.isa.arg(0).and_then(frame)) {
            (_, None) => return false,
            (Some(seen), Some(at)) if seen != at => return false,
            (_, at) => local = at,
         }
         // Only copies made after the last push carry its final words.
         copies.clear();
         since = since.max(index);
      } else if local.is_some_and(|local| touches_local(ix, steps, step, regs, local)) {
         // An extend or an inlined push's len step changes the Vec too.
         copies.clear();
         vregs.clear();
         since = since.max(index);
      }
      if flow::calls(step) {
         vregs.clear();
         continue;
      }
      match track_vector(ix, step, &frame, &slot, &mut vregs, &mut copies) {
         VectorStep::Scalar => {},
         VectorStep::Tracked => continue,
         VectorStep::Unsourced => return false,
      }
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } if let Some(at) = slot(base) => {
            let Some(from) = fresh_word(steps, states, since, index, value) else {
               return false;
            };
            copies.push(SlotCopy {
               slot_offset:  at + offset,
               byte_len:     8,
               frame_offset: from,
            });
         },
         Op::Store { base, .. }
         | Op::StorePair { base, .. }
         | Op::VecStore { base, .. }
         | Op::VecStorePair { base, .. }
         | Op::Atomic { base, .. }
            if slot(base).is_some() =>
         {
            return false;
         },
         _ => {},
      }
   }
   local.is_some_and(|local| {
      copies_vec(&copies, local)
         && !rewrites_local(ix, &body, &all_states, block.end, appends, local, layout)
   })
}

/// Whether `callee`, handed a `Vec` in its first argument, only appends
/// `layout` items to it, as `Vec::extend` does: it hands the `Vec` only to
/// one [`reserve`](crate::locate::vec_push::reserve) and writes only `len`,
/// to a value that can be a grown `len`.
#[cfg(desktop_locators)]
fn extends_vec(ix: &Index<'_>, callee: usize, layout: GrowLayout) -> bool {
   let (Some(raw), Ok(func)) = (ix.isa.arg(0), ix.func(callee)) else {
      return false;
   };
   let steps = seeded_steps(ix, func.flat_steps(), &[(raw, 0)]);
   let states = regs_of(ix, &steps);
   let on_stack = stack_handed(ix, &steps, &states, |val| arg_offset(val).is_some());
   let mut reserved = false;
   for ((step, regs), on_stack) in steps.iter().zip(&states).zip(on_stack) {
      let vec = |reg: Reg| arg_offset(regs[usize::from(reg)]);
      if hands_off_or_leaves(&steps, step) {
         if on_stack {
            return false;
         }
         let mut handed = call_regs(ix).filter(|&reg| vec(reg).is_some()).peekable();
         if handed.peek().is_none() {
            continue;
         }
         let is_reserve = matches!(step.op, Op::Call(target)
            if crate::locate::vec_push::reserve(ix, target) == Some(layout));
         if reserved || !is_reserve || vec(raw) != Some(0) || !handed.all(|reg| reg == raw) {
            return false;
         }
         reserved = true;
         continue;
      }
      match store_span(ix, step, Some(regs)) {
         Some(span) => {
            if vec(span.base).is_some_and(|at| at + span.offset != 16 || span.len != 8) {
               return false;
            }
            // Only a value that can't be a grown `len` rejects.
            let wrong = |value: Value| {
               if constant(ix, regs, value).is_some() {
                  return true;
               }
               let Value::Reg(reg) = value else {
                  return false;
               };
               let len = crate::locate::ARG + 16;
               match regs[usize::from(reg)] {
                  Val::Spilled { slot, bias } if slot == len => bias < 0,
                  Val::Spilled { slot, .. } => {
                     (crate::locate::ARG..crate::locate::ARG + 24).contains(&slot)
                  },
                  Val::Stack(_) | Val::Addr(_) | Val::Returned(_) => true,
                  Val::Unknown | Val::Imm(_) => false,
               }
            };
            // A write to `len` whose value isn't read off it, an atomic
            // `lock sub` say, can shrink it.
            let words = stored_words(ix, step);
            let to_len = |&(base, offset, _): &(Reg, isize, Value)| {
               vec(base).is_some_and(|at| at + offset == 16)
            };
            let unread = vec(span.base).is_some() && !words.iter().any(to_len);
            let bad = words.iter().any(|word| to_len(word) && wrong(word.2));
            if unread || bad {
               return false;
            }
         },
         None => {
            if step.op == Op::Other && written(ix, step, &vec).is_some() {
               return false;
            }
         },
      }
   }
   reserved
}

/// Whether `steps`, laid out to return at `end`, can put another `Vec` in the
/// local at `local` once one of `appends` has pushed to it: any write over it
/// but an inlined push's `len + 1`, or a hand-off of it that isn't another
/// push or an [`extends_vec`] by `layout` items.
///
/// Without a graph of the blocks, that is every step from the first push on,
/// from the start of any loop back to before it, and past `end` when a step
/// there jumps back, so a rewrite on any branch counts.
#[cfg(desktop_locators)]
fn rewrites_local(
   ix: &Index<'_>,
   steps: &[Step],
   states: &[crate::index::flow::Regs],
   end: usize,
   appends: &[usize],
   local: isize,
   layout: GrowLayout,
) -> bool {
   use crate::index::flow::Val;
   let pushes = |step: &Step| matches!(step.op, Op::Call(target) if appends.contains(&target));
   let Some(first) = steps[..end].iter().position(pushes) else {
      return true;
   };
   let target = |step: &Step| {
      match step.op {
         Op::Jump(to) | Op::Branch(to) => steps.iter().position(|step| step.at == to),
         _ => None,
      }
   };
   // An arm that fills the local and jumps past the push returns a Vec no
   // push made. Branches past it, as when a grow or a loop is skipped, leave
   // the local as it was.
   let starts = steps.iter().filter_map(target).collect::<HashSet<_>>();
   let fills_and_skips = steps[..first].iter().enumerate().any(|(at, step)| {
      if !matches!(step.op, Op::Jump(_)) || !target(step).is_some_and(|to| to > first && to < end) {
         return false;
      }
      let start = (0..at)
         .rev()
         .find(|&before| {
            starts.contains(&(before + 1))
               || matches!(steps[before].op, Op::Jump(_) | Op::Branch(_) | Op::Ret)
         })
         .map_or(0, |before| before + 1);
      (start..at).any(|arm| touches_local(ix, steps, &steps[arm], &states[arm], local))
   });
   if fills_and_skips {
      return true;
   }
   let from = steps[first..]
      .iter()
      .filter_map(target)
      .fold(first, usize::min);
   let to = if steps[end..]
      .iter()
      .any(|step| target(step).is_some_and(|at| at < end))
   {
      steps.len()
   } else {
      end
   };
   let inline = steps[from..to].iter().any(|step| {
      matches!(step.op, Op::Call(push) if appends.contains(&push)
         && matches!(VecPush::decode(ix, push), Ok(VecPush::Inline { .. })))
   });
   let vec = local..local + 24;
   let len = local + 16;
   // An address in it stored before the push can still reach a call after.
   let on_stack = stack_handed(
      ix,
      steps,
      states,
      |val| matches!(val, Val::Stack(at) if vec.contains(&at)),
   );
   steps
      .iter()
      .zip(states)
      .zip(on_stack)
      .take(to)
      .skip(from)
      .any(|((step, regs), on_stack)| {
         if on_stack {
            return true;
         }
         if !touches_local(ix, steps, step, regs, local) {
            return false;
         }
         if hands_off(steps, step) {
            // Another push or an `extend` keeps the local the push's Vec on
            // any path after it.
            let first = ix.isa.arg(0);
            let only_first = call_regs(ix)
               .filter(|&reg| frame_of(regs, reg).is_some_and(|at| vec.contains(&at)))
               .all(|reg| Some(reg) == first);
            let extends = first.and_then(|reg| frame_of(regs, reg)) == Some(local)
               && only_first
               && (pushes(step)
                  || matches!(step.op, Op::Call(callee) if extends_vec(ix, callee, layout)));
            return !extends;
         }
         let steps_len = matches!(step.op, Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } if frame_of(regs, base).map(|at| at + offset) == Some(len)
            && regs[usize::from(value)] == Val::Spilled { slot: len, bias: 1 });
         !(inline && steps_len)
      })
}

/// The frame offset `reg` holds an address at, below the arguments.
#[cfg(desktop_locators)]
fn frame_of(regs: &crate::index::flow::Regs, reg: Reg) -> Option<isize> {
   use crate::{
      index::flow::Val,
      locate::ARG,
   };
   match regs[usize::from(reg)] {
      Val::Stack(at) if at < ARG / 2 => Some(at),
      _ => None,
   }
}

/// Whether `step` writes any of the 24 bytes of the `Vec` at frame offset
/// `local`, or hands a call or tail jump a pointer into them.
#[cfg(desktop_locators)]
fn touches_local(
   ix: &Index<'_>,
   steps: &[Step],
   step: &Step,
   regs: &crate::index::flow::Regs,
   local: isize,
) -> bool {
   touches_frame(ix, steps, step, regs, local..local + 24)
}

/// Whether `step` writes any of the frame bytes `vec`, or hands a call or
/// tail jump a pointer into them.
#[cfg(desktop_locators)]
fn touches_frame(
   ix: &Index<'_>,
   steps: &[Step],
   step: &Step,
   regs: &crate::index::flow::Regs,
   vec: std::ops::Range<isize>,
) -> bool {
   let frame = |reg: Reg| frame_of(regs, reg);
   if hands_off(steps, step) {
      return call_regs(ix).any(|reg| frame(reg).is_some_and(|at| vec.contains(&at)));
   }
   // An address in them stored anywhere can reach a call on the stack.
   let inside = |reg: Reg| frame(reg).is_some_and(|at| vec.contains(&at));
   let escapes = match step.op {
      Op::Store {
         value: Value::Reg(value),
         ..
      } => inside(value),
      Op::StorePair { values, .. } => values.into_iter().any(inside),
      _ => false,
   };
   if escapes {
      return true;
   }
   let span = match store_span(ix, step, Some(regs)) {
      Some(span) => {
         frame(span.base).map(|at| {
            let start = at + span.offset;
            start..start.saturating_add(isize::try_from(span.len).unwrap_or(isize::MAX))
         })
      },
      None if step.op == Op::Other => written(ix, step, &frame),
      None => None,
   };
   span.is_some_and(|span| span.start < vec.end && vec.start < span.end)
}

/// `states` with every word reloaded from a frame slot that holds the return
/// slot, as builds that save it across calls reload it, standing for the
/// return slot itself. A slot counts only when the return slot is all that
/// is ever stored there.
#[cfg(desktop_locators)]
fn unspill_slot(ix: &Index<'_>, steps: &[Step], states: &mut [crate::index::flow::Regs]) {
   use crate::{
      index::flow::Val,
      locate::ARG,
   };
   let save = |step: &Step, regs: &crate::index::flow::Regs| {
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } if arg_offset(regs[usize::from(value)]) == Some(0) => {
            frame_of(regs, base).map(|at| at + offset)
         },
         _ => None,
      }
   };
   let saved = steps
      .iter()
      .zip(&*states)
      .filter_map(|(step, regs)| save(step, regs))
      .collect::<HashSet<_>>()
      .into_iter()
      .filter(|&at| {
         steps.iter().zip(&*states).all(|(step, regs)| {
            save(step, regs) == Some(at) || !touches_frame(ix, steps, step, regs, at..at + 8)
         })
      })
      .collect::<HashSet<_>>();
   if saved.is_empty() {
      return;
   }
   for val in states.iter_mut().flatten() {
      if let Val::Spilled { slot, bias } = *val
         && saved.contains(&slot)
      {
         *val = Val::Stack(ARG + bias);
      }
   }
}

/// For each of `steps`, whether it is a call or tail jump that can get a value
/// `tracked` picks out as a stack argument.
#[cfg(desktop_locators)]
pub(super) fn stack_handed(
   ix: &Index<'_>,
   steps: &[Step],
   states: &[crate::index::flow::Regs],
   tracked: impl Fn(crate::index::flow::Val) -> bool,
) -> Vec<bool> {
   // Each frame word that has held such a value. Steps run in address order
   // across branches, so a write on one arm doesn't clear a word the other
   // arm stored; a call can also leave the words it is handed as they were.
   let mut stored = Vec::new();
   steps
      .iter()
      .zip(states)
      .map(|(step, regs)| {
         if hands_off_or_leaves(steps, step) {
            passes_on_stack(ix, steps, step, regs, &stored)
         } else {
            track_stores(ix, step, regs, &mut stored, &tracked);
            false
         }
      })
      .collect()
}

/// `stored`, the frame words that have held a value `tracked` picks out,
/// after `step` writes the frame. Words stay in it once there, so a write
/// that only some paths make can't hide one.
#[cfg(desktop_locators)]
fn track_stores(
   ix: &Index<'_>,
   step: &Step,
   regs: &crate::index::flow::Regs,
   stored: &mut Vec<isize>,
   tracked: impl Fn(crate::index::flow::Val) -> bool,
) {
   if let Some(pushed) = pushed(ix, step) {
      let Some(at) = frame_of(regs, ix.isa.sp()).map(|sp| sp - 8) else {
         return;
      };
      let holds = match pushed {
         Pushed::Reg(value) => tracked(regs[usize::from(value)]),
         Pushed::Mem { base, offset } => {
            frame_of(regs, base).is_some_and(|word| stored.contains(&(word + offset)))
         },
         Pushed::Unknown => true,
      };
      if holds {
         stored.push(at);
      }
      return;
   }
   let (values, base, offset) = match step.op {
      Op::Store {
         value: Value::Reg(value),
         base,
         offset,
         size: 8,
      } => ([Some(value), None], base, offset),
      Op::StorePair {
         values: [first, second],
         base,
         offset,
         size: 8,
      } => ([Some(first), Some(second)], base, offset),
      _ => return,
   };
   let Some(at) = frame_of(regs, base).map(|at| at + offset) else {
      return;
   };
   for (word, value) in values.into_iter().enumerate() {
      let Some(value) = value else {
         continue;
      };
      if tracked(regs[usize::from(value)]) {
         stored.push(at + 8 * isize::try_from(word).unwrap_or(0));
      }
   }
}

/// What an x86 `push` puts below the stack pointer.
#[cfg(desktop_locators)]
enum Pushed {
   Reg(Reg),
   /// The 8 bytes at `base + offset`.
   Mem {
      base:   Reg,
      offset: isize,
   },
   /// A value this can't name.
   Unknown,
}

/// What `step` pushes, when it is an x86 `push` of anything but an
/// immediate. A 16-bit push names nothing.
#[cfg(desktop_locators)]
fn pushed(ix: &Index<'_>, step: &Step) -> Option<Pushed> {
   use iced_x86::OpKind;
   // A seeded step has no bytes and carries the first step's mnemonic.
   if step.len == 0
      || !matches!(
         step.native,
         crate::index::Native::X86(iced_x86::Mnemonic::Push)
      )
   {
      return None;
   }
   let Some(insn) = super::http::x86_insn(ix.image, step) else {
      return Some(Pushed::Unknown);
   };
   let named = match insn.op0_kind() {
      OpKind::Register => {
         let reg = insn.op0_register();
         reg.is_gpr64()
            .then(|| Reg::try_from(reg.number()).ok())
            .flatten()
            .map(Pushed::Reg)
      },
      OpKind::Memory => {
         super::memory_operand(&insn)
            .filter(|&(_, _, size)| size == 8)
            .map(|(base, offset, _)| Pushed::Mem { base, offset })
      },
      OpKind::Immediate8
      | OpKind::Immediate8to64
      | OpKind::Immediate16
      | OpKind::Immediate32to64 => return None,
      _ => None,
   };
   Some(named.unwrap_or(Pushed::Unknown))
}

/// Whether the call or tail jump `step` in `body` can get one of the frame
/// words `stored` as a stack argument: one its callee reads, or any when the
/// callee isn't known.
#[cfg(desktop_locators)]
fn passes_on_stack(
   ix: &Index<'_>,
   body: &[Step],
   step: &Step,
   regs: &crate::index::flow::Regs,
   stored: &[isize],
) -> bool {
   if stored.is_empty() {
      return false;
   }
   let Some(sp) = frame_of(regs, ix.isa.sp()) else {
      return true;
   };
   // Stack arguments are counted from the callee's entry, past the return
   // address an x86 call pushes; a tail jump pushes none.
   let pushed = match ix.isa {
      crate::index::Isa::X86_64 { .. } if flow::calls(step) => 8,
      _ => 0,
   };
   let read = match step.op {
      Op::Call(callee) => Some(callee),
      Op::Jump(callee) if hands_off(body, step) => Some(callee),
      _ => None,
   }
   .and_then(|callee| ix.func(callee).ok())
   .and_then(|func| stack_reads(ix, &func, 3));
   stored.iter().any(|&at| {
      crate::locate::stack_arg(ix, at - sp + pushed)
         .is_some_and(|arg| read.is_none_or(|read| arg < read))
   })
}

/// How many stack arguments `func` reads, counting those it hands on unread
/// to the functions it tail calls, `depth` deep. `None` past that, or when
/// it jumps through a register or memory.
#[cfg(desktop_locators)]
fn stack_reads(ix: &Index<'_>, func: &Func<'_>, depth: u8) -> Option<usize> {
   let steps = func.flat_steps();
   let mut reads = crate::locate::stack_arity(ix, func)
      .unwrap_or(0)
      .max(stack_reads_in_place(ix, func)?);
   for step in &steps {
      if flow::calls(step) || !hands_off_or_leaves(&steps, step) {
         continue;
      }
      let (Op::Jump(target), Some(depth)) = (step.op, depth.checked_sub(1)) else {
         return None;
      };
      reads = reads.max(stack_reads(ix, &ix.func(target).ok()?, depth)?);
   }
   Some(reads)
}

/// How many stack arguments `func` reads through any x86 instruction that
/// takes memory, where [`crate::locate::stack_arity`] counts the loads that
/// start on an argument: also `push [rsp + 0x10]`, `add rax, [rsp + 0x10]`,
/// a compare, or a load of part of one. Any part of an argument counts as all
/// of it. `None` when one indexes off the stack, which can reach any.
#[cfg(desktop_locators)]
fn stack_reads_in_place(ix: &Index<'_>, func: &Func<'_>) -> Option<usize> {
   use iced_x86::OpKind;

   use crate::index::flow::Val;
   let width = isize::try_from(ix.image.pointer_width).ok()?;
   let steps = crate::locate::framed_steps(func);
   let mut reads = Some(0);
   flow::walk(ix.isa, &steps, |_, step, vals| {
      if !matches!(step.native, crate::index::Native::X86(_)) {
         return;
      }
      let Some(insn) = crate::locate::http::x86_insn(ix.image, step) else {
         return;
      };
      for op in 0..insn.op_count() {
         if insn.op_kind(op) != OpKind::Memory {
            continue;
         }
         let base = insn.memory_base();
         let at = base
            .is_gpr64()
            .then(|| Reg::try_from(base.number()).ok())
            .flatten()
            .map(|reg| vals[usize::from(reg)]);
         if matches!(at, Some(Val::Stack(_))) && insn.memory_index() != iced_x86::Register::None {
            reads = None;
            continue;
         }
         let (Some(Val::Stack(at)), Ok(disp), Ok(len)) = (
            at,
            isize::try_from(insn.memory_displacement64().cast_signed()),
            isize::try_from(insn.memory_size().size().max(1)),
         ) else {
            continue;
         };
         // Each slot from the one holding the first byte to the last byte's.
         let start = at + disp;
         reads = reads.map(|reads| {
            (start - width + 1..start + len)
               .filter_map(|at| crate::locate::stack_arg(ix, at))
               .fold(reads, |reads, arg| reads.max(arg + 1))
         });
      }
   });
   reads
}

/// A call or tail jump the return slot reaches.
#[cfg(desktop_locators)]
#[derive(Clone, Copy)]
struct SlotCall {
   at:      usize,
   /// The callee to check as the fill, when this is a direct call.
   callee:  Option<usize>,
   /// Whether the callee gets the slot in its own return slot register.
   in_sret: bool,
}

/// The one call `steps` hand their own return slot to, in any argument, when
/// that callee fills it with the `Vec<MenuItem>` `appends`, a push and the
/// `grow_one` it inlines as, append to: it writes nothing outside the `Vec`'s
/// three words, and those words are the local `Vec` it hands them, copied
/// over word for word after the last push.
#[cfg(desktop_locators)]
fn menu_vec_fill(
   ix: &Index<'_>,
   steps: &[Step],
   appends: &[usize],
   layout: GrowLayout,
) -> Found<usize> {
   use crate::locate::ARG;
   let sret = ix.isa.sret();
   // Each call or tail jump the slot reaches, in any argument.
   let mut handed = Vec::new();
   flow::follow(ix.isa, steps, sret, |step, holds| {
      if hands_off_or_leaves(steps, step) && call_regs(ix).any(&holds) {
         let callee = match step.op {
            Op::Call(callee) => Some(callee),
            _ => None,
         };
         handed.push(SlotCall {
            at: step.at,
            callee,
            in_sret: holds(sret),
         });
      }
   });
   // And each that gets an address inside it, such as `out + 8`, or the
   // slot or an address in it on the stack.
   let seeded = seeded_steps(ix, steps.to_vec(), &[(sret, 0)]);
   let states = regs_of(ix, &seeded);
   let on_stack = stack_handed(ix, &seeded, &states, |val| arg_offset(val).is_some());
   for ((step, regs), on_stack) in seeded.iter().zip(&states).zip(on_stack) {
      if hands_off_or_leaves(&seeded, step)
         && (on_stack
            || call_regs(ix)
               .any(|reg| matches!(regs[usize::from(reg)], Val::Stack(at) if at > ARG)))
      {
         handed.push(SlotCall {
            at:      step.at,
            callee:  None,
            in_sret: false,
         });
      }
   }
   let fill = |callee: usize| {
      ix.func(callee).is_ok_and(|func| {
         past_vec(&slot_stores(ix, &func.flat_steps(), sret)).is_none()
            && returns_pushed_local(ix, &func, appends, layout)
      })
   };
   // Any other call could write the slot after the fill, so there is none.
   let [
      SlotCall {
         at,
         callee: Some(callee),
         in_sret,
      },
   ] = handed[..]
   else {
      let sites = handed
         .iter()
         .map(|call| format!("{:#x}", call.at))
         .collect::<Vec<_>>();
      return Err(format!(
         "the search result menu's return slot reaches {} calls or tail jumps, not one fill: {}",
         handed.len(),
         sites.join(", ")
      ));
   };
   // The callee checks read the slot from its return slot register.
   if !in_sret {
      return Err(format!(
         "{callee:#x}, the one call the search result menu hands its return slot, gets it in \
          another register than its own return slot"
      ));
   }
   // A path that returns without it leaves the slot unwritten.
   if !every_return_runs(steps, at) {
      return Err(format!(
         "the search result menu can return without its fill call at {at:#x}"
      ));
   }
   if fill(callee) {
      Ok(callee)
   } else {
      Err(format!(
         "{callee:#x}, the one call the search result menu hands its return slot, does not fill \
          it with the Vec<MenuItem> its push appends to"
      ))
   }
}

/// Whether every path through `body`, the function's steps, from its start
/// to a return or a jump out runs the step at `at` first. A path that
/// reaches a jump through a register or a table first doesn't, since where
/// it lands isn't decoded, and neither does a branch out of `body` or a step
/// falling off its end.
#[cfg(desktop_locators)]
fn every_return_runs(body: &[Step], at: usize) -> bool {
   use iced_x86::Mnemonic;
   let index = body
      .iter()
      .enumerate()
      .map(|(index, step)| (step.at, index))
      .collect::<HashMap<_, _>>();
   let mut seen = vec![false; body.len()];
   let mut todo = vec![0];
   while let Some(next) = todo.pop() {
      let step = &body[next];
      if step.at == at || std::mem::replace(&mut seen[next], true) {
         continue;
      }
      if step.op == Op::Ret || flow::jumps_away(step) {
         return false;
      }
      if let Op::Branch(target) | Op::Jump(target) = step.op {
         match index.get(&target) {
            Some(&target) => todo.push(target),
            None => return false,
         }
      }
      // A trap ends the path; LLVM puts one after each call that can't return.
      let ends = matches!(step.op, Op::Jump(_))
         || matches!(
            step.native,
            crate::index::Native::X86(Mnemonic::Ud2 | Mnemonic::Int3)
         );
      if !ends {
         match index.get(&(step.at + usize::from(step.len))) {
            Some(&after) => todo.push(after),
            None => return false,
         }
      }
   }
   true
}

/// The search result menu's `Vec<MenuItem>` push: the one it calls three
/// times or more at the message menu's stride, once the `MenuItem::Action`
/// constructors it calls decode to the message menu's layout.
#[cfg(desktop_locators)]
fn search_push(ix: &Index<'_>, func: &Func<'_>, chat: &MessageMenu) -> Found<VecPush> {
   let calls = func.calls();
   // Search has its own push and constructor copies, so match their layout.
   let cores = action_cores(ix, calls.clone());
   let same = |core: &MenuLayout| {
      (
         core.props,
         core.props_size,
         core.action_tag,
         core.on_click,
         core.on_click_tag,
      ) == (
         chat.layout.props,
         chat.layout.props_size,
         chat.layout.action_tag,
         chat.layout.on_click,
         chat.layout.on_click_tag,
      )
   };
   let agree = cores.iter().filter(|core| same(&core.layout)).count();
   if agree < 2 || 2 * agree <= cores.len() {
      return Err(format!(
         "{agree} of the {} MenuItem constructors the search result menu calls decode to the \
          message menu's layout",
         cores.len()
      ));
   }
   let mut counts = HashMap::<usize, usize>::new();
   for &callee in &calls {
      *counts.entry(callee).or_default() += 1;
   }
   let mut pushes = counts
      .into_iter()
      .filter(|&(_, count)| count >= 3)
      .filter_map(|(callee, _)| VecPush::decode(ix, callee).ok())
      .filter(|push| push.size() == chat.layout.size)
      .collect::<Vec<_>>();
   pushes.sort_unstable_by_key(|push| push.callee());
   one("the search result menu's MenuItem push", &pushes)
}

/// Checks that `push` appends to a `Vec` laid out `[cap, ptr, len]`, the
/// order the detour reads it in, and returns its `grow_one`.
#[cfg(desktop_locators)]
fn push_layout(ix: &Index<'_>, build: &Func<'_>, push: VecPush) -> Found<usize> {
   use crate::locate::ARG;
   match push {
      VecPush::Inline { grow, .. } => {
         let grows = build
            .flat_steps()
            .iter()
            .filter(|step| matches!(step.op, Op::Call(target) if build.through_outlined(target) == Some(grow)))
            .count();
         let sites = crate::locate::vec_push::inline_sites(ix, build, grow).len();
         if sites == 0 || sites != grows {
            return Err(format!(
               "inlined push: {sites} of its {grows} MenuItem pushes step len at the Vec's third \
                word"
            ));
         }
         Ok(grow)
      },
      VecPush::Function { push, size } => {
         let raw = ix.isa.arg(0).ok_or("ISA has no first argument register")?;
         let steps = seeded_steps(ix, ix.func(push)?.flat_steps(), &[(raw, 0)]);
         let states = regs_of(ix, &steps);
         let len = Val::Spilled {
            slot: ARG + 16,
            bias: 1,
         };
         let on_stack = stack_handed(ix, &steps, &states, |val| arg_offset(val).is_some());
         let (mut stepped, mut handed) = (false, None);
         for ((step, regs), on_stack) in steps.iter().zip(&states).zip(on_stack) {
            let vec = |reg: Reg| arg_offset(regs[usize::from(reg)]);
            if on_stack {
               return Err(format!(
                  "push {push:#x} hands its Vec to {:#x} on the stack",
                  step.at
               ));
            }
            if hands_off_or_leaves(&steps, step) {
               let grows = matches!(step.op, Op::Call(target)
                  if VecPush::decode(ix, target).is_ok_and(|grow| grow == VecPush::Inline { grow: target, size }));
               let taken = call_regs(ix).any(|reg| vec(reg).is_some());
               if taken && (!grows || vec(raw) != Some(0)) {
                  return Err(format!(
                     "push {push:#x} hands its Vec to {:#x}, not to a grow_one",
                     step.at
                  ));
               }
               // Past the check, a grow that took the Vec took it first.
               if taken && let Op::Call(target) = step.op {
                  if handed.is_some_and(|grow| grow != target) {
                     return Err(format!("push {push:#x} hands its Vec to two grow_ones"));
                  }
                  handed = Some(target);
               }
               continue;
            }
            let steps_len = matches!(step.op, Op::Store {
               value: Value::Reg(value),
               size: 8,
               ..
            } if regs[usize::from(value)] == len);
            let writes = match store_span(ix, step, Some(regs)) {
               Some(span) => vec(span.base).map(|at| (at + span.offset, span.len)),
               None if step.op == Op::Other && written(ix, step, &vec).is_some() => {
                  Some((0, usize::MAX))
               },
               None => None,
            };
            match writes {
               Some((16, 8)) if steps_len => stepped = true,
               Some((at, bytes)) => {
                  return Err(format!(
                     "push {push:#x} writes {bytes} bytes at {at:+#x} of its Vec at {:#x}, not \
                      only len at +0x10",
                     step.at
                  ));
               },
               None => {},
            }
         }
         // The grow_one reads cap from the first word, which with len at the
         // third leaves ptr the second.
         let Some(grow) = handed else {
            return Err(format!("push {push:#x} hands its Vec to no grow_one"));
         };
         if stepped {
            Ok(grow)
         } else {
            Err(format!(
               "push {push:#x} stores no len + 1 at +0x10 of its Vec"
            ))
         }
      },
   }
}

/// The first step in `steps` that [`Op`] leaves as [`Op::Other`] and that can
/// write the return slot in `out`, such as `movq [rcx], xmm0`: through a copy
/// of `out`, a reload of one, or an address derived from it.
#[cfg(desktop_locators)]
fn unknown_slot_write(ix: &Index<'_>, steps: &[Step], out: Reg) -> Option<usize> {
   let mut found = None;
   flow::follow(ix.isa, steps, out, |step, holds| {
      if found.is_none()
         && step.op == Op::Other
         && written(ix, step, &|reg| holds(reg).then_some(0)).is_some()
      {
         found = Some(step.at);
      }
   });
   let seeded = seeded_steps(ix, steps.to_vec(), &[(out, 0)]);
   let states = regs_of(ix, &seeded);
   let derived = seeded.iter().zip(&states).find_map(|(step, regs)| {
      let slot = |reg: Reg| arg_offset(regs[usize::from(reg)]);
      (step.op == Op::Other && written(ix, step, &slot).is_some()).then_some(step.at)
   });
   match (found, derived) {
      (Some(first), Some(second)) => Some(first.min(second)),
      (first, second) => first.or(second),
   }
}

/// [`SearchResultMenu`], from the one function that panics in
/// `nav/menus/message_search.rs` and loads the Mark Unread and Copy Message
/// Link label keys.
///
/// - One call site, so no shared helper is hooked, and no argument past the
///   eight the detour forwards.
/// - Its return slot holds a `Vec<MenuItem>` of the message menu's layout,
///   filled only from the local its push appends to, so rows can append to it.
/// - Its message is the `Message` the serializer reads `id` and `channel_id`
///   from.
#[cfg(desktop_locators)]
pub fn search_result_menu(ix: &Index<'_>, chat: &MessageMenu) -> Found<SearchResultMenu> {
   if !matches!(ix.isa, crate::index::Isa::X86_64 { .. }) {
      return Err("the search result menu is x86-64 only".to_owned());
   }
   let message = ix
      .isa
      .slot_arg(0)
      .ok_or("ISA has no first argument register")?;
   let out = ix.isa.slot().ok_or("ISA has no return slot")?;
   let func = ix
      .source("nav/menus/message_search.rs")
      .and(&ix.literal(b"MARK_UNREAD"))
      .and(&ix.literal(b"COPY_MESSAGE_LINK"))
      .one("the search result menu builder")?;
   let build = func.start;
   // Two sites in one caller are one caller, but both would run the detour.
   let sites = ix.call_sites(build).len();
   if sites != SEARCH_CALLERS {
      return Err(format!(
         "the search result menu builder has {sites} call sites, not {SEARCH_CALLERS}"
      ));
   }
   crate::locate::hookable(ix, build)?;
   crate::locate::passes_on(ix, &func)?;
   Abi::sret(&[Ptr]).check(ix, "the search result menu", build)?;

   let push = search_push(ix, &func, chat)?;
   let grow =
      push_layout(ix, &func, push).map_err(|err| format!("the search result menu's {err}"))?;
   // Rows append with the message menu's push, so its Vec must be laid out
   // the same. An inlined one is written the way the detour reads the Vec.
   let chat_grow = match chat.vec_push {
      VecPush::Function { .. } => {
         push_layout(ix, &func, chat.vec_push).map_err(|err| format!("the message menu's {err}"))?
      },
      VecPush::Inline { grow, .. } => grow,
   };
   // And grow it as the search result menu's own push does.
   let layouts = [grow, chat_grow].map(|grow| crate::locate::vec_push::grow_one_layout(ix, grow));
   let layout = match layouts {
      [Some(layout), Some(chat)] if layout == chat && layout.size == push.size() => layout,
      _ => {
         return Err(format!(
            "the search result menu's grow_one {grow:#x} grows by {:?}, the message menu's \
             {chat_grow:#x} by {:?}, its push by {:#x}-byte items",
            layouts[0],
            layouts[1],
            push.size()
         ));
      },
   };

   let steps = func.flat_steps();
   // The fill call writes the whole `Vec`; the builder itself writes none of
   // it, so nothing can replace a word of it afterwards.
   if let Some(write) = slot_stores(ix, &steps, out).first() {
      return Err(format!(
         "the search result menu {build:#x} stores {} bytes at {:+#x} of its return slot itself",
         write.len, write.offset
      ));
   }
   if let Some(at) = unknown_slot_write(ix, &steps, out) {
      return Err(format!(
         "the search result menu {build:#x} can write its return slot at {at:#x} itself"
      ));
   }
   // A fill can inline the push the builder calls, as a call of its grow.
   let mut appends = vec![push.callee()];
   if grow != push.callee() {
      appends.push(grow);
   }
   menu_vec_fill(ix, &steps, &appends, layout)?;

   let channel_offset = chat.message_channel_offset;
   // Read off Discord's own serializer, so neither is guessed from where the
   // builder loads.
   let ids = crate::locate::message::message_ids(ix)?;
   if ids.channel_id != channel_offset {
      return Err(format!(
         "Message serializes channel_id at +{:#x}, the message menu reads +{channel_offset:#x}",
         ids.channel_id
      ));
   }
   let message_id_offset = ids.id;
   let head = &steps[..steps.len().min(SEARCH_HEAD)];
   let mut read = HashSet::new();
   flow::follow(ix.isa, head, message, |step, holds| {
      if let Op::Load {
         base,
         offset,
         size: 8,
         ..
      } = step.op
         && holds(base)
         && let Ok(offset) = usize::try_from(offset)
      {
         read.insert(offset);
      }
   });
   for (name, at) in [("channel id", channel_offset), ("id", message_id_offset)] {
      if !read.contains(&at) {
         return Err(format!(
            "the search result menu {build:#x} reads no message {name} at +{at:#x}"
         ));
      }
   }
   Ok(SearchResultMenu {
      build,
      message_id_offset,
      channel_id_offset: channel_offset,
      item_align: layout.align,
   })
}

/// The alignment of the items each target menu's own push appends, for the
/// menus that build on items of their own type ([`TargetMenu::items`]). The
/// rest push the message menu's `MenuItem`.
#[cfg(desktop_locators)]
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct TargetAligns {
   pub user:     Option<usize>,
   pub channel:  Option<usize>,
   pub group_dm: Option<usize>,
   pub guild:    Option<usize>,
}

/// [`TargetAligns`] for `menus`. A menu with items of its own whose push
/// doesn't decode is an error, so the runtime never guesses its alignment.
#[cfg(desktop_locators)]
pub fn target_aligns(ix: &Index<'_>, menus: &TargetMenus) -> Found<TargetAligns> {
   let align = |what: &str, menu: &Found<TargetMenu>| {
      let Some(items) = menu.as_ref().ok().and_then(|menu| menu.items) else {
         return Ok(None);
      };
      push_align(ix, items.push)
         .map(Some)
         .map_err(|err| format!("the {what} menu's items: {err}"))
   };
   Ok(TargetAligns {
      user:     align("person", &menus.user)?,
      channel:  align("channel", &menus.channel)?,
      group_dm: align("group dm", &menus.group_dm)?,
      guild:    align("server", &menus.guild)?,
   })
}

/// The alignment of the items `push` appends: the one its `grow_one` grows
/// the `Vec` with, for items of the push's size.
#[cfg(desktop_locators)]
pub fn push_align(ix: &Index<'_>, push: VecPush) -> Found<usize> {
   let grows = match push {
      VecPush::Inline { grow, .. } => vec![grow],
      VecPush::Function { push, .. } => ix.func(push)?.calls(),
   };
   let mut aligns = grows
      .into_iter()
      .filter_map(|grow| crate::locate::vec_push::grow_one_layout(ix, grow))
      .filter(|layout| layout.size == push.size())
      .map(|layout| layout.align)
      .collect::<Vec<_>>();
   aligns.sort_unstable();
   aligns.dedup();
   let what = format!("the alignment push {:#x} grows by", push.callee());
   one(&what, &aligns)
}

/// Mana's icon names in id order: a `MenuItem`'s icon is the index of its
/// name in this list.
///
/// The icon table pairs each name with `icons/<Name>.svg`, and the ids are
/// the names sorted, which Discord's own menu icons (`Copy` 0x99, `Id` 0x15b,
/// `Link` 0x177, `Trash` 0x280 on 2026-11 builds) confirm. Linux builds share
/// 46 of the paths with other strings outside the table's run, so every path
/// in the image counts.
#[cfg(desktop_locators)]
pub fn icon_names(image: &Image<'_>) -> Found<Vec<String>> {
   /// The longest name read.
   const NAME: usize = 128;
   let mut names = image
      .find_bytes_iter(b"icons/")
      .filter_map(|at| {
         let rest = image.read(at + 6, NAME)?;
         let end = rest.iter().position(|byte| !byte.is_ascii_alphanumeric())?;
         // `Name.secondary.svg` is a second layer of `Name`, with no id.
         (end > 0 && rest[end..].starts_with(b".svg"))
            .then(|| String::from_utf8_lossy(&rest[..end]).into_owned())
      })
      .collect::<Vec<_>>();
   names.sort_unstable();
   names.dedup();
   let has = |name: &str| {
      names
         .binary_search_by(|probe| probe.as_str().cmp(name))
         .is_ok()
   };
   if names.len() < 100 || !["Copy", "Id", "Link", "Trash"].into_iter().all(has) {
      return Err(format!("icon table holds {} names", names.len()));
   }
   Ok(names)
}

#[cfg(all(test, desktop_locators))]
mod tests {
   use phoenix_hook::image::{
      Format,
      FunctionStarts,
   };

   use super::{
      SlotWrite,
      every_return_runs,
      extends_vec,
      menu_vec_fill,
      past_vec,
      push_align,
      push_layout,
      returns_pushed_local,
      rewrites_local,
      slot_stores,
      store_span,
      unknown_slot_write,
   };
   use crate::{
      index::{
         Index,
         Isa,
         Op,
         flow::Val,
         op,
         test_image::{
            BASE,
            image,
         },
      },
      locate::{
         regs_of,
         vec_push::{
            self,
            VecPush,
         },
      },
   };

   const SYSV: Isa = Isa::X86_64 { win64: false };
   /// `lea rdi, [rsp + 0x20]`, the local `Vec` the push gets.
   const LEA_LOCAL: [u8; 5] = [0x48, 0x8D, 0x7C, 0x24, 0x20];
   /// `call` the next instruction, standing in for the push.
   const CALL_NEXT: [u8; 5] = [0xE8, 0, 0, 0, 0];
   /// The item size the fixtures' `Vec`s hold.
   const ITEM: usize = 0x210;
   /// How the fixtures' `grow_one` and `reserve` grow their `Vec`s.
   const LAYOUT: vec_push::GrowLayout = vec_push::GrowLayout {
      size:  ITEM,
      align: 8,
   };
   /// Bytes between the functions [`functions`] lays out.
   const STRIDE: usize = 0x40;

   /// `call` from `at` to `target`.
   fn call(at: usize, target: usize) -> Vec<u8> {
      let rel = i32::try_from(target.cast_signed() - (at + 5).cast_signed()).expect("a near call");
      [&[0xE8][..], &rel.to_le_bytes()].concat()
   }

   /// An image of one function per part, each [`STRIDE`] bytes past the last,
   /// with their starts listed. A part gets its own address.
   fn functions(parts: &[&dyn Fn(usize) -> Vec<u8>]) -> phoenix_hook::image::Image<'static> {
      let mut code = Vec::new();
      for (index, part) in parts.iter().enumerate() {
         let mut bytes = part(BASE + index * STRIDE);
         assert!(bytes.len() <= STRIDE, "part {index} is too long");
         bytes.resize(STRIDE, 0xCC);
         code.extend(bytes);
      }
      let starts = code.len();
      code.push(1);
      code.extend(std::iter::repeat_n(
         u8::try_from(STRIDE).expect("a small stride"),
         parts.len() - 1,
      ));
      code.push(0);
      let mut image = image(Format::MachO, code);
      image.function_starts = Some(FunctionStarts::new(
         BASE + starts,
         parts.len() + 1,
         BASE - 1,
      ));
      image
   }

   /// Whether `steps`, after a push of the local at `rsp + 0x20`, rewrite it.
   fn rewrites_in(ix: &Index<'_>, steps: &[crate::index::Step]) -> bool {
      let states = regs_of(ix, steps);
      let push = steps
         .iter()
         .find_map(|step| {
            match step.op {
               Op::Call(target) => Some(target),
               _ => None,
            }
         })
         .expect("a push");
      let Val::Stack(local) = states[1][7] else {
         panic!("rdi holds no frame address at the push");
      };
      rewrites_local(ix, steps, &states, steps.len(), &[push], local, LAYOUT)
   }

   /// Whether `tail`, after a push of the local at `rsp + 0x20`, rewrites it.
   fn rewrites(tail: &[u8]) -> bool {
      let code = [&LEA_LOCAL[..], &CALL_NEXT, tail].concat();
      let image = image(Format::Elf, code);
      let end = BASE + image.segments[0].bytes.len();
      let ix = Index::new(&image, SYSV);
      rewrites_in(&ix, &op::decode(&image, SYSV, BASE, end))
   }

   /// `mov rdx, rsi; mov rsi, [rdi + 0x10]; mov ecx, 8; mov r8d, ITEM`:
   /// `Vec::reserve`'s arguments to `grow(vec, len, additional, 8, ITEM)`.
   const RESERVE_HEAD: [u8; 18] = [
      0x48, 0x89, 0xF2, 0x48, 0x8B, 0x77, 0x10, 0xB9, 8, 0, 0, 0, 0x41, 0xB8, 0x10, 0x02, 0, 0,
   ];

   /// `Vec::reserve` of [`ITEM`]-byte items, calling the grow at `grow_at`.
   fn reserve(grow_at: usize) -> impl Fn(usize) -> Vec<u8> {
      move |at| {
         [
            &RESERVE_HEAD[..],
            &call(at + RESERVE_HEAD.len(), grow_at),
            &[0xC3],
         ]
         .concat()
      }
   }

   /// `RawVec::grow_one` of [`ITEM`]-byte items: `grow(vec, cap, 1, 8,
   /// ITEM)`, the grow at `grow_at`.
   fn grow_one(grow_at: usize) -> impl Fn(usize) -> Vec<u8> {
      move |at| {
         // mov rsi, [rdi]; mov edx, 1; mov ecx, 8; mov r8d, ITEM
         let head = [
            0x48, 0x8B, 0x37, 0xBA, 1, 0, 0, 0, 0xB9, 8, 0, 0, 0, 0x41, 0xB8, 0x10, 0x02, 0, 0,
         ];
         [&head[..], &call(at + head.len(), grow_at), &[0xC3]].concat()
      }
   }

   fn ret(_: usize) -> Vec<u8> {
      vec![0xC3]
   }

   /// The generic grow, which goes on to allocate: `call` itself; `ret`.
   fn grow(at: usize) -> Vec<u8> {
      [&call(at, at)[..], &[0xC3]].concat()
   }

   /// Whether a fill whose last call after the push hands the local to an
   /// `extend` that reserves, then stores `len + 1` at `+stored`, rewrites it.
   fn rewrites_by_extend(stored: u8) -> bool {
      let ext = BASE + STRIDE;
      let fill = |at: usize| {
         [
            &LEA_LOCAL[..],
            &CALL_NEXT,
            &LEA_LOCAL,
            &call(at + 15, ext),
            &[0xC3],
         ]
         .concat()
      };
      let image = functions(&[
         &fill,
         &extend(stored, BASE + 2 * STRIDE),
         &reserve(BASE + 3 * STRIDE),
         &grow,
      ]);
      let ix = Index::new(&image, SYSV);
      rewrites_in(&ix, &op::decode(&image, SYSV, BASE, BASE + 21))
   }

   /// An `extend` that reserves through `reserve`, then stores `len + 1` at
   /// `+stored`.
   fn extend(stored: u8, reserve: usize) -> impl Fn(usize) -> Vec<u8> {
      move |at| {
         // push rbx; mov rbx, rdi; mov esi, 1
         let head = [0x53, 0x48, 0x89, 0xFB, 0xBE, 1, 0, 0, 0];
         // mov rax, [rbx + 0x10]; add rax, 1; mov [rbx + stored], rax; pop rbx;
         // ret
         let tail = [
            0x48, 0x8B, 0x43, 0x10, 0x48, 0x83, 0xC0, 0x01, 0x48, 0x89, 0x43, stored, 0x5B, 0xC3,
         ];
         [&head[..], &call(at + head.len(), reserve), &tail].concat()
      }
   }

   /// Whether a fill that pushes the local at `rsp + 0x20`, extends it, and
   /// copies cap and ptr to its return slot `before` the extend or after it,
   /// then len after it, returns the pushed local.
   fn returns_across_extend(before: bool) -> bool {
      // mov rax, [rsp + 0x20]; mov [rbx], rax; mov rax, [rsp + 0x28];
      // mov [rbx + 8], rax
      let head = [
         0x48, 0x8B, 0x44, 0x24, 0x20, 0x48, 0x89, 0x03, 0x48, 0x8B, 0x44, 0x24, 0x28, 0x48, 0x89,
         0x43, 0x08,
      ];
      let fill = |at: usize| {
         // push rbx; mov rbx, rdi; lea rdi, [rsp + 0x20]; call the push
         let start = [&[0x53, 0x48, 0x89, 0xFB][..], &LEA_LOCAL].concat();
         let pushed = [&start[..], &call(at + start.len(), BASE + 2 * STRIDE)].concat();
         let early = if before { &head[..] } else { &[] };
         let extended = [&pushed[..], early, &LEA_LOCAL].concat();
         let late = if before { &[][..] } else { &head[..] };
         // mov rax, [rsp + 0x30]; mov [rbx + 0x10], rax; mov rax, rbx; pop rbx;
         // ret
         let tail = [
            0x48, 0x8B, 0x44, 0x24, 0x30, 0x48, 0x89, 0x43, 0x10, 0x48, 0x89, 0xD8, 0x5B, 0xC3,
         ];
         [
            &extended[..],
            &call(at + extended.len(), BASE + STRIDE),
            late,
            &tail,
         ]
         .concat()
      };
      let image = functions(&[
         &fill,
         &extend(0x10, BASE + 3 * STRIDE),
         &ret,
         &reserve(BASE + 4 * STRIDE),
         &grow,
      ]);
      let ix = Index::new(&image, SYSV);
      let func = ix.func(BASE).expect("a function");
      returns_pushed_local(&ix, &func, &[BASE + 2 * STRIDE], LAYOUT)
   }

   #[test]
   fn words_copied_before_an_extend_are_not_its_vec() {
      assert!(returns_across_extend(false));
      assert!(!returns_across_extend(true));
   }

   /// Whether a fill whose first arm runs `arm` and jumps past the push of
   /// the local at `rsp + 0x20` rewrites the local.
   fn rewrites_past(arm: &[u8]) -> bool {
      // test al, al; jne push; arm; jmp past; push: lea rdi, [rsp + 0x20];
      // call push; past: nop
      let skip = u8::try_from(arm.len() + 2).expect("a short arm");
      let code = [
         &[0x84, 0xC0, 0x75, skip][..],
         arm,
         &[0xEB, 0x0A],
         &LEA_LOCAL,
         &CALL_NEXT,
         &[0x90],
      ]
      .concat();
      let image = image(Format::Elf, code);
      let end = BASE + image.segments[0].bytes.len();
      let ix = Index::new(&image, SYSV);
      let steps = op::decode(&image, SYSV, BASE, end);
      let states = regs_of(&ix, &steps);
      let at = steps.len() - 3;
      let Val::Stack(local) = states[at + 1][7] else {
         panic!("rdi holds no frame address at the push");
      };
      let Op::Call(push) = steps[at + 1].op else {
         panic!("no push after the lea");
      };
      rewrites_local(&ix, &steps, &states, steps.len(), &[push], local, LAYOUT)
   }

   #[test]
   fn an_arm_filling_the_local_past_the_push_returns_another_vec() {
      // mov qword ptr [rsp + 0x30], 0: another Vec's length.
      assert!(rewrites_past(&[0x48, 0xC7, 0x44, 0x24, 0x30, 0, 0, 0, 0]));
      // mov rcx, rdi: a skip that leaves the local as it was.
      assert!(!rewrites_past(&[0x48, 0x89, 0xF9]));
   }

   /// Whether an inlined push's `grow_one` of the local at `rsp + 0x20`,
   /// followed by `tail`, rewrites the local.
   fn rewrites_inline(tail: &[u8]) -> bool {
      let fill = |at: usize| {
         let grow = [&LEA_LOCAL[..], &call(at + LEA_LOCAL.len(), BASE + STRIDE)].concat();
         [&grow[..], tail, &[0xC3]].concat()
      };
      let image = functions(&[&fill, &grow_one(BASE + 2 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      let end = BASE + 2 * LEA_LOCAL.len() + tail.len() + 1;
      rewrites_in(&ix, &op::decode(&image, SYSV, BASE, end))
   }

   #[test]
   fn an_inlined_push_stepping_len_keeps_the_local() {
      // mov rax, [rsp + 0x30]; add rax, 1; mov [rsp + 0x30], rax
      assert!(!rewrites_inline(&[
         0x48, 0x8B, 0x44, 0x24, 0x30, 0x48, 0x83, 0xC0, 0x01, 0x48, 0x89, 0x44, 0x24, 0x30,
      ]));
      // mov qword ptr [rsp + 0x30], 0
      let zero = [0x48, 0xC7, 0x44, 0x24, 0x30, 0, 0, 0, 0];
      assert!(rewrites_inline(&zero));
   }

   /// `jmp` from `at` to `target`.
   fn jump(at: usize, target: usize) -> Vec<u8> {
      let rel = i32::try_from(target.cast_signed() - (at + 5).cast_signed()).expect("a near jump");
      [&[0xE9][..], &rel.to_le_bytes()].concat()
   }

   #[test]
   fn a_reserve_may_tail_jump_to_its_grow() {
      let reserve = |at: usize| {
         [
            &RESERVE_HEAD[..],
            &jump(at + RESERVE_HEAD.len(), BASE + STRIDE),
         ]
         .concat()
      };
      let image = functions(&[&reserve, &grow]);
      let ix = Index::new(&image, SYSV);
      assert_eq!(vec_push::reserve(&ix, BASE), Some(LAYOUT));
   }

   #[test]
   fn a_fill_may_inline_the_push_through_its_grow() {
      let push = BASE + STRIDE;
      let grow_at = BASE + 2 * STRIDE;
      let fill = |at: usize| {
         // push rbx; mov rbx, rdi; lea rdi, [rsp + 0x20]; call the grow
         let start = [&[0x53, 0x48, 0x89, 0xFB][..], &LEA_LOCAL].concat();
         let grown = [&start[..], &call(at + start.len(), grow_at)].concat();
         // mov rax, [rsp + 0x30]; add rax, 1; mov [rsp + 0x30], rax;
         // mov rax, [rsp + 0x20]; mov [rbx], rax; mov rax, [rsp + 0x28];
         // mov [rbx + 8], rax; mov rax, [rsp + 0x30]; mov [rbx + 0x10], rax;
         // mov rax, rbx; pop rbx; ret
         let tail = [
            0x48, 0x8B, 0x44, 0x24, 0x30, 0x48, 0x83, 0xC0, 0x01, 0x48, 0x89, 0x44, 0x24, 0x30,
            0x48, 0x8B, 0x44, 0x24, 0x20, 0x48, 0x89, 0x03, 0x48, 0x8B, 0x44, 0x24, 0x28, 0x48,
            0x89, 0x43, 0x08, 0x48, 0x8B, 0x44, 0x24, 0x30, 0x48, 0x89, 0x43, 0x10, 0x48, 0x89,
            0xD8, 0x5B, 0xC3,
         ];
         [&grown[..], &tail].concat()
      };
      // push rbx; mov rbx, rdi; call the grow; pop rbx; ret
      let pusher = |at: usize| {
         [&[0x53, 0x48, 0x89, 0xFB][..], &call(at + 4, grow_at), &[
            0x5B, 0xC3,
         ]]
         .concat()
      };
      let image = functions(&[&fill, &pusher, &grow_one(BASE + 3 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      let func = ix.func(BASE).expect("a function");
      assert!(returns_pushed_local(&ix, &func, &[push, grow_at], LAYOUT));
      assert!(!returns_pushed_local(&ix, &func, &[push], LAYOUT));
   }

   /// Whether a fill that saves its return slot at `rsp - 0x10`, pushes the
   /// local, runs `between`, then reloads the slot and copies the local to
   /// it, returns the pushed local.
   fn returns_through_saved_slot(between: &[u8]) -> bool {
      let fill = |at: usize| {
         // mov [rsp - 0x10], rdi; lea rdi, [rsp + 0x20]; call the push
         let start = [&[0x48, 0x89, 0x7C, 0x24, 0xF0][..], &LEA_LOCAL].concat();
         let pushed = [&start[..], &call(at + start.len(), BASE + STRIDE)].concat();
         // mov rax, [rsp - 0x10]; mov rcx, [rsp + 0x20]; mov [rax], rcx;
         // mov rcx, [rsp + 0x28]; mov [rax + 8], rcx; mov rcx, [rsp + 0x30];
         // mov [rax + 0x10], rcx; ret
         let copy = [
            0x48, 0x8B, 0x44, 0x24, 0xF0, 0x48, 0x8B, 0x4C, 0x24, 0x20, 0x48, 0x89, 0x08, 0x48,
            0x8B, 0x4C, 0x24, 0x28, 0x48, 0x89, 0x48, 0x08, 0x48, 0x8B, 0x4C, 0x24, 0x30, 0x48,
            0x89, 0x48, 0x10, 0xC3,
         ];
         [&pushed[..], between, &copy].concat()
      };
      let image = functions(&[&fill, &ret]);
      let ix = Index::new(&image, SYSV);
      let func = ix.func(BASE).expect("a function");
      returns_pushed_local(&ix, &func, &[BASE + STRIDE], LAYOUT)
   }

   #[test]
   fn a_return_slot_reloaded_from_its_save_is_the_slot() {
      assert!(returns_through_saved_slot(&[]));
      // mov [rsp - 0x10], rsi
      assert!(!returns_through_saved_slot(&[0x48, 0x89, 0x74, 0x24, 0xF0]));
      // test esi, esi; je over it; jmp rax: a jump table could land partway
      // into the copy.
      assert!(!returns_through_saved_slot(&[
         0x85, 0xF6, 0x74, 0x02, 0xFF, 0xE0
      ]));
   }

   /// What [`push_layout`] makes of a push that loads `len`, grows through
   /// `grow_one` and stores `len + 1` at `+stored`.
   fn push_stores(stored: u8) -> Result<usize, String> {
      push_with(&[], &[], stored)
   }

   /// [`push_stores`] running `before` ahead of the grow and `after` past it,
   /// with the `Vec` in rbx.
   fn push_with(before: &[u8], after: &[u8], stored: u8) -> Result<usize, String> {
      push_sized(before, after, stored, ITEM)
   }

   /// [`push_with`] for a push decoded as moving `size`-byte items.
   fn push_sized(before: &[u8], after: &[u8], stored: u8, size: usize) -> Result<usize, String> {
      let push = |at: usize| {
         // push rbx; push r12; mov rbx, rdi; mov r12, [rdi + 0x10]
         let head = [
            &[0x53, 0x41, 0x54, 0x48, 0x89, 0xFB, 0x4C, 0x8B, 0x67, 0x10][..],
            before,
         ]
         .concat();
         // inc r12; mov [rbx + stored], r12; pop r12; pop rbx; ret
         let tail = [
            0x49, 0xFF, 0xC4, 0x4C, 0x89, 0x63, stored, 0x41, 0x5C, 0x5B, 0xC3,
         ];
         [
            &head[..],
            &call(at + head.len(), BASE + STRIDE),
            after,
            &tail,
         ]
         .concat()
      };
      let image = functions(&[&push, &grow_one(BASE + 2 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      assert!(matches!(
         VecPush::decode(&ix, BASE + STRIDE),
         Ok(VecPush::Inline { size: ITEM, .. })
      ));
      let build = ix.func(BASE).expect("a function");
      push_layout(&ix, &build, VecPush::Function { push: BASE, size })
   }

   #[test]
   fn a_rep_movs_writes_rcx_elements_or_an_unknown_length() {
      // mov ecx, 3; rep movsq; rep movsb; movsd xmm0, [rax]
      let code = vec![
         0xB9, 3, 0, 0, 0, 0xF3, 0x48, 0xA5, 0xF3, 0xA4, 0xF2, 0x0F, 0x10, 0x00,
      ];
      let image = image(Format::Elf, code);
      let ix = Index::new(&image, SYSV);
      let steps = op::decode(&image, SYSV, BASE, BASE + 14);
      let states = regs_of(&ix, &steps);
      let len = |at: usize, known: bool| {
         store_span(&ix, &steps[at], known.then(|| &states[at])).map(|span| (span.base, span.len))
      };
      assert_eq!(len(1, true), Some((7, 24)));
      assert_eq!(len(1, false), Some((7, usize::MAX)));
      assert_eq!(len(2, false), Some((7, usize::MAX)));
      assert_eq!(len(3, true), None);
   }

   #[test]
   fn a_block_copy_into_the_return_slot_is_a_store() {
      // mov ecx, 8; rep movsb; ret
      let code = vec![0xB9, 8, 0, 0, 0, 0xF3, 0xA4, 0xC3];
      let image = image(Format::Elf, code);
      let ix = Index::new(&image, SYSV);
      let steps = op::decode(&image, SYSV, BASE, BASE + 8);
      assert_eq!(slot_stores(&ix, &steps, 7), [SlotWrite {
         offset: 0,
         len:    8,
      }]);
      assert_eq!(past_vec(&slot_stores(&ix, &steps, 7)), None);
   }

   #[test]
   fn the_local_is_rewritten_by_a_copy_or_call_after_the_last_push() {
      // lea rdi, [rsp + 0x20]; mov ecx, 0x18; rep movsb; ret
      assert!(rewrites(&[
         0x48, 0x8D, 0x7C, 0x24, 0x20, 0xB9, 0x18, 0, 0, 0, 0xF3, 0xA4, 0xC3,
      ]));
      // lea rdi, [rsp + 0x20]; call next; ret
      assert!(rewrites(&[
         0x48, 0x8D, 0x7C, 0x24, 0x20, 0xE8, 0, 0, 0, 0, 0xC3,
      ]));
      // lea rdi, [rsp + 0x40]; mov ecx, 8; rep movsb; ret: past the local
      assert!(!rewrites(&[
         0x48, 0x8D, 0x7C, 0x24, 0x40, 0xB9, 8, 0, 0, 0, 0xF3, 0xA4, 0xC3,
      ]));
   }

   #[test]
   fn a_call_the_loop_could_jump_back_from_still_rewrites_the_local() {
      // lea rdi, [rsp + 0x20]; call next; test eax, eax; jne back to the
      // first push at 5; ret: the branch can fall through to the return.
      let tail = [
         0x48, 0x8D, 0x7C, 0x24, 0x20, 0xE8, 0, 0, 0, 0, 0x85, 0xC0, 0x75, 0xED, 0xC3,
      ];
      let code = [&LEA_LOCAL[..], &CALL_NEXT, &tail].concat();
      let end = BASE + code.len();
      let image = image(Format::Elf, code);
      let ix = Index::new(&image, SYSV);
      let steps = op::decode(&image, SYSV, BASE, end);
      assert!(steps.iter().any(|step| step.op == Op::Branch(BASE + 5)));
      assert!(rewrites_in(&ix, &steps));
   }

   #[test]
   fn a_branch_that_replaces_the_local_between_pushes_rewrites_it() {
      // test eax, eax; je over the first arm; first arm: mov qword
      // [rsp + `at`], 0; jmp to the ret; second arm: lea rdi, [rsp + 0x20];
      // call the push at 10 again; ret.
      let arms = |at: u8| {
         let tail = [
            0x85, 0xC0, 0x74, 0x0B, 0x48, 0xC7, 0x44, 0x24, at, 0, 0, 0, 0, 0xEB, 0x0A, 0x48, 0x8D,
            0x7C, 0x24, 0x20, 0xE8, 0xE7, 0xFF, 0xFF, 0xFF, 0xC3,
         ];
         rewrites(&tail)
      };
      assert!(arms(0x20));
      assert!(!arms(0x40));
   }

   #[test]
   fn a_loop_that_replaces_the_local_before_its_push_rewrites_it() {
      // mov qword [rsp + `at`], 0; lea rdi, [rsp + 0x20]; call next, the
      // push; test eax, eax; jne back to the start; ret.
      let looped = |at: u8| {
         let code = vec![
            0x48, 0xC7, 0x44, 0x24, at, 0, 0, 0, 0, 0x48, 0x8D, 0x7C, 0x24, 0x20, 0xE8, 0, 0, 0, 0,
            0x85, 0xC0, 0x75, 0xE9, 0xC3,
         ];
         let end = BASE + code.len();
         let image = image(Format::Elf, code);
         let ix = Index::new(&image, SYSV);
         let steps = op::decode(&image, SYSV, BASE, end);
         assert!(steps.iter().any(|step| step.op == Op::Branch(BASE)));
         let states = regs_of(&ix, &steps);
         let Val::Stack(local) = states[2][7] else {
            panic!("rdi holds no frame address at the push");
         };
         rewrites_local(
            &ix,
            &steps,
            &states,
            steps.len(),
            &[BASE + 19],
            local,
            LAYOUT,
         )
      };
      assert!(looped(0x20));
      assert!(!looped(0x40));
   }

   #[test]
   fn a_tail_jump_with_the_local_rewrites_it() {
      // lea rdi, [rsp + 0x20]; jmp out of the function
      assert!(rewrites(&[
         0x48, 0x8D, 0x7C, 0x24, 0x20, 0xE9, 0, 0x10, 0, 0,
      ]));
   }

   /// What [`menu_vec_fill`] makes of a builder made of `code`, with a `ret`
   /// right after it.
   fn fill(code: &[u8]) -> Result<usize, String> {
      let len = code.len();
      let build = |_: usize| code.to_vec();
      let image = functions(&[&build, &ret]);
      let ix = Index::new(&image, SYSV);
      menu_vec_fill(
         &ix,
         &op::decode(&image, SYSV, BASE, BASE + len),
         &[BASE],
         LAYOUT,
      )
   }

   #[test]
   fn a_return_slot_tail_jumped_with_is_no_fill() {
      // mov rsi, rdi; xor edi, edi; jmp to the next function
      let head = [0x48, 0x89, 0xFE, 0x31, 0xFF];
      let code = [&head[..], &jump(BASE + head.len(), BASE + STRIDE)].concat();
      let error = fill(&code).expect_err("a tail jump");
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
   }

   #[test]
   fn an_extend_that_only_steps_len_keeps_the_local() {
      assert!(!rewrites_by_extend(0x10));
      // The same extend storing over `ptr` instead.
      assert!(rewrites_by_extend(0x08));
   }

   #[test]
   fn a_push_proves_the_vec_layout_by_stepping_len_alone() {
      assert_eq!(push_stores(0x10), Ok(BASE + STRIDE));
      assert!(push_stores(0x08).is_err());
      assert!(push_sized(&[], &[], 0x10, 2 * ITEM).is_err());
   }

   #[test]
   fn a_push_grows_through_the_grow_one_it_hands_the_vec() {
      // xor edi, edi; call ret, a call that gets no Vec; mov rdi, rbx. The
      // push's head is 10 bytes from its start.
      let before = [&[0x31, 0xFF][..], &call(BASE + 12, BASE + 2 * STRIDE), &[
         0x48, 0x89, 0xDF,
      ]]
      .concat();
      assert_eq!(push_with(&before, &[], 0x10), Ok(BASE + STRIDE));
      let image = functions(&[&grow_one(BASE + STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      assert_eq!(vec_push::grow_one_layout(&ix, BASE), Some(LAYOUT));
      // A grow that only returns allocates nothing.
      let image = functions(&[&grow_one(BASE + STRIDE), &ret]);
      let ix = Index::new(&image, SYSV);
      assert_eq!(vec_push::grow_one_layout(&ix, BASE), None);
   }

   #[test]
   fn a_push_aligns_its_items_as_its_grow_one_does() {
      // mov rbx, rdi; call grow_one; ret
      const MOV: [u8; 3] = [0x48, 0x89, 0xFB];
      let push = |at: usize| [&MOV[..], &call(at + 3, BASE + STRIDE), &[0xC3]].concat();
      let image = functions(&[&push, &grow_one(BASE + 2 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      let function = |size| VecPush::Function { push: BASE, size };
      assert_eq!(push_align(&ix, function(ITEM)), Ok(LAYOUT.align));
      let inline = VecPush::Inline {
         grow: BASE + STRIDE,
         size: ITEM,
      };
      assert_eq!(push_align(&ix, inline), Ok(LAYOUT.align));
      // A grow_one for items of another size says nothing about these.
      assert!(push_align(&ix, function(2 * ITEM)).is_err());
      // Nor does a push that calls no grow_one.
      let image = functions(&[&ret, &grow_one(BASE + 2 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      assert!(push_align(&ix, function(ITEM)).is_err());
   }

   #[test]
   fn a_push_that_jumps_through_a_register_with_its_vec_is_none() {
      assert_eq!(push_with(&[], &[], 0x10), Ok(BASE + STRIDE));
      // mov rdi, rbx; jmp rax, after the grow
      let error = push_with(&[], &[0x48, 0x89, 0xDF, 0xFF, 0xE0], 0x10).expect_err("a hand-off");
      assert!(error.contains("hands its Vec"), "{error}");
   }

   #[test]
   fn a_win64_grow_one_passes_its_size_on_the_stack_by_call_or_tail_jump() {
      const WIN64: Isa = Isa::X86_64 { win64: true };
      // mov rdx, [rcx]; mov r8d, 1; mov r9d, 8
      const ARGS: [u8; 15] = [
         0x48, 0x8B, 0x11, 0x41, 0xB8, 1, 0, 0, 0, 0x41, 0xB9, 8, 0, 0, 0,
      ];
      // `mov qword [rsp + slot], size`
      let store = |slot: u8, size: u16| {
         let [lo, hi] = size.to_le_bytes();
         [0x48, 0xC7, 0x44, 0x24, slot, lo, hi, 0, 0]
      };
      let item = u16::try_from(ITEM).expect("a small item");
      // sub rsp, 0x38; the size at [rsp + 0x20]; call; add rsp, 0x38; ret
      let called = |at: usize| {
         let head = [&[0x48, 0x83, 0xEC, 0x38][..], &ARGS, &store(0x20, item)].concat();
         let grow = call(at + head.len(), BASE + STRIDE);
         [&head[..], &grow, &[0x48, 0x83, 0xC4, 0x38, 0xC3]].concat()
      };
      // The size at [rsp + 0x28] past the return address the jump keeps, and
      // something else in the shadow slot under it; jmp.
      let jumped = |at: usize| {
         let head = [&ARGS[..], &store(0x20, 0x18), &store(0x28, item)].concat();
         [&head[..], &jump(at + head.len(), BASE + STRIDE)].concat()
      };
      for part in [&called as &dyn Fn(usize) -> Vec<u8>, &jumped] {
         let image = functions(&[part, &grow]);
         let ix = Index::new(&image, WIN64);
         assert_eq!(
            vec_push::grow_one_layout(&ix, BASE),
            Some(vec_push::GrowLayout {
               size:  ITEM,
               align: 8,
            })
         );
      }
   }

   #[test]
   fn an_undecoded_write_through_the_return_slot_is_found() {
      let at = |code: Vec<u8>| {
         let end = BASE + code.len();
         let image = image(Format::Elf, code);
         let ix = Index::new(&image, SYSV);
         unknown_slot_write(&ix, &op::decode(&image, SYSV, BASE, end), 7)
      };
      // add qword ptr [rdi], 1; ret
      assert_eq!(at(vec![0x48, 0x83, 0x07, 0x01, 0xC3]), Some(BASE));
      // mov rax, rdi; add qword ptr [rax + 8], 1; ret
      assert_eq!(
         at(vec![0x48, 0x89, 0xF8, 0x48, 0x83, 0x40, 0x08, 0x01, 0xC3]),
         Some(BASE + 3)
      );
      // add qword ptr [rsp + 8], 1; ret
      assert_eq!(at(vec![0x48, 0x83, 0x44, 0x24, 0x08, 0x01, 0xC3]), None);
   }

   /// `mov rdi, rbx; jmp` out of the function, tail jumping with it.
   const JUMP_RBX: [u8; 8] = [0x48, 0x89, 0xDF, 0xE9, 0, 0x10, 0, 0];

   /// The item layout [`vec_push::reserve`] finds in a reserve that keeps the
   /// `Vec` in rbx and runs `tail` with it after the grow.
   fn reserve_then(tail: &[u8]) -> Option<vec_push::GrowLayout> {
      let reserve = |at: usize| {
         // push rbx; mov rbx, rdi
         let head = [&[0x53, 0x48, 0x89, 0xFB][..], &RESERVE_HEAD].concat();
         // pop rbx; ret
         [&head[..], &call(at + head.len(), BASE + STRIDE), tail, &[
            0x5B, 0xC3,
         ]]
         .concat()
      };
      let image = functions(&[&reserve, &grow]);
      let ix = Index::new(&image, SYSV);
      vec_push::reserve(&ix, BASE)
   }

   #[test]
   fn a_reserve_that_tail_jumps_with_the_vec_is_none() {
      assert_eq!(reserve_then(&[]), Some(LAYOUT));
      assert_eq!(reserve_then(&JUMP_RBX), None);
      // mov rdi, rbx; jmp rax
      assert_eq!(reserve_then(&[0x48, 0x89, 0xDF, 0xFF, 0xE0]), None);
   }

   #[test]
   fn a_grow_one_that_can_jump_through_a_register_first_is_none() {
      let image = functions(&[&grow_one(BASE + STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      assert_eq!(
         vec_push::grow_one_layout(&ix, BASE),
         Some(vec_push::GrowLayout {
            size:  ITEM,
            align: 8,
         })
      );
      // test edi, edi; je over it; jmp rax: a path that may never reach the
      // grow call whose arguments are read.
      let jumping = |at: usize| {
         [
            &[0x85, 0xFF, 0x74, 0x02, 0xFF, 0xE0][..],
            &grow_one(BASE + STRIDE)(at + 6),
         ]
         .concat()
      };
      let image = functions(&[&jumping, &grow]);
      let ix = Index::new(&image, SYSV);
      assert_eq!(vec_push::grow_one_layout(&ix, BASE), None);
   }

   /// Whether an `extend` that reserves, runs `tail` with the `Vec` in rbx
   /// and steps `len` is an [`extends_vec`].
   fn extends_then(tail: &[u8]) -> bool {
      let extend = |at: usize| {
         // push rbx; mov rbx, rdi; mov esi, 1
         let head = [0x53, 0x48, 0x89, 0xFB, 0xBE, 1, 0, 0, 0];
         // mov rax, [rbx + 0x10]; add rax, 1; mov [rbx + 0x10], rax; pop rbx;
         // ret
         let step = [
            0x48, 0x8B, 0x43, 0x10, 0x48, 0x83, 0xC0, 0x01, 0x48, 0x89, 0x43, 0x10, 0x5B, 0xC3,
         ];
         [
            &head[..],
            &call(at + head.len(), BASE + STRIDE),
            tail,
            &step,
         ]
         .concat()
      };
      let image = functions(&[&extend, &reserve(BASE + 2 * STRIDE), &grow]);
      let ix = Index::new(&image, SYSV);
      extends_vec(&ix, BASE, LAYOUT)
   }

   #[test]
   fn an_extend_that_tail_jumps_with_the_vec_is_none() {
      assert!(extends_then(&[]));
      assert!(!extends_then(&JUMP_RBX));
      // mov rdi, rbx; jmp rax: through a register, to code not decoded.
      assert!(!extends_then(&[0x48, 0x89, 0xDF, 0xFF, 0xE0]));
   }

   #[test]
   fn an_extend_that_resets_len_is_none() {
      // mov qword ptr [rbx + 0x10], 0
      assert!(!extends_then(&[0x48, 0xC7, 0x43, 0x10, 0, 0, 0, 0]));
      // mov rax, [rbx + 0x10]; lea rax, [rax - 1]; mov [rbx + 0x10], rax
      assert!(!extends_then(&[
         0x48, 0x8B, 0x43, 0x10, 0x48, 0x8D, 0x40, 0xFF, 0x48, 0x89, 0x43, 0x10,
      ]));
      // lock sub qword ptr [rbx + 0x10], 1
      assert!(!extends_then(&[0xF0, 0x48, 0x83, 0x6B, 0x10, 0x01]));
      // sub qword ptr [rbx + 0x10], 1
      assert!(!extends_then(&[0x48, 0x83, 0x6B, 0x10, 0x01]));
   }

   #[test]
   fn an_extend_that_stores_another_vec_word_as_len_is_none() {
      // mov rax, [rbx + 8]; mov [rbx + 0x10], rax: the pointer as `len`
      assert!(!extends_then(&[
         0x48, 0x8B, 0x43, 0x08, 0x48, 0x89, 0x43, 0x10,
      ]));
   }

   #[test]
   fn an_extend_may_grow_len_in_any_unproven_way() {
      // mov rax, [rbx + 0x10]; add rax, rcx; mov [rbx + 0x10], rax
      assert!(extends_then(&[
         0x48, 0x8B, 0x43, 0x10, 0x48, 0x01, 0xC8, 0x48, 0x89, 0x43, 0x10,
      ]));
      // add rdi, [rbx + 0x10]; mov [rbx + 0x10], rdi
      assert!(extends_then(&[
         0x48, 0x03, 0x7B, 0x10, 0x48, 0x89, 0x7B, 0x10,
      ]));
      // mov rax, [rbx + 0x10]; lea rax, [rax + rcx]; mov [rbx + 0x10], rax
      assert!(extends_then(&[
         0x48, 0x8B, 0x43, 0x10, 0x48, 0x8D, 0x04, 0x08, 0x48, 0x89, 0x43, 0x10,
      ]));
      // mov rax, [rbx + 0x10]; add rax, rcx; mov rdx, rax;
      // mov [rbx + 0x10], rdx
      assert!(extends_then(&[
         0x48, 0x8B, 0x43, 0x10, 0x48, 0x01, 0xC8, 0x48, 0x89, 0xC2, 0x48, 0x89, 0x53, 0x10,
      ]));
   }

   #[test]
   fn pushing_a_vec_word_only_reads_it() {
      // push qword ptr [rbx + 0x10]; pop rax
      assert!(extends_then(&[0xFF, 0x73, 0x10, 0x58]));
   }

   #[test]
   fn a_push_that_tail_jumps_or_grows_another_vec_proves_nothing() {
      let error = push_with(&[], &JUMP_RBX, 0x10).expect_err("a tail jump");
      assert!(error.contains("not to a grow_one"), "{error}");
      // mov rdi, rax: the grow_one gets another Vec.
      let error = push_with(&[0x48, 0x89, 0xC7], &[], 0x10).expect_err("another Vec");
      assert!(error.contains("to no grow_one"), "{error}");
   }

   #[test]
   fn a_grow_one_growing_another_vec_is_none() {
      let other = |at: usize| {
         // mov rsi, [rdi]; mov rdi, rax; mov edx, 1; mov ecx, 8; mov r8d, ITEM
         let head = [
            0x48, 0x8B, 0x37, 0x48, 0x89, 0xC7, 0xBA, 1, 0, 0, 0, 0xB9, 8, 0, 0, 0, 0x41, 0xB8,
            0x10, 0x02, 0, 0,
         ];
         [&head[..], &call(at + head.len(), BASE + 2 * STRIDE), &[
            0xC3,
         ]]
         .concat()
      };
      let image = functions(&[&grow_one(BASE + 2 * STRIDE), &other, &grow]);
      let ix = Index::new(&image, SYSV);
      assert!(matches!(
         VecPush::decode(&ix, BASE),
         Ok(VecPush::Inline { size: ITEM, .. })
      ));
      assert!(!matches!(
         VecPush::decode(&ix, BASE + STRIDE),
         Ok(VecPush::Inline { .. })
      ));
   }

   #[test]
   fn an_undecoded_write_over_the_local_rewrites_it() {
      // add qword ptr [rsp + 0x28], 1; ret
      assert!(rewrites(&[0x48, 0x83, 0x44, 0x24, 0x28, 0x01, 0xC3]));
      // add qword ptr [rsp + 0x40], 1; ret: past the local
      assert!(!rewrites(&[0x48, 0x83, 0x44, 0x24, 0x40, 0x01, 0xC3]));
   }

   #[test]
   fn a_fill_a_return_can_skip_is_no_fill() {
      // test esi, esi; je over the call; call next; ret
      let code = [0x85, 0xF6, 0x74, 0x05, 0xE8, 0, 0, 0, 0, 0xC3];
      let error = fill(&code).expect_err("a skipped fill");
      assert!(error.contains("can return without its fill"), "{error}");
      let branched = image(Format::Elf, code.to_vec());
      let steps = op::decode(&branched, SYSV, BASE, BASE + code.len());
      assert!(!every_return_runs(&steps, BASE + 4));
      // call next; ret: no way around it.
      let code = [0xE8, 0, 0, 0, 0, 0xC3];
      let plain = image(Format::Elf, code.to_vec());
      let steps = op::decode(&plain, SYSV, BASE, BASE + code.len());
      assert!(every_return_runs(&steps, BASE));
   }

   #[test]
   fn a_jump_through_a_register_before_the_fill_is_no_fill() {
      // test esi, esi; je to the jmp; call next; ret; jmp rax
      let code = [0x85, 0xF6, 0x74, 0x06, 0xE8, 0, 0, 0, 0, 0xC3, 0xFF, 0xE0];
      let branched = image(Format::Elf, code.to_vec());
      let steps = op::decode(&branched, SYSV, BASE, BASE + code.len());
      assert!(!every_return_runs(&steps, BASE + 4));
      // call next; jmp rax: past the fill, where the jump lands is left to
      // the hand-off check.
      let code = [0xE8, 0, 0, 0, 0, 0xFF, 0xE0];
      let plain = image(Format::Elf, code.to_vec());
      let steps = op::decode(&plain, SYSV, BASE, BASE + code.len());
      assert!(every_return_runs(&steps, BASE));
   }

   #[test]
   fn a_jump_through_a_register_with_the_slot_is_a_hand_off() {
      // mov rbx, rdi; call next; mov rdi, rbx; then `jump`, the return slot
      // back in rdi.
      let handed = |jump: &[u8]| {
         let code = [
            &[0x48, 0x89, 0xFB, 0xE8, 0, 0, 0, 0, 0x48, 0x89, 0xDF][..],
            jump,
         ]
         .concat();
         fill(&code).expect_err("a second hand-off")
      };
      // jmp rax
      let error = handed(&[0xFF, 0xE0]);
      assert!(error.contains("reaches 2 calls or tail jumps"), "{error}");
      // jmp [rip]
      let error = handed(&[0xFF, 0x25, 0, 0, 0, 0]);
      assert!(error.contains("reaches 2 calls or tail jumps"), "{error}");
   }

   /// How many calls or tail jumps [`menu_vec_fill`] finds the slot reaching
   /// in a builder of `head`, a call or jump to the next function, then
   /// `tail`, where the functions after it are `next` and `last`.
   fn reaches_on(head: &[u8], jumps: bool, tail: &[u8], next: &[u8], last: &[u8]) -> String {
      let build = |at: usize| {
         let leave = if jumps { jump } else { call };
         let leave = leave(at + head.len(), BASE + STRIDE);
         [head, &leave, tail].concat()
      };
      let len = build(BASE).len();
      let next = |_: usize| next.to_vec();
      let last = |_: usize| last.to_vec();
      let image = functions(&[&build, &next, &last]);
      let ix = Index::new(&image, SYSV);
      menu_vec_fill(
         &ix,
         &op::decode(&image, SYSV, BASE, BASE + len),
         &[BASE],
         LAYOUT,
      )
      .expect_err("no fill")
   }

   /// [`reaches_on`] with a `ret` last.
   fn reaches(head: &[u8], jump: bool, tail: &[u8], next: &[u8]) -> String {
      reaches_on(head, jump, tail, next, &[0xC3])
   }

   #[test]
   fn a_call_reading_the_slot_from_its_stack_arguments_is_a_hand_off() {
      // sub rsp, 0x18; mov [rsp], rdi; xor edi, edi; call; add rsp, 0x18;
      // ret: the slot only in the seventh System V argument.
      let head = [0x48, 0x83, 0xEC, 0x18, 0x48, 0x89, 0x3C, 0x24, 0x31, 0xFF];
      let tail = [0x48, 0x83, 0xC4, 0x18, 0xC3];
      // mov rax, [rsp + 8]; ret
      let reads = [0x48, 0x8B, 0x44, 0x24, 0x08, 0xC3];
      let error = reaches(&head, false, &tail, &reads);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // push qword [rsp + 8]; pop rax; ret: a read that isn't a load.
      let error = reaches(&head, false, &tail, &[0xFF, 0x74, 0x24, 0x08, 0x58, 0xC3]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // cmp byte [rsp + 0xC], 0; ret: part of it.
      let error = reaches(&head, false, &tail, &[0x80, 0x7C, 0x24, 0x0C, 0x00, 0xC3]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // mov eax, [rsp + 0xC]; ret: a load of part of it.
      let error = reaches(&head, false, &tail, &[0x8B, 0x44, 0x24, 0x0C, 0xC3]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // mov rax, [rsp + rcx*8]; ret: an index can reach any argument.
      let error = reaches(&head, false, &tail, &[0x48, 0x8B, 0x04, 0xCC, 0xC3]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // A callee that reads no stack argument isn't handed it.
      let error = reaches(&head, false, &tail, &[0xC3]);
      assert!(error.contains("reaches 0 calls or tail jumps"), "{error}");
      // Unless it jumps on, here through rax, and can hand its own on.
      let error = reaches(&head, false, &tail, &[0xFF, 0xE0]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // Or jumps on to one that reads it.
      let jump = [0xE9, 0x3B, 0, 0, 0];
      let error = reaches_on(&head, false, &tail, &jump, &reads);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      let error = reaches_on(&head, false, &tail, &jump, &[0xC3]);
      assert!(error.contains("reaches 0 calls or tail jumps"), "{error}");
      // push rdi; xor edi, edi; call; pop rcx; ret
      let error = reaches(&[0x57, 0x31, 0xFF], false, &[0x59, 0xC3], &reads);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // A call that leaves it doesn't hide it from the next that reads it.
      let tail = [&call(BASE + head.len() + 5, BASE + 2 * STRIDE)[..], &[
         0x48, 0x83, 0xC4, 0x18, 0xC3,
      ]]
      .concat();
      let error = reaches_on(&head, false, &tail, &[0xC3], &reads);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // sub rsp, 0x18; test al, al; jz L2; mov [rsp], rdi; jmp L3;
      // L2: mov qword [rsp], 0; L3: xor edi, edi: the other arm's write
      // doesn't take the slot back from the arm that stored it.
      let one_arm = [
         0x48, 0x83, 0xEC, 0x18, 0x84, 0xC0, 0x74, 0x06, 0x48, 0x89, 0x3C, 0x24, 0xEB, 0x08, 0x48,
         0xC7, 0x04, 0x24, 0, 0, 0, 0, 0x31, 0xFF,
      ];
      let error = reaches(&one_arm, false, &[0x48, 0x83, 0xC4, 0x18, 0xC3], &reads);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
      // push di; xor edi, edi; call; pop cx; ret: a push of any other width
      // may hold part of the slot, so the call that reads it counts.
      let error = reaches(
         &[0x66, 0x57, 0x31, 0xFF],
         false,
         &[0x66, 0x59, 0xC3],
         &reads,
      );
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
   }

   #[test]
   fn a_tail_jump_reading_the_slot_from_its_stack_arguments_is_a_hand_off() {
      // mov [rsp + 8], rdi; xor edi, edi; jmp: the seventh argument of a
      // tail call sits right above the caller's own return address.
      let head = [0x48, 0x89, 0x7C, 0x24, 0x08, 0x31, 0xFF];
      let error = reaches(&head, true, &[], &[0x48, 0x8B, 0x44, 0x24, 0x08, 0xC3]);
      assert!(error.contains("reaches 1 calls or tail jumps"), "{error}");
   }

   #[test]
   fn the_local_s_address_stored_anywhere_rewrites_it() {
      // lea rax, [rsp + 0x20]; mov [rsp], rax; ret
      assert!(rewrites(&[
         0x48, 0x8D, 0x44, 0x24, 0x20, 0x48, 0x89, 0x04, 0x24, 0xC3,
      ]));
      // lea rax, [rsp + 0x40]; mov [rsp], rax; ret: past the local
      assert!(!rewrites(&[
         0x48, 0x8D, 0x44, 0x24, 0x40, 0x48, 0x89, 0x04, 0x24, 0xC3,
      ]));
   }
}

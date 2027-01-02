//! The script Phoenix adds to every embed's web view, which plugins extend.
//!
//! Phoenix plays `YouTube`, `TikTok` and other embeds in a `WebView2` on
//! Windows and in CEF on Linux, and hands its builder a script that runs before each page's own, in every
//! frame (`chat` embeds' `play()` diagnostics, which only acts on
//! `tiktok.com`, `youtube.com` and `youtube-nocookie.com`). The builder's
//! `with_initialization_script(&'static str)` pushes the borrowed text onto
//! its list, so a hook there can hand it a longer `'static` script instead.

use crate::{
   Found,
   index::{
      Index,
      Native,
      Op,
   },
   locate::gpui::{
      EntitySlots,
      entity_slots,
   },
   one,
};

/// How the script starts, the only text in the image that does.
const START: &[u8] = b"(function () {\n  if (!/(^|\\.)tiktok\\.com$/.test(location.hostname) &&";
/// How it ends.
const END: &[u8] = b"})();";
/// The script is about a kilobyte long.
const MAX_LEN: usize = 0x1000;
/// The script Phoenix runs in an embed's page to pause it.
pub const PAUSE: &[u8] = b"if (typeof window.discordMediaPause === 'function') window.discordMediaPause();";
/// How many steps after its address the call adding it comes.
const CALL_WITHIN: usize = 6;

/// The embed web view's script, and the builder method it goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmbedScript {
   /// The call adding the script, the only call that passes it.
   pub site:   usize,
   /// The script's text.
   pub script: usize,
   pub len:    usize,
}

/// Locates [`EmbedScript`]: the one load of the script's text, whose
/// function puts its length in the fourth argument and calls the builder
/// method within a few steps.
pub fn embed_script(ix: &Index<'_>) -> Found<EmbedScript> {
   let texts = ix.text(START);
   let script = one("embed script", &texts)?;
   let tail = ix
      .image
      .read(script, MAX_LEN)
      .ok_or("embed script runs off its section")?;
   let len = tail
      .windows(END.len())
      .position(|window| window == END)
      .ok_or("embed script has no end")?
      + END.len();
   let pointer = ix.isa.arg(2).ok_or("no third argument register")?;
   let length = ix.isa.arg(3).ok_or("no fourth argument register")?;
   let loads = ix
      .loads_of(script..script + 1)
      .into_iter()
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   let site = one("embed script load", &loads)?;
   let func = ix
      .function(site)
      .ok_or("embed script load has no function bounds")?;
   let steps = func.steps();
   let at = steps
      .iter()
      .position(|step| step.at == site)
      .ok_or("embed script load not decoded")?;
   if !matches!(steps[at].op, Op::Addr { reg, .. } if reg == pointer) {
      return Err("embed script is not loaded into the third argument".into());
   }
   let after = &steps[at + 1..steps.len().min(at + 1 + CALL_WITHIN)];
   let call = after
      .iter()
      .position(|step| matches!(step.op, Op::Call(_)))
      .ok_or("embed script load reaches no call")?;
   let sized = after[..call].iter().any(|step| {
      step.op
         == Op::Imm {
            reg:   length,
            value: len as u64,
         }
   });
   if !sized {
      return Err(format!(
         "embed script's {len}-byte length is not the fourth argument"
      ));
   }
   Ok(EmbedScript {
      site: after[call].at,
      script,
      len,
   })
}

/// Runs a script in the page of a web view that is already open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmbedPage {
   /// `fn(view: &EntityId, script: *const u8, len: usize, app)`. Panics unless
   /// the entity is a live web view.
   pub run:       usize,
   /// The 16-byte `TypeId` of a web view.
   pub view_type: usize,
   /// Where the views are among GPUI's entities.
   pub entities:  EntitySlots,
   /// The entity's `Box<dyn Any>` in its slot.
   pub value:     usize,
}

/// Locates [`EmbedPage`]: the call after the load of the script pausing an
/// embed, and the type its callee checks the entity for.
pub fn embed_page(ix: &Index<'_>) -> Found<EmbedPage> {
   let func = ix.literal(PAUSE).one("embed pause")?;
   let texts = ix.text(PAUSE);
   let steps = func.steps();
   let load = steps
      .iter()
      .position(|step| matches!(step.op, Op::Addr { target, .. } if texts.contains(&target)))
      .ok_or("embed pause script is not loaded")?;
   let run = steps[load..]
      .iter()
      .take(CALL_WITHIN)
      .find_map(|step| {
         if let Op::Call(target) = step.op {
            Some(target)
         } else {
            None
         }
      })
      .ok_or("embed pause script reaches no call")?;
   // Windows checks the page first and jumps to the rest.
   let checks = ix.func(run)?;
   let rest = checks.steps().iter().find_map(|step| match step.op {
      Op::Jump(target) if !(checks.start..checks.end).contains(&target) => ix.func(target).ok(),
      _ => None,
   });
   let types = rest
      .unwrap_or(checks)
      .steps()
      .iter()
      .filter_map(|step| match (step.op, step.native) {
         (
            Op::Global {
               target,
               store: false,
            },
            Native::X86(iced_x86::Mnemonic::Pcmpeqb),
         ) => Some(target),
         _ => None,
      })
      .collect::<Vec<_>>();
   let view_type = one("web view type", &types)?;
   let entities = entity_slots(ix)?;
   let get = super::fields::text_fields(ix)?.entity_map_get;
   // The pointer and vtable are the last thing read before it returns them.
   let loads = ix
      .func(get)?
      .steps()
      .iter()
      .filter_map(|step| match step.op {
         Op::Load {
            offset, size: 8, ..
         } => usize::try_from(offset).ok(),
         _ => None,
      })
      .collect::<Vec<_>>();
   let value = loads
      .array_windows()
      .rev()
      .find(|[data, vtable]| *vtable == data + 8 && vtable + 8 <= entities.stride)
      .map(|[data, _]| *data)
      .ok_or("an entity's slot holds no pointer and vtable")?;
   Ok(EmbedPage {
      run,
      view_type,
      entities,
      value,
   })
}

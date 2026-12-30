//! What draws a picture still or moving, for `animate-images`.
//!
//! Avatars, icons and the like move only under the pointer, in two ways. Some
//! keep a still and a moving address and ask one function which to draw. It
//! starts a `hover-delay` timer, as tooltips do, but a tooltip also makes its
//! own `hover-since` state for when the pointer came, where a picture brings
//! one. In a message the row knows about the pointer, so a picture there is
//! handed one address and whether it moves, which its render reads.
//!
//! The server list asks for a server's icon once still, and once more moving
//! while the pointer is on it.

use crate::{
   Found,
   index::{
      Index,
      Op,
      Step,
   },
   one,
};

const TIMER: &[u8] = b"hover-delay";
const TOOLTIP_STATE: &[u8] = b"hover-since";
/// A name only the picture's render gives, for a part of one with a tint.
const TINT: &[u8] = b"{}.tint_mask";
/// Names only the function drawing a server in the server list gives both of.
const SERVER: [&[u8]; 2] = [b"rail-combine", b"rail-guild"];

/// The picture's address, a `SharedString`.
pub const ADDRESS_AT: usize = 0x68;
/// How many steps apart its render asks for two of the picture's bools at most.
const TOGETHER: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AnimatedImages {
   /// `fn(state, delay, played by: u8, window, app) -> bool`.
   pub hover_plays: usize,
   /// `fn(out, &picture, bool, 5 words)`.
   pub render:      usize,
   /// Whether the picture moves, a bool in it.
   pub moves_at:    usize,
}

pub fn animated_images(ix: &Index<'_>) -> Found<AnimatedImages> {
   let (render, moves_at) = render(ix)?;
   Ok(AnimatedImages {
      hover_plays: hover_plays(ix)?,
      render,
      moves_at,
   })
}

/// Where the server list draws a server's icon. It asks for a still address,
/// and for a moving one too under the pointer, then makes a picture of both or
/// of the still one alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServerIcon {
   /// The call asking for the still address, `fn(out: &mut Option<String>,
   /// server, size: f32, scale: f32, moving: bool, app)`. A moving address is
   /// none for an icon that does not move.
   pub address: usize,
   /// The call `fn(picture, kind: u8) -> picture` on the still one alone.
   pub picture: usize,
   /// `fn(picture, moves: bool) -> picture`.
   pub moves:   usize,
}

pub fn server_icon(ix: &Index<'_>) -> Found<ServerIcon> {
   let [combine, server] = SERVER.map(|text| loaders_of(ix, text));
   let func = combine.and(&server).one("server in the server list")?;
   let calls = func.calls_at();
   let twice = |callee: usize| {
      let mut at = (0..calls.len()).filter(|&at| calls[at].1 == callee);
      match (at.next(), at.next(), at.next()) {
         (Some(first), Some(second), None) => Some((first, second)),
         _ => None,
      }
   };
   // Nothing it calls twice comes earlier, and only a folder's small icons ask
   // for an address too.
   let (still, moving) = calls
      .iter()
      .filter(|&&(_, callee)| ix.call_sites(callee).len() <= 3)
      .find_map(|&(_, callee)| twice(callee))
      .ok_or("the server list asks for no icon twice")?;
   let &[(_, new), (_, kind), (_, moves), ref rest @ ..] = &calls[moving + 1..] else {
      return Err("no picture of a server's icon".to_owned());
   };
   let picture = rest
      .array_windows()
      .find(|[(_, first), (_, second)]| (*first, *second) == (new, kind))
      .map(|[_, (site, _)]| *site)
      .ok_or("no picture of a server's still icon")?;
   Ok(ServerIcon {
      address: calls[still].0,
      picture,
      moves,
   })
}

fn hover_plays(ix: &Index<'_>) -> Found<usize> {
   let func = loaders_of(ix, TIMER)
      .filter(|func| {
         !func
            .loads()
            .iter()
            .any(|&at| ix.image.read(at, TOOLTIP_STATE.len()) == Some(TOOLTIP_STATE))
      })
      .one("hovered picture check")?;
   Ok(func.start)
}

fn render(ix: &Index<'_>) -> Found<(usize, usize)> {
   let func = loaders_of(ix, TINT).one("picture render")?;
   let steps = func.steps();
   let takes_address = steps.iter().any(
      |step| matches!(step.op, Op::Offset { offset, .. } if offset == ADDRESS_AT.cast_signed()),
   );
   if !takes_address {
      return Err("the picture's render takes no address".to_owned());
   }
   // It asks whether the picture moves and then the bool after that one, the
   // only two it asks for one after the other.
   let unset = |step: &Step| {
      match step.op {
         Op::CmpMem {
            base,
            offset,
            size: 1,
            value: 0,
         } => Some((base, usize::try_from(offset).ok()?)),
         _ => None,
      }
   };
   let mut asked = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let (base, first) = unset(step)?;
         steps[at + 1..]
            .iter()
            .take(TOGETHER)
            .any(|next| unset(next) == Some((base, first + 1)))
            .then_some(first)
      })
      .filter(|&at| at > ADDRESS_AT)
      .collect::<Vec<_>>();
   asked.sort_unstable();
   asked.dedup();
   let moves_at = one("moving picture bool", &asked)?;
   Ok((func.start, moves_at))
}

fn loaders_of<'ix>(ix: &'ix Index<'_>, text: &[u8]) -> crate::index::Funcs<'ix> {
   let sites = ix
      .text(text)
      .into_iter()
      .flat_map(|at| ix.loads_of(at..at + 1))
      .map(|(site, _)| site);
   ix.funcs(sites)
}

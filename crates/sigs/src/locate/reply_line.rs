//! The line above a reply that shows the message it answers, where
//! `message-reply` decorations draw.

use crate::{
   Found,
   index::{
      Index,
      Isa,
   },
   locate::{
      abi::{
         Abi,
         Arg,
      },
      hookable,
      stack_arity,
   },
   one,
};

/// `reply_line(node, &reply, message id, &colors, ..) -> node`, which adds the
/// avatar, the author and the start of the message to `node`.
///
/// It names the line and its "(edited)" mark by the reply's own id. `None` off
/// x86-64, where nothing hooks it.
pub fn reply_line(ix: &Index<'_>) -> Found<Option<usize>> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Ok(None);
   }
   let found = ix
      .literal(b"reply-edited-")
      .and(&ix.literal(b"reply-flow-"))
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let build = one("the reply line builder", &found)?;
   // Seven on 2.0.101321 and nine from 2.0.101652, which the hook passes on.
   if stack_arity(ix, &ix.func(build)?).is_none_or(|args| args > 9) {
      return Err("the reply line builder takes more than nine arguments".to_owned());
   }
   Abi::plain(&[Arg::Ptr, Arg::Ptr, Arg::Scalar, Arg::Ptr]).check(
      ix,
      "the reply line builder",
      build,
   )?;
   hookable(ix, build)?;
   Ok(Some(build))
}

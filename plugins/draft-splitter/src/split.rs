use std::collections::BTreeMap;

use unicode_segmentation::UnicodeSegmentation;

pub const LIMIT: usize = 2000;

const UNSAFE_BREAK: &str =
   "Can't split safely. Check long links, spoilers, whitespace and code spans or fences.";

#[derive(Clone, Copy)]
struct Cut<'a> {
   end:   usize,
   fence: &'a str,
}

impl Cut<'_> {
   fn closing(self, text: &str) -> &'static str {
      if self.fence.is_empty() {
         ""
      } else if text[..self.end].ends_with('\n') {
         "```"
      } else {
         "\n```"
      }
   }
}

// A label can run past the budget, so find its destination before recording any
// cuts.
fn link_targets(text: &str) -> BTreeMap<usize, usize> {
   let mut targets = BTreeMap::new();
   if !text.contains("](") {
      return targets;
   }
   let mut brackets = Vec::new();
   let mut code = 0;
   let mut chars = text.char_indices().peekable();
   while let Some((at, ch)) = chars.next() {
      match ch {
         '`' => {
            let mut run = 1;
            while chars.next_if(|&(_, ch)| ch == '`').is_some() {
               run += 1;
            }
            if code == 0 {
               code = run;
            } else if code == run {
               code = 0;
            }
         },
         _ if code != 0 => {},
         '\\' => {
            chars.next();
         },
         '[' => brackets.push(at),
         ']' => {
            if let Some(start) = brackets.pop()
               && matches!(chars.peek(), Some((_, '(')))
            {
               targets.insert(start, at + 1);
            }
         },
         _ => {},
      }
   }
   targets
}

fn target_end(text: &str, target: usize) -> Result<usize, &'static str> {
   let mut depth = 0;
   let mut quote = None;
   let mut chars = text[target..].char_indices();
   while let Some((at, ch)) = chars.next() {
      match ch {
         '\\' => {
            chars.next();
         },
         _ if quote == Some(ch) => quote = None,
         _ if quote.is_some() => {},
         '<' => quote = Some('>'),
         '"' | '\'' if text[..target + at].ends_with(char::is_whitespace) => quote = Some(ch),
         '(' => depth += 1,
         ')' => {
            depth -= 1;
            if depth == 0 {
               return Ok(target + at + 1);
            }
         },
         _ => {},
      }
   }
   Err(UNSAFE_BREAK)
}

// A continuation repeats the original opening line, including its language and
// line ending.
fn next<'a>(
   text: &'a str,
   mut fence: &'a str,
   targets: &BTreeMap<usize, usize>,
   offset: usize,
) -> Result<Cut<'a>, &'static str> {
   let mut used = fence.encode_utf16().count();
   let mut end = 0;
   let mut link_end = 0;
   let mut spoiler = false;
   let mut inline = 0;
   let mut newline = None;
   let mut space = None;
   let mut hard = None;
   let mut content = false;
   let last = text.trim_end().len();
   'lines: for line in text.split_inclusive('\n') {
      if let Some(language) = line.trim().strip_prefix("```") {
         if end < link_end
            || spoiler
            || inline != 0
            || language.contains('`')
            || (!fence.is_empty() && !language.is_empty())
         {
            return Err(UNSAFE_BREAK);
         }
         used += line.encode_utf16().count();
         end += line.len();
         if used > LIMIT {
            break;
         }
         if fence.is_empty() {
            fence = line;
         } else {
            fence = "";
            newline = Some(Cut { end, fence });
         }
         continue;
      }
      if line.contains("```") {
         return Err(UNSAFE_BREAK);
      }
      // A space and its combining marks can straddle two words.
      let start = end;
      let mut boundaries = line
         .grapheme_indices(true)
         .map(|(at, cluster)| start + at + cluster.len())
         .peekable();
      for word in line.split_inclusive([' ', '\t', '\n']) {
         // Keep link and mention tokens whole even when they exceed the entire
         // budget.
         let protected = word.contains(['.', ':', '/', '<', '>', '@', '|', '`']);
         let word_end = end + word.trim_end().len();
         if fence.is_empty() && word.contains('`') {
            if word.contains("\\`") || word.contains("||") {
               return Err(UNSAFE_BREAK);
            }
         } else if fence.is_empty() && inline == 0 {
            if word.contains("\\|") || word.contains("|||") {
               return Err(UNSAFE_BREAK);
            }
            spoiler ^= word.matches("||").count() % 2 == 1;
         }
         let mut ticks = 0;
         for ch in word.chars() {
            if ch == '['
               && end >= link_end
               && fence.is_empty()
               && inline == 0
               && let Some(&target) = targets.get(&(offset + end))
            {
               link_end = target_end(text, target - offset)?;
            }
            used += ch.len_utf16();
            end += ch.len_utf8();
            // Single and double backticks can each enclose literal link syntax.
            if ch == '`' && fence.is_empty() {
               ticks += 1;
               if !text[end..].starts_with('`') {
                  if inline == 0 {
                     inline = ticks;
                  } else if inline == ticks {
                     inline = 0;
                  }
                  ticks = 0;
               }
            }
            let cut = Cut { end, fence };
            if used + cut.closing(text).len() > LIMIT {
               break 'lines;
            }
            content |= !ch.is_whitespace();
            if boundaries.next_if_eq(&end).is_none()
               || !content
               || end < link_end
               || spoiler
               || inline != 0
               || end >= last
            {
               continue;
            }
            if ch == '\n' {
               newline = Some(cut);
            } else if matches!(ch, ' ' | '\t') || end == word_end {
               space = Some(cut);
            } else if !protected {
               hard = Some(cut);
            }
         }
      }
   }
   if end == text.len() && used <= LIMIT {
      if spoiler || inline != 0 || !fence.is_empty() {
         return Err(UNSAFE_BREAK);
      }
      return Ok(Cut { end, fence });
   }
   newline.or(space).or(hard).ok_or(UNSAFE_BREAK)
}

pub fn split(mut text: &str) -> Result<Vec<String>, &'static str> {
   if text.len() > 32 * 1024 {
      return Err("Draft exceeds 32 KiB. Shorten it before previewing.");
   }
   if text.trim().is_empty() {
      return Err("Type or paste a draft first.");
   }
   if text.encode_utf16().count() <= LIMIT {
      return Ok(vec![text.to_owned()]);
   }
   let targets = link_targets(text);
   let len = text.len();
   let mut parts = Vec::new();
   let mut opening = "";
   while !text.is_empty() {
      let cut = next(text, opening, &targets, len - text.len())?;
      let (body, rest) = text.split_at(cut.end);
      if body.trim().is_empty() || parts.len() >= 64 {
         return Err(UNSAFE_BREAK);
      }
      parts.push(format!("{opening}{body}{}", cut.closing(text)));
      text = rest;
      opening = cut.fence;
   }
   Ok(parts)
}

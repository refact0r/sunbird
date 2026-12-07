//! The statements and declarations of a stylesheet, each with where it
//! starts, so that a mistake is reported at its line.

use std::{
   collections::BTreeMap,
   ops::Range,
};

use crate::css::{
   MAX_VAR_BYTES,
   MAX_VAR_DEPTH,
   find_var_call,
   split_balanced_paren,
   split_top_level_comma,
};

/// `head;` or `head { body }`, with the byte offsets they start at.
pub struct Statement<'a> {
   pub head: &'a str,
   pub at:   usize,
   pub body: Option<(&'a str, usize)>,
}

/// Line numbers by byte offset.
#[derive(Default)]
pub struct Lines(Vec<usize>);

impl Lines {
   pub fn of(text: &str) -> Self {
      Self(text.match_indices('\n').map(|(at, _)| at).collect())
   }

   pub fn at(&self, offset: usize) -> usize {
      self.0.partition_point(|&newline| newline < offset) + 1
   }
}

/// Past what starts at byte `at`: a string, an unquoted `url(…)`, whose
/// address is anything up to its `)`, or that byte alone. One that does not
/// close on its line is neither, so a mistake spoils no more than it must.
/// `unclosed` keeps how far each close was looked for in vain, since no later
/// start before there finds one either.
fn past(bytes: &[u8], at: usize, unclosed: &mut [usize; 3]) -> usize {
   let (close, unclosed) = match bytes[at] {
      b'"' => (b'"', &mut unclosed[0]),
      b'\'' => (b'\'', &mut unclosed[1]),
      b'u' | b'U' if unquoted_url(bytes, at) => (b')', &mut unclosed[2]),
      _ => return at + 1,
   };
   if at < *unclosed {
      return at + 1;
   }
   let mut end = at + 1;
   while let Some(&byte) = bytes.get(end) {
      end += match byte {
         b'\\' => 2,
         b'\n' => break,
         _ if byte == close => return end + 1,
         _ => 1,
      };
   }
   *unclosed = end;
   at + 1
}

fn unquoted_url(bytes: &[u8], at: usize) -> bool {
   let in_name = bytes[..at].last().is_some_and(|byte| {
      byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') || !byte.is_ascii()
   });
   !in_name
      && starts(&bytes[at..], b"url(")
      && !matches!(bytes[at + 4..].trim_ascii_start(), [b'"' | b'\'', ..])
}

fn starts(text: &[u8], word: &[u8]) -> bool {
   text
      .get(..word.len())
      .is_some_and(|start| start.eq_ignore_ascii_case(word))
}

/// Where each comment of `css` is, also one that is never closed. The code of
/// a `@shader` block has `//` comments too, which may hold a lone brace.
pub fn comments(css: &str) -> impl Iterator<Item = Range<usize>> + '_ {
   let bytes = css.as_bytes();
   let mut at = 0;
   let mut shader = None;
   let mut unclosed = [0; 3];
   std::iter::from_fn(move || {
      while let Some(&byte) = bytes.get(at) {
         let start = at;
         let rest = &bytes[at..];
         let close = match (byte, shader) {
            (b'/', _) if rest.starts_with(b"/*") => Some("*/"),
            (b'/', Some(1..)) if rest.starts_with(b"//") => Some("\n"),
            _ => None,
         };
         if let Some(close) = close {
            let inside = start + 2;
            at = css[inside..]
               .find(close)
               .map_or(css.len(), |len| inside + len + close.len());
            return Some(start..at);
         }
         shader = match (byte, shader) {
            (b'@', None) if starts(rest, b"@shader") => Some(0_usize),
            (b'{', Some(open)) => Some(open + 1),
            (b'}', Some(open)) => open.checked_sub(1).filter(|&open| open > 0),
            _ => shader,
         };
         at = past(bytes, at, &mut unclosed);
      }
      None
   })
}

/// `css` with each comment made spaces, newlines kept, and where a comment
/// that is never closed starts.
pub fn blank_comments(css: &str) -> (String, Option<usize>) {
   let mut out = String::with_capacity(css.len());
   let mut unclosed = None;
   let mut kept = 0;
   for at in comments(css) {
      out.push_str(&css[kept..at.start]);
      kept = at.end;
      let comment = &css[at];
      if comment
         .strip_prefix("/*")
         .is_some_and(|inside| !inside.ends_with("*/"))
      {
         unclosed = Some(out.len());
      }
      out.extend(comment.chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
   }
   out.push_str(&css[kept..]);
   (out, unclosed)
}

/// Each byte of `text` outside strings and parentheses, and each brace
/// outside strings: a `(` that is never closed ends with its block.
pub fn bare(text: &str) -> impl Iterator<Item = (usize, u8)> + '_ {
   let bytes = text.as_bytes();
   let mut next = 0;
   let mut depth = 0usize;
   let mut unclosed = [0; 3];
   std::iter::from_fn(move || {
      while let Some(&byte) = bytes.get(next) {
         let at = next;
         next = past(bytes, at, &mut unclosed);
         match byte {
            b'"' | b'\'' => {},
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'{' | b'}' => {
               depth = 0;
               return Some((at, byte));
            },
            _ if depth == 0 => return Some((at, byte)),
            _ => {},
         }
      }
      None
   })
}

/// The parts of a value, split by whitespace outside quotes and parentheses,
/// so that `rgb(1, 2, 3)` is one.
pub fn words(text: &str) -> Vec<&str> {
   let mut start = 0;
   let cuts = bare(text)
      .filter(|(_, byte)| byte.is_ascii_whitespace())
      .map(|(at, _)| at);
   cuts
      .chain([text.len()])
      .filter_map(|end| {
         let word = &text[start..end];
         start = end + 1;
         (!word.is_empty()).then_some(word)
      })
      .collect()
}

/// The statements of `text`, which starts at byte `base` of its file, and
/// where a block that is never closed starts.
pub fn statements(text: &str, base: usize) -> (Vec<Statement<'_>>, Option<usize>) {
   let mut found = Vec::new();
   let mut start = 0;
   let mut depth = 0usize;
   let mut open = 0;
   for (at, byte) in bare(text) {
      match byte {
         b';' if depth == 0 => {
            push(&mut found, text, base, start, at, None);
            start = at + 1;
         },
         b'{' => {
            if depth == 0 {
               open = at;
            }
            depth += 1;
         },
         b'}' if depth > 0 => {
            depth -= 1;
            if depth == 0 {
               let body = (&text[open + 1..at], base + open + 1);
               push(&mut found, text, base, start, open, Some(body));
               start = at + 1;
            }
         },
         _ => {},
      }
   }
   if depth > 0 {
      let body = (&text[open + 1..], base + open + 1);
      push(&mut found, text, base, start, open, Some(body));
      return (found, Some(base + open));
   }
   if !text[start..].trim().is_empty() {
      push(&mut found, text, base, start, text.len(), None);
   }
   (found, None)
}

fn push<'a>(
   found: &mut Vec<Statement<'a>>,
   text: &'a str,
   base: usize,
   start: usize,
   end: usize,
   body: Option<(&'a str, usize)>,
) {
   let raw = &text[start..end];
   let head = raw.trim();
   if head.is_empty() && body.is_none() {
      return;
   }
   let at = base + start + (raw.len() - raw.trim_start().len());
   found.push(Statement { head, at, body });
}

/// One declaration of a block, where it starts: its name and value, or why
/// it is none.
pub struct Said<'a> {
   pub at:   usize,
   pub said: Result<(&'a str, &'a str), String>,
}

/// The declarations of a block body starting at byte `base`. A block inside
/// it is none, whatever it holds.
pub fn declarations(body: &str, base: usize) -> impl Iterator<Item = Said<'_>> {
   let (found, _) = statements(body, base);
   found.into_iter().map(|Statement { head, at, body }| {
      let said = match head.split_once(':') {
         _ if body.is_some() => {
            Err("a block holds declarations, not rules: there is no nesting".to_owned())
         },
         Some((name, value)) if !name.trim().is_empty() && !value.trim().is_empty() => {
            Ok((name.trim(), value.trim()))
         },
         _ => Err(format!("{head:?} is not `property: value`")),
      };
      Said { at, said }
   })
}

/// A mode's variables as element rules read them. As in CSS, one that refers
/// to itself or to one without a value has none, so `var()` takes its
/// fallback; the token reader reads such a variable as empty.
pub struct Vars {
   raw:  BTreeMap<String, String>,
   /// What each variable read so far comes to, or why it has no value.
   read: BTreeMap<String, Result<String, String>>,
   /// The variables being read, each for the one before it.
   open: Vec<String>,
}

impl Vars {
   pub const fn new(raw: BTreeMap<String, String>) -> Self {
      Self {
         raw,
         read: BTreeMap::new(),
         open: Vec::new(),
      }
   }

   fn value(&mut self, name: &str, depth: usize) -> Result<String, String> {
      if let Some(at) = self.open.iter().position(|open| open == name) {
         for name in &self.open[at..] {
            let why = format!("{name} refers to itself");
            self.read.insert(name.clone(), Err(why));
         }
      }
      if let Some(read) = self.read.get(name) {
         return read.clone();
      }
      let raw = self
         .raw
         .get(name)
         .ok_or_else(|| format!("no :root defines {name}"))?
         .clone();
      self.open.push(name.to_owned());
      let value = self.expand(&raw, depth);
      self.open.pop();
      self.read.entry(name.to_owned()).or_insert(value).clone()
   }

   /// `text` with each `var(--name)` replaced by the variable's value or the
   /// fallback after its comma, within the token reader's bounds.
   pub fn expand(&mut self, text: &str, depth: usize) -> Result<String, String> {
      if depth == MAX_VAR_DEPTH {
         return Err(format!("var() is not read more than {MAX_VAR_DEPTH} deep"));
      }
      let mut out = String::with_capacity(text.len());
      let mut rest = text;
      while let Some(at) = find_var_call(rest) {
         out.push_str(&rest[..at]);
         let (inside, after) =
            split_balanced_paren(&rest[at + 4..]).ok_or("`var(` without its `)`")?;
         let (name, fallback) = split_top_level_comma(inside);
         let value = self.value(&name.trim().to_ascii_lowercase(), depth + 1);
         out.push_str(&match (value, fallback) {
            (Err(_), Some(fallback)) => self.expand(fallback.trim(), depth + 1)?,
            (value, _) => value?,
         });
         if out.len() > MAX_VAR_BYTES {
            return Err(format!("a value longer than {} KB", MAX_VAR_BYTES / 1024));
         }
         rest = after;
      }
      out.push_str(rest);
      Ok(out)
   }
}

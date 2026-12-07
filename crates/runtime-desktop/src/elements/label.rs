//! The text of a rectangle a rule adds, its `content`, shaped as Discord
//! shapes a line: the font looked up in the app's text system, the line laid
//! out once by the window's line cache, and the glyphs kept here, so that
//! painting it again is the glyph calls alone. The count the cache hands over
//! is given back at once; the cache keeps the text, interned so that it
//! outlives any sheet. The line is read where [`LineShape`] says.

use std::{
   cell::RefCell,
   collections::HashMap,
   rc::Rc,
   sync::{
      Once,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_sigs::locate::line::LineShape;
use phoenix_themes::elements::props::Prop;

use crate::os::{
   DesktopOs,
   Os,
};

/// A glyph of a font, from the line's left end and its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
   pub font: usize,
   pub id:   u32,
   pub x:    f32,
   pub y:    f32,
}

#[derive(Debug, PartialEq)]
pub struct Shaped {
   pub width:   f32,
   pub ascent:  f32,
   pub descent: f32,
   pub glyphs:  Vec<Glyph>,
}

/// A line of text and how it is set, the text and family borrowed from the
/// sheet in effect.
#[derive(Clone, Copy)]
pub struct Label<'a> {
   pub text:   &'a str,
   pub family: &'a str,
   pub weight: f32,
   /// In pixels as Discord paints them.
   pub size:   f32,
}

impl<'a> Label<'a> {
   /// The text and font `props` give, 14 pixels of the system's font unsaid.
   pub fn of(props: &'a [Prop]) -> Self {
      let mut label = Self {
         text:   "",
         family: ".SystemUIFont",
         weight: 400.0,
         size:   14.0,
      };
      for prop in props {
         match prop {
            Prop::Content(text) => label.text = text,
            Prop::FontFamily(family) => label.family = family,
            Prop::FontWeight(weight) => label.weight = *weight,
            _ => {},
         }
      }
      label
   }
}

/// `(cache, text, len, runs, runs_len, force_width, font_size, _)`.
type LayoutFn = unsafe extern "C" fn(
   *const u8,
   *const u8,
   usize,
   *const [usize; 2],
   usize,
   u64,
   f32,
   f32,
) -> *const AtomicUsize;

/// An `Arc`'s two counts in front of what it holds.
const COUNTS: usize = 16;

/// Labels shaped for the rules of the generation at the first key, by the
/// addresses of their text and family in them.
type Known = (u64, HashMap<(usize, usize, u32, u32), Option<Rc<Shaped>>>);

thread_local! {
   static SHAPED: RefCell<Known> = RefCell::default();
}

/// Set once Discord answered a label in a way not expected: no more labels.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub fn stop(why: &str) {
   static TOLD: Once = Once::new();
   STOPPED.store(true, Ordering::Relaxed);
   TOLD.call_once(|| log::warn!("element rules: labels are off for this run: {why}"));
}

/// The label's glyphs, `None` where they cannot be had.
///
/// # Safety
/// `window` is the live window being painted.
pub unsafe fn shaped(window: *const u8, sheet: u64, label: &Label<'_>) -> Option<Rc<Shaped>> {
   const MOST: usize = 256;
   if STOPPED.load(Ordering::Relaxed) {
      return None;
   }
   let key = (
      label.text.as_ptr() as usize,
      label.family.as_ptr() as usize,
      label.weight.to_bits(),
      label.size.to_bits(),
   );
   SHAPED.with(|known| {
      let mut known = known.borrow_mut();
      if known.0 != sheet || known.1.len() >= MOST {
         *known = (sheet, HashMap::new());
      }
      if let Some(shaped) = known.1.get(&key) {
         return shaped.clone();
      }
      // SAFETY: the caller's window.
      let shaped = unsafe { shape(window, label) }.map(Rc::new);
      // A line the cache would not lay out now is tried again next time.
      if shaped.is_some() {
         known.1.insert(key, shaped.clone());
      }
      shaped
   })
}

/// # Safety
/// `window` is the live window being painted.
unsafe fn shape(window: *const u8, label: &Label<'_>) -> Option<Shaped> {
   let at = super::FOUND.get()?.text.as_ref()?;
   // The window's text system, and the app's it points at, through offsets
   // `text_layout` read off `paint_glyph`, read where they may not be mapped,
   // and believed only if the app's is the one Discord last looked a font up
   // in.
   let word = |at: usize| Some(usize::from_ne_bytes(Os::read_memory(at, 8)?.try_into().ok()?));
   let own = word((window as usize).checked_add(at.window_text_system)?)? as *const u8;
   let app = word((own as usize).checked_add(at.text_system)?)?.wrapping_add(COUNTS);
   if own.is_null() || app != crate::gpui_font::system() {
      return None;
   }
   let font = crate::gpui_font::number(label.family, label.weight)?;
   let mut run = [label.text.len(); 2];
   *run.get_mut(at.font.run / size_of::<usize>())? = font;
   // SAFETY: the window's live text system, checked above.
   unsafe {
      // The line cache opens the window's text system; laying out borrows it.
      let cache = own.add(COUNTS);
      if cache.add(at.cache_borrow).cast::<isize>().read_unaligned() != 0 {
         return None;
      }
      let layout = std::mem::transmute::<usize, LayoutFn>(at.line_layout);
      // The cache keys the line by this text for frames after this one.
      let text = crate::gpui::intern_str(label.text);
      let line = layout(cache, text.as_ptr(), text.len(), &raw const run, 1, 0, label.size, 0.0);
      let strong = line.as_ref()?;
      let shaped = read(line.cast::<u8>().add(COUNTS), &at.line, label);
      // The cache keeps a count of its own until the frame ends.
      let _ = strong.try_update(Ordering::Release, Ordering::Relaxed, |count| {
         (count > 1).then(|| count - 1)
      });
      shaped
   }
}

/// What the cache laid out, if it is of the size asked for and of a sane
/// shape.
///
/// # Safety
/// `line` is a `LineLayout` the cache handed out, laid out as `at` says.
unsafe fn read(line: *const u8, at: &LineShape, label: &Label<'_>) -> Option<Shaped> {
   const FONTS: usize = 1 << 16;
   let length = label.text.len();
   // SAFETY: a field of the caller's line, or of a list it holds.
   let word = |base: *const u8, at: usize| unsafe { base.add(at).cast::<usize>().read_unaligned() };
   // SAFETY: as above.
   let float = |base: *const u8, at: usize| unsafe { base.add(at).cast::<f32>().read_unaligned() };
   // The elements of a list of at most `most`.
   let list = |base, [first, count]: [usize; 2], most, bytes| {
      let (first, count) = (word(base, first), word(base, count));
      (first != 0 && first.is_multiple_of(align_of::<usize>()) && count <= most)
         .then(|| (0..count).map(move |index| (first + index * bytes) as *const u8))
   };
   let [ascent, descent] = [at.ascent, at.descent].map(|at| float(line, at));
   if float(line, at.font_size).to_bits() != label.size.to_bits() || ascent < descent {
      return None;
   }
   let mut glyphs = Vec::new();
   for run in list(line, at.runs, length, at.run)? {
      let font = word(run, at.font);
      if font >= FONTS {
         return None;
      }
      for glyph in list(run, at.glyphs, 4 * length, at.glyph)? {
         // SAFETY: a glyph of the line's.
         let (id, emoji) =
            unsafe { (glyph.add(at.id).cast::<u32>().read_unaligned(), glyph.add(at.emoji).read()) };
         // An emoji is painted another way and takes no color.
         if emoji & 1 == 0 {
            let (x, y) = (float(glyph, at.x), float(glyph, at.y));
            glyphs.push(Glyph { font, id, x, y });
         }
      }
   }
   Some(Shaped {
      width: float(line, at.width),
      ascent,
      descent,
      glyphs,
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   /// As no build lays them out, so that nothing but `at` places a field.
   const AT: LineShape = LineShape {
      runs:      [24, 8],
      font_size: 4,
      width:     16,
      ascent:    0,
      descent:   20,
      run:       32,
      font:      8,
      glyphs:    [0, 16],
      glyph:     24,
      id:        0,
      x:         20,
      y:         16,
      emoji:     4,
   };

   /// Words holding `fields`, at their offsets.
   fn bytes(size: usize, fields: &[(usize, &[u8])]) -> Vec<usize> {
      let mut bytes = vec![0; size];
      for (at, field) in fields {
         bytes[*at..at + field.len()].copy_from_slice(field);
      }
      let words = bytes.as_chunks().0;
      words.iter().map(|&word| usize::from_ne_bytes(word)).collect()
   }

   #[test]
   fn a_line_is_read_where_the_build_keeps_it_if_it_is_the_one_asked_for() {
      let label = Label {
         text:   "nav",
         family: "DM Mono",
         weight: 400.0,
         size:   12.0,
      };
      let glyph = |id: u32, x: f32, emoji| {
         let fields: [(usize, &[u8]); 4] = [
            (AT.id, &id.to_ne_bytes()),
            (AT.x, &x.to_ne_bytes()),
            (AT.y, &1_f32.to_ne_bytes()),
            (AT.emoji, &[emoji]),
         ];
         bytes(AT.glyph, &fields)
      };
      let glyphs = [glyph(7, 0.0, 0), glyph(8, 7.2, 1), glyph(9, 14.4, 0)].concat();
      let run = |font: usize, count: usize, from: usize| {
         let first = glyphs.as_ptr() as usize + from;
         let fields: [(usize, &[u8]); 3] = [
            (AT.font, &font.to_ne_bytes()),
            (AT.glyphs[0], &first.to_ne_bytes()),
            (AT.glyphs[1], &count.to_ne_bytes()),
         ];
         bytes(AT.run, &fields)
      };
      let read = |size: f32, descent: f32, run: &[usize], count: usize| {
         let fields: [(usize, &[u8]); 6] = [
            (AT.font_size, &size.to_ne_bytes()),
            (AT.width, &21.6_f32.to_ne_bytes()),
            (AT.ascent, &11_f32.to_ne_bytes()),
            (AT.descent, &descent.to_ne_bytes()),
            (AT.runs[0], &run.as_ptr().addr().to_ne_bytes()),
            (AT.runs[1], &count.to_ne_bytes()),
         ];
         let line = bytes(32, &fields);
         // SAFETY: a line laid out as `AT` says.
         unsafe { super::read(line.as_ptr().cast(), &AT, &label) }
      };
      let good = run(5, 3, 0);
      let shaped = read(12.0, 3.0, &good, 1).expect("the line asked for");
      let glyph = |id, x| Glyph { font: 5, id, x, y: 1.0 };
      assert_eq!(shaped, Shaped {
         width:   21.6,
         ascent:  11.0,
         descent: 3.0,
         glyphs:  vec![glyph(7, 0.0), glyph(9, 14.4)],
      });
      assert_eq!(read(13.0, 3.0, &good, 1), None, "another size");
      assert_eq!(read(12.0, 12.0, &good, 1), None, "a descent past the ascent");
      assert_eq!(read(12.0, 3.0, &good, 4), None, "more runs than bytes");
      assert_eq!(read(12.0, 3.0, &run(1 << 20, 3, 0), 1), None, "a font of no list");
      assert_eq!(read(12.0, 3.0, &run(5, 13, 0), 1), None, "more glyphs than fit");
      assert_eq!(read(12.0, 3.0, &run(5, 3, 1), 1), None, "a pointer to no glyph");
   }
}

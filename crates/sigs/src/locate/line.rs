//! How GPUI keeps a font to look up and a line it shaped, whose fields the
//! compiler laid out as it chose, read off the functions that use them.

use crate::{
   Found,
   index::{
      Index,
      Native,
      Op,
      Step,
      flow,
   },
   locate::{
      paint::Paints,
      resolve_font,
      trace::Trace,
   },
   only,
};

/// Where `gpui::LineLayout`, its runs and their glyphs keep what paints them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LineShape {
   /// The runs, a pointer and a count.
   pub runs:      [usize; 2],
   pub font_size: usize,
   pub width:     usize,
   pub ascent:    usize,
   pub descent:   usize,
   /// Bytes from one `ShapedRun` to the next.
   pub run:       usize,
   pub font:      usize,
   /// A run's glyphs, a pointer and a count.
   pub glyphs:    [usize; 2],
   /// Bytes from one `ShapedGlyph` to the next.
   pub glyph:     usize,
   pub id:        usize,
   pub x:         usize,
   pub y:         usize,
   pub emoji:     usize,
}

/// Where a `gpui::Font` keeps its weight, a float, and its style, a byte, zero
/// for upright; and where a `gpui::FontRun`, two words, keeps its font, the
/// other being the bytes of text it is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontShape {
   pub weight: usize,
   pub style:  usize,
   pub run:    usize,
}

/// The bytes of a glyph's and a line's floats.
const FLOAT: isize = 4;
/// The bytes of a word.
const WORD: isize = 8;
/// An `Arc`'s two counts.
const COUNTS: isize = 2 * WORD;

/// Reads [`LineShape`] off the functions that paint a line and search it.
///
/// `paint_line`, the `line.rs` function that calls `paint_glyph`, hands it the
/// run's font, the glyph's ID and the line's size, which leads to the lists
/// they are in. It tests one byte of a glyph, whether that is an emoji, and
/// reads the counts, a run's one other word and as far from the runs.
///
/// `WrappedLineLayout`'s search for a position is the `line_layout.rs` function
/// that walks the same lists and reads one float of a line, its width, and one
/// of a glyph, its x. The line's last two floats are the ascent and the
/// descent in GPUI's order: `paint_line` takes both from the line's height and
/// adds the first back to find the baseline.
pub fn line_shape(ix: &Index<'_>, paints: &Paints) -> Found<LineShape> {
   let paint_line = ix
      .source("text_system/line.rs")
      .filter(|func| func.calls().contains(&paints.glyph))
      .one("paint_line")?;
   let trace = Trace::of(ix, &paint_line.steps());
   let calls = trace
      .calls
      .iter()
      .filter(|call| call.callee == paints.glyph)
      .map(|call| [call.ints[1], call.ints[2], call.floats[2]].map(|arg| trace.field(arg)))
      .collect::<Vec<_>>();
   let [Some(font), Some(id), Some(size)] = crate::one("a glyph painted", &calls)? else {
      return Err(format!("{paint_line:?} hands paint_glyph {calls:?}"));
   };
   let [run, glyph, line] = [font.of, id.of, size.of];
   let (Some(glyphs), Some(runs)) = (trace.from[glyph], trace.from[run]) else {
      return Err(format!("{paint_line:?} walks no list of runs"));
   };
   if [glyphs.of, runs.of] != [run, line] {
      return Err(format!(
         "{paint_line:?} paints a glyph of no run of the line"
      ));
   }
   let count = trace
      .fields(run, WORD, false)
      .into_iter()
      .filter(|&at| at != glyphs.offset && at != font.offset)
      .map(|at| at - glyphs.offset)
      .collect();
   let count = only(count, "a run's count of glyphs")?;
   if !trace
      .fields(line, WORD, false)
      .contains(&(runs.offset + count))
   {
      return Err(format!("{paint_line:?} reads no count of runs"));
   }
   let emoji = only(trace.fields(glyph, 1, false), "a glyph's emoji byte")?;

   let searches = ix
      .source("text_system/line_layout.rs")
      .iter()
      .filter_map(|func| {
         let search = Trace::of(ix, &func.steps());
         (0..search.from.len()).find_map(|glyph| {
            let run = search.from[glyph]
               .filter(|at| at.offset == glyphs.offset)?
               .of;
            let line = search.from[run]?;
            let walks = [search.strides[run], search.strides[glyph]];
            (line.offset == runs.offset + COUNTS
               && walks == [trace.strides[font.of], trace.strides[id.of]])
            .then(|| [line.of, glyph].map(|of| search.fields(of, FLOAT, true)))
         })
      })
      .filter_map(|floats| {
         match floats.each_ref().map(Vec::as_slice) {
            [&[width], &[x]] => Some((width - COUNTS, x)),
            _ => None,
         }
      })
      .collect();
   let (width, x) = only(searches, "a line's width")?;
   let left = |of, known: [isize; 2]| {
      let mut floats = trace.fields(of, FLOAT, true);
      floats.retain(|at| !known.contains(at));
      floats
   };
   let floats = [left(line, [size.offset, width]), left(glyph, [x, x])];
   let [&[ascent, descent], &[y]] = floats.each_ref().map(Vec::as_slice) else {
      return Err(format!("{paint_line:?} reads floats at {floats:?} too"));
   };
   let at = |offset: isize| usize::try_from(offset).map_err(|_| "a field before its struct");
   Ok(LineShape {
      runs:      [at(runs.offset)?, at(runs.offset + count)?],
      font_size: at(size.offset)?,
      width:     at(width)?,
      ascent:    at(ascent)?,
      descent:   at(descent)?,
      run:       at(trace.strides[run])?,
      font:      at(font.offset)?,
      glyphs:    [at(glyphs.offset)?, at(glyphs.offset + count)?],
      glyph:     at(trace.strides[glyph])?,
      id:        at(id.offset)?,
      x:         at(x)?,
      y:         at(y)?,
      emoji:     at(emoji)?,
   })
}

/// Reads [`FontShape`] off the functions that compare two fonts and that list
/// a line's.
///
/// `resolve_font` calls the first, which compares one float and one byte of
/// them. The only caller of `layout_line` gets the runs from the second, which
/// resolves each font and compares it first with the last run's, to lengthen
/// that one.
pub fn font_shape(ix: &Index<'_>, line_layout: usize) -> Found<FontShape> {
   let resolve = resolve_font(ix)?;
   let compared = resolve
      .calls()
      .into_iter()
      .filter_map(|call| {
         let trace = Trace::of(ix, &ix.func(call).ok()?.steps());
         let fields = [(FLOAT, true), (1, false)].map(|(size, float)| trace.fields(1, size, float));
         match fields.each_ref().map(Vec::as_slice) {
            [&[weight], &[style]] => Some((weight, style)),
            _ => None,
         }
      })
      .collect();
   let (weight, style) = only(compared, "Font's comparison")?;
   let user = ix
      .func(line_layout)?
      .callers()
      .one("layout_line's caller")?;
   let lists = ix
      .funcs(user.calls())
      .filter(|func| func.calls().contains(&resolve.start))
      .one("the list of a line's fonts")?;
   let steps = lists.steps();
   let last = steps
      .iter()
      .skip_while(|step| !matches!(step.op, Op::Call(callee) if callee == resolve.start))
      .skip(1)
      .take_while(|step| !flow::calls(step))
      .find_map(|step| before_end(ix, step))
      .ok_or_else(|| format!("{lists:?} compares no font with the last"))?;
   let at = |offset: isize| usize::try_from(offset).map_err(|_| "a field before its struct");
   Ok(FontShape {
      weight: at(weight)?,
      style:  at(style)?,
      run:    at(last + 2 * WORD)?,
   })
}

/// How far from the end of a list `step` reads a word.
fn before_end(ix: &Index<'_>, step: &Step) -> Option<isize> {
   let offset = match step.native {
      Native::X86(iced_x86::Mnemonic::Cmp) => {
         let code = ix.image.read(step.at, usize::from(step.len))?;
         let insn = iced_x86::Decoder::new(64, code, iced_x86::DecoderOptions::NONE).decode();
         insn.memory_displacement64().cast_signed().try_into().ok()?
      },
      _ => {
         match step.op {
            Op::Load {
               offset, size: 8, ..
            } => offset,
            _ => return None,
         }
      },
   };
   (offset < 0).then_some(offset)
}

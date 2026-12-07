//! Where GPUI paints: `Window`'s four functions that put a glyph, an image, an
//! icon and a box into the scene. Each takes what a rule changes behind a
//! pointer, so a hook can hand it a changed copy.

use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Op,
      Reg,
      Step,
      flow,
   },
   locate::kept,
};

/// What [`paints`] finds. Each is `(window, ...)`, with the pointer a rule
/// changes in the register [`Paints::subject`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Paints {
   /// `paint_glyph(window, font_id, glyph_id, &color, x, y, size)`.
   pub glyph:   usize,
   /// `paint_image(window, &bounds, _, &corner_radii, ..)`.
   pub image:   usize,
   /// `paint_svg(window, &bounds, .., &color)`.
   pub svg:     usize,
   /// `paint_quad(window, &PaintQuad)`.
   pub quad:    usize,
   /// The argument register holding the color, the corner radii, the color
   /// and the quad, in the order of the functions above.
   pub subject: [Reg; 4],
}

/// `gpui::PaintQuad`, which `paint_quad` reads through its pointer.
///
/// A border style word, a `Background` (a kind and color space word each, the
/// solid color, a gradient), then four sets of four floats. Checked against
/// the code by [`paints`].
pub mod quad {
   pub const BACKGROUND: usize = 4;
   /// The solid color in the background.
   pub const SOLID: usize = BACKGROUND + 8;
   pub const BOUNDS: usize = 76;
   pub const CORNER_RADII: usize = 92;
   pub const BORDER_WIDTHS: usize = 108;
   pub const BORDER_COLOR: usize = 124;
   pub const BYTES: usize = 140;
}

/// What `paint_image` says when its sprite does not fit, a string of
/// Discord's own GPUI.
const ATLAS: &[u8] = b"the atlas built no tile";

/// Locates [`Paints`].
///
/// The scene takes each kind of primitive through a copy of one generic
/// insert, so the copies call the same functions in the same order.
/// `paint_image` is the function in `window.rs` that names [`ATLAS`] and
/// calls one of them. `paint_glyph` is the other `window.rs` function that
/// calls two, `paint_svg` the other caller of the one it shares, and
/// `paint_quad` calls one and nothing else, once per side and corner set.
/// What a hook replaces is decoded in each: the color or corners where the
/// function reads 16 bytes ([`subject`]), the quad as the one argument
/// `paint_quad` reads through. `paint_glyph` keeps its font and glyph, which
/// a label hands it.
pub fn paints(ix: &Index<'_>) -> Found<Paints> {
   const HEAD: usize = 24;
   let window = ix.source("src/window.rs");
   let image = ix.literal(ATLAS).and(&window).one("paint_image")?;
   let inserts = image
      .calls()
      .into_iter()
      .filter_map(|call| ix.func(call).ok())
      .find_map(|insert| copies(ix, &insert).filter(|copies| copies.len() >= 4))
      .ok_or("paint_image calls no copy of the scene's insert")?;
   let is_insert = |call: &usize| inserts.iter().any(|insert| insert.start == *call);
   let inserted = |func: &Func<'_>| {
      let mut calls = func.calls();
      calls.retain(is_insert);
      calls.sort_unstable();
      calls.dedup();
      calls
   };
   let painters = inserts.callers();
   let glyph = window
      .filter(|func| func.start != image.start && inserted(func).len() == 2)
      .one("paint_glyph")?;
   let shared = inserted(&glyph);
   let svg = painters
      .iter()
      .copied()
      .filter(|func| func.start != glyph.start && inserted(func).len() == 1)
      .filter(|func| shared.contains(&inserted(func)[0]))
      .collect::<Vec<_>>();
   let svg = crate::one("paint_svg", &svg)?;
   let quad = painters
      .iter()
      .copied()
      .filter(|func| {
         let calls = func.calls();
         calls.len() >= 4 && is_insert(&calls[0]) && calls.iter().all(|&call| call == calls[0])
      })
      .collect::<Vec<_>>();
   let quad = crate::one("paint_quad", &quad)?;
   if kept(ix, &glyph, 1, HEAD).is_none() || kept(ix, &glyph, 2, HEAD).is_none() {
      return Err(format!("{glyph:?} keeps no font and glyph"));
   }
   let steps = quad.steps();
   let read = (1..8)
      .filter_map(|arg| ix.isa.arg(arg))
      .filter(|&arg| reads(ix, &steps, arg) != (0, false))
      .collect::<Vec<_>>();
   let quad_arg = crate::one("paint_quad's quad", &read)?;
   if !reads_quad(ix, &quad, quad_arg) {
      return Err(format!("{quad:?} reads no quad of {} bytes", quad::BYTES));
   }
   Ok(Paints {
      glyph: glyph.start,
      image: image.start,
      svg: svg.start,
      quad: quad.start,
      subject: [subject(ix, &glyph)?, subject(ix, &image)?, subject(ix, &svg)?, quad_arg],
   })
}

/// The pointer a rule changes in a paint function: the last argument through
/// which it reads exactly the 16 bytes of an `Hsla` or a set of corners and
/// nothing past them. Bounds, read the same way, come before it in each of
/// `Window`'s paint functions; a matrix reads past them.
fn subject(ix: &Index<'_>, func: &Func<'_>) -> Found<Reg> {
   let steps = func.steps();
   (1..8)
      .filter_map(|arg| ix.isa.arg(arg))
      .filter(|&arg| reads(ix, &steps, arg) == (u16::MAX, false))
      .last()
      .ok_or_else(|| format!("{func:?} reads no color or corners through an argument"))
}

/// What `steps` read through argument `arg`, or a register holding it: which
/// of its first 16 bytes, a bit each, and whether anything past them.
fn reads(ix: &Index<'_>, steps: &[Step], arg: Reg) -> (u16, bool) {
   let (mut within, mut past) = (0u16, false);
   flow::follow(ix.isa, steps, arg, |step, holds| {
      let mut read = |offset: isize, size: usize| {
         match usize::try_from(offset) {
            Ok(at) if at + size <= 16 => within |= (u16::MAX >> (16 - size)) << at,
            _ => past = true,
         }
      };
      match step.op {
         Op::Load { base, offset, size, .. } | Op::VecLoad { base, offset, size, .. }
            if holds(base) =>
         {
            read(offset, size.into());
         },
         Op::LoadPair { base, offset, size, .. } | Op::VecLoadPair { base, offset, size, .. }
            if holds(base) =>
         {
            read(offset, 2 * usize::from(size));
         },
         _ => {},
      }
   });
   (within, past)
}

/// The functions that call what `insert` calls, in its order, when it calls
/// enough to tell.
fn copies<'ix>(ix: &'ix Index<'ix>, insert: &Func<'ix>) -> Option<Funcs<'ix>> {
   const ENOUGH: usize = 8;
   let body = insert.calls();
   if body.len() < ENOUGH {
      return None;
   }
   Some(ix.func(body[0]).ok()?.callers().filter(|func| func.calls() == body))
}

/// Whether `paint_quad` reads the quad's bounds and its last two floats
/// through `arg` where [`quad`] has them: `ldur dT, [xA, #bounds]` and
/// `ldp sA, sB, [xA, #bytes - 8]`.
fn reads_quad(ix: &Index<'_>, func: &Func<'_>, arg: Reg) -> bool {
   const HEAD: usize = 160;
   #[expect(clippy::cast_possible_truncation, reason = "both offsets are under 512")]
   let (bounds, last) = (quad::BOUNDS as u32, (quad::BYTES as u32 - 8) / 4);
   let base = u32::from(arg) << 5;
   let words = func
      .head(HEAD)
      .iter()
      .filter_map(|step| ix.image.read_u32(step.at))
      .collect::<Vec<u32>>();
   words.iter().any(|&word| word & !31 == 0xFC40_0000 | bounds << 12 | base)
      && words.iter().any(|&word| word & !(31 | 31 << 10) == 0x2D40_0000 | last << 15 | base)
}

//! Where GPUI paints: `Window`'s four functions that put a glyph, an image, an
//! icon and a box into the scene. Each takes what a rule changes behind a
//! pointer, so a hook can hand it a changed copy.

use std::collections::HashMap;

use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
   },
   layout,
   locate::{
      image::reads_before_writing,
      kept,
      line::{
         FontShape,
         LineShape,
         font_shape,
         line_shape,
      },
      passes_on,
      regs_of,
      selectable::holders,
      stack_arg,
      stack_arity,
   },
   only,
};

/// What [`paints`] finds. Each is `(window, ...)`, with the pointer a rule
/// changes in the argument [`Paints::subject`] says.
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
   /// Which integer argument, counted from zero, points to the color, the
   /// corner radii, the color and the quad, in the order of the functions
   /// above. System V passes the seventh on, `paint_svg`'s color among
   /// them, on the stack.
   pub subject: [usize; 4],
   pub shape:   QuadShape,
}

/// Where `gpui::PaintQuad`, laid out as the compiler chose, keeps what
/// `paint_quad` reads through its pointer. Read off it by [`paints`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuadShape {
   /// `Background`, [`layout::BACKGROUND`] bytes.
   pub background:    usize,
   pub bounds:        usize,
   pub corner_radii:  usize,
   pub border_widths: usize,
   pub border_color:  usize,
   pub bytes:         usize,
}

impl QuadShape {
   /// The background's solid color, after its tag and color space words.
   #[must_use]
   pub const fn solid(&self) -> usize {
      self.background + 8
   }

   /// Whether the parts lie apart within the quad's bytes.
   fn fits(&self) -> bool {
      let mut parts = [
         (self.background, layout::BACKGROUND),
         (self.bounds, 16),
         (self.corner_radii, 16),
         (self.border_widths, 16),
         (self.border_color, 16),
      ];
      parts.sort_unstable();
      let end = parts.iter().map(|&(at, size)| at + size).max().unwrap_or(0);
      parts
         .windows(2)
         .all(|pair| pair[0].0 + pair[0].1 <= pair[1].0)
         && end <= self.bytes
         && self.bytes <= layout::PAINT_QUAD_CAP
   }
}

/// Where the text of a rectangle a rule adds is shaped, the way Discord
/// shapes a line: in the window's line cache, in a font the app's text system
/// looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextLayout {
   /// `LineLayoutCache::layout_line::<&str>(cache, text, len, runs, runs_len,
   /// force_width, font_size) -> Arc<LineLayout>`.
   pub line_layout:        usize,
   /// Where the cache counts who borrows it.
   pub cache_borrow:       usize,
   /// `Window`'s `Arc<WindowTextSystem>`, which starts with the line cache.
   pub window_text_system: usize,
   /// The `WindowTextSystem`'s `Arc<TextSystem>`, where fonts are looked up.
   pub text_system:        usize,
   pub line:               LineShape,
   pub font:               FontShape,
}

/// What `paint_image` says when its sprite does not fit, a string of
/// Discord's own GPUI.
const ATLAS: &[u8] = b"the atlas built no tile";

/// Locates [`Paints`].
///
/// The scene takes each kind of primitive through a copy of one generic
/// insert, so the copies call the same functions in the same order.
/// `paint_image` is the function in `window.rs` that names [`ATLAS`] and
/// calls one of them, and `paint_glyph` the other `window.rs` function that
/// calls two and keeps its font and glyph, which a label hands it; that tells
/// the inserts from other generics `paint_image` calls.
/// `paint_svg` is the other caller of the one it shares, and `paint_quad`
/// the caller that reads a whole quad ([`quad_shape`]) through its one
/// pointer argument. What a hook replaces is decoded in each: the color or
/// corners where the function reads 16 bytes ([`subject`]), and the quad.
/// The runtime calls `paint_glyph` and `paint_quad` itself, so those must take
/// what it hands them ([`called_as_ours`]).
pub fn paints(ix: &Index<'_>) -> Found<Paints> {
   const HEAD: usize = 24;
   let window = ix.source("src/window.rs");
   let image = ix.literal(ATLAS).and(&window).one("paint_image")?;
   let mut calls = image.calls();
   calls.sort_unstable();
   calls.dedup();
   let found = calls
      .into_iter()
      .filter_map(|call| copies(ix, &ix.func(call).ok()?).filter(|copies| copies.len() >= 4))
      .filter_map(|inserts| {
         let glyph = window
            .iter()
            .copied()
            .filter(|func| {
               func.start != image.start
                  && inserted(func, &inserts).len() == 2
                  && keeps(ix, func, 1, HEAD)
                  && keeps(ix, func, 2, HEAD)
            })
            .collect::<Vec<_>>();
         Some((inserts, crate::one("paint_glyph", &glyph).ok()?))
      })
      .collect::<Vec<_>>();
   let [(ref inserts, glyph)] = found[..] else {
      return Err(format!(
         "paint_image and paint_glyph share {} inserts",
         found.len()
      ));
   };
   let painters = inserts.callers();
   let shared = inserted(&glyph, inserts);
   let svg = painters
      .iter()
      .copied()
      .filter(|func| func.start != glyph.start)
      .filter(|func| matches!(inserted(func, inserts)[..], [one] if shared.contains(&one)))
      .collect::<Vec<_>>();
   let svg = crate::one("paint_svg", &svg)?;
   let quads = painters
      .iter()
      .copied()
      .filter_map(|func| {
         let steps = func.steps();
         let read = (1..8)
            .filter(|&index| reads(ix, &steps, index) != (0, false))
            .collect::<Vec<_>>();
         let index = crate::one("quad", &read).ok()?;
         Some((func, index, quad_shape(ix, &func, ix.isa.arg(index)?).ok()?))
      })
      .collect::<Vec<_>>();
   let (quad, quad_arg, shape) = crate::one("paint_quad", &quads)?;
   for func in [&glyph, &image, &svg, &quad] {
      passes_on(ix, func)?;
   }
   let subject = [
      subject(ix, &glyph.steps(), "paint_glyph's color")?,
      subject(ix, &image.steps(), "paint_image's corners")?,
      subject(ix, &svg.steps(), "paint_svg's color")?,
      quad_arg,
   ];
   called_as_ours(ix, &glyph, &quad, subject)?;
   Ok(Paints {
      glyph: glyph.start,
      image: image.start,
      svg: svg.start,
      quad: quad.start,
      subject,
      shape,
   })
}

/// Refuses a `paint_glyph` or `paint_quad` that takes anything but what the
/// runtime's own calls hand it, `(window, font, glyph, &color, x, y, size)`
/// and `(window, &PaintQuad)`. A font is a word and a glyph half of one; the
/// window and the size are the arguments left.
fn called_as_ours(ix: &Index<'_>, glyph: &Func<'_>, quad: &Func<'_>, at: [usize; 4]) -> Found<()> {
   let taken = [glyph, quad].map(|func| (stack_arity(ix, func), taken(ix, &func.flat_steps())));
   let ids = [1, 2].map(|index| stored(ix, &glyph.steps(), index));
   let ours = [(None, (0b1111, 0b111, true)), (None, (0b11, 0, false))];
   if taken != ours || [at[0], at[3]] != [3, 1] || ids != [Some(8), Some(4)] {
      return Err(format!(
         "{glyph:?} and {quad:?} take {taken:?}, {at:?} changed and IDs of {ids:?} bytes"
      ));
   }
   Ok(())
}

/// The fewest bytes of integer argument `index` that `steps` store.
fn stored(ix: &Index<'_>, steps: &[Step], index: usize) -> Option<u8> {
   let mut sizes = Vec::new();
   flow::follow(ix.isa, steps, ix.isa.arg(index)?, |step, holds| {
      if let Some((reg, _, size)) = step.op.stored_reg()
         && holds(reg)
      {
         sizes.push(size);
      }
   });
   sizes.into_iter().min()
}

/// The integer and the float argument registers `steps` read before they write
/// them or call out, a bit each, and whether the first two floats are x and y:
/// both are scaled by one factor and x once more, to the part of a pixel a
/// glyph is drawn at. Of float reads only those [`Float`] tells are seen.
fn taken(ix: &Index<'_>, steps: &[Step]) -> (u8, u8, bool) {
   /// Added to the number of an argument once it is scaled.
   const SCALED: usize = 8;
   let ints = (0..8)
      .filter_map(|index| Some((index, ix.isa.arg(index)?)))
      .filter(|&(_, reg)| reads_before_writing(ix.isa, Some(ix.image), steps, reg))
      .fold(0, |ints, (index, _)| ints | 1 << index);
   let mut held = Held::default();
   for (arg, field) in held.fields[..SCALED].iter_mut().enumerate() {
      *field = Some((arg, 4));
   }
   let (mut floats, mut scaled, mut parted) = (0, Vec::new(), Vec::new());
   for step in steps.iter().take_while(|step| !flow::calls(step)) {
      let float = float(ix, step);
      let operands = match (step.op, &float) {
         (Op::VecStore { value, .. }, _) => [Operand::Reg(value), Operand::Zero],
         (Op::VecStorePair { values, .. }, _) => values.map(Operand::Reg),
         (_, &Some(Float::Spill { reg, .. } | Float::Copy { src: reg, .. })) => {
            [Operand::Reg(reg), Operand::Zero]
         },
         (_, &Some(Float::Add { a, b, .. } | Float::Mul { a, b, .. } | Float::Cmp(a, b))) => [a, b],
         _ => [Operand::Zero; 2],
      };
      let args = operands.map(|operand| held.field(operand, 4, &|_| false));
      for arg in args.into_iter().flatten().filter(|&arg| arg < SCALED) {
         floats |= 1 << arg;
      }
      let Some(float) = float else {
         continue;
      };
      held.apply(&float, &|_| false);
      let Float::Mul {
         dst, lanes: false, ..
      } = float
      else {
         continue;
      };
      if let ([Some(arg), None], [_, by]) | ([None, Some(arg)], [by, _]) = (args, operands) {
         if arg < SCALED {
            scaled.push((arg, by));
            held.set(dst, Some((arg + SCALED, 4)), false);
         } else {
            parted.push(arg - SCALED);
         }
      }
   }
   scaled.sort_unstable_by_key(|&(arg, _)| arg);
   let placed = matches!(scaled[..], [(0, by), (1, again)] if by == again) && parted == [0];
   (ints, floats, placed)
}

/// The pointer a rule changes in a paint function: the one argument through
/// which it, or a function it hands it to, reads exactly the 16 bytes of an
/// `Hsla` or a set of corners. Bounds and a matrix lead to more ([`reads`]).
fn subject(ix: &Index<'_>, steps: &[Step], what: &str) -> Found<usize> {
   let found = (1..8)
      .filter(|&index| reads(ix, steps, index) == (u16::MAX, false))
      .collect::<Vec<_>>();
   crate::one(what, &found)
}

/// What `steps` read through integer argument `index`: which of its first 16
/// bytes, a bit each, and whether it leads to more than a color or corners:
/// they read past those, or add its last two floats, the size of bounds, to
/// others. Arguments past the registers are on the stack.
fn reads(ix: &Index<'_>, steps: &[Step], index: usize) -> (u16, bool) {
   if let Some(arg) = ix.isa.arg(index) {
      return reads_through(ix, steps, arg, true);
   }
   let regs = regs_of(ix, steps);
   steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = step.op
         else {
            return None;
         };
         let Val::Stack(slot) = regs[at][usize::from(base)] else {
            return None;
         };
         (stack_arg(ix, slot + offset) == Some(index))
            .then(|| reads_through(ix, &steps[at + 1..], reg, true))
      })
      .fold((0, false), |(within, past), read| {
         (within | read.0, past || read.1)
      })
}

/// What `steps` read through `arg`, a register holding it, and, when
/// `callees`, a function they hand it to.
fn reads_through(ix: &Index<'_>, steps: &[Step], arg: Reg, callees: bool) -> (u16, bool) {
   let (mut within, mut past, mut held) = (0u16, false, Held::default());
   flow::follow(ix.isa, steps, arg, |step, holds| {
      if callees
         && let Op::Call(callee) = step.op
         && let Ok(callee) = ix.func(callee)
      {
         let steps = callee.steps();
         for arg in (0..8)
            .filter_map(|index| ix.isa.arg(index))
            .filter(|&arg| holds(arg))
         {
            let (them, beyond) = reads_through(ix, &steps, arg, false);
            within |= them;
            past |= beyond;
         }
      }
      let mut read = |offset: isize, size: usize| {
         match usize::try_from(offset) {
            Ok(at) if at + size <= 16 => within |= (u16::MAX >> (16 - size)) << at,
            _ => past = true,
         }
      };
      match step.op {
         Op::Load {
            base, offset, size, ..
         } if holds(base) => read(offset, size.into()),
         Op::LoadPair {
            base, offset, size, ..
         } if holds(base) => {
            read(offset, 2 * usize::from(size));
         },
         _ => {},
      }
      if let Some(float) = float(ix, step) {
         if let Some((base, offset, size)) = float.read()
            && holds(base)
         {
            read(offset, size);
         }
         if let Float::Add { a, b, .. } = float {
            past |= [a, b]
               .iter()
               .any(|&half| held.field(half, 8, holds) == Some(8));
         }
         held.apply(&float, holds);
      }
   });
   (within, past)
}

/// Reads [`QuadShape`] off `paint_quad`, which turns the quad into the
/// scene's own. It snaps the bounds by their origin and their far corner,
/// the origin plus the size; scales the corner radii, as one vector or a
/// float at a time by something other than what fades; keeps a border width
/// of zero at zero, so tests each against zero; reads the background's tag
/// and color space as one word; and fades the background's solid color and
/// the border color by the element's opacity, both alphas by one multiplier.
/// Floats pass through the stack on x86. The parts must not overlap.
fn quad_shape(ix: &Index<'_>, quad: &Func<'_>, arg: Reg) -> Found<QuadShape> {
   /// An `Hsla`'s alpha, and the solid color's in a `Background`.
   const ALPHA: usize = 12;
   let mut held = Held::default();
   let (mut sums, mut scaled, mut zeroed, mut products, mut words) =
      (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
   let mut bytes = 0;
   flow::follow(ix.isa, &quad.steps(), arg, |step, through| {
      match step.op {
         Op::Load {
            base, offset, size, ..
         } if through(base) => {
            if let Ok(at) = usize::try_from(offset) {
               bytes = bytes.max(at + usize::from(size));
               if size == 8 {
                  words.push(at);
               }
            }
         },
         Op::Store { base, offset, .. } => {
            held.spills.remove(&(base, offset));
         },
         _ => {},
      }
      let Some(float) = float(ix, step) else {
         return;
      };
      if let Some((base, offset, size)) = float.read()
         && through(base)
         && let Ok(at) = usize::try_from(offset)
      {
         bytes = bytes.max(at + size);
      }
      let field = |operand, size| held.field(operand, size, through);
      match float {
         Float::Add { a, b, .. } => {
            if let (Some(first), Some(second)) = (field(a, 8), field(b, 8))
               && first.abs_diff(second) == 8
            {
               sums.push(first.min(second));
            }
         },
         Float::Mul { a, lanes: true, .. } => scaled.extend(field(a, 16)),
         Float::Mul {
            a, b, lanes: false, ..
         } => {
            match (field(a, 4), field(b, 4)) {
               (Some(at), None) => products.push((b, at)),
               (None, Some(at)) => products.push((a, at)),
               _ => {},
            }
         },
         Float::Cmp(a, b) if held.zero(b) => zeroed.extend(field(a, 4)),
         Float::Cmp(a, b) if held.zero(a) => zeroed.extend(field(b, 4)),
         _ => {},
      }
      held.apply(&float, through);
   });
   let background = only(words, "PaintQuad background")?;
   let solid = background + 8 + ALPHA;
   let gradient = background..background + layout::BACKGROUND;
   let fades = |by: Operand| products.contains(&(by, solid));
   let border_color = products
      .iter()
      .filter(|&&(by, at)| fades(by) && !gradient.contains(&at))
      .filter_map(|&(_, at)| at.checked_sub(ALPHA))
      .collect();
   scaled.extend(
      products
         .iter()
         .filter(|&&(by, _)| !fades(by))
         .map(|&(_, at)| at),
   );
   let corner_radii = scaled
      .iter()
      .min()
      .copied()
      .filter(|&corners| scaled.iter().all(|&at| at < corners + 16))
      .ok_or_else(|| format!("PaintQuad corner radii are no one set: {scaled:x?}"))?;
   let sides = zeroed
      .iter()
      .copied()
      .filter(|&at| (1..4).all(|side| zeroed.contains(&(at + 4 * side))))
      .collect();
   let shape = QuadShape {
      background,
      bounds: only(sums, "PaintQuad bounds")?,
      corner_radii,
      border_widths: only(sides, "PaintQuad border widths")?,
      border_color: only(border_color, "PaintQuad border color")?,
      bytes,
   };
   if !shape.fits() {
      return Err(format!(
         "{quad:?} reads a quad of overlapping parts: {shape:x?}"
      ));
   }
   Ok(shape)
}

/// What a function's float registers and the stack slots it spills them to
/// hold: a field of what a pointer leads to, as its offset and width, or zero.
#[derive(Default)]
struct Held {
   fields: [Option<(usize, usize)>; 32],
   zeros:  u32,
   spills: HashMap<(Reg, isize), (usize, usize)>,
}

impl Held {
   /// The offset of the `size`-byte field `operand` holds, `through` telling
   /// which registers point to the quad.
   fn field(&self, operand: Operand, size: usize, through: &dyn Fn(Reg) -> bool) -> Option<usize> {
      match operand {
         Operand::Reg(reg) => self.fields[usize::from(reg)],
         Operand::Mem { base, offset, size } if through(base) => {
            Some((usize::try_from(offset).ok()?, size))
         },
         Operand::Mem { base, offset, .. } => self.spills.get(&(base, offset)).copied(),
         Operand::Zero | Operand::Global => None,
      }
      .and_then(|(at, width)| (width == size).then_some(at))
   }

   const fn zero(&self, operand: Operand) -> bool {
      match operand {
         Operand::Reg(reg) => self.zeros & 1 << reg != 0,
         Operand::Zero => true,
         Operand::Mem { .. } | Operand::Global => false,
      }
   }

   fn set(&mut self, reg: Reg, field: Option<(usize, usize)>, zero: bool) {
      self.fields[usize::from(reg)] = field;
      self.zeros = self.zeros & !(1 << reg) | u32::from(zero) << reg;
   }

   /// What `float` leaves in the registers and slots it writes.
   fn apply(&mut self, float: &Float, through: &dyn Fn(Reg) -> bool) {
      match *float {
         Float::Load(ref load) => {
            for (index, &reg) in load.regs.iter().enumerate() {
               let slot = load.offset + (index * load.size).cast_signed();
               let field = if through(load.base) {
                  usize::try_from(slot).ok().map(|at| (at, load.size))
               } else {
                  self.spills.get(&(load.base, slot)).copied()
               };
               self.set(reg, field, false);
            }
         },
         Float::Spill { reg, base, offset } => {
            match self.fields[usize::from(reg)] {
               Some(field) => self.spills.insert((base, offset), field),
               None => self.spills.remove(&(base, offset)),
            };
         },
         Float::Copy { dst, src } => {
            self.set(
               dst,
               self.fields[usize::from(src)],
               self.zero(Operand::Reg(src)),
            );
         },
         Float::Zero(dst) => self.set(dst, None, true),
         Float::Add { dst, .. } | Float::Mul { dst, .. } | Float::Write(dst) => {
            self.set(dst, None, false);
         },
         Float::Cmp(..) => {},
      }
   }
}

/// Locates [`TextLayout`].
///
/// `paint_glyph` keeps the window and goes from it to the app's text system
/// in two loads, the first the window's own, and hands what that `Arc` holds
/// to the next function it calls. The line cache's `layout_line`
/// is the `line_layout.rs` function that keeps six arguments, the text
/// coming as a pointer and a length, and borrows its cache: loads the count,
/// checks it against `isize::MAX` and stores it back one more.
pub fn text_layout(ix: &Index<'_>, paints: &Paints) -> Found<TextLayout> {
   const HEAD: usize = 24;
   let glyph = ix.func(paints.glyph)?;
   let steps = glyph.steps();
   let window = ix.isa.arg(0).ok_or("no first argument register")?;
   let mut chains = Vec::new();
   for (at, own, first) in words(ix, &steps, window) {
      let rest = &steps[at..];
      chains.extend(
         words(ix, rest, own)
            .into_iter()
            .filter(|&(at, arc, _)| hands_contents(&rest[at..], arc))
            .map(|(.., second)| (first, second)),
      );
   }
   let (window_text_system, text_system) = only(chains, "paint_glyph's text system")?;
   let layouts = ix
      .source("text_system/line_layout.rs")
      .iter()
      .filter(|func| (0..6).all(|arg| kept(ix, func, arg, HEAD).is_some()))
      .filter_map(|func| {
         let cache = ix.isa.arg(0)?;
         let borrow = only(
            borrows(ix, &func.head(2 * HEAD), cache),
            "line cache borrow",
         )
         .ok()?;
         Some((func.start, borrow))
      })
      .collect::<Vec<_>>();
   let (line_layout, cache_borrow) = crate::one("layout_line", &layouts)?;
   Ok(TextLayout {
      line_layout,
      cache_borrow,
      window_text_system,
      text_system,
      line: line_shape(ix, paints)?,
      font: font_shape(ix, line_layout)?,
   })
}

/// The words `steps` load through `base` or a register holding it: the step
/// after the load, the register loaded and the word's offset.
fn words(ix: &Index<'_>, steps: &[Step], base: Reg) -> Vec<(usize, Reg, usize)> {
   let held = holders(ix.isa, steps, base);
   (1..)
      .zip(steps.iter().zip(held))
      .filter_map(|(next, (step, held))| {
         match step.op {
            Op::Load {
               reg,
               base,
               offset,
               size: 8,
            } if held & 1 << base != 0 => Some((next, reg, usize::try_from(offset).ok()?)),
            _ => None,
         }
      })
      .collect()
}

/// Whether `steps` take the address of what `arc` holds, past its two counts,
/// before their next call, and that is a direct one.
fn hands_contents(steps: &[Step], arc: Reg) -> bool {
   let call = steps.iter().position(flow::calls);
   call.is_some_and(|call| {
      matches!(steps[call].op, Op::Call(_))
         && steps[..call]
            .iter()
            .any(|step| matches!(step.op, Op::Offset { base, offset: 16, .. } if base == arc))
   })
}

/// Where `steps` borrow a `RefCell` through `cell`, or a copy or reload of
/// it: the count loaded, checked against `isize::MAX` and stored back one
/// more.
fn borrows(ix: &Index<'_>, steps: &[Step], cell: Reg) -> Vec<usize> {
   const MOST: u64 = i64::MAX.cast_unsigned();
   let mut cells = Vec::with_capacity(steps.len());
   flow::follow(ix.isa, steps, cell, |_, holds| {
      cells.push(
         (0..32)
            .filter(|&reg| holds(reg))
            .fold(0u32, |mask, reg| mask | 1 << reg),
      );
   });
   let holds = |at: usize, base: Reg| cells[at] & 1 << base != 0;
   (0..steps.len().saturating_sub(7))
      .filter_map(|at| {
         let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = steps[at].op
         else {
            return None;
         };
         let rest = || (at + 1..at + 8).map(|at| (at, steps[at].op));
         let checked = rest().any(|(_, op)| matches!(op, Op::Imm { value: MOST, .. }));
         let more = rest().find_map(|(_, op)| {
            match op {
               Op::Offset {
                  reg: more,
                  base: from,
                  offset: 1,
               } if from == reg => Some(more),
               _ => None,
            }
         })?;
         let back = rest().any(|(at, op)| {
            matches!(op, Op::Store { value: Value::Reg(value), base, offset: to, size: 8 }
               if value == more && to == offset && holds(at, base))
         });
         (holds(at, base) && checked && back)
            .then(|| usize::try_from(offset).ok())
            .flatten()
      })
      .collect()
}

/// Whether `func` keeps argument `arg` among its first `head` instructions,
/// in a register or a stack slot.
fn keeps(ix: &Index<'_>, func: &Func<'_>, arg: usize, head: usize) -> bool {
   let spilled = |reg| {
      func.head(head).iter().any(|step| {
         matches!(step.op, Op::Store { value: Value::Reg(value), base, .. }
            if value == reg && base == ix.isa.sp())
      })
   };
   kept(ix, func, arg, head).is_some() || ix.isa.arg(arg).is_some_and(spilled)
}

/// The copies of `inserts` that `func` calls, each once.
fn inserted(func: &Func<'_>, inserts: &Funcs<'_>) -> Vec<usize> {
   let mut calls = func.calls();
   calls.retain(|&call| inserts.iter().any(|insert| insert.start == call));
   calls.sort_unstable();
   calls.dedup();
   calls
}

/// The functions that call what `insert` calls, in its order, when it calls
/// enough to tell.
fn copies<'ix>(ix: &'ix Index<'ix>, insert: &Func<'ix>) -> Option<Funcs<'ix>> {
   const ENOUGH: usize = 8;
   let body = insert.calls();
   if body.len() < ENOUGH {
      return None;
   }
   Some(
      ix.func(body[0])
         .ok()?
         .callers()
         .filter(|func| func.calls() == body),
   )
}

/// A float instruction, as far as reading what a paint function's pointers
/// point to needs. `Op` has arm64's float loads but no float arithmetic, so
/// each ISA decodes the rest itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Float {
   Load(FloatLoad),
   /// `[base + offset] = reg`.
   Spill {
      reg:    Reg,
      base:   Reg,
      offset: isize,
   },
   Copy {
      dst: Reg,
      src: Reg,
   },
   Zero(Reg),
   /// `dst = a + b`, lane by lane.
   Add {
      dst: Reg,
      a:   Operand,
      b:   Operand,
   },
   /// `dst = a * b`, of one float, or of every lane of `a` by one of `b`.
   Mul {
      dst:   Reg,
      a:     Operand,
      b:     Operand,
      lanes: bool,
   },
   /// Flags from comparing `a` with `b`.
   Cmp(Operand, Operand),
   /// Writes `reg` some other way.
   Write(Reg),
}

/// A float register, or `size` bytes of memory at `base` plus `offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operand {
   Reg(Reg),
   Mem {
      base:   Reg,
      offset: isize,
      size:   usize,
   },
   Zero,
   /// Memory at a fixed address.
   Global,
}

impl Float {
   /// `(base, offset, size)` of the memory it reads.
   const fn read(&self) -> Option<(Reg, isize, usize)> {
      match *self {
         Self::Load(ref load) => Some((load.base, load.offset, load.regs.len() * load.size)),
         Self::Add { b, .. } | Self::Mul { b, .. } | Self::Cmp(_, b) => {
            match b {
               Operand::Mem { base, offset, size } => Some((base, offset, size)),
               _ => None,
            }
         },
         _ => None,
      }
   }
}

/// `step` as a [`Float`], if it is one.
pub(super) fn float(ix: &Index<'_>, step: &Step) -> Option<Float> {
   let load = |regs, base, offset, size: u8| {
      Some(Float::Load(FloatLoad {
         regs,
         base,
         offset,
         size: size.into(),
      }))
   };
   match step.native {
      Native::X86(_) => x86_float(ix, step),
      Native::Arm64(_) => {
         match step.op {
            Op::VecLoad {
               reg,
               base,
               offset,
               size,
            } => load(vec![reg], base, offset, size),
            Op::VecLoadPair {
               regs,
               base,
               offset,
               size,
            } => load(regs.to_vec(), base, offset, size),
            _ => ix.image.read_u32(step.at).and_then(arm64_float),
         }
      },
      Native::Thumb(_) => None,
   }
}

fn arm64_float(word: u32) -> Option<Float> {
   let reg = |at: u32| ((word >> at) & 31) as Reg;
   let (dst, a, b) = (reg(0), Operand::Reg(reg(5)), Operand::Reg(reg(16)));
   Some(if word & 0xFFE0_FC00 == 0x0E20_D400 {
      Float::Add { dst, a, b }
   } else if word & 0xFFC0_F400 == 0x4F80_9000 {
      Float::Mul {
         dst,
         a,
         b,
         lanes: true,
      }
   } else if word & 0xFFFF_FC1F == 0x1E20_2008 {
      Float::Cmp(a, Operand::Zero)
   } else if word & 0xFFE0_FC00 == 0x1E20_0800 {
      Float::Mul {
         dst,
         a,
         b,
         lanes: false,
      }
   } else if word & 0xBFE0_FC00 == 0x0EA0_1C00 && a == b || word & 0xFFFF_FC00 == 0x1E20_4000 {
      Float::Copy { dst, src: reg(5) }
   } else if writes_float(word) {
      Float::Write(dst)
   } else {
      return None;
   })
}

/// An SSE instruction on `xmm` registers.
fn x86_float(ix: &Index<'_>, step: &Step) -> Option<Float> {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      OpKind,
      Register,
   };
   let code = ix.image.read(step.at, usize::from(step.len))?;
   let insn = Decoder::new(64, code, DecoderOptions::NONE).decode();
   let operand = |index| {
      match insn.op_kind(index) {
         OpKind::Register => {
            let reg = insn.op_register(index);
            reg.is_xmm()
               .then(|| Some(Operand::Reg(Reg::try_from(reg.number()).ok()?)))?
         },
         OpKind::Memory if insn.is_ip_rel_memory_operand() => Some(Operand::Global),
         OpKind::Memory if insn.memory_index() == Register::None => {
            let base = insn.memory_base().full_register();
            base.is_gpr64().then(|| {
               Some(Operand::Mem {
                  base:   Reg::try_from(base.number()).ok()?,
                  offset: isize::try_from(insn.memory_displacement64().cast_signed()).ok()?,
                  size:   insn.memory_size().size(),
               })
            })?
         },
         _ => None,
      }
   };
   let moves = matches!(
      insn.mnemonic(),
      Mnemonic::Movss
         | Mnemonic::Movsd
         | Mnemonic::Movd
         | Mnemonic::Movq
         | Mnemonic::Movlps
         | Mnemonic::Movups
         | Mnemonic::Movaps
         | Mnemonic::Movupd
         | Mnemonic::Movapd
         | Mnemonic::Movdqu
         | Mnemonic::Movdqa
   );
   let (a, b) = (operand(0), operand(1));
   Some(match (insn.mnemonic(), a?, b) {
      (_, Operand::Mem { base, offset, .. }, Some(Operand::Reg(reg))) if moves => {
         Float::Spill { reg, base, offset }
      },
      (_, Operand::Mem { .. } | Operand::Zero | Operand::Global, _) => return None,
      (_, Operand::Reg(reg), Some(Operand::Mem { base, offset, size })) if moves => {
         Float::Load(FloatLoad {
            regs: vec![reg],
            base,
            offset,
            size,
         })
      },
      (
         Mnemonic::Movups | Mnemonic::Movaps | Mnemonic::Movdqa,
         Operand::Reg(dst),
         Some(Operand::Reg(src)),
      ) => Float::Copy { dst, src },
      (Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor, Operand::Reg(dst), _) if a == b => {
         Float::Zero(dst)
      },
      (Mnemonic::Addps, Operand::Reg(dst), Some(b)) => {
         Float::Add {
            dst,
            a: Operand::Reg(dst),
            b,
         }
      },
      (Mnemonic::Mulss, Operand::Reg(dst), Some(b)) => {
         Float::Mul {
            dst,
            a: Operand::Reg(dst),
            b,
            lanes: false,
         }
      },
      (Mnemonic::Ucomiss | Mnemonic::Comiss, a, Some(b)) => Float::Cmp(a, b),
      (_, Operand::Reg(dst), _) => Float::Write(dst),
   })
}

/// An `ldr`, `ldur` or `ldp` into `s`, `d` or `q` registers: `size` bytes
/// each into `regs` from `base` plus `offset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FloatLoad {
   pub(super) regs:   Vec<Reg>,
   pub(super) base:   Reg,
   pub(super) offset: isize,
   pub(super) size:   usize,
}

/// Whether the instruction writes the SIMD and FP register its low five bits
/// name: data processing other than a compare, or a load.
const fn writes_float(word: u32) -> bool {
   let compare = word & 0xFF20_FC07 == 0x1E20_2000 || word & 0xFF20_0C00 == 0x1E20_0400;
   let processing = word & 0x0E00_0000 == 0x0E00_0000 && !compare;
   let load = word & 0x0E00_0000 == 0x0C00_0000 && word & 0x0040_0000 != 0;
   processing || load
}

#[cfg(test)]
mod tests {
   use phoenix_hook::image::{
      Format,
      FunctionStarts,
   };

   use super::{
      subject,
      taken,
   };
   use crate::{
      index::{
         Index,
         Isa,
         op,
      },
      locate::{
         elements::tests::{
            BASE,
            image,
         },
         passes_on,
      },
   };

   /// `read` over a function of `words` with the index it is in.
   fn arm64<T>(words: &[u32], read: impl Fn(&Index<'_>) -> T) -> T {
      let mut code = words
         .iter()
         .flat_map(|word| word.to_le_bytes())
         .collect::<Vec<_>>();
      // The list of function starts: one, a byte past `BASE - 1`.
      code.push(1);
      let mut image = image(Format::MachO, code);
      image.function_starts = Some(FunctionStarts::new(BASE + 4 * words.len(), 1, BASE - 1));
      read(&Index::new(&image, Isa::Aarch64))
   }

   #[test]
   fn an_extra_or_misplaced_argument_is_told() {
      // ldr s12, [x0, #16]; fmul s0, s0, s12; fmul s1, s1, s12; fmov s3, #4.0;
      // fmul s0, s0, s3; mov.16b v8, v2; ret
      const PLACED: [u32; 7] = [
         0xBD40_100C,
         0x1E2C_0800,
         0x1E2C_0821,
         0x1E22_1003,
         0x1E23_0800,
         0x4EA2_1C48,
         0xD65F_03C0,
      ];
      let with = |at: usize, word| {
         let mut words = PLACED;
         words[at] = word;
         arm64(&words, |ix| taken(ix, &ix.func(BASE).unwrap().steps()))
      };
      assert_eq!(with(0, PLACED[0]), (0b1, 0b111, true));
      // fmul s1, s1, s3: y is the one scaled twice
      assert_eq!(with(4, 0x1E23_0821), (0b1, 0b111, false));
      // mov x19, x4
      assert_eq!(with(6, 0xAA04_03F3), (0b1_0001, 0b111, true));
      // cset w4, eq
      assert_eq!(with(6, 0x1A9F_17E4), (0b1, 0b111, true));
      // str s4, [sp]
      assert_eq!(with(6, 0xBD00_03E4), (0b1, 0b1_0111, true));
   }

   #[test]
   fn a_glyph_is_read_off_system_v_code() {
      // movss [rsp + 12], xmm2; movaps xmm2, xmm0; movss xmm0, [rdi + 16];
      // mulss xmm2, xmm0; mulss xmm1, xmm0; mulss xmm2, [rip + 16]
      let code = vec![
         0xF3, 0x0F, 0x11, 0x54, 0x24, 0x0C, 0x0F, 0x28, 0xD0, 0xF3, 0x0F, 0x10, 0x47, 0x10, 0xF3,
         0x0F, 0x59, 0xD0, 0xF3, 0x0F, 0x59, 0xC8, 0xF3, 0x0F, 0x59, 0x15, 0x10, 0x00, 0x00, 0x00,
      ];
      let (isa, end) = (Isa::X86_64 { win64: false }, BASE + code.len());
      let image = image(Format::Elf, code);
      let steps = op::decode(&image, isa, BASE, end);
      assert_eq!(taken(&Index::new(&image, isa), &steps), (0b1, 0b111, true));
   }

   #[test]
   fn a_hook_refuses_a_pair_of_arguments_past_the_eighth() {
      // ldp x8, x9, [sp]; ret
      arm64(&[0xA940_27E8, 0xD65F_03C0], |ix| {
         assert!(passes_on(ix, &ix.func(BASE).unwrap()).is_err());
      });
   }

   #[test]
   fn the_subject_is_the_one_color_or_corners() {
      let subject = |words: &[u32]| {
         arm64(words, |ix| {
            subject(ix, &ix.func(BASE).unwrap().steps(), "color")
         })
      };
      // ldp d0, d1, [x1]; fadd.2s v1, v1, v0; ldr q2, [x2]; ret
      assert_eq!(
         subject(&[0x6D40_0420, 0x0E20_D421, 0x3DC0_0042, 0xD65F_03C0]),
         Ok(2)
      );
      // ldr q0, [x1]; ldr q1, [x2]; ret
      assert!(subject(&[0x3DC0_0020, 0x3DC0_0041, 0xD65F_03C0]).is_err());
   }
}

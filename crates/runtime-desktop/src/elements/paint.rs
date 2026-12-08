//! Rules for what an element paints (`::text`, `::icon`, `::image`, `::box`),
//! applied as GPUI paints it. Text, icons and images have no style of their
//! own: their element hands GPUI a finished color or set of corners. Each of
//! `Window`'s paint functions is hooked, and inside a matching element its
//! argument is swapped for a changed copy; Discord's memory is not written.
//!
//! The window's ID stack is as valid while painting as during layout, so a
//! selector is matched against the names on it.
//!
//! `::before` and `::after` are rectangles of the theme's own, painted with
//! an element's background through the same `paint_quad`, under it or over
//! it; one with text is painted over the element's border, which Discord
//! paints after the element's content, and its text through `paint_glyph`.

use std::{
   cell::{
      Cell,
      LazyCell,
      RefCell,
   },
   rc::Rc,
   sync::atomic::{
      AtomicU64,
      Ordering,
   },
};

use phoenix_sigs::{
   layout,
   locate::paint::QuadShape,
};
use phoenix_themes::elements::{
   Sheet,
   props::{
      Axis,
      Edges,
      Len,
      Prop,
      Sizes,
   },
   rules::Rule,
   selector::{
      Level,
      NameSet,
      Target,
   },
};

use crate::{
   elements::{
      Call,
      FOUND,
      Hook,
      guard,
      label::{
         self,
         Glyph,
         Label,
         Shaped,
      },
      measured,
      path::{
         DEEPEST,
         Stack,
      },
      sheet,
      tint,
      zoom,
   },
   mana_theme::color_to_hsla,
};

/// The four hooks, in the order of `Paints::subject`.
const GLYPH: usize = 0;
const IMAGE: usize = 1;
const SVG: usize = 2;
const QUAD: usize = 3;
const ENDINGS: [Target; 4] = [Target::Text, Target::Image, Target::Icon, Target::Box];

pub static HOOKS: [Hook; 4] = [
   hook!("paint glyph", painted::<GLYPH>),
   hook!("paint image", painted::<IMAGE>),
   hook!("paint svg", painted::<SVG>),
   hook!("paint quad", painted::<QUAD>),
];

type Floats = [f32; 4];

thread_local! {
   /// What a hooked call reads in place of Discord's own argument.
   static FLOATS: Cell<Floats> = const { Cell::new([0.0; 4]) };
   static QUAD_COPY: Cell<[u8; layout::PAINT_QUAD_CAP]> =
      const { Cell::new([0; layout::PAINT_QUAD_CAP]) };
   /// The rules each hook matched for the last ID stack it saw. The glyphs of
   /// one run of text come one after another under the same stack.
   static MEMO: RefCell<[Memo; 4]> = RefCell::new(Default::default());
}

#[derive(Default)]
struct Memo {
   /// The generation of the rules in effect the memo is of.
   sheet: u64,
   stack: Vec<u8>,
   rules: Vec<u32>,
   /// Per entry of the stack, the bounds of the background a rectangle was
   /// last added to this frame, and whether its text has been painted.
   hosts: Vec<Option<(Floats, bool)>>,
   /// The entry of the last name on the stack, whose element is the host.
   level: usize,
   frame: u64,
}

/// Counts the layouts that begin a frame: what was added to an element in
/// the last one is forgotten.
static FRAME: AtomicU64 = AtomicU64::new(0);

pub fn new_frame() {
   FRAME.fetch_add(1, Ordering::Relaxed);
}

/// # Safety
/// `call` is Discord's, of the paint function `KIND`.
unsafe fn painted<const KIND: usize>(mut call: Call) -> usize {
   // SAFETY: `Window`'s paint function's own arguments, decoded by `paints`.
   guard("painting", || unsafe { repaint(KIND, &mut call.x) });
   // SAFETY: the caller's call, its subject at most swapped for a copy.
   unsafe { HOOKS[KIND].pass(&call) }
}

/// Points the call's argument at a changed copy when rules match.
///
/// # Safety
/// `x` are the arguments of the hooked paint function `kind`.
unsafe fn repaint(kind: usize, x: &mut [usize; 8]) {
   let window = x[0];
   let wanted = |sheet: &Sheet| {
      let ending = |target| sheet.index.any_ending_in(target);
      ending(ENDINGS[kind]) || kind == QUAD && (ending(Target::Before) || ending(Target::After))
   };
   let (Some(sheet), Some(found)) = (sheet(wanted), FOUND.get()) else {
      return;
   };
   // SAFETY: the window being painted.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return;
   };
   let subject = usize::from(found.paints.subject[kind]);
   let (zoom, measured) = (zoom(), measured());
   let px = |len: &Len| {
      match len.now(zoom, &measured) {
         Some(Len::Px(px)) => Some(px),
         _ => None,
      }
   };
   let _ = MEMO.try_with(|memo| {
      let mut memo = memo.borrow_mut();
      let memo = &mut memo[kind];
      matched(memo, &sheet, sheet.generation, kind, stack);
      let props = memo.rules.iter().flat_map(|&rule| &sheet.rules[rule as usize].props);
      if memo.rules.is_empty() || x[subject] == 0 {
         return;
      }
      if kind == QUAD {
         // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
         let host = unsafe { Quad::read(x[subject] as *const u8, &found.paints.shape) };
         let shape = |text: &Label<'_>| {
            // SAFETY: the window being painted.
            unsafe { label::shaped(window as *const u8, sheet.generation, text) }
         };
         let (first, last) = plan(memo, &sheet.rules, host, &px).paints(&px, &shape);
         for paint in &first {
            // SAFETY: the window being painted, the hooks' originals.
            unsafe { paint.paint(window) };
         }
         x[subject] = QUAD_COPY.with(|cell| {
            cell.set(last.bytes);
            cell.as_ptr() as usize
         });
         return;
      }
      // SAFETY: the color or corner radii the function reads, four floats.
      let mut floats = unsafe { (x[subject] as *const Floats).read_unaligned() };
      for prop in props {
         match prop {
            Prop::TextColor(color) => floats = color_to_hsla(*color, None),
            Prop::Edge(Edges::Radius, corner, len) => set(&mut floats, *corner, px(len)),
            _ => {},
         }
      }
      x[subject] = FLOATS.with(|cell| {
         cell.set(floats);
         cell.as_ptr() as usize
      });
   });
}

/// Brings `memo` up to date with the rules of `sheet`, of `generation`,
/// ending in hook `kind`'s target that match the names on `stack`. A new
/// frame starts it afresh.
fn matched(memo: &mut Memo, sheet: &Sheet, generation: u64, kind: usize, stack: Stack<'_>) {
   let frame = FRAME.load(Ordering::Relaxed);
   if memo.frame != frame {
      *memo = Memo {
         frame,
         ..Memo::default()
      };
   } else if memo.sheet == generation && memo.stack == stack.bytes() {
      return;
   }
   let kept = stack
      .bytes()
      .chunks_exact(stack.entry())
      .zip(memo.stack.chunks_exact(stack.entry()))
      .take_while(|(new, old)| new == old)
      .count();
   memo.hosts.truncate(kept);
   memo.hosts.resize(stack.len(), None);
   memo.level = (0..stack.len()).rposition(|index| stack.name(index).is_some()).unwrap_or(0);
   memo.sheet = generation;
   memo.stack.clear();
   memo.stack.extend_from_slice(stack.bytes());
   memo.rules.clear();
   let names = || stack.names(0).take(DEEPEST);
   let mut present = NameSet::default();
   names().for_each(|name| present.insert_name(name));
   let path = LazyCell::new(|| {
      let level = |name, target| {
         Level {
            name,
            target,
            container: false,
            ..Level::EMPTY
         }
      };
      names()
         .map(|name| level(name, Target::Div))
         .chain([level(&[], ENDINGS[kind])])
         .collect::<Vec<_>>()
   });
   let endings: &[Target] = if kind == QUAD {
      &[Target::Box, Target::Before, Target::After]
   } else {
      &ENDINGS[kind..=kind]
   };
   for &ending in endings {
      memo.rules.extend(sheet.index.ending_in(ending).filter(|&number| {
         let rule = &sheet.rules[number as usize];
         present.contains(&rule.required) && rule.selector.matches(&path)
      }));
   }
   memo.rules.sort_unstable();
}

fn set(sides: &mut Floats, side: u8, value: Option<f32>) {
   if let Some(value) = value {
      sides[usize::from(side)] = value;
   }
}

/// What the rules paint with one quad of Discord's: the quads and text
/// painted before it, then the quad the hooked call paints.
struct Plan<'a> {
   /// The quad as Discord painted it, which rectangles are placed against.
   host:     Quad,
   restyled: Quad,
   under:    Vec<&'a [Prop]>,
   over:     Vec<&'a [Prop]>,
}

enum Paint {
   Quad(Quad),
   /// Glyphs of one size and color, each where its baseline starts.
   Glyphs {
      color:  Floats,
      size:   f32,
      glyphs: Vec<Glyph>,
   },
}

/// An element's own background gets the rectangles without text added under
/// and over it. Its border, the same bounds painted again after its content,
/// gets those with text, so that a label is over the border and the content.
fn plan<'a>(
   memo: &mut Memo,
   rules: &'a [Rule],
   host: Quad,
   px: &impl Fn(&Len) -> Option<f32>,
) -> Plan<'a> {
   let matched = || memo.rules.iter().map(|&number| &rules[number as usize]);
   let mut restyled = host;
   for prop in matched().filter(|rule| rule.target() == Target::Box).flat_map(|rule| &rule.props) {
      restyle(&mut restyled, &host, prop, px);
   }
   let labelled = |rule: &Rule| {
      rule.props.iter().any(|prop| matches!(prop, Prop::Content(text) if !text.is_empty()))
   };
   let added = |endings: &[Target], text: bool| {
      matched()
         .filter(|rule| endings.contains(&rule.target()) && labelled(rule) == text)
         .map(|rule| &rule.props[..])
         .collect::<Vec<_>>()
   };
   let (mut under, mut over) = (Vec::new(), Vec::new());
   let bounds = host.bounds();
   let slot = memo.hosts.get(memo.level).copied().flatten();
   if host.filled() {
      // A background inside the last host is a child's, or the same again.
      if !slot.is_some_and(|(outer, _)| within(bounds, outer)) {
         (under, over) = (added(&[Target::Before], false), added(&[Target::After], false));
         let labels = matched().any(|rule| rule.target().added() && labelled(rule));
         if (!under.is_empty() || !over.is_empty() || labels)
            && let Some(slot) = memo.hosts.get_mut(memo.level)
         {
            *slot = Some((bounds, false));
         }
      }
   } else if host.bordered()
      && slot == Some((bounds, false))
      && let Some(slot) = memo.hosts.get_mut(memo.level)
   {
      over = added(&[Target::Before, Target::After], true);
      *slot = Some((bounds, true));
   }
   Plan {
      host,
      restyled,
      under,
      over,
   }
}

impl Plan<'_> {
   /// What to paint before the hooked call, and the quad it paints: the last
   /// one, or an empty one where text comes last.
   fn paints(
      self,
      px: &impl Fn(&Len) -> Option<f32>,
      shape: &dyn Fn(&Label<'_>) -> Option<Rc<Shaped>>,
   ) -> (Vec<Paint>, Quad) {
      let add = |list: &[&[Prop]]| {
         list
            .iter()
            .filter_map(|props| addition(&self.host, props, px, shape))
            .flat_map(|(quad, text)| std::iter::once(Paint::Quad(quad)).chain(text))
            .collect::<Vec<_>>()
      };
      let mut paints = add(&self.under);
      paints.push(Paint::Quad(self.restyled));
      paints.extend(add(&self.over));
      match paints.pop() {
         Some(Paint::Quad(last)) => (paints, last),
         last => {
            let [x, y, ..] = self.host.bounds();
            let mut empty = Quad::empty(self.host.shape);
            empty.set(self.host.shape.bounds, [x, y, 0.0, 0.0]);
            (paints.into_iter().chain(last).collect(), empty)
         },
      }
   }
}

impl Paint {
   /// Through the hooks' originals, so no rule changes it again.
   ///
   /// # Safety
   /// `window` is the window being painted.
   unsafe fn paint(&self, window: usize) {
      match self {
         // SAFETY: `paint_quad(window, &PaintQuad)`.
         Self::Quad(quad) => unsafe {
            HOOKS[QUAD].pass(&Call::new([window, quad.bytes.as_ptr() as usize], []));
         },
         Self::Glyphs {
            color,
            size,
            glyphs,
         } => {
            for glyph in glyphs {
               let ints = [window, glyph.font, glyph.id as usize, color.as_ptr() as usize];
               let call = Call::new(ints, [glyph.x, glyph.y, *size]);
               // SAFETY: `paint_glyph(window, font, glyph, &color, x, y, size)`,
               // which answers with an error or with nothing.
               let error = unsafe { HOOKS[GLYPH].pass(&call) };
               if error != 0 {
                  label::stop("Discord would not paint a glyph of one");
                  break;
               }
            }
         },
      }
   }
}

/// A rectangle a rule adds to an element painted as `host`, placed as CSS
/// places an absolutely positioned box, and its text. A rectangle with text
/// is as large as its text and padding where the rule neither gives a size
/// nor holds both sides. Unsaid, its text is white, 14 pixels, in the
/// system's font. `None` while the text cannot be shaped.
fn addition(
   host: &Quad,
   props: &[Prop],
   px: &impl Fn(&Len) -> Option<f32>,
   shape: &dyn Fn(&Label<'_>) -> Option<Rc<Shaped>>,
) -> Option<(Quad, Option<Paint>)> {
   let bounds = host.bounds();
   let [x, y, width, height] = bounds;
   let of = |len: &Len, extent: f32| {
      match len.now(1.0, &[]) {
         Some(Len::Fraction(part)) => Some(part * extent),
         _ => px(len),
      }
   };
   let mut added = Quad::empty(host.shape);
   let (mut insets, mut size, mut padding) = ([None; 4], [None; 2], [0.0; 4]);
   let mut text = Label::of(props);
   text.size = px(&Len::Px(text.size)).unwrap_or(text.size);
   let (mut line_height, mut color) = (None, [0.0, 0.0, 1.0, 1.0]);
   for prop in props {
      restyle_added(&mut added, prop, px);
      match prop {
         Prop::Edge(Edges::Padding, at, len) => set(&mut padding, *at, of(len, width)),
         Prop::Edge(Edges::Inset, at, len) => {
            let at = usize::from(*at);
            insets[at] = of(len, if at % 2 == 0 { height } else { width });
         },
         Prop::Size(Sizes::Size, axis, len) => {
            let axis = usize::from(*axis == Axis::Height);
            size[axis] = of(len, bounds[2 + axis]);
         },
         Prop::FontSize(said) => text.size = px(said).unwrap_or(text.size),
         Prop::LineHeight(said) => line_height = px(said),
         Prop::TextColor(said) => color = color_to_hsla(*said, None),
         _ => {},
      }
   }
   let [top, right, bottom, left] = insets;
   let line = if text.text.is_empty() {
      None
   } else {
      let shaped = shape(&text)?;
      Some((line_height.unwrap_or(shaped.ascent + shaped.descent), shaped))
   };
   if let Some((line, shaped)) = &line {
      let fits = |own: Option<f32>, near: Option<f32>, far: Option<f32>, content: f32| {
         own.or_else(|| near.and(far).is_none().then_some(content))
      };
      size = [
         fits(size[0], left, right, shaped.width + padding[1] + padding[3]),
         fits(size[1], top, bottom, line + padding[0] + padding[2]),
      ];
   }
   let ((x, width), (y, height)) =
      (span(x, width, left, right, size[0]), span(y, height, top, bottom, size[1]));
   added.set(host.shape.bounds, [x, y, width, height]);
   let glyphs = line.map(|(line, shaped)| {
      let left = x + padding[3];
      let baseline = y + padding[0] + (line - shaped.ascent - shaped.descent) / 2.0 + shaped.ascent;
      Paint::Glyphs {
         color,
         size: text.size,
         glyphs: shaped
            .glyphs
            .iter()
            .map(|glyph| {
               Glyph {
                  x: left + glyph.x,
                  y: baseline + glyph.y,
                  ..*glyph
               }
            })
            .collect(),
      }
   });
   Some((added, glyphs))
}

/// One axis of an added rectangle: from the insets given, or from one inset
/// and a length.
fn span(
   start: f32,
   extent: f32,
   near: Option<f32>,
   far: Option<f32>,
   length: Option<f32>,
) -> (f32, f32) {
   match (near, far, length) {
      (None, Some(far), Some(length)) => (start + extent - far - length, length),
      (near, _, Some(length)) => (start + near.unwrap_or(0.0), length),
      (near, far, None) => {
         let near = near.unwrap_or(0.0);
         (start + near, extent - near - far.unwrap_or(0.0))
      },
   }
}

fn within(inner: Floats, outer: Floats) -> bool {
   const SLACK: f32 = 0.5;
   let [x, y, width, height] = inner;
   x >= outer[0] - SLACK
      && y >= outer[1] - SLACK
      && x + width <= outer[0] + outer[2] + SLACK
      && y + height <= outer[1] + outer[3] + SLACK
}

/// A copy of a `PaintQuad`, its parts where `shape` has them.
#[derive(Clone, Copy)]
struct Quad {
   bytes: [u8; layout::PAINT_QUAD_CAP],
   shape: &'static QuadShape,
}

impl Quad {
   const fn empty(shape: &'static QuadShape) -> Self {
      Self {
         bytes: [0; layout::PAINT_QUAD_CAP],
         shape,
      }
   }

   /// # Safety
   /// `at` points to a `PaintQuad` of `shape`.
   const unsafe fn read(at: *const u8, shape: &'static QuadShape) -> Self {
      let mut quad = Self::empty(shape);
      // SAFETY: the caller's quad, `shape.bytes` long, which the locator
      // checked fits the copy.
      unsafe { std::ptr::copy_nonoverlapping(at, quad.bytes.as_mut_ptr(), shape.bytes) };
      quad
   }

   fn get(&self, at: usize) -> Floats {
      std::array::from_fn(|index| {
         let word = self.bytes[at + index * 4..at + index * 4 + 4].try_into().unwrap_or_default();
         f32::from_ne_bytes(word)
      })
   }

   fn set(&mut self, at: usize, value: Floats) {
      for (index, float) in value.iter().enumerate() {
         self.bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&float.to_ne_bytes());
      }
   }

   fn bounds(&self) -> Floats {
      self.get(self.shape.bounds)
   }

   fn filled(&self) -> bool {
      let background = self.shape.background;
      self.bytes[background..background + 4] != [0; 4] || self.get(self.shape.solid())[3] > 0.0
   }

   fn bordered(&self) -> bool {
      self.get(self.shape.border_widths).iter().any(|&width| width > 0.0)
   }
}

/// A rectangle's own declaration: its parts are all the rule's, so none
/// waits for the quad to have it.
fn restyle_added(quad: &mut Quad, prop: &Prop, px: &impl Fn(&Len) -> Option<f32>) {
   let shape = quad.shape;
   match prop {
      Prop::Background(color) => quad.set(shape.solid(), color_to_hsla(*color, None)),
      Prop::BorderColor(color) => quad.set(shape.border_color, color_to_hsla(*color, None)),
      Prop::Edge(Edges::BorderWidth | Edges::Radius, side, len) => {
         let at = if matches!(prop, Prop::Edge(Edges::Radius, ..)) {
            shape.corner_radii
         } else {
            shape.border_widths
         };
         let mut values = quad.get(at);
         set(&mut values, *side, px(len));
         quad.set(at, values);
      },
      _ => {},
   }
}

/// One `::box` declaration on a `PaintQuad`, Discord's `host` as it came. An
/// element paints its background and its border as separate quads, the
/// border after its children, so a property changes only a quad that has
/// that part. A tint takes Discord's color, whatever rules wrote before it.
fn restyle(quad: &mut Quad, host: &Quad, prop: &Prop, px: &impl Fn(&Len) -> Option<f32>) {
   match prop {
      Prop::Background(_) if quad.filled() => {
         let background = quad.shape.background;
         quad.bytes[background..background + layout::BACKGROUND].fill(0);
         restyle_added(quad, prop, px);
      },
      Prop::BackgroundTint(color) => {
         let (background, solid) = (host.shape.background, host.shape.solid());
         let under = host.get(solid);
         if host.bytes[background..background + 4] == [0; 4] && under[3] > 0.0 {
            quad.set(solid, tint(under, *color));
         }
      },
      Prop::BorderColor(_) | Prop::Edge(Edges::BorderWidth, ..) if quad.bordered() => {
         restyle_added(quad, prop, px);
      },
      Prop::Edge(Edges::Radius, ..) => restyle_added(quad, prop, px),
      _ => {},
   }
}

#[cfg(test)]
mod tests {
   use phoenix_themes::{
      Color,
      ThemeSpec,
   };

   use super::*;
   use crate::elements::path::tests::stack;

   /// What was matched for a stack is not kept for an empty one in the next
   /// frame.
   #[test]
   fn a_frame_starts_matching_afresh() {
      let elements = ThemeSpec::parse_css("#a::box { background: #ffffff; }").elements;
      let named = stack(&[Some("a")]);
      let mut memo = Memo::default();
      matched(&mut memo, &elements.dark, 1, QUAD, Stack::new(&named));
      assert_eq!(memo.rules.len(), 1);
      new_frame();
      matched(&mut memo, &elements.dark, 1, QUAD, Stack::new(&[]));
      assert_eq!(memo.rules, Vec::<u32>::new());
   }

   fn quad(background: Floats, widths: Floats) -> Quad {
      // As `paints` reads it on 2498 and 2.0.100805.
      const SHAPE: QuadShape = QuadShape {
         background:    0x4,
         bounds:        0x4C,
         corner_radii:  0x5C,
         border_widths: 0x6C,
         border_color:  0x7C,
         bytes:         0x8C,
      };
      let mut quad = Quad::empty(&SHAPE);
      quad.set(quad.shape.solid(), background);
      quad.set(quad.shape.border_widths, widths);
      quad.set(quad.shape.corner_radii, [8.0; 4]);
      quad
   }

   #[test]
   fn a_box_changes_only_the_part_it_has() {
      let px = |len: &Len| {
         match len.now(1.0, &[]) {
            Some(Len::Px(px)) => Some(px),
            _ => None,
         }
      };
      let white = Prop::Background(Color::rgb(255, 255, 255));
      let tinted = Prop::BackgroundTint(Color::rgba(255, 0, 0, 128));
      let red = Prop::BorderColor(Color::rgb(255, 0, 0));
      let square = (0..4).map(|corner| Prop::Edge(Edges::Radius, corner, Len::Px(0.0)));
      let square = square.collect::<Vec<_>>();
      let mut background = quad([0.0, 0.0, 0.1, 1.0], [0.0; 4]);
      let mut border = quad([0.0; 4], [1.0; 4]);
      let host = quad([0.5, 0.5, 0.5, 0.5], [0.0; 4]);
      let mut tinted_background = host;
      let blue = Color::rgba(0, 0, 255, 64);
      for prop in [&tinted, &white, &Prop::BackgroundTint(blue)] {
         restyle(&mut tinted_background, &host, prop, &px);
      }
      for quad in [&mut background, &mut border] {
         let host = *quad;
         for prop in [&tinted, &white, &red].into_iter().chain(&square) {
            restyle(quad, &host, prop, &px);
         }
      }
      let shape = background.shape;
      let white = color_to_hsla(Color::rgb(255, 255, 255), None);
      assert_eq!(background.get(shape.solid()), white);
      let blue = color_to_hsla(blue, None);
      assert_eq!(tinted_background.get(shape.solid()), [blue[0], blue[1], blue[2], 0.5 * blue[3]]);
      assert_eq!(background.get(shape.border_color), [0.0; 4], "no border to color");
      assert_eq!(border.get(shape.solid()), [0.0; 4], "no background to fill");
      assert_eq!(border.get(shape.border_color), color_to_hsla(Color::rgb(255, 0, 0), None));
      assert_eq!(background.get(shape.corner_radii), [0.0; 4]);
      assert_eq!(border.get(shape.corner_radii), [0.0; 4]);
   }

   /// The cache of shaped labels knows a text by its address, so each paint
   /// hands it the sheet's own and not a copy, whose address another label's
   /// copy can have next.
   #[test]
   fn a_label_is_shaped_from_the_sheets_own_text() {
      let css = "#a::after { content: \"one\"; font-family: \"X\"; }
                 #a::before { content: \"two\"; font-family: \"Y\"; }";
      let sheet = ThemeSpec::parse_css(css).elements.dark;
      let own = sheet.rules.iter().map(|rule| Label::of(&rule.props));
      let own = own.map(|label| (label.text.as_ptr(), label.family.as_ptr())).collect::<Vec<_>>();
      let named = stack(&[Some("a")]);
      let mut memo = Memo::default();
      matched(&mut memo, &sheet, 1, QUAD, Stack::new(&named));
      let px = |_: &Len| None;
      let shaped = RefCell::new(Vec::new());
      let shape = |label: &Label<'_>| {
         shaped.borrow_mut().push((label.text.as_ptr(), label.family.as_ptr()));
         None
      };
      for host in [quad([0.0, 0.0, 0.1, 1.0], [0.0; 4]), quad([0.0; 4], [1.0; 4])] {
         plan(&mut memo, &sheet.rules, host, &px).paints(&px, &shape);
      }
      assert_eq!(shaped.into_inner(), own);
   }
}

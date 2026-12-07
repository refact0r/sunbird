//! Rules for what an element paints (`::text`, `::icon`, `::image`, `::box`),
//! applied as GPUI paints it. Text, icons and images have no style of their
//! own: their element hands GPUI a finished color or set of corners. Each of
//! `Window`'s paint functions is hooked, and inside a matching element its
//! argument is swapped for a changed copy; Discord's memory is not written.
//!
//! The window's ID stack is as valid while painting as during layout, so a
//! selector is matched against the names on it.

use std::cell::{
   Cell,
   LazyCell,
   RefCell,
};

use phoenix_sigs::locate::paint::quad;
use phoenix_themes::elements::{
   Sheet,
   props::{
      Edges,
      Len,
      Prop,
   },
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
   static QUAD_COPY: Cell<[u8; quad::BYTES]> = const { Cell::new([0; quad::BYTES]) };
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
   let wanted = |sheet: &Sheet| sheet.index.any_ending_in(ENDINGS[kind]);
   let (Some(sheet), Some(found)) = (sheet(wanted), FOUND.get()) else {
      return;
   };
   // SAFETY: the window being painted.
   let Some(stack) = (unsafe { found.stack(x[0]) }) else {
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
         // SAFETY: `paint_quad`'s `&PaintQuad`, `quad::BYTES` long.
         let mut bytes = unsafe { (x[subject] as *const [u8; quad::BYTES]).read_unaligned() };
         for prop in props {
            restyle(&mut bytes, prop, &px);
         }
         x[subject] = QUAD_COPY.with(|cell| {
            cell.set(bytes);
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
/// ending in hook `kind`'s target that match the names on `stack`.
fn matched(memo: &mut Memo, sheet: &Sheet, generation: u64, kind: usize, stack: Stack<'_>) {
   if memo.sheet == generation && memo.stack == stack.bytes() {
      return;
   }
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
   memo.rules.extend(sheet.index.ending_in(ENDINGS[kind]).filter(|&number| {
      let rule = &sheet.rules[number as usize];
      present.contains(&rule.required) && rule.selector.matches(&path)
   }));
}

fn set(sides: &mut Floats, side: u8, value: Option<f32>) {
   if let Some(value) = value {
      sides[usize::from(side)] = value;
   }
}

/// One `::box` declaration on a `PaintQuad`. An element paints its
/// background and its border as separate quads, the border after its
/// children, so a property changes only a quad that has that part.
fn restyle(bytes: &mut [u8; quad::BYTES], prop: &Prop, px: &impl Fn(&Len) -> Option<f32>) {
   let floats = |bytes: &[u8; quad::BYTES], at: usize| -> Floats {
      let mut out = [0.0; 4];
      for (index, slot) in out.iter_mut().enumerate() {
         let word = bytes[at + index * 4..at + index * 4 + 4].try_into().unwrap_or_default();
         *slot = f32::from_ne_bytes(word);
      }
      out
   };
   let put = |bytes: &mut [u8; quad::BYTES], at: usize, value: Floats| {
      for (index, float) in value.iter().enumerate() {
         bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&float.to_ne_bytes());
      }
   };
   let solid = bytes[quad::BACKGROUND..quad::BACKGROUND + 4] == [0; 4];
   let filled = !solid || floats(bytes, quad::SOLID)[3] > 0.0;
   let bordered = floats(bytes, quad::BORDER_WIDTHS).iter().any(|&width| width > 0.0);
   match prop {
      Prop::Background(color) if filled => {
         bytes[quad::BACKGROUND..quad::BACKGROUND + 8].fill(0);
         put(bytes, quad::SOLID, color_to_hsla(*color, None));
         bytes[quad::SOLID + 16..quad::BOUNDS].fill(0);
      },
      Prop::BackgroundTint(color) if solid && filled => {
         put(bytes, quad::SOLID, tint(floats(bytes, quad::SOLID), *color));
      },
      Prop::BorderColor(color) if bordered => {
         put(bytes, quad::BORDER_COLOR, color_to_hsla(*color, None));
      },
      Prop::Edge(Edges::BorderWidth, side, len) if bordered => {
         let mut widths = floats(bytes, quad::BORDER_WIDTHS);
         set(&mut widths, *side, px(len));
         put(bytes, quad::BORDER_WIDTHS, widths);
      },
      Prop::Edge(Edges::Radius, corner, len) => {
         let mut radii = floats(bytes, quad::CORNER_RADII);
         set(&mut radii, *corner, px(len));
         put(bytes, quad::CORNER_RADII, radii);
      },
      _ => {},
   }
}

#[cfg(test)]
mod tests {
   use phoenix_themes::Color;

   use super::*;

   fn quad(background: Floats, widths: Floats) -> [u8; quad::BYTES] {
      let mut bytes = [0; quad::BYTES];
      for (at, floats) in [(quad::SOLID, background), (quad::BORDER_WIDTHS, widths)] {
         for (index, float) in floats.iter().enumerate() {
            bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&float.to_ne_bytes());
         }
      }
      bytes
   }

   fn read(bytes: &[u8; quad::BYTES], at: usize) -> Floats {
      std::array::from_fn(|index| {
         f32::from_ne_bytes(bytes[at + index * 4..at + index * 4 + 4].try_into().unwrap())
      })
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
      let mut tinted_background = quad([0.5, 0.5, 0.5, 0.5], [0.0; 4]);
      restyle(&mut tinted_background, &tinted, &px);
      for bytes in [&mut background, &mut border] {
         bytes[quad::CORNER_RADII..quad::CORNER_RADII + 4].copy_from_slice(&8f32.to_ne_bytes());
         for prop in [&tinted, &white, &red].into_iter().chain(&square) {
            restyle(bytes, prop, &px);
         }
      }
      assert_eq!(read(&background, quad::SOLID), color_to_hsla(Color::rgb(255, 255, 255), None));
      let [hue, saturation, lightness, alpha] = color_to_hsla(Color::rgba(255, 0, 0, 128), None);
      assert_eq!(read(&tinted_background, quad::SOLID), [hue, saturation, lightness, 0.5 * alpha]);
      assert_eq!(read(&background, quad::BORDER_COLOR), [0.0; 4], "no border to color");
      assert_eq!(read(&border, quad::SOLID), [0.0; 4], "no background to fill");
      assert_eq!(read(&border, quad::BORDER_COLOR), color_to_hsla(Color::rgb(255, 0, 0), None));
      assert_eq!(read(&background, quad::CORNER_RADII), [0.0; 4]);
      assert_eq!(read(&border, quad::CORNER_RADII), [0.0; 4]);
   }
}

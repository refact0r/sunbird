//! Properties, their values, and the one table of which target takes which.

use crate::{
   color::{
      Color,
      parse_css_color,
   },
   css::strip_important,
   elements::selector::Target,
   read::words,
};

/// One property of a rule, as the runtime writes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
   Background(Color),
   /// The color of a solid background Discord set itself, its alpha times
   /// the tint's.
   BackgroundTint(Color),
   TextColor(Color),
   BorderColor(Color),
   /// A length on one side or corner, numbered from 0: top, right, bottom,
   /// left, or top left clockwise.
   Edge(Edges, u8, Len),
   Opacity(f32),
   Gap(Len),
   Size(Sizes, Axis, Len),
   Position(Placement),
   /// A flexbox keyword, as its place in GPUI's copy of Taffy's enum.
   Flex(Flex, u8),
   Overflow(Overflow),
   Hidden,
   /// Remembers the element's width under the name a [`Measures`] numbers.
   MeasureWidth(u8),
   FontSize(Len),
   LineHeight(Len),
   FontWeight(f32),
   FontFamily(String),
   /// The one line of text of an added rectangle.
   Content(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edges {
   Padding,
   Margin,
   Inset,
   BorderWidth,
   Radius,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sizes {
   Size,
   Min,
   Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
   Width,
   Height,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
   Relative,
   Absolute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flex {
   Direction,
   AlignItems,
   AlignSelf,
   JustifyContent,
}

impl Flex {
   const ALIGN: &[&str] = &["start", "end", "flex-start", "flex-end", "center", "baseline", "stretch"];

   /// `name` with the one keyword of `parts`, if it is a flexbox property.
   fn read(name: &str, parts: &[&str]) -> Option<Result<Prop, String>> {
      let (flex, keywords): (_, &[&str]) = match name {
         "flex-direction" => (Self::Direction, &["row", "column", "row-reverse", "column-reverse"]),
         "align-items" => (Self::AlignItems, Self::ALIGN),
         "align-self" => (Self::AlignSelf, Self::ALIGN),
         "justify-content" => {
            (Self::JustifyContent, &[
               "start",
               "end",
               "flex-start",
               "flex-end",
               "center",
               "stretch",
               "space-between",
               "space-evenly",
               "space-around",
            ])
         },
         _ => return None,
      };
      let at = match parts {
         [word] => keywords.iter().position(|keyword| keyword == word),
         _ => None,
      };
      let prop = at.and_then(|at| u8::try_from(at).ok()).map(|at| Prop::Flex(flex, at));
      Some(prop.ok_or_else(|| format!("{name} is one of {}", keywords.join(", "))))
   }
}

/// GPUI's `Overflow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
   Visible,
   Clip,
   Hidden,
}

/// A rule's block: what always holds, or the look under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
   Set,
   Hover,
}

/// A length. Discord's zoom is no scale on the window: Discord multiplies
/// every size it writes into a style by it, so a theme's `px` are at 100% and
/// are multiplied the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
   Px(f32),
   /// `dpx`: pixels at any zoom, for hairlines.
   Dpx(f32),
   /// Of the parent, or of the element itself for an added rectangle.
   Fraction(f32),
   Auto,
   /// Added to the width `measure-width` remembered under this number.
   Measured(u8, f32),
}

impl Len {
   const FARTHEST: f32 = 10_000.0;

   /// What it comes to at `zoom`, with the widths measured so far (NaN where
   /// none was): never `Measured`. `None` while that width is unmeasured.
   #[must_use]
   pub fn now(self, zoom: f32, measured: &[f32]) -> Option<Self> {
      match self {
         Self::Px(px) => Some(Self::Px(px * zoom)),
         Self::Dpx(px) => Some(Self::Px(px)),
         Self::Measured(at, offset) => {
            let base = measured.get(usize::from(at)).copied().filter(|base| !base.is_nan())?;
            Some(Self::Px((base + offset) * zoom))
         },
         Self::Fraction(_) | Self::Auto => Some(self),
      }
   }

   fn parse(text: &str, measures: &Measures) -> Result<Self, String> {
      let number = |text: &str| text.parse::<f32>().ok().filter(|value| value.is_finite());
      let far = |value: f32| value.clamp(-Self::FARTHEST, Self::FARTHEST);
      let len = if text == "auto" {
         Self::Auto
      } else if let Some(percent) = text.strip_suffix('%').and_then(number) {
         Self::Fraction((percent / 100.0).clamp(-100.0, 100.0))
      } else if let Some(px) = text.strip_suffix("dpx").and_then(number) {
         Self::Dpx(far(px))
      } else if let Some(px) = text.strip_suffix("px").and_then(number) {
         Self::Px(far(px))
      } else if text == "0" {
         Self::Px(0.0)
      } else if let Some((name, offset)) = measured(text) {
         Self::Measured(measures.named(name)?, far(offset))
      } else {
         return Err(format!(
            "{text:?} is not a length: 12px, 1dpx, 50%, auto, or a measured width such as sidebar+84"
         ));
      };
      Ok(len)
   }
}

/// `sidebar`, `sidebar+84`, `sidebar-2`.
fn measured(text: &str) -> Option<(&str, f32)> {
   let end = text
      .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
      .unwrap_or(text.len());
   let (name, rest) = text.split_at(end);
   let named = name.starts_with(|c: char| c.is_ascii_alphabetic())
      && !matches!(name, "inherit" | "initial" | "unset" | "revert" | "none" | "inf" | "nan");
   let value = match rest {
      "" => 0.0,
      _ if rest.starts_with(['+', '-']) => rest.parse::<f32>().ok().filter(|v| v.is_finite())?,
      _ => return None,
   };
   named.then_some((name, value))
}

/// The names a sheet gives to measured widths, in the order it measures them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Measures(Vec<String>);

impl Measures {
   /// How many widths a sheet may measure.
   pub const MOST: usize = 8;

   fn named(&self, name: &str) -> Result<u8, String> {
      (0..)
         .zip(&self.0)
         .find_map(|(at, known)| (known == name).then_some(at))
         .ok_or_else(|| format!("no measure-width names {name:?}"))
   }

   fn number(&mut self, name: &str) -> Result<u8, String> {
      if self.named(name).is_err() {
         if self.0.len() == Self::MOST {
            return Err(format!("at most {} measured widths", Self::MOST));
         }
         self.0.push(name.to_owned());
      }
      self.named(name)
   }
}

/// The properties one declaration stands for, or why it stands for none.
/// `var()` has been put in already.
pub(crate) fn declaration(
   name: &str,
   text: &str,
   measures: &mut Measures,
) -> Result<Vec<Prop>, String> {
   if strip_important(text) != text.trim() {
      return Err("there is no !important: a later rule wins".to_owned());
   }
   let parts = words(text);
   let one = || match parts[..] {
      [one] => Ok(one),
      _ => Err(format!("{name} takes one value")),
   };
   let color = |text: &str| {
      parse_css_color(text).ok_or_else(|| format!("{text:?} is not a color {name} reads"))
   };
   let number = |unit: &str, least: f32, most: f32| {
      one()?
         .strip_suffix(unit)
         .and_then(|n| n.parse::<f32>().ok())
         .filter(|n| (least..=most).contains(n))
         .ok_or_else(|| format!("{name} is {least}{unit} to {most}{unit}"))
   };
   let len = |text: &str| Len::parse(text, measures);
   if let Some((edges, set)) = edge(name) {
      return sides(edges, set, &parts, &len);
   }
   if let Some(flex) = Flex::read(name, &parts) {
      return flex.map(|prop| vec![prop]);
   }
   let prop = match name {
      "background" | "background-color" => Prop::Background(color(one()?)?),
      "background-tint" => Prop::BackgroundTint(color(one()?)?),
      "color" => Prop::TextColor(color(one()?)?),
      "border-color" => Prop::BorderColor(color(one()?)?),
      "border" => {
         let said = parts.iter().filter(|&&part| part != "solid").collect::<Vec<_>>();
         let [width, color_text] = said[..] else {
            return Err("border is `<width> solid <color>`".to_owned());
         };
         let width = plain(len(width)?, name)?;
         let mut props = (0..4)
            .map(|side| Prop::Edge(Edges::BorderWidth, side, width))
            .collect::<Vec<_>>();
         props.push(Prop::BorderColor(color(color_text)?));
         return Ok(props);
      },
      "opacity" => Prop::Opacity(number("", 0.0, 1.0)?),
      "gap" if one()? == "auto" => return Err("gap cannot be auto".to_owned()),
      "gap" => Prop::Gap(len(one()?)?),
      "width" => Prop::Size(Sizes::Size, Axis::Width, len(one()?)?),
      "height" => Prop::Size(Sizes::Size, Axis::Height, len(one()?)?),
      "min-width" => Prop::Size(Sizes::Min, Axis::Width, len(one()?)?),
      "min-height" => Prop::Size(Sizes::Min, Axis::Height, len(one()?)?),
      "max-width" => Prop::Size(Sizes::Max, Axis::Width, len(one()?)?),
      "max-height" => Prop::Size(Sizes::Max, Axis::Height, len(one()?)?),
      "position" => {
         match one()? {
            "absolute" => Prop::Position(Placement::Absolute),
            "relative" => Prop::Position(Placement::Relative),
            _ => return Err("position is absolute or relative".to_owned()),
         }
      },
      "display" if one()? == "none" => Prop::Hidden,
      "display" => return Err("display is none: an element is flex or block as Discord made it".into()),
      "overflow" => {
         match one()? {
            "visible" => Prop::Overflow(Overflow::Visible),
            "clip" => Prop::Overflow(Overflow::Clip),
            "hidden" => Prop::Overflow(Overflow::Hidden),
            _ => return Err("overflow is visible, clip or hidden".to_owned()),
         }
      },
      "measure-width" => {
         let name_text = one()?;
         if measured(name_text) != Some((name_text, 0.0)) {
            return Err(format!("{name_text:?} is not a name for a width"));
         }
         Prop::MeasureWidth(measures.number(name_text)?)
      },
      "font-size" => Prop::FontSize(Len::Px(number("px", 1.0, 1000.0)?)),
      "line-height" => Prop::LineHeight(Len::Px(number("px", 1.0, 1000.0)?)),
      "font-weight" => Prop::FontWeight(number("", 1.0, 1000.0)?),
      "font-family" => {
         let first = text.split(',').next().unwrap_or_default().trim();
         Prop::FontFamily(
            quoted(first)
               .ok_or("font-family names a family in quotes, such as \"DM Mono\"")?
               .to_owned(),
         )
      },
      "content" => {
         Prop::Content(
            quoted(text)
               .filter(|line| !line.contains(['\\', '\n']) && line.len() <= 200)
               .ok_or("content is one quoted line of up to 200 bytes, without escapes")?
               .to_owned(),
         )
      },
      _ => return Err(format!("unknown property {name:?}")),
   };
   Ok(vec![prop])
}

/// What is between the quotes of `text`, which holds no other of that quote.
pub(crate) fn quoted(text: &str) -> Option<&str> {
   let text = text.trim();
   ['"', '\''].into_iter().find_map(|quote| {
      text.strip_prefix(quote)?.strip_suffix(quote).filter(|inside| !inside.contains(quote))
   })
}

/// A border width or radius is a plain length.
fn plain(len: Len, name: &str) -> Result<Len, String> {
   match len {
      Len::Px(_) | Len::Dpx(_) | Len::Measured(..) => Ok(len),
      _ => Err(format!("{name} is a length in px")),
   }
}

/// The property a name stands for and the sides or corners it sets, in the
/// order its values come: `padding`, `padding-top`, `padding-inline`,
/// `padding-inline-start`, `top`, `border-top-left-radius`,
/// `border-block-width`. Logical sides are those of left-to-right text.
fn edge(name: &str) -> Option<(Edges, &'static [u8])> {
   const ALL: &[u8] = &[0, 1, 2, 3];
   const ONE: [&[u8]; 4] = [&[0], &[1], &[2], &[3]];
   let one = |list: [&str; 4], word: &str| list.iter().position(|&at| at == word).map(|at| ONE[at]);
   let two = |word: &str| -> Option<&'static [u8]> {
      match word {
         "inline" => Some(&[3, 1]),
         "block" => Some(&[0, 2]),
         _ => one(["block-start", "inline-end", "block-end", "inline-start"], word),
      }
   };
   let side = |word: &str| two(word).or_else(|| one(["top", "right", "bottom", "left"], word));
   let corner = |word: &str| one(["top-left", "top-right", "bottom-right", "bottom-left"], word);
   if let Some(sides) = one(["top", "right", "bottom", "left"], name) {
      return Some((Edges::Inset, sides));
   }
   for (prefix, edges) in [("padding", Edges::Padding), ("margin", Edges::Margin), ("inset", Edges::Inset)] {
      match name.strip_prefix(prefix) {
         Some("") => return Some((edges, ALL)),
         Some(rest) if edges == Edges::Inset => return Some((edges, two(rest.strip_prefix('-')?)?)),
         Some(rest) => return Some((edges, side(rest.strip_prefix('-')?)?)),
         None => {},
      }
   }
   match name.strip_prefix("border")? {
      "-width" => Some((Edges::BorderWidth, ALL)),
      "-radius" => Some((Edges::Radius, ALL)),
      rest => {
         let rest = rest.strip_prefix('-')?;
         let width = rest.strip_suffix("-width").and_then(side).map(|set| (Edges::BorderWidth, set));
         width.or_else(|| Some((Edges::Radius, corner(rest.strip_suffix("-radius")?)?)))
      },
   }
}

/// Values over the sides or corners `set` names, as CSS spreads them: one
/// to four over all four, one or two over two, one for one.
fn sides(
   edges: Edges,
   set: &[u8],
   parts: &[&str],
   len: &impl Fn(&str) -> Result<Len, String>,
) -> Result<Vec<Prop>, String> {
   let picks: &[usize] = match (set.len(), parts.len()) {
      (1, 1) => &[0],
      (2, 1) => &[0, 0],
      (2, 2) => &[0, 1],
      (4, 1) => &[0, 0, 0, 0],
      (4, 2) => &[0, 1, 0, 1],
      (4, 3) => &[0, 1, 2, 1],
      (4, 4) => &[0, 1, 2, 3],
      _ => return Err("one to four lengths for four sides, one or two for two, one for one".to_owned()),
   };
   set.iter()
      .zip(picks)
      .map(|(&side, &pick)| {
         let value = len(parts[pick])?;
         let fits = match value {
            Len::Fraction(_) => !matches!(edges, Edges::BorderWidth | Edges::Radius),
            Len::Auto => matches!(edges, Edges::Margin | Edges::Inset),
            Len::Px(_) | Len::Dpx(_) | Len::Measured(..) => true,
         };
         if !fits {
            return Err(format!("{} cannot be {}", edges.name(), parts[pick]));
         }
         Ok(Prop::Edge(edges, side, value))
      })
      .collect()
}

impl Edges {
   const fn name(self) -> &'static str {
      match self {
         Self::Padding => "padding",
         Self::Margin => "margin",
         Self::Inset => "inset",
         Self::BorderWidth => "border-width",
         Self::Radius => "border-radius",
      }
   }
}

/// Whether `prop`, in `block` of a rule whose selector ends in `target`, can
/// do anything. The loader leaves out the rest.
pub(crate) const fn accepts(target: Target, block: Block, prop: &Prop) -> bool {
   use Prop::{
      Background,
      BackgroundTint,
      BorderColor,
      Content,
      Edge,
      FontFamily,
      FontSize,
      FontWeight,
      Gap,
      Hidden,
      LineHeight,
      MeasureWidth,
      Position,
      Size,
      TextColor,
   };
   let rectangle = matches!(
      prop,
      Background(_) | BorderColor(_) | Edge(Edges::BorderWidth | Edges::Radius, ..)
   );
   let font = matches!(prop, FontFamily(_) | FontSize(_) | FontWeight(_) | LineHeight(_));
   match (target, block) {
      (Target::Div, Block::Set) => !font && !matches!(prop, Content(_)),
      (Target::Div, _) => !font && !matches!(prop, Content(_) | MeasureWidth(_)),
      (Target::Svg, Block::Set) => {
         matches!(prop, TextColor(_) | Size(Sizes::Size, ..) | Prop::Opacity(_) | Hidden)
      },
      (Target::Node, Block::Set) => {
         matches!(
            prop,
            Edge(Edges::Padding | Edges::Margin | Edges::Inset, ..)
               | Size(..)
               | Gap(_)
               | Position(_)
               | Hidden
         )
      },
      (Target::Text | Target::Icon, Block::Set) => matches!(prop, TextColor(_)),
      (Target::Image, Block::Set) => matches!(prop, Edge(Edges::Radius, ..)),
      (Target::Box, Block::Set) => rectangle || matches!(prop, BackgroundTint(_)),
      (Target::Before | Target::After, Block::Set) => {
         rectangle
            || font
            || matches!(
               prop,
               Edge(Edges::Inset | Edges::Padding, ..)
                  | Size(Sizes::Size, ..)
                  | Content(_)
                  | TextColor(_)
            )
      },
      _ => false,
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn read(name: &str, text: &str) -> Result<Vec<Prop>, String> {
      declaration(name, text, &mut Measures::default())
   }

   #[test]
   fn shorthands_spread_over_sides_and_corners_as_css_does() {
      let px = Len::Px;
      let padding = |side, value| Prop::Edge(Edges::Padding, side, px(value));
      assert_eq!(read("padding", "4px 8px").expect("padding"), vec![
         padding(0, 4.0),
         padding(1, 8.0),
         padding(2, 4.0),
         padding(3, 8.0),
      ]);
      assert_eq!(read("top", "100%").expect("top"), vec![Prop::Edge(
         Edges::Inset,
         0,
         Len::Fraction(1.0)
      )]);
      assert_eq!(read("border-top-left-radius", "15px").expect("corner"), vec![
         Prop::Edge(Edges::Radius, 0, px(15.0))
      ]);
      assert_eq!(read("border-left-width", "0").expect("side"), vec![Prop::Edge(
         Edges::BorderWidth,
         3,
         px(0.0)
      )]);
      let border = read("border", "2px solid rgb(111 111 111 / 20%)").expect("border");
      assert_eq!(border[3], Prop::Edge(Edges::BorderWidth, 3, px(2.0)));
      assert_eq!(border[4], Prop::BorderColor(Color::rgba(111, 111, 111, 51)));
      let sides = |name, text| {
         let props = read(name, text).expect(name);
         props.iter().map(|prop| match prop {
            Prop::Edge(_, side, Len::Px(value) | Len::Dpx(value)) => (*side, *value),
            _ => unreachable!(),
         }).collect::<Vec<_>>()
      };
      assert_eq!(sides("padding-inline", "4px 8px"), [(3, 4.0), (1, 8.0)]);
      assert_eq!(sides("margin-block", "2px"), [(0, 2.0), (2, 2.0)]);
      assert_eq!(sides("inset-inline", "0"), [(3, 0.0), (1, 0.0)]);
      assert_eq!(sides("border-block-width", "1dpx 0"), [(0, 1.0), (2, 0.0)]);
      assert_eq!(sides("padding-inline-start", "4px"), [(3, 4.0)]);
      assert_eq!(sides("inset-block-end", "0"), [(2, 0.0)]);
      assert_eq!(sides("border-inline-end-width", "1px"), [(1, 1.0)]);
   }

   #[test]
   fn a_measured_width_is_a_name_and_an_offset() {
      let mut measures = Measures::default();
      declaration("measure-width", "sidebar", &mut measures).expect("measure");
      let width = declaration("width", "sidebar+84", &mut measures).expect("width");
      assert_eq!(width, vec![Prop::Size(Sizes::Size, Axis::Width, Len::Measured(0, 84.0))]);
      let Prop::Size(_, _, len) = width[0] else {
         unreachable!()
      };
      assert_eq!(len.now(1.5, &[f32::NAN]), None, "unmeasured");
      assert_eq!(len.now(1.5, &[236.0]), Some(Len::Px(480.0)));
      assert_eq!(Len::Dpx(1.0).now(1.5, &[]), Some(Len::Px(1.0)), "dpx keeps out of the zoom");
   }

   #[test]
   fn what_a_declaration_cannot_say_is_refused_with_why() {
      for (name, text, why) in [
         ("colour", "#fff", "unknown property"),
         ("color", "#fff !important", "!important"),
         ("display", "flex", "display is none"),
         ("line-height", "1.5", "1px to 1000px"),
         ("font-family", "monospace", "in quotes"),
         ("border-radius", "50%", "border-radius cannot be"),
         ("padding", "auto", "padding cannot be"),
         ("gap", "auto", "gap cannot be"),
         ("border", "1px dashed #333", "solid"),
         ("width", "calc(100%)", "not a length"),
         ("opacity", "50%", "0 to 1"),
         ("opacity", "1px", "0 to 1"),
         ("font-weight", "500px", "1 to 1000"),
         ("width", "12", "not a length"),
         ("content", "attr(title)", "quoted line"),
         ("background", "rgb(1, 2)", "not a color"),
         ("align-items", "middle", "one of start"),
         ("inset-top", "0", "unknown property"),
         ("padding-inline", "1px 2px 3px", "one or two for two"),
      ] {
         let err = read(name, text).expect_err(name);
         assert!(err.contains(why), "{name}: {text}: {err}");
      }
   }

   /// The one table of which target takes which property, in full.
   #[test]
   fn each_target_takes_what_it_can_do_and_refuses_the_rest() {
      let said = [
         ('b', "background", "#000"),
         ('T', "background-tint", "#fff"),
         ('c', "color", "#fff"),
         ('k', "border-color", "#fff"),
         ('w', "border-width", "1px"),
         ('r', "border-radius", "4px"),
         ('p', "padding", "1px"),
         ('m', "margin", "1px"),
         ('i', "inset", "0"),
         ('g', "gap", "1px"),
         ('s', "width", "1px"),
         ('n', "min-width", "1px"),
         ('o', "opacity", "0.5"),
         ('a', "position", "absolute"),
         ('x', "align-items", "center"),
         ('v', "overflow", "hidden"),
         ('d', "display", "none"),
         ('M', "measure-width", "x"),
         ('f', "font-size", "12px"),
         ('t', "content", "\"x\""),
      ];
      for (target, set, hover) in [
         (Target::Div, "bTckwrpmigsnoaxvdM", "bTckwrpmigsnoaxvd"),
         (Target::Svg, "csod", ""),
         (Target::Node, "pmigsnad", ""),
         (Target::Text, "c", ""),
         (Target::Icon, "c", ""),
         (Target::Image, "r", ""),
         (Target::Box, "bTkwr", ""),
         (Target::Before, "bckwrpisft", ""),
         (Target::After, "bckwrpisft", ""),
      ] {
         for (block, want) in [(Block::Set, set), (Block::Hover, hover)] {
            let taken = said
               .iter()
               .filter(|(_, name, text)| {
                  let props = declaration(name, text, &mut Measures::default()).expect(name);
                  props.iter().all(|prop| accepts(target, block, prop))
               })
               .map(|&(letter, ..)| letter)
               .collect::<String>();
            assert_eq!(taken, want, "{target:?} {block:?}");
         }
      }
   }
}

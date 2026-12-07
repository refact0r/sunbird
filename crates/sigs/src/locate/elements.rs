//! Where element rules are applied: GPUI's container layout, the layout of a
//! container's children, and the window's stack of element IDs that names
//! the element being laid out.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Step,
      flow,
   },
   layout,
   locate::{
      gpui::Gpui,
      gpui_layout::GpuiLayout,
      image::img_builders,
      one_decoded,
      passes_on,
      svg::svg_builders,
   },
   one,
   only,
};

/// What [`element_layout`] finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ElementLayout {
   /// `Window::with_image_cache` around `Div::request_layout`'s body:
   /// `(window, _, closure)`, the closure's first word the `Div`; the window
   /// is checked where a caller pushes the ID, the rest is not. The `Div`'s own
   /// element ID is on the window's stack by then and its style not yet read.
   pub div_layout:      usize,
   /// `SmallVec<[LayoutId; 2]>::extend` over a `Div`'s children:
   /// `(out, &[first, end, window, app])`, one [`layout::ANY_ELEMENT`] each.
   pub children_layout: usize,
   /// `Option<ElementId>` in `Interactivity`, `0xFF` when `None`.
   pub element_id:      usize,
   pub id_stack:        IdStack,
}

/// Where a `Div` keeps its styles in its `Interactivity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ElementStyles {
   /// The boxed base `StyleRefinement`.
   pub style: usize,
   /// The `Option<Box<StyleRefinement>>` applied while the pointer is over it.
   pub hover: usize,
}

/// `Window`'s `SmallVec<[ElementId; inline]>` of the IDs from the root down
/// to the element being laid out or painted.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct IdStack {
   /// The inline entries, or the heap pointer and length once spilled.
   pub data:     usize,
   /// The length while inline, the capacity once spilled.
   pub capacity: usize,
   pub inline:   usize,
   /// One `ElementId`.
   pub entry:    usize,
}

/// The most single-caller closures looked through between `Div`'s layout and
/// its children's, of which builds 2498 and 2.0.100805 have five.
const CLOSURES: usize = 8;

/// The panic of GPUI's `Drawable::request_layout`, which lays out `Div` and
/// `Stateful<Div>` through the function [`element_layout`] finds. Each
/// codegen unit has a copy, so it witnesses the function rather than finds it.
const REQUEST_LAYOUT: &[u8] = b"must call request_layout only once";

/// Locates [`ElementLayout`].
///
/// The children's layout is the one `extend` that takes a four-word iterator
/// (`IterMut<AnyElement>`, window, app), steps by `AnyElement` and calls each
/// element's `request_layout` through its vtable, with an inline capacity of
/// two. Each closure above it is generic over its caller and so has one
/// caller, up to `with_image_cache`, whose closure is `Div::request_layout`'s
/// own, so every caller lays out a `Div`. The callers that inline that
/// `request_layout` push the element's ID before it and pop it after, the
/// others leave that to theirs; one panics with [`REQUEST_LAYOUT`], which a
/// newer build formats in a cold function two calls away.
pub fn element_layout(ix: &Index<'_>) -> Found<ElementLayout> {
   let candidates = ix
      .heads(16, |head| takes_children(ix, head))
      .filter(|func| steps_by_children(ix, func));
   one_decoded("children layout", candidates.iter(), |children| {
      let mut div = *children;
      for _ in 0..CLOSURES {
         let callers = div.callers();
         if callers.len() != 1 {
            break;
         }
         div = callers.one("closure caller")?;
      }
      let pushes = div
         .callers()
         .iter()
         .filter_map(|caller| id_push(ix, caller, div.start).ok())
         .collect::<Vec<_>>();
      let (element_id, id_stack) = only(pushes, "element ID push")?;
      let panics = ix.literal(REQUEST_LAYOUT).iter().map(|func| func.start).collect::<Vec<_>>();
      if !div.callers().iter().any(|caller| panics_within(ix, caller.start, &panics, 2)) {
         return Err("no Drawable::request_layout calls the div layout".to_owned());
      }
      passes_on(ix, &div)?;
      passes_on(ix, children)?;
      Ok(ElementLayout {
         div_layout: div.start,
         children_layout: children.start,
         element_id,
         id_stack,
      })
   })
}

/// Whether `func` panics with one of `panics`, the functions that load its
/// message, itself or through the cold functions it calls, `depth` deep.
fn panics_within(ix: &Index<'_>, func: usize, panics: &[usize], depth: usize) -> bool {
   panics.contains(&func)
      || depth > 0
         && ix.func(func).is_ok_and(|func| {
            func.calls().into_iter().any(|callee| panics_within(ix, callee, panics, depth - 1))
         })
}

/// Locates [`ElementStyles`] from the builders the settings page uses. The
/// base box is where `Svg` and `Img`, which hold their `Interactivity`
/// inline, keep theirs, and both slots lie inside the `Interactivity`.
pub fn element_styles(ix: &Index<'_>, gpui: &Gpui, layout: &GpuiLayout) -> Found<ElementStyles> {
   let size = layout.div.interactivity_size;
   let style = style_box(ix, gpui.div_style_mut, layout.div.interactivity)?;
   let hover = hover_slot(ix, style, layout.style.mouse_cursor)?;
   let (svg, img) = (svg_builders(ix)?.style_box, img_builders(ix, size)?.style_box);
   if style != svg || style != img {
      return Err(format!("the base style box is at {style:#x}, an Svg's {svg:#x}, an Img's {img:#x}"));
   }
   if style == hover || style.max(hover) + 8 > size {
      return Err(format!("style boxes {style:#x}, {hover:#x} outside an Interactivity of {size:#x}"));
   }
   Ok(ElementStyles { style, hover })
}

/// Where `Div::style_mut` finds the base style: the box it loads from the
/// `Interactivity` it loads from the `Div`.
fn style_box(ix: &Index<'_>, style_mut: usize, interactivity: usize) -> Found<usize> {
   let div = ix.isa.arg(0).ok_or("no first argument register")?;
   let interactivity = isize::try_from(interactivity).map_err(|err| err.to_string())?;
   let boxes = ix
      .func(style_mut)?
      .steps()
      .windows(2)
      .filter_map(|pair| {
         match (pair[0].op, pair[1].op) {
            (
               Op::Load { reg, base, offset, size: 8 },
               Op::Load { base: inter, offset: field, size: 8, .. },
            ) if base == div && offset == interactivity && inter == reg => {
               usize::try_from(field).ok()
            },
            _ => None,
         }
      })
      .collect();
   only(boxes, "Div::style_mut's base style box")
}

/// The hover box: `Interactivity::paint` listens for the pointer when it is
/// set or when the base style has a cursor, so its test of the box is
/// followed by a load of the base style and a test of its cursor for `None`.
fn hover_slot(ix: &Index<'_>, style: usize, cursor: usize) -> Found<usize> {
   const WINDOW: usize = 8;
   let (style, cursor) = (
      isize::try_from(style).map_err(|err| err.to_string())?,
      isize::try_from(cursor).map_err(|err| err.to_string())?,
   );
   let slots = ix
      .source("div.rs")
      .iter()
      .flat_map(|func| {
         let steps = func.steps();
         (0..steps.len())
            .filter_map(|at| {
               let window = &steps[at..steps.len().min(at + WINDOW)];
               let Op::Load { base: inter, offset: slot, size: 8, .. } = window.first()?.op else {
                  return None;
               };
               let base = window[1..].iter().find_map(|step| {
                  match step.op {
                     Op::Load { reg, base, offset, size: 8 }
                        if base == inter && offset == style =>
                     {
                        Some(reg)
                     },
                     _ => None,
                  }
               })?;
               let tests_cursor = window.windows(2).any(|pair| {
                  pair[0].op == (Op::CmpMem { base, offset: cursor, size: 1, value: 0xFF })
                     || matches!(
                        (pair[0].op, pair[1].op),
                        (
                           Op::Load { reg, base: box_reg, offset, size: 1 },
                           Op::Cmp { reg: tested, value: 0xFF },
                        ) if box_reg == base && offset == cursor && tested == reg
                     )
               });
               (slot != style && tests_cursor).then(|| usize::try_from(slot).ok())?
            })
            .collect::<Vec<_>>()
      })
      .collect::<Vec<_>>();
   only(slots, "hover style box")
}

/// Opens by loading `[first, end]` and `[window, app]` from its second
/// argument.
fn takes_children(ix: &Index<'_>, head: &[Step]) -> bool {
   let Some(iter) = ix.isa.arg(1) else {
      return false;
   };
   let pair = |at| {
      head.iter().any(|step| {
         let Op::LoadPair { base, offset, size: 8, .. } = step.op else {
            return false;
         };
         base == iter && offset == at
      })
   };
   pair(0) && pair(16)
}

/// Steps through the children one `AnyElement` at a time, loads each one's
/// `request_layout` from its vtable, and checks an inline capacity of two.
fn steps_by_children(ix: &Index<'_>, func: &Func<'_>) -> bool {
   let Some(iter) = ix.isa.arg(1) else {
      return false;
   };
   let steps = func.steps();
   let Some(first) = steps.iter().find_map(|step| {
      match step.op {
         Op::LoadPair {
            regs: [first, _],
            base,
            offset: 0,
            size: 8,
         } if base == iter => Some(first),
         _ => None,
      }
   }) else {
      return false;
   };
   let stride = isize::try_from(layout::ANY_ELEMENT).unwrap_or(isize::MAX);
   let steps_by = steps
      .iter()
      .filter(|step| step.op == Op::Offset { reg: first, base: first, offset: stride })
      .count();
   let vtables = steps
      .iter()
      .filter(|step| {
         matches!(step.op, Op::LoadPair { base, offset: 8, size: 8, .. } if base == first)
      })
      .count();
   let inline_two = steps
      .iter()
      .any(|step| matches!(step.op, Op::Cmp { value: 2, .. }));
   steps_by >= 2 && vtables >= 2 && inline_two
}

/// In a `Div`'s `request_layout`, which calls `layout` with the window it
/// takes: the `Option<ElementId>` it tests for `None` before pushing it, and
/// the window's ID stack it pops after.
fn id_push(ix: &Index<'_>, caller: &Func<'_>, layout: usize) -> Found<(usize, IdStack)> {
   let isa = ix.isa;
   let (Some(window), Some(first)) = (isa.arg(1), isa.arg(0)) else {
      return Err("no argument registers".to_owned());
   };
   let steps = caller.steps();
   let mut holds_window = vec![0u32; steps.len()];
   let mut index = 0;
   let mut calls_layout = false;
   flow::follow(isa, &steps, window, |step, holds| {
      holds_window[index] = (0..32).filter(|&reg| holds(reg)).fold(0, |set, reg| set | 1 << reg);
      calls_layout |= step.op == Op::Call(layout) && holds(first);
      index += 1;
   });
   if !calls_layout {
      return Err(format!("{:#x} does not lay out with its window", caller.start));
   }
   let window_base = |at: usize, base: u8| holds_window[at] & 1 << base != 0;
   let element_id = only(
      steps
         .windows(2)
         .filter_map(|pair| {
            match (pair[0].op, pair[1].op) {
               (Op::Load { reg, base, offset, size: 1 }, Op::Cmp { reg: tested, value: 0xFF })
                  if reg == tested && base != isa.sp() =>
               {
                  usize::try_from(offset).ok()
               },
               _ => None,
            }
         })
         .collect(),
      "ElementId None test",
   )?;
   let mut stacks = Vec::new();
   flow::walk(isa, &steps, |at, step, _| {
      let Op::Load { reg, base, offset, size: 8 } = step.op else {
         return;
      };
      let near = steps.get(at + 1..at + 5).unwrap_or_default();
      let inline = near.iter().find_map(|next| {
         match next.op {
            Op::Cmp { reg: tested, value } if tested == reg => Some(value),
            _ => None,
         }
      });
      if let (true, Some(inline)) = (window_base(at, base), inline) {
         for next in near {
            if let Op::Imm { value: length, .. } = next.op {
               stacks.extend(id_stack(offset, inline, length));
            }
         }
      }
   });
   let id_stack = one("window ID stack", &stacks)?;
   Ok((element_id, id_stack))
}

/// A `SmallVec` whose capacity word, read at `capacity`, is compared with
/// `inline`, and whose heap length is at `length`, if its inline entries
/// between the two are of a size an `ElementId` can have.
fn id_stack(capacity: isize, inline: u64, length: u64) -> Option<IdStack> {
   let capacity = usize::try_from(capacity).ok()?;
   let inline = usize::try_from(inline).ok().filter(|&n| n > 1)?;
   let data = usize::try_from(length).ok()?.checked_sub(8)?;
   let bytes = capacity.checked_sub(data)?;
   let entry = bytes / inline;
   (bytes % inline == 0 && (24..=64).contains(&entry) && entry % 8 == 0).then_some(IdStack {
      data,
      capacity,
      inline,
      entry,
   })
}

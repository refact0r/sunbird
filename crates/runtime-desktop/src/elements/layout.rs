//! Container rules, written into each `Div`'s style as its layout begins,
//! and the children's layout, which gives each child its place.

use std::{
   cell::LazyCell,
   sync::{
      Once,
      atomic::Ordering,
   },
};

use phoenix_themes::elements::{
   props::{
      Axis,
      Block,
      Edges,
      Flex,
      Len,
      Overflow,
      Placement,
      Prop,
      Sizes,
   },
   rules::Rule,
   selector::Level,
};

use crate::{
   elements::{
      Call,
      FOUND,
      Found,
      Hook,
      MEASURED,
      guard,
      lays_out,
      measured,
      path::{
         self,
         DEEPEST,
         FRAMES,
         Frame,
         Stack,
      },
      sheet,
      tint,
      zoom,
   },
   gpui::{
      self,
      Style,
   },
   mana_theme::color_to_hsla,
};

pub static DIV: Hook = hook!("div layout", lay_out_div);
pub static CHILDREN: Hook = hook!("children layout", lay_out_children);

/// `Option<ElementId>`'s `None`.
const NO_ID: u8 = 0xFF;

/// `(window, inspector_id, closure) -> LayoutId`, the closure's first word the
/// `Div`. Gives the `Div` a frame for as long as its layout runs, and writes
/// its rules before Discord reads its style, while rules applied at layout are
/// in effect.
///
/// # Safety
/// `call` is Discord's, of a `Div`'s layout.
unsafe fn lay_out_div(call: Call) -> usize {
   struct Leave(usize);
   impl Drop for Leave {
      fn drop(&mut self) {
         let _ = FRAMES.try_with(|frames| frames.borrow_mut().truncate(self.0));
      }
   }
   if sheet(lays_out).is_none() {
      // Layout runs before paint, so this keeps what `::before` and `::after`
      // remember per frame from outliving it.
      super::paint::new_frame();
      // SAFETY: the caller's call.
      return unsafe { DIV.pass(&call) };
   }
   let [window, _, env, ..] = call.x;
   let depth = FRAMES
      .try_with(|frames| {
         let mut frames = frames.borrow_mut();
         let place = frames.last().and_then(|parent| parent.child);
         frames.push(Frame {
            place,
            ..Frame::default()
         });
         frames.len() - 1
      })
      .unwrap_or(usize::MAX);
   let _leave = Leave(depth);
   if depth == 0 {
      super::paint::new_frame();
   }
   if let Some(found) = FOUND.get()
      && env != 0
   {
      // SAFETY: Discord's live window and the closure whose first word is the
      // `Div` being laid out.
      guard("styling a container", || unsafe {
         style(found, window, *(env as *const *const u8), depth);
      });
   }
   // SAFETY: the caller's call.
   unsafe { DIV.pass(&call) }
}

/// `(out, &[first, end, window, app])`. Calls the original once per child, so
/// each child's layout knows its place, while rules are in effect.
///
/// # Safety
/// `call` is Discord's, of the layout of a `Div`'s children.
unsafe fn lay_out_children(mut call: Call) -> usize {
   let parent = FRAMES.try_with(|frames| frames.borrow().len().checked_sub(1)).ok().flatten();
   let (Some(parent), Some(_)) = (parent, sheet(|_| true)) else {
      // SAFETY: the caller's call.
      return unsafe { CHILDREN.pass(&call) };
   };
   // SAFETY: Discord's iterator, four words.
   let [first, end, window, app] = unsafe { *(call.x[1] as *const [usize; 4]) };
   let size = phoenix_sigs::layout::ANY_ELEMENT;
   let count = end.saturating_sub(first) / size;
   if count == 0 || (end - first) % size != 0 {
      // SAFETY: the caller's call.
      return unsafe { CHILDREN.pass(&call) };
   }
   let total = u32::try_from(count).unwrap_or(u32::MAX);
   let set = |child| {
      let _ = FRAMES.try_with(|frames| {
         if let Some(frame) = frames.borrow_mut().get_mut(parent) {
            frame.child = child;
         }
      });
   };
   let mut answer = 0;
   for (index, place) in (0..count).zip(1..) {
      set(Some((place, total)));
      let mut one = [first + index * size, first + (index + 1) * size, window, app];
      call.x[1] = (&raw mut one) as usize;
      // SAFETY: the same call over one child of the list, which the original
      // appends to `out` as it would have in the loop.
      answer = unsafe { CHILDREN.pass(&call) };
   }
   set(None);
   answer
}

/// Writes the rules that match the `Div` whose frame is `depth`.
///
/// # Safety
/// `window` is the live window, `div` the `Div` it is laying out.
unsafe fn style(found: &Found, window: usize, div: *const u8, depth: usize) {
   // SAFETY: a laid-out `Div` boxes its `Interactivity`, which boxes its
   // base style and holds its `Option<ElementId>`.
   let (interactivity, base, has_id) = unsafe {
      let interactivity = div.add(found.gpui.div.interactivity).cast::<*mut u8>().read_unaligned();
      if interactivity.is_null() {
         return;
      }
      let base = interactivity.add(found.styles.style).cast::<*mut u8>().read_unaligned();
      (interactivity, base, *interactivity.add(found.layout.element_id) != NO_ID)
   };
   // SAFETY: the caller's live window.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return;
   };
   // SAFETY: the `Div`'s base style, as `interactivity` has it.
   let base = LazyCell::new(|| unsafe { Boxed::open(base, found) });
   let mut hover = None;
   let (zoom, measured) = (zoom(), measured());
   container(stack, depth, has_id, |rule| {
      let boxed = match rule.block {
         Block::Set => base.as_ref(),
         Block::Hover if has_id => {
            if hover.is_none() {
               // SAFETY: the live `Interactivity`, whose hover box is decoded.
               hover = unsafe { hover_box(found, interactivity, &rule.props) };
            }
            hover.as_ref()
         },
         Block::Hover => None,
      };
      if let Some(boxed) = boxed {
         write(boxed, &rule.props, zoom, &measured);
      }
   });
}

/// Runs `apply` for each rule that matches the `Div` whose frame is `depth`,
/// once the frame has what the `Div` adds to the path: the elements inside it
/// need that of a sheet without container rules too.
fn container(stack: Stack<'_>, depth: usize, has_id: bool, apply: impl FnMut(&Rule)) {
   let Some(sheet) = sheet(lays_out) else {
      return;
   };
   let len = stack.len();
   let own = has_id.then(|| len.checked_sub(1).and_then(|last| stack.name(last))).flatten();
   let found_frames = FRAMES.try_with(|frames| {
      let mut frames = frames.borrow_mut();
      let parent = depth.checked_sub(1).and_then(|parent| frames.get(parent)).copied();
      let mut names = parent.map_or_default(|parent| parent.names);
      let since = parent.map_or(0, |parent| parent.id_len.min(len));
      for name in stack.names(since) {
         names.insert_name(name);
      }
      let frame = frames.get_mut(depth)?;
      frame.id_len = len;
      frame.named = own.is_some();
      frame.names = names;
      Some(names)
   });
   let Ok(Some(names)) = found_frames else {
      return;
   };
   let mut rules = sheet
      .index
      .candidates(own.unwrap_or_default())
      .map(|number| &sheet.rules[number as usize])
      .filter(|rule| names.contains(&rule.required))
      .peekable();
   if rules.peek().is_none() {
      return;
   }
   let mut levels = [Level::EMPTY; DEEPEST];
   let read = FRAMES.try_with(|frames| path::read(&frames.borrow()[..=depth], stack, &mut levels));
   let Ok(Some(count)) = read else {
      return;
   };
   rules.filter(|rule| rule.selector.matches(&levels[..count])).for_each(apply);
}

/// A boxed `StyleRefinement`, and what a tint and `measure-width` take, its
/// solid color and its width in pixels from before any rule wrote to it.
struct Boxed {
   style: Style,
   under: Option<[f32; 4]>,
   width: Option<f32>,
}

impl Boxed {
   /// The refinement at `ptr`, if that looks like one's box.
   ///
   /// # Safety
   /// `ptr` was read where Discord's element keeps such a box.
   unsafe fn open(ptr: *mut u8, found: &Found) -> Option<Self> {
      // SAFETY: a heap block of a refinement's size, as far as can be told.
      is_style_box(ptr, found).then(|| Self::new(unsafe { Style::at(ptr, &found.gpui.style) }))
   }

   fn new(style: Style) -> Self {
      Self {
         under: style.solid(),
         width: style.read_px(style.at.size[0]),
         style,
      }
   }
}

/// The `Div`'s hover box, one added where Discord gave it none and `props` set
/// more than a tint. GPUI frees it with the element.
///
/// # Safety
/// `interactivity` is a live `Div`'s `Interactivity`.
#[expect(clippy::cast_ptr_alignment, reason = "the slot uses unaligned reads and writes")]
unsafe fn hover_box(found: &Found, interactivity: *mut u8, props: &[Prop]) -> Option<Boxed> {
   let at = &found.gpui.style;
   // SAFETY: the caller's live `Interactivity`, the slot decoded inside it.
   unsafe {
      let slot = interactivity.add(found.styles.hover).cast::<*mut u8>();
      let boxed = slot.read_unaligned();
      if !boxed.is_null() {
         return Boxed::open(boxed, found);
      }
      if props.iter().all(|prop| matches!(prop, Prop::BackgroundTint(_))) {
         return None;
      }
      let unset = gpui::unset_refinement()?;
      let fresh = gpui::host_alloc(at.bytes, 8)?;
      std::ptr::copy_nonoverlapping(unset.as_ptr(), fresh, unset.len().min(at.bytes));
      slot.write_unaligned(fresh);
      Some(Boxed::new(Style::at(fresh, at)))
   }
}

fn write(boxed: &Boxed, props: &[Prop], zoom: f32, measured: &[f32]) {
   let Boxed { style, under, width } = boxed;
   let at = style.at;
   let word = |len: &Len| length_word(*len, zoom, measured);
   let definite = |len: &Len| definite_word(*len, zoom, measured);
   for prop in props {
      match prop {
         Prop::Background(color) => style.solid_background(color_to_hsla(*color, None)),
         Prop::BackgroundTint(color) => {
            if let Some(under) = *under {
               style.solid_background(tint(under, *color));
            }
         },
         Prop::TextColor(color) => style.hsla(at.text_color, color_to_hsla(*color, None)),
         Prop::BorderColor(color) => style.hsla(at.border_color, color_to_hsla(*color, None)),
         Prop::Opacity(opacity) => style.float(at.opacity, *opacity),
         Prop::Edge(edges, side, len) => {
            let fields = match edges {
               Edges::Padding => at.padding,
               Edges::Margin => at.margin,
               Edges::Inset => at.inset,
               Edges::BorderWidth => at.border_widths,
               Edges::Radius => at.corner_radii,
            };
            let word = if *edges == Edges::Padding { definite(len) } else { word(len) };
            if let (Some(word), Some(&field)) = (word, fields.get(usize::from(*side))) {
               style.length(field, word);
            }
         },
         Prop::Gap(len) => {
            if let Some(word) = definite(len) {
               style.lengths(&at.gap, word);
            }
         },
         Prop::Size(sizes, axis, len) => {
            let [width, height] = match sizes {
               Sizes::Size => at.size,
               Sizes::Min => at.min_size,
               Sizes::Max => at.max_size,
            };
            if let Some(word) = word(len) {
               style.length(if *axis == Axis::Width { width } else { height }, word);
            }
         },
         Prop::Position(placement) => style.set(at.position, u8::from(*placement == Placement::Absolute)),
         Prop::Flex(flex, keyword) => {
            let field = match flex {
               Flex::Direction => at.flex_direction,
               Flex::AlignItems => at.align_items,
               Flex::AlignSelf => at.align_self,
               Flex::JustifyContent => at.justify_content,
            };
            style.set(field, *keyword);
         },
         Prop::Overflow(overflow) => {
            let value = match overflow {
               Overflow::Visible => 0,
               Overflow::Clip => 1,
               Overflow::Hidden => 2,
            };
            style.set(at.overflow_x, value);
            style.set(at.overflow_y, value);
         },
         Prop::Hidden => style.set(at.display, gpui::DISPLAY_NONE),
         Prop::MeasureWidth(number) => {
            if let Some(px) = width
               && let Some(measured) = MEASURED.get(usize::from(*number))
            {
               measured.store((px / zoom).to_bits(), Ordering::Relaxed);
            }
         },
         Prop::Content(_)
         | Prop::FontFamily(_)
         | Prop::FontWeight(_)
         | Prop::FontSize(_)
         | Prop::LineHeight(_) => {},
      }
   }
}

/// A gap or padding, which GPUI holds as a `DefiniteLength`: never `auto`.
fn definite_word(len: Len, zoom: f32, measured: &[f32]) -> Option<u64> {
   length_word(len, zoom, measured).filter(|&word| word != gpui::LENGTH_AUTO)
}

/// Whether `ptr` looks like a boxed `StyleRefinement`: the system allocator
/// says it is a block of that size. That stops most writes through a box read
/// from a field a build moved, not all: a freed block passes, and so can a
/// stray pointer.
fn is_style_box(ptr: *const u8, found: &Found) -> bool {
   let boxed =
      !ptr.is_null() && ptr.addr().is_multiple_of(16) && is_block_of(ptr, found.gpui.style.bytes);
   if !boxed && !ptr.is_null() {
      static TOLD: Once = Once::new();
      TOLD.call_once(|| {
         log::warn!("element rules: a style box at {ptr:p} is not one; such elements are left alone");
      });
   }
   boxed
}

/// `malloc_size` answers with the size class the request was rounded up to.
#[cfg(target_os = "macos")]
fn is_block_of(ptr: *const u8, bytes: usize) -> bool {
   // SAFETY: `malloc_size` answers 0 for a pointer no zone owns, and
   // `malloc_good_size` only rounds.
   unsafe { libc::malloc_size(ptr.cast()) == libc::malloc_good_size(bytes) }
}

#[cfg(not(target_os = "macos"))]
const fn is_block_of(_: *const u8, _: usize) -> bool {
   false
}

/// A length as GPUI's styles encode it, `None` while it is unmeasured.
fn length_word(len: Len, zoom: f32, measured: &[f32]) -> Option<u64> {
   match len.now(zoom, measured)? {
      Len::Px(px) => Some(gpui::gpui_px(px)),
      Len::Fraction(part) => Some(gpui::fraction(part)),
      Len::Auto => Some(gpui::LENGTH_AUTO),
      Len::Dpx(_) | Len::Measured(..) => None,
   }
}

#[cfg(test)]
mod tests {
   use std::{
      cell::Cell,
      sync::PoisonError,
   };

   use phoenix_sigs::locate::gpui_layout::StyleOffsets;
   use phoenix_themes::{
      Color,
      ThemeSpec,
   };

   use super::*;
   use crate::{
      elements::paint::HOOKS,
      mana_theme::tests::TEST_LOCK,
   };

   /// A block is as large as the allocator rounds its size to.
   #[cfg(target_os = "macos")]
   #[test]
   fn a_style_box_is_known_by_the_size_it_was_asked_for() {
      for bytes in [0x280, 0x288, 0x3F0, 0x4D0] {
         // SAFETY: a plain allocation, released below.
         unsafe {
            let block = libc::malloc(bytes).cast::<u8>();
            assert!(is_block_of(block, bytes), "{bytes:#x}");
            assert!(!is_block_of(block, bytes / 2), "{bytes:#x}");
            assert!(!is_block_of(block.add(16), bytes), "{bytes:#x}");
            libc::free(block.cast());
         }
      }
   }

   /// A refinement of 256 bytes, the fields no test writes at its end.
   fn offsets() -> &'static StyleOffsets {
      const ELSEWHERE: usize = 0xF8;
      Box::leak(Box::new(StyleOffsets {
         bytes:           0x100,
         background:      0,
         font_family:     0x48,
         font_weight:     Some(0x60),
         font_size:       0x68,
         line_height:     0x70,
         align_items:     0x78,
         text_color:      ELSEWHERE,
         white_space:     ELSEWHERE,
         font_style:      None,
         underline:       None,
         strikethrough:   None,
         flex_shrink:     ELSEWHERE,
         opacity:         ELSEWHERE,
         border_color:    ELSEWHERE,
         overflow_x:      ELSEWHERE,
         restrict_scroll: None,
         overflow_y:      ELSEWHERE,
         position:        ELSEWHERE,
         flex_wrap:       ELSEWHERE,
         display:         ELSEWHERE,
         flex_direction:  ELSEWHERE,
         align_self:      ELSEWHERE,
         justify_content: ELSEWHERE,
         mouse_cursor:    ELSEWHERE,
         border_widths:   [ELSEWHERE; 4],
         corner_radii:    [ELSEWHERE; 4],
         padding:         [ELSEWHERE; 4],
         margin:          [ELSEWHERE; 4],
         inset:           [ELSEWHERE; 4],
         gap:             [ELSEWHERE; 2],
         size:            [0x80, 0x88],
         min_size:        [ELSEWHERE; 2],
         max_size:        [ELSEWHERE; 2],
      }))
   }

   /// A tint recolors only a solid background Discord set, its alpha times
   /// the tint's, and the later of two tints wins; a flex keyword is written
   /// where the refinement keeps it.
   #[test]
   fn a_container_rule_tints_only_a_solid_background() {
      let at = offsets();
      let mut bytes = [0_u8; 0x100];
      bytes[4] = 2;
      // SAFETY: a buffer of `at.bytes` bytes.
      let style = unsafe { Style::at(bytes.as_mut_ptr(), at) };
      let red = Prop::BackgroundTint(Color::rgba(255, 0, 0, 128));
      let boxed = Boxed::new(style);
      write(&boxed, std::slice::from_ref(&red), 1.0, &[]);
      let style = boxed.style;
      assert_eq!(style.solid(), None, "unset stays unset");
      style.solid_background([0.5, 0.5, 0.5, 0.5]);
      let boxed = Boxed::new(style);
      let center = Prop::Flex(Flex::AlignItems, 4);
      write(&boxed, &[red, center], 1.0, &[]);
      let blue = Color::rgba(0, 0, 255, 64);
      write(&boxed, &[Prop::BackgroundTint(blue)], 1.0, &[]);
      let [hue, saturation, lightness, alpha] = color_to_hsla(blue, None);
      assert_eq!(boxed.style.solid(), Some([hue, saturation, lightness, 0.5 * alpha]));
      assert_eq!(bytes[0x78], 4);
   }

   /// `measure-width` remembers Discord's width, not one an earlier rule wrote,
   /// so a width measured and written on one element does not grow each frame.
   #[test]
   fn a_width_is_measured_as_discord_set_it() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      let css = "#a { width: own+84; }\n#a { measure-width: own; }";
      let rules = ThemeSpec::parse_css(css).elements.dark.rules;
      let width = offsets().size[0];
      MEASURED[0].store(f32::NAN.to_bits(), Ordering::Relaxed);
      let frames = [(); 3].map(|()| {
         let mut bytes = [0_u8; 0x100];
         // SAFETY: a buffer of `offsets().bytes` bytes.
         let style = unsafe { Style::at(bytes.as_mut_ptr(), offsets()) };
         style.length(width, gpui::gpui_px(200.0));
         let boxed = Boxed::new(style);
         for rule in &rules {
            write(&boxed, &rule.props, 2.0, &measured());
         }
         boxed.style.read_px(width)
      });
      MEASURED[0].store(f32::NAN.to_bits(), Ordering::Relaxed);
      assert_eq!(frames, [Some(200.0), Some(368.0), Some(368.0)]);
   }

   /// With nothing in effect, a hook calls its original once with every
   /// register the caller filled, answers what it answered, and keeps no
   /// frame, even inside one.
   #[test]
   fn a_hook_with_no_rules_passes_every_register_on() {
      thread_local! {
         static CALLS: Cell<Vec<Call>> = const { Cell::new(Vec::new()) };
      }
      unsafe fn note(call: Call) -> usize {
         let mut calls = CALLS.take();
         calls.push(call);
         CALLS.set(calls);
         7
      }
      let original = hook!("original", note).detour;
      let size = phoenix_sigs::layout::ANY_ELEMENT;
      let list = [0x1000, 0x1000 + 2 * size, 0x30, 0x40];
      let list = list.as_ptr() as usize;
      let passed = Call {
         x: [1, list, 3, 4, 5, 6, 7, 8],
         d: [9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0],
      };
      FRAMES.set(vec![Frame::default()]);
      for hook in [&DIV, &CHILDREN].into_iter().chain(&HOOKS) {
         let _ = hook.original.set(original);
         // SAFETY: the test's own original, which reads nothing.
         let answer = unsafe {
            (hook.detour)(1, list, 3, 4, 5, 6, 7, 8, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0)
         };
         assert_eq!((answer, CALLS.take()), (7, vec![passed]), "{}", hook.what);
         assert_eq!(FRAMES.with_borrow(Vec::len), 1, "{}", hook.what);
      }
      FRAMES.take();
   }
}

//! Container rules, written into each `Div`'s style as its layout begins,
//! and the children's layout, which gives each child its place. `svg` rules
//! are written into an `Svg`'s style as its layout begins, and `node` rules
//! into the finished style any other element hands the layout engine, each
//! while a `Div` lays it out as one of its children.

use std::{
   cell::{
      Cell,
      LazyCell,
   },
   sync::{
      Once,
      atomic::Ordering,
   },
};

use phoenix_sigs::locate::elements::NodeStyle;
use phoenix_themes::elements::{
   Sheet,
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
   selector::{
      Level,
      Target,
   },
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
pub static NODE: Hook = hook!("layout request", request_layout);
pub static SVG: Hook = hook!("svg layout", lay_out_svg);

thread_local! {
   /// The window the outermost `Div` on this thread is being laid out in, 0
   /// between layouts.
   static WINDOW: Cell<usize> = const { Cell::new(0) };
}

/// `Option<ElementId>`'s `None`.
const NO_ID: u8 = 0xFF;

/// `(engine, &mut Style, children, count)`, the rem size and scale in float
/// registers.
///
/// # Safety
/// `call` is Discord's, of the layout engine's entry.
unsafe fn request_layout(call: Call) -> usize {
   // SAFETY: the style the engine is handed, `&mut Style`.
   guard("styling a layout node", || unsafe { style_node(call.x[1]) });
   // SAFETY: the caller's call.
   unsafe { NODE.pass(&call) }
}

/// `(window, global_id, app, svg)`.
///
/// # Safety
/// `call` is Discord's, of `Svg`'s layout.
unsafe fn lay_out_svg(call: Call) -> usize {
   // SAFETY: the window and the `Svg` being laid out.
   guard("styling an svg", || unsafe { style_svg(call.x[0], call.x[3]) });
   // SAFETY: the caller's call.
   unsafe { SVG.pass(&call) }
}

/// Writes the `svg` rules that match an `Svg` into its base style.
///
/// # Safety
/// `window` is the window laying out `svg`.
unsafe fn style_svg(window: usize, svg: usize) {
   let wanted = |sheet: &Sheet| sheet.index.any_ending_in(Target::Svg);
   let (Some(sheet), Some(found)) = (sheet(wanted), FOUND.get()) else {
      return;
   };
   // SAFETY: the caller's window.
   let Some(stack) = (unsafe { found.stack(window) }).filter(|_| svg != 0) else {
      return;
   };
   let base = LazyCell::new(|| {
      // SAFETY: the `Svg`'s boxed base style, where `svg_layout` found it.
      let boxed =
         unsafe { (svg as *const u8).add(found.svg.style_box).cast::<*mut u8>().read_unaligned() };
      // SAFETY: as read there.
      unsafe { Boxed::open(boxed, found) }
   });
   let (zoom, measured) = (zoom(), measured());
   leaf(&sheet, stack, Target::Svg, |rule| {
      if let Some(base) = &*base {
         write(base, &rule.props, zoom, &measured);
      }
   });
}

/// Runs `apply` for each rule of `sheet` ending in `target` that matches a
/// leaf a `Div` is laying out as one of its children: its path is the `Div`'s,
/// then any names pushed since, then the leaf at that child's place.
fn leaf(sheet: &Sheet, stack: Stack<'_>, target: Target, apply: impl FnMut(&Rule)) {
   let _ = FRAMES.try_with(|frames| {
      let frames = frames.borrow();
      let parent = frames.last().filter(|parent| parent.child.is_some())?;
      let pushed = || stack.names(parent.id_len.min(stack.len()));
      let mut names = parent.names;
      pushed().for_each(|name| names.insert_name(name));
      let mut rules = sheet
         .index
         .ending_in(target)
         .map(|number| &sheet.rules[number as usize])
         .filter(|rule| names.contains(&rule.required))
         .peekable();
      rules.peek()?;
      let mut levels = [Level::EMPTY; DEEPEST];
      let mut count = path::read(&frames, stack, &mut levels)?;
      for (name, target) in pushed().map(|name| (name, Target::Div)).chain([(&[][..], target)]) {
         *levels.get_mut(count)? = Level {
            name,
            place: parent.child,
            target,
            container: false,
         };
         count += 1;
      }
      rules.filter(|rule| rule.selector.matches(&levels[..count])).for_each(apply);
      Some(())
   });
}

/// Writes the `node` rules that match a box a `Div` is laying out as one of
/// its children into the full `Style` it hands the layout engine.
///
/// # Safety
/// `style` is the full `Style` being handed to the layout engine.
unsafe fn style_node(style: usize) {
   let wanted = |sheet: &Sheet| sheet.index.any_ending_in(Target::Node);
   let (Some(sheet), Some(found)) = (sheet(wanted), FOUND.get()) else {
      return;
   };
   // SAFETY: the window this thread lays out, 0 for none.
   let stack = unsafe { found.stack(WINDOW.try_with(Cell::get).unwrap_or(0)) };
   let Some(stack) = stack.filter(|_| style != 0) else {
      return;
   };
   let (zoom, measured) = (zoom(), measured());
   leaf(&sheet, stack, Target::Node, |rule| {
      write_node(style as *mut u8, &found.nodes.style, &rule.props, zoom, &measured);
   });
}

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
         if self.0 == 0 {
            let _ = WINDOW.try_with(|cell| cell.set(0));
         }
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
      let _ = WINDOW.try_with(|cell| cell.set(window));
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

/// Writes the `node` declarations of `props` into a full `Style`, whose
/// lengths are definite where a refinement's are, and which holds nothing
/// else a `node` rule sets.
fn write_node(style: *mut u8, at: &NodeStyle, props: &[Prop], zoom: f32, measured: &[f32]) {
   // SAFETY: the caller's `Style`, whose fields `at` holds.
   let put = |field: usize, word: u64| unsafe { style.add(field).cast::<u64>().write_unaligned(word) };
   for prop in props {
      match prop {
         Prop::Edge(edges, side, len) => {
            let (fields, word) = match edges {
               Edges::Padding => (at.padding, definite_word(*len, zoom, measured)),
               Edges::Margin => (at.margin, length_word(*len, zoom, measured)),
               Edges::Inset => (at.inset, length_word(*len, zoom, measured)),
               Edges::BorderWidth | Edges::Radius => continue,
            };
            if let (Some(word), Some(&field)) = (word, fields.get(usize::from(*side))) {
               put(field, word);
            }
         },
         Prop::Gap(len) => {
            if let Some(word) = definite_word(*len, zoom, measured) {
               at.gap.iter().for_each(|&field| put(field, word));
            }
         },
         Prop::Size(sizes, axis, len) => {
            let [width, height] = match sizes {
               Sizes::Size => at.size,
               Sizes::Min => at.min_size,
               Sizes::Max => at.max_size,
            };
            if let Some(word) = length_word(*len, zoom, measured) {
               put(if *axis == Axis::Width { width } else { height }, word);
            }
         },
         // SAFETY: as `put`, one byte.
         Prop::Position(placement) => unsafe {
            style.add(at.position).write(u8::from(*placement == Placement::Absolute));
         },
         // SAFETY: as `put`, one byte.
         Prop::Hidden => unsafe { style.add(at.display).write(gpui::DISPLAY_NONE) },
         _ => {},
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
/// stray pointer. Under a preloaded allocator no box does on Linux, so rules
/// that write a style do nothing there.
fn is_style_box(ptr: *const u8, found: &Found) -> bool {
   let boxed =
      !ptr.is_null() && ptr.addr().is_multiple_of(16) && is_block_of(ptr, found.gpui.style.bytes);
   if !boxed && !ptr.is_null() {
      static TOLD: Once = Once::new();
      TOLD.call_once(|| {
         log::warn!(
            "element rules: the system allocator knows no style box at {ptr:p}, so rules that \
             write to one like it do nothing (under a preloaded allocator, all of them)"
         );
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

/// Discord's Rust heap on Linux is glibc's, which keeps a block's size, three
/// flag bits low, in the word before it: the request plus that word, rounded
/// to 16, or up to one minimum block more when glibc kept a remainder too
/// small to split. `ptr` may be no box at all, so the word is read without
/// faulting.
#[cfg(target_os = "linux")]
fn is_block_of(ptr: *const u8, bytes: usize) -> bool {
   const FLAGS: usize = 0b111;
   const MMAPPED: usize = 0b010;
   const MIN: usize = 32;
   let mut header = 0usize;
   let word = size_of::<usize>();
   let local = libc::iovec {
      iov_base: (&raw mut header).cast(),
      iov_len:  word,
   };
   let remote = libc::iovec {
      iov_base: ptr.wrapping_sub(word).cast_mut().cast(),
      iov_len:  word,
   };
   // SAFETY: reads this process's memory into `header`; a word that is not
   // mapped fails with `EFAULT`.
   let read = unsafe {
      libc::process_vm_readv(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0)
   };
   let fits = (bytes + word).next_multiple_of(16).max(MIN);
   read == word.cast_signed()
      && header & MMAPPED == 0
      && (fits..fits + MIN).contains(&(header & !FLAGS))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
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
      rc::Rc,
      sync::{
         Arc,
         PoisonError,
      },
   };

   use phoenix_sigs::locate::gpui_layout::StyleOffsets;
   use phoenix_themes::{
      Color,
      ThemeMode,
      ThemeSpec,
      elements::selector::NameSet,
   };

   use super::*;
   use crate::{
      elements::{
         IN_EFFECT,
         InEffect,
         paint::HOOKS,
         path::tests::{
            READS,
            stack,
         },
      },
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

   /// A block glibc handed out of a refinement's size is one; a small number
   /// and a pointer whose word before it is on a page not mapped are not, and
   /// reading them does not fault.
   #[cfg(target_os = "linux")]
   #[test]
   fn only_a_heap_block_of_the_size_is_a_style_box() {
      const BYTES: usize = 0x280;
      // SAFETY: plain allocation and mapping calls; each is released below.
      unsafe {
         let block = libc::malloc(BYTES).cast::<u8>();
         assert!(is_block_of(block, BYTES));
         assert!(!is_block_of(block, BYTES / 2));
         libc::free(block.cast());
         assert!(!is_block_of(0x10 as *const u8, BYTES));
         let page = 4096;
         let pages = libc::mmap(
            std::ptr::null_mut(),
            2 * page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
         );
         assert_ne!(pages, libc::MAP_FAILED);
         libc::munmap(pages, page);
         assert!(!is_block_of(pages.cast::<u8>().add(page), BYTES));
         libc::munmap(pages.cast::<u8>().add(page).cast(), page);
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
      for hook in [&DIV, &CHILDREN, &NODE, &SVG].into_iter().chain(&HOOKS) {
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

   /// An unnamed `Div` is a level of a leaf's path in a sheet without
   /// container rules too.
   #[test]
   fn a_node_is_below_every_div_though_no_rule_styles_one() {
      let css = "#list > node { gap: 1px; }\n#list > div > node { gap: 2px; }";
      let elements = Arc::new(ThemeSpec::parse_css(css).elements);
      IN_EFFECT.set(Some(Rc::new(InEffect {
         elements,
         mode: ThemeMode::Dark,
         generation: 1,
      })));
      let bytes = stack(&[Some("list")]);
      let stack = Stack::new(&bytes);
      let frame = Frame {
         child: Some((1, 1)),
         ..Frame::default()
      };
      FRAMES.set(vec![frame; 2]);
      container(stack, 0, true, |_| {});
      container(stack, 1, false, |_| {});
      let sheet = IN_EFFECT.take().expect("sheet");
      let mut applied = Vec::new();
      leaf(&sheet, stack, Target::Node, |rule| applied.extend(rule.props.iter().cloned()));
      FRAMES.take();
      assert_eq!(applied, [Prop::Gap(Len::Px(2.0))]);
   }

   /// A leaf's path is read only once a rule's names are all on it.
   #[test]
   fn a_leafs_path_waits_for_a_rule_whose_names_match() {
      let css = "#list > node { gap: 1px; }";
      let sheet = ThemeSpec::parse_css(css).elements.dark;
      let applied = |name| {
         let bytes = stack(&[Some(name)]);
         let stack = Stack::new(&bytes);
         let mut names = NameSet::default();
         stack.names(0).for_each(|name| names.insert_name(name));
         let frame = Frame {
            id_len: 1,
            named: true,
            child: Some((1, 1)),
            names,
            ..Frame::default()
         };
         FRAMES.set(vec![frame]);
         READS.set(0);
         let mut applied = 0;
         leaf(&sheet, stack, Target::Node, |_| applied += 1);
         FRAMES.take();
         (READS.get(), applied)
      };
      assert_eq!(applied("other"), (0, 0));
      assert_eq!(applied("list"), (1, 1));
   }

   /// A `node` rule writes only what a full `Style` holds: no `auto` gap or
   /// padding, which GPUI holds as definite lengths, and nothing a node has
   /// no field for.
   #[test]
   fn a_node_rule_writes_only_what_a_style_holds() {
      let at = NodeStyle {
         display:  0,
         position: 1,
         padding:  [8, 16, 24, 32],
         margin:   [40, 48, 56, 64],
         inset:    [72, 80, 88, 96],
         gap:      [104, 112],
         size:     [120, 128],
         min_size: [136, 144],
         max_size: [152, 160],
      };
      let mut style = [0xAA_u8; 168];
      let unwritten = [
         Prop::Gap(Len::Auto),
         Prop::Edge(Edges::Padding, 0, Len::Auto),
         Prop::Opacity(0.5),
         Prop::Edge(Edges::Radius, 0, Len::Px(4.0)),
      ];
      write_node(style.as_mut_ptr(), &at, &unwritten, 1.0, &[]);
      assert_eq!(style, [0xAA; 168]);
      write_node(style.as_mut_ptr(), &at, &[Prop::Gap(Len::Px(4.0))], 1.0, &[]);
      assert_eq!(style[104..112], gpui::gpui_px(4.0).to_ne_bytes());
   }
}

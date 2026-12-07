//! An element's path: the names on the window's ID stack, with a level for
//! each container being laid out that has no name of its own.

use std::{
   cell::RefCell,
   slice,
};

use phoenix_sigs::locate::elements::IdStack;
use phoenix_themes::elements::selector::{
   Level,
   NameSet,
};

use phoenix_hook::image::Image;

use crate::gpui::SharedString;

/// The longest name read.
const LONGEST: usize = 512;

/// Where an `ElementId` holds a name, and where a static name can be.
#[derive(Clone, Copy)]
pub struct Names {
   /// The tag and the name's place of `ElementId::Name(SharedString)`,
   /// pinned, and of `ElementId::NamedInteger(SharedString, u64)`, which
   /// Sunbird's scale fade locator decodes.
   variants: [(u8, usize); 2],
   /// Discord's image, where a `&'static str` lies.
   image:    (usize, usize),
}

impl Names {
   pub fn new(named_integer: (u8, usize), image: &Image<'_>) -> Self {
      let ends = image.segments.iter().map(|segment| (segment.addr, segment.addr + segment.bytes.len()));
      let image = ends.reduce(|(start, end), (from, to)| (start.min(from), end.max(to))).unwrap_or_default();
      Self {
         variants: [(2, 8), named_integer],
         image,
      }
   }
}

/// The window's ID stack, its entries' bytes.
#[derive(Clone, Copy)]
pub struct Stack<'a> {
   bytes: &'a [u8],
   entry: usize,
   names: &'a Names,
}

impl<'a> Stack<'a> {
   /// The ID stack of `window`, laid out as `at` says.
   ///
   /// # Safety
   /// `window` is the live `Window` Discord is laying out or painting in.
   pub unsafe fn of(window: *const u8, at: &IdStack, names: &'a Names) -> Option<Self> {
      // SAFETY: the caller's live window, `at` decoded from the code that
      // pushes and pops this stack.
      unsafe {
         let capacity = window.add(at.capacity).cast::<usize>().read_unaligned();
         let (data, len) = if capacity > at.inline {
            let heap = window.add(at.data).cast::<[usize; 2]>().read_unaligned();
            (heap[0] as *const u8, heap[1])
         } else {
            (window.add(at.data), capacity)
         };
         (!data.is_null() && len <= 256).then(|| {
            Self {
               bytes: slice::from_raw_parts(data, len * at.entry),
               entry: at.entry,
               names,
            }
         })
      }
   }

   pub const fn bytes(&self) -> &'a [u8] {
      self.bytes
   }

   /// The bytes of one entry.
   pub const fn entry(&self) -> usize {
      self.entry
   }

   pub const fn len(&self) -> usize {
      self.bytes.len() / self.entry
   }

   /// The name of entry `index`, if it has one: a `SharedString` whose tag,
   /// length and place make sense, else none.
   pub fn name(&self, index: usize) -> Option<&'a [u8]> {
      let entry = self.bytes.get(index * self.entry..(index + 1) * self.entry)?;
      let (_, at) = self.names.variants.into_iter().find(|&(tag, at)| {
         entry[0] == tag && at + size_of::<SharedString>() <= entry.len()
      })?;
      let word = |offset: usize| {
         let bytes = entry[at + offset..at + offset + 8].try_into().unwrap_or_default();
         usize::from_ne_bytes(bytes)
      };
      let (start, end) = self.names.image;
      let (ptr, len) = match entry[at] {
         SharedString::STATIC if (start..end).contains(&word(8)) => (word(8) as *const u8, word(16)),
         SharedString::ARC if word(8) % 8 == 0 => ((word(8) as *const u8).wrapping_add(16), word(16)),
         len @ 0..SharedString::STATIC => (entry[at + 1..].as_ptr(), usize::from(len)),
         _ => return None,
      };
      // SAFETY: the `SharedString`'s own bytes, which live as long as its
      // entry is on the stack: a static name's in Discord's image, an `Arc`'s
      // after its counts, an inline one's in the entry.
      (!ptr.is_null() && (1..=LONGEST).contains(&len) && (entry[at] != SharedString::STATIC || ptr as usize + len <= end))
         .then(|| unsafe { slice::from_raw_parts(ptr, len) })
   }

   pub fn names(&self, from: usize) -> impl Iterator<Item = &'a [u8]> + '_ {
      (from..self.len()).filter_map(|index| self.name(index))
   }
}

/// One container whose layout is under way on this thread.
#[derive(Clone, Copy, Default)]
pub struct Frame {
   /// The stack's length with this container's own entries on it.
   pub id_len: usize,
   /// Its own ID has a name, the last entry.
   pub named:  bool,
   /// Its place among its parent's children, and their number.
   pub place:  Option<(u32, u32)>,
   /// Which of its own children is being laid out.
   pub child:  Option<(u32, u32)>,
   /// Every name on its path.
   pub names:  NameSet,
}

/// The deepest path read.
pub const DEEPEST: usize = 128;

thread_local! {
   /// The containers being laid out, outermost first: the chain of ancestors
   /// back to where this layout pass began.
   pub static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// The path of the container whose frame is the last of `frames`: the names
/// each frame's entries cover, a level for a frame without one, each at the
/// frame's place. `None` if it is deeper than [`DEEPEST`].
pub fn read<'a>(
   frames: &[Frame],
   stack: Stack<'a>,
   levels: &mut [Level<'a>; DEEPEST],
) -> Option<usize> {
   #[cfg(test)]
   tests::READS.set(tests::READS.get() + 1);
   let (mut count, mut start) = (0, 0);
   for frame in frames {
      let end = frame.id_len.clamp(start, stack.len());
      let own = frame.named.then(|| end.checked_sub(1)).flatten();
      let named = (start..end).filter_map(|index| Some((stack.name(index)?, Some(index) == own)));
      let unnamed = (!frame.named && frame.id_len != 0).then_some((&[][..], true));
      for (name, container) in named.chain(unnamed) {
         *levels.get_mut(count)? = Level {
            name,
            place: frame.place,
            container,
            ..Level::EMPTY
         };
         count += 1;
      }
      start = end;
   }
   Some(count)
}

#[cfg(test)]
pub mod tests {
   use std::cell::Cell;

   use super::*;

   thread_local! {
      /// Counts the paths read.
      pub static READS: Cell<usize> = const { Cell::new(0) };
   }

   pub const ENTRY: usize = 40;

   pub const NAMES: Names = Names {
      variants: [(2, 8), (5, 16)],
      image:    (0, usize::MAX),
   };

   impl<'a> Stack<'a> {
      pub const fn new(bytes: &'a [u8]) -> Self {
         Self {
            bytes,
            entry: ENTRY,
            names: &NAMES,
         }
      }
   }

   /// An ID stack of these entries, `None` for an ID without a name.
   pub fn stack(names: &[Option<&'static str>]) -> Vec<u8> {
      let mut bytes = vec![0u8; names.len() * ENTRY];
      for (entry, name) in bytes.chunks_mut(ENTRY).zip(names) {
         let Some(name) = name else {
            entry[0] = 1;
            continue;
         };
         entry[0] = 2;
         let string = SharedString::from_static(name);
         entry[8] = string.tag;
         entry[16..24].copy_from_slice(&(string.ptr as usize).to_ne_bytes());
         entry[24..32].copy_from_slice(&string.len.to_ne_bytes());
      }
      bytes
   }

   #[test]
   fn a_path_has_the_names_and_a_level_for_each_unnamed_container() {
      let bytes = stack(&[Some("app"), Some("mana::Avatar"), Some("face"), None]);
      let stack = Stack::new(&bytes);
      let frames = [
         Frame {
            id_len: 1,
            named: true,
            ..Frame::default()
         },
         Frame {
            id_len: 1,
            place: Some((2, 3)),
            ..Frame::default()
         },
         Frame {
            id_len: 3,
            named: true,
            place: Some((1, 1)),
            ..Frame::default()
         },
      ];
      let mut levels = [Level::EMPTY; DEEPEST];
      let count = read(&frames, stack, &mut levels).expect("path");
      let names = levels[..count]
         .iter()
         .map(|level| (String::from_utf8_lossy(level.name).into_owned(), level.container))
         .collect::<Vec<_>>();
      assert_eq!(names, [
         ("app".to_owned(), true),
         (String::new(), true),
         ("mana::Avatar".to_owned(), false),
         ("face".to_owned(), true),
      ]);
      assert_eq!(levels[1].place, Some((2, 3)));
      assert_eq!(stack.name(3), None, "an ID without a name");
   }
}

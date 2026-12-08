//! Where a function's pointers lead: each register's value told by where it
//! was loaded from, starting at an argument, through spills, joins and loops.

use std::collections::{
   BTreeMap,
   HashMap,
};

use crate::{
   index::{
      Index,
      Native,
      Op,
      Reg,
      Step,
      flow,
   },
   locate::{
      paint::{
         Float,
         float,
      },
      selectable,
   },
};

/// So many bytes past what the value numbered `of` points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
   pub of:     usize,
   pub offset: isize,
}

/// The stack pointer at entry. The arguments follow it.
const STACK: usize = 0;
const ARGS: usize = 8;
/// Where the float registers start among a [`State`]'s.
const FLOATS: usize = 32;

type Regs = [Option<At>; 2 * FLOATS];

/// What the registers and the stack hold.
#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
   regs:  Regs,
   slots: BTreeMap<isize, At>,
}

#[derive(Clone, Copy, Debug)]
pub struct Read {
   pub at:    At,
   pub size:  isize,
   pub float: bool,
}

/// A direct call and its first integer and float arguments.
#[derive(Clone, Copy, Debug)]
pub struct Call {
   pub callee: usize,
   pub ints:   [Option<At>; 4],
   pub floats: [Option<At>; 4],
}

/// Each value is the stack, an argument, or what was loaded from one place.
#[derive(Debug, Default)]
pub struct Trace {
   /// The place each value was loaded from.
   pub from:    Vec<Option<At>>,
   /// By how much loops move each pointer, zero for one they leave alone. Its
   /// offsets are those into one element of the list it walks.
   pub strides: Vec<isize>,
   pub reads:   Vec<Read>,
   pub calls:   Vec<Call>,
   incoming:    HashMap<usize, State>,
   /// Whether the last walk met a pointer loops move as it did not know.
   moved:       bool,
   settled:     bool,
}

impl Trace {
   /// Walks `steps` until no join learns anything. Two offsets of one pointer
   /// meeting are a loop over a list, and start the walk again.
   pub fn of(ix: &Index<'_>, steps: &[Step]) -> Self {
      let mut trace = Self {
         from: vec![None; 1 + ARGS],
         strides: vec![0; 1 + ARGS],
         ..Self::default()
      };
      while !trace.settled {
         trace.settled = true;
         trace.reads.clear();
         trace.calls.clear();
         trace.walk(ix, steps);
         if std::mem::take(&mut trace.moved) {
            trace.incoming.clear();
         }
      }
      trace
   }

   /// Where `value` was loaded from, if it is just what was there.
   pub fn field(&self, value: Option<At>) -> Option<At> {
      value
         .filter(|value| value.offset == 0)
         .and_then(|value| self.from[value.of])
   }

   /// The offsets at which `size` bytes are read through value `of`, as floats
   /// or not. Floats read together are told apart.
   pub fn fields(&self, of: usize, size: isize, float: bool) -> Vec<isize> {
      let mut offsets = self
         .reads
         .iter()
         .filter(|read| read.at.of == of && read.float == float)
         .filter(|read| read.size == size || float && read.size % size == 0)
         .flat_map(|read| (0..read.size / size).map(move |at| read.at.offset + at * size))
         .collect::<Vec<_>>();
      offsets.sort_unstable();
      offsets.dedup();
      offsets
   }

   fn walk(&mut self, ix: &Index<'_>, steps: &[Step]) {
      let isa = ix.isa;
      let mut entry = State {
         regs:  [None; 2 * FLOATS],
         slots: BTreeMap::new(),
      };
      entry.regs[usize::from(isa.sp())] = Some(At {
         of:     STACK,
         offset: 0,
      });
      for (index, reg) in (0..ARGS).filter_map(|index| Some((index, isa.arg(index)?))) {
         entry.regs[usize::from(reg)] = Some(At {
            of:     1 + index,
            offset: 0,
         });
      }
      let mut state = Some(entry);
      for step in steps {
         if let Some(mut joined) = self.incoming.remove(&step.at) {
            if let Some(state) = &state {
               self.meet(&mut joined, state);
            }
            self.incoming.insert(step.at, joined.clone());
            state = Some(joined);
         }
         let Some(now) = &mut state else {
            continue;
         };
         self.step(ix, step, now);
         if let Op::Branch(target) | Op::Jump(target) = step.op {
            let mut joined = self.incoming.remove(&target).unwrap_or_else(|| {
               self.settled = false;
               now.clone()
            });
            self.meet(&mut joined, now);
            self.incoming.insert(target, joined);
         }
         if matches!(step.op, Op::Jump(_) | Op::Ret) || flow::jumps_away(step) {
            state = None;
         }
      }
   }

   /// Leaves in `into` what `other` agrees on.
   fn meet(&mut self, into: &mut State, other: &State) {
      let mut agree = |mine: At, theirs: Option<At>| {
         if let Some(theirs) = theirs
            && theirs != mine
            && theirs.of == mine.of
            && mine.of != STACK
         {
            let stride = gcd(self.strides[mine.of], mine.offset - theirs.offset);
            self.moved |= stride != self.strides[mine.of];
            self.strides[mine.of] = stride;
         }
         let agrees = theirs == Some(mine);
         self.settled &= agrees;
         agrees
      };
      for (mine, &theirs) in into.regs.iter_mut().zip(&other.regs) {
         *mine = mine.filter(|&mine| agree(mine, theirs));
      }
      into
         .slots
         .retain(|slot, mine| agree(*mine, other.slots.get(slot).copied()));
   }

   /// `by` bytes past `at`, within one element of a list.
   fn past(&self, at: At, by: isize) -> At {
      let offset = at.offset + by;
      At {
         of:     at.of,
         offset: offset
            .checked_rem_euclid(self.strides[at.of])
            .unwrap_or(offset),
      }
   }

   /// The value loaded from `at`, which is not on the stack.
   fn loaded(&mut self, at: At, size: isize, float: bool) -> At {
      self.reads.push(Read { at, size, float });
      let of = self
         .from
         .iter()
         .position(|&from| from == Some(at))
         .unwrap_or_else(|| {
            self.from.push(Some(at));
            self.strides.push(0);
            self.from.len() - 1
         });
      At { of, offset: 0 }
   }

   fn step(&mut self, ix: &Index<'_>, step: &Step, state: &mut State) {
      let before = state.regs;
      let of = |reg: Reg| before[usize::from(reg)];
      for (reg, value) in state.regs[..FLOATS].iter_mut().enumerate() {
         *value = value.filter(|_| step.writes & 1 << reg == 0);
      }
      let float = float(ix, step);
      for access in accessed(ix, step, float.as_ref()) {
         let at = of(access.base).map(|base| self.past(base, access.offset));
         let on_stack = at.filter(|at| at.of == STACK).map(|at| at.offset);
         if access.write {
            if let Some(slot) = on_stack {
               state
                  .slots
                  .retain(|&at, _| at + 8 <= slot || slot + access.size <= at);
               let value = access.reg.and_then(|reg| before[reg]);
               state.slots.extend(value.map(|value| (slot, value)));
            }
            continue;
         }
         let value = on_stack.map_or_else(
            || at.map(|at| self.loaded(at, access.size, access.float)),
            |slot| state.slots.get(&slot).copied(),
         );
         if let Some(reg) = access.reg {
            state.regs[reg] = value;
         }
      }
      match step.op {
         Op::Move { dst, src } => state.regs[usize::from(dst)] = of(src),
         Op::Offset { reg, base, offset } => {
            state.regs[usize::from(reg)] = of(base).map(|base| self.past(base, offset));
         },
         Op::Call(callee) => {
            self.calls.push(Call {
               callee,
               ints: std::array::from_fn(|index| of(ix.isa.arg(index)?)),
               floats: std::array::from_fn(|index| before[FLOATS + index]),
            });
         },
         _ => {},
      }
      match float {
         Some(Float::Copy { dst, src }) => {
            state.regs[FLOATS + usize::from(dst)] = before[FLOATS + usize::from(src)];
         },
         Some(
            Float::Zero(dst) | Float::Write(dst) | Float::Add { dst, .. } | Float::Mul { dst, .. },
         ) => state.regs[FLOATS + usize::from(dst)] = None,
         _ => {},
      }
      if let Some((reg, by)) = step.writeback {
         state.regs[usize::from(reg)] = of(reg).map(|at| self.past(at, by));
      }
      if flow::calls(step) {
         for (reg, value) in state.regs.iter_mut().enumerate() {
            *value = value.filter(|_| reg < FLOATS && ix.isa.caller_saved() & 1 << reg == 0);
         }
      }
   }
}

const fn gcd(a: isize, b: isize) -> isize {
   if b == 0 { a.abs() } else { gcd(b, a % b) }
}

/// Memory a step reads or writes, and the register it goes to or comes from.
struct Access {
   reg:    Option<usize>,
   base:   Reg,
   offset: isize,
   size:   isize,
   float:  bool,
   write:  bool,
}

fn accessed(ix: &Index<'_>, step: &Step, float: Option<&Float>) -> Vec<Access> {
   if matches!(step.native, Native::X86(_)) {
      let reg = match (step.op, float) {
         (_, Some(Float::Load(load))) => Some(FLOATS + usize::from(load.regs[0])),
         (_, Some(&Float::Spill { reg, .. })) => Some(FLOATS + usize::from(reg)),
         (Op::Load { reg, .. }, _) => Some(reg.into()),
         (op, _) => op.stored_reg().map(|(reg, ..)| reg.into()),
      };
      let at = |access: selectable::Access| {
         Access {
            reg,
            base: access.base,
            offset: access.offset,
            size: access.size.cast_signed(),
            float: float.is_some(),
            write: access.write,
         }
      };
      return selectable::accesses(ix, step).into_iter().map(at).collect();
   }
   let (first, second, base, offset, size, write) = match step.op {
      Op::Load {
         reg,
         base,
         offset,
         size,
      }
      | Op::VecLoad {
         reg,
         base,
         offset,
         size,
      } => (Some(reg), None, base, offset, size, false),
      Op::LoadPair {
         regs,
         base,
         offset,
         size,
      }
      | Op::VecLoadPair {
         regs,
         base,
         offset,
         size,
      } => (Some(regs[0]), Some(regs[1]), base, offset, size, false),
      Op::StorePair {
         values,
         base,
         offset,
         size,
      }
      | Op::VecStorePair {
         values,
         base,
         offset,
         size,
      } => (Some(values[0]), Some(values[1]), base, offset, size, true),
      Op::VecStore {
         value,
         base,
         offset,
         size,
      } => (Some(value), None, base, offset, size, true),
      Op::Store {
         base, offset, size, ..
      } => {
         (
            step.op.stored_reg().map(|(reg, ..)| reg),
            None,
            base,
            offset,
            size,
            true,
         )
      },
      _ => return Vec::new(),
   };
   let vector = matches!(
      step.op,
      Op::VecLoad { .. } | Op::VecLoadPair { .. } | Op::VecStore { .. } | Op::VecStorePair { .. }
   );
   let at = |reg: Option<Reg>, past| {
      Access {
         reg: reg.map(|reg| usize::from(reg) + if vector { FLOATS } else { 0 }),
         base,
         offset: offset + past,
         size: size.into(),
         float: vector,
         write,
      }
   };
   let second = second.map(|reg| at(Some(reg), size.into()));
   std::iter::once(at(first, 0)).chain(second).collect()
}

#[cfg(test)]
mod tests {
   use phoenix_hook::image::Format;

   use super::{
      At,
      Trace,
   };
   use crate::{
      index::{
         Index,
         Isa,
         op,
      },
      locate::elements::tests::{
         BASE,
         image,
      },
   };

   fn trace(format: Format, isa: Isa, code: Vec<u8>) -> Trace {
      let end = BASE + code.len();
      let image = image(format, code);
      let steps = op::decode(&image, isa, BASE, end);
      Trace::of(&Index::new(&image, isa), &steps)
   }

   #[test]
   fn a_list_is_walked_through_the_stack_to_a_call() {
      // ldr x1, [x0, #8]; str x1, [sp, #16];
      // loop: ldr x2, [sp, #16]; ldr x3, [x2, #24]; ldr s0, [x2, #4];
      // add x2, x2, #32; str x2, [sp, #16]; cbnz x3, loop;
      // mov x1, x3; bl .; ret
      const CODE: [u32; 11] = [
         0xF940_0401,
         0xF900_0BE1,
         0xF940_0BE2,
         0xF940_0C43,
         0xBD40_0440,
         0x9100_8042,
         0xF900_0BE2,
         0xB5FF_FF63,
         0xAA03_03E1,
         0x9400_0000,
         0xD65F_03C0,
      ];
      let code = CODE.iter().flat_map(|word| word.to_le_bytes()).collect();
      let trace = trace(Format::MachO, Isa::Aarch64, code);
      let [call] = trace.calls[..] else {
         panic!("{:?}", trace.calls);
      };
      let font = trace.field(call.ints[1]).expect("loaded");
      let size = trace.field(call.floats[0]).expect("loaded");
      assert_eq!((font.offset, size), (24, At { offset: 4, ..font }));
      assert_eq!(
         trace.from[font.of],
         Some(At {
            of:     1,
            offset: 8,
         })
      );
      assert_eq!(trace.strides[font.of], 32);
      assert_eq!(trace.fields(font.of, 4, true), [4]);
   }

   #[test]
   fn a_list_is_walked_in_system_v_code() {
      // mov rax, [rdi + 8];
      // loop: mov [rsp - 16], rax; movss xmm0, [rax + 4]; mov rax, [rsp - 16];
      // add rax, 24; cmp byte ptr [rax - 4], 0; jne loop; ret
      let code = vec![
         0x48, 0x8B, 0x47, 0x08, 0x48, 0x89, 0x44, 0x24, 0xF0, 0xF3, 0x0F, 0x10, 0x40, 0x04, 0x48,
         0x8B, 0x44, 0x24, 0xF0, 0x48, 0x83, 0xC0, 0x18, 0x80, 0x78, 0xFC, 0x00, 0x75, 0xE7, 0xC3,
      ];
      let trace = trace(Format::Elf, Isa::X86_64 { win64: false }, code);
      let list = Some(At {
         of:     1,
         offset: 8,
      });
      let of = trace
         .from
         .iter()
         .position(|&from| from == list)
         .expect("loaded");
      assert_eq!(trace.strides[of], 24);
      assert_eq!(trace.fields(of, 4, true), [4]);
      assert_eq!(trace.fields(of, 1, false), [20]);
   }
}

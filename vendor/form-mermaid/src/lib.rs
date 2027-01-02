//! Offline execution of the single, checked Form DiagramRender computation.
//! No chat bytes are evaluated as code. The term extractor, Rust runtime and
//! scene decoder are outside Form's proof of the source program.

#![forbid(unsafe_code)]

use std::marker::PhantomData;

mod scene;
pub use scene::{Edge, Label, Point, Scene, Shape, layout};

pub const MAX_INPUT: usize = 16_384;
const MAX_OUTPUT: usize = 65_536;
const MAX_CELLS: usize = 512 * 1024;
const MAX_STACK: usize = 64 * 1024;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const STEPS: usize = 32_000_000;

// Persistent Form lists. Zero denotes nil, otherwise the index is one-based
// in the pool for exactly T. Cells never move logically and contain no
// owning references. Dropping the pools cannot recurse through a long list.
#[derive(Clone, Copy)]
struct List<T>(u32, PhantomData<T>);

impl<T> List<T> {
    const NIL: Self = Self(0, PhantomData);
}

// For indexed lists the high bit marks a non-adjacent link anywhere in
// the tail. Incrementing the length preserves that bit and cannot overflow.
const GAP: u32 = 1 << 31;
const _: () = assert!(MAX_CELLS < GAP as usize);

struct Cell<T> {
    head: T,
    tail: List<T>,
    len: u32,
}

trait Stored: Copy {
    // Index geometry tables, not the much larger population of short-lived
    // scalar lists (e.g. output bytes), which are mostly traversed once.
    const INDEXED: bool = size_of::<Self>() > size_of::<u32>();
    fn cells(p: &Pools) -> &[Cell<Self>];
    fn cells_mut(p: &mut Pools) -> &mut Vec<Cell<Self>>;
}

// Each render has its own arena. One generic implementation for every
// list type in the reviewed frame, even lists of other lists.
macro_rules! pools {
    ($($field:ident : $t:ty),* $(,)?) => {
        #[derive(Default)]
        pub(super) struct Pools {
            $($field: Vec<Cell<$t>>,)*
        }
        $(impl Stored for $t {
            fn cells(p: &Pools) -> &[Cell<Self>] { &p.$field }
            fn cells_mut(p: &mut Pools) -> &mut Vec<Cell<Self>> { &mut p.$field }
        })*
    };
}

#[rustfmt::skip]
mod program;
use program::Pools;

// Same range as the tagged naturals in the previous evaluator.
#[inline]
fn nat(n: u32) -> Option<u32> {
    (n < 1 << 31).then_some(n)
}

struct Machine {
    pools: Pools,
    stack: Vec<u32>,
    cells: usize,
    bytes: usize,
    fuel: usize,
}

// Include the old vector while allocating its replacement. No graph-sized
// host allocation is made outside these pools or the final bounded SVG.
#[cold]
fn grow<T>(space: &mut usize, items: &mut Vec<T>) -> Option<()> {
    let old = items.capacity();
    let size = size_of::<T>();
    let next = (old * 2).max(8).min(*space / size);
    if next <= old {
        return None;
    }
    items.try_reserve_exact(next - old).ok()?;
    *space = space.checked_sub((items.capacity() - old) * size)?;
    Some(())
}

impl Machine {
    fn new() -> Self {
        Self {
            pools: Pools::default(),
            stack: Vec::new(),
            cells: MAX_CELLS,
            bytes: MAX_BYTES,
            fuel: STEPS,
        }
    }

    #[inline]
    fn pay(&mut self, n: usize) -> Option<()> {
        self.fuel = self.fuel.checked_sub(n)?;
        Some(())
    }

    #[inline]
    fn cons<T: Stored>(&mut self, head: T, tail: List<T>) -> Option<List<T>> {
        self.pay(1)?;
        self.cells = self.cells.checked_sub(1)?;
        let mut len = self.cell(tail).map_or(0, |c| c.len) + 1;
        let pool = T::cells_mut(&mut self.pools);
        if T::INDEXED && tail.0 != 0 && tail.0 as usize != pool.len() {
            len |= GAP;
        }
        if pool.len() == pool.capacity() {
            grow(&mut self.bytes, pool)?;
        }
        pool.push(Cell { head, tail, len });
        Some(List(pool.len() as u32, PhantomData))
    }

    #[inline]
    fn cell<T: Stored>(&self, list: List<T>) -> Option<&Cell<T>> {
        T::cells(&self.pools).get(list.0.wrapping_sub(1) as usize)
    }

    #[inline]
    fn parts<T: Stored>(&self, list: List<T>) -> Option<(T, List<T>)> {
        self.cell(list).map(|c| (c.head, c.tail))
    }

    #[inline]
    fn len<T: Stored>(&self, list: List<T>) -> u32 {
        self.cell(list).map_or(0, |c| c.len & !GAP)
    }

    fn get<T: Stored>(&mut self, mut list: List<T>, i: u32) -> Option<Option<T>> {
        let len = self.cell(list).map_or(0, |c| c.len);
        if i >= (len & !GAP) {
            return Some(None);
        }
        // Charge the full logical traversal even when the cells form a run.
        self.pay(i as usize + 1)?;
        if T::INDEXED && len & GAP == 0 {
            let id = list.0.checked_sub(i)?;
            #[cfg(test)]
            {
                let mut cursor = list;
                for _ in 0..i {
                    cursor = self.cell(cursor).unwrap().tail;
                }
                assert_eq!(id, cursor.0);
            }
            list.0 = id;
            return Some(Some(self.cell(list)?.head));
        }
        for _ in 0..i {
            list = self.cell(list)?.tail;
        }
        Some(Some(self.cell(list)?.head))
    }

    fn push(&mut self, id: u32) -> Option<()> {
        if self.stack.len() >= MAX_STACK {
            return None;
        }
        if self.stack.len() == self.stack.capacity() {
            grow(&mut self.bytes, &mut self.stack)?;
        }
        self.stack.push(id);
        Some(())
    }

    // Emit a right fold iteratively, including folds nested inside another
    // fold. A frame is one cell index, never an address or an owned value.
    fn save<T: Stored>(&mut self, mut list: List<T>) -> Option<usize> {
        let mark = self.stack.len();
        self.pay(self.len(list) as usize)?;
        while list.0 != 0 {
            self.push(list.0)?;
            list = self.cell(list)?.tail;
        }
        Some(mark)
    }

    fn rewind<T: Stored>(&mut self, mark: usize) -> Option<(T, List<T>)> {
        if self.stack.len() == mark {
            return None;
        }
        let id = self.stack.pop()?;
        self.parts(List(id, PhantomData))
    }

    fn restore<T: Stored>(&mut self, mark: usize, mut tail: List<T>) -> Option<List<T>> {
        while let Some((x, _)) = self.rewind::<T>(mark) {
            tail = self.cons(x, tail)?;
        }
        Some(tail)
    }

    fn append<T: Stored>(&mut self, xs: List<T>, ys: List<T>) -> Option<List<T>> {
        if ys.0 == 0 {
            return Some(xs);
        }
        let mark = self.save(xs)?;
        self.restore(mark, ys)
    }

    fn reverse_into<T: Stored>(&mut self, mut xs: List<T>, mut ys: List<T>) -> Option<List<T>> {
        while let Some((x, tail)) = self.parts(xs) {
            ys = self.cons(x, ys)?;
            xs = tail;
        }
        Some(ys)
    }

    fn prepend(&mut self, s: &[u8], mut xs: List<u32>) -> Option<List<u32>> {
        for &c in s.iter().rev() {
            xs = self.cons(u32::from(c), xs)?;
        }
        Some(xs)
    }

    fn run(&mut self, source: &str) -> Option<Vec<u8>> {
        if source.is_empty() || source.len() > MAX_INPUT || !source.is_ascii() {
            return None;
        }
        let input = self.prepend(source.as_bytes(), List::NIL)?;
        let mut output = self.filterMain(input)??;
        let len = self.len(output) as usize;
        if len > MAX_OUTPUT {
            return None;
        }
        self.pay(len)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        while let Some((b, tail)) = self.parts(output) {
            bytes.push(u8::try_from(b).ok()?);
            output = tail;
        }
        Some(bytes)
    }
}

/// Run the fixed Form filter on a worker. No partial image on rejection,
/// arithmetic overflow, or exhaustion of any render-local resource.
pub fn render(source: &str) -> Option<Vec<u8>> {
    Machine::new().run(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_writes_each_entity_straight_onto_the_suffix() {
        let mut m = Machine::new();
        let text = "&".repeat(12_936);
        let svg = m.run(&format!("graph LR; A[\"{text}\"]")).unwrap();
        assert_eq!(svg.len(), MAX_OUTPUT);
        assert!(
            String::from_utf8(svg)
                .unwrap()
                .contains(&"&amp;".repeat(12_936))
        );
        assert!(MAX_CELLS - m.cells < 120_000);
    }

    #[test]
    fn chart_has_room_to_spare_and_every_resource_is_enforced() {
        let input = include_str!("../tests/fixtures/chat.mmd");
        let mut m = Machine::new();
        assert_eq!(m.run(input).unwrap().len(), 7890);
        assert!(m.stack.is_empty());
        let charged = STEPS - m.fuel;
        // Regression ceilings in native units, not a speed claim or new limits.
        assert!((1..1_000_000).contains(&charged));
        assert!(MAX_BYTES - m.bytes < 1024 * 1024);
        assert!(MAX_CELLS - m.cells < 24_000);

        let mut exhausted = Machine::new();
        exhausted.fuel = charged - 1;
        assert!(exhausted.run(input).is_none());
        let mut full = Machine::new();
        full.cells = MAX_CELLS - m.cells - 1;
        assert!(full.run(input).is_none());
        let mut small = Machine::new();
        small.bytes = 1;
        assert!(small.run(input).is_none());
        let mut stacked = Machine::new();
        stacked.stack.resize(MAX_STACK, 0);
        assert!(stacked.push(1).is_none());
        assert_eq!(nat(0x7fff_ffff), Some(0x7fff_ffff));
        assert_eq!(nat(0x8000_0000), None);
    }
}

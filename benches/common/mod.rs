#[path = "../../src/storage.rs"]
mod storage;

use cpu_local::CpuLocal;
use crossbeam_utils::CachePadded;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use storage::{Leaf, Overflow};

pub type Counter = CachePadded<AtomicU64>;

pub trait Table: Default + Sync {
    fn slot(&self, cpu: u32) -> &Counter;
    fn sum(&self) -> u64;
}

pub type Radix64 = CpuLocal<Counter>;

impl Table for Radix64 {
    fn slot(&self, cpu: u32) -> &Counter {
        self.get_or_init_at(cpu, Counter::default)
    }

    fn sum(&self) -> u64 {
        self.iter().map(|x| x.load(Relaxed)).sum()
    }
}

pub type Boxed64 = CpuLocal<Box<Counter>>;

impl Table for Boxed64 {
    fn slot(&self, cpu: u32) -> &Counter {
        self.get_or_init_at(cpu, Box::default)
    }

    fn sum(&self) -> u64 {
        self.iter().map(|x| x.load(Relaxed)).sum()
    }
}

pub struct Radix16 {
    root: Leaf<Box<Leaf<Box<Leaf<Counter, 16>>, 16>>, 16>,
    overflow: Overflow<Counter>,
}

impl Default for Radix16 {
    fn default() -> Self {
        Self {
            root: Leaf::new(),
            overflow: Overflow::new(),
        }
    }
}

impl Table for Radix16 {
    fn slot(&self, cpu: u32) -> &Counter {
        if cpu >= 4096 {
            return self.overflow.get_or_init(cpu, Counter::default);
        }
        let id = cpu as usize;
        self.root
            .get_or_init(id >> 8, || Box::new(Leaf::new()))
            .get_or_init((id >> 4) & 15, || Box::new(Leaf::new()))
            .get_or_init(id & 15, Counter::default)
    }

    fn sum(&self) -> u64 {
        self.root
            .iter()
            .flat_map(|mid| mid.iter())
            .flat_map(|leaf| leaf.iter())
            .chain(self.overflow.iter())
            .map(|x| x.load(Relaxed))
            .sum()
    }
}

// Match the 64-way table's storage and publication costs, scanning all
// OnceLocks instead of consulting either presence bitmap.
pub struct Linear64 {
    root: Leaf<Box<Leaf<Counter, 64>>, 64>,
    overflow: Overflow<Counter>,
}

impl Default for Linear64 {
    fn default() -> Self {
        Self {
            root: Leaf::new(),
            overflow: Overflow::new(),
        }
    }
}

impl Table for Linear64 {
    fn slot(&self, cpu: u32) -> &Counter {
        if cpu >= 4096 {
            return self.overflow.get_or_init(cpu, Counter::default);
        }
        self.root
            .get_or_init(cpu as usize >> 6, || Box::new(Leaf::new()))
            .get_or_init(cpu as usize & 63, Counter::default)
    }

    fn sum(&self) -> u64 {
        self.root
            .slots
            .iter()
            .filter_map(OnceLock::get)
            .flat_map(|leaf| leaf.slots.iter().filter_map(OnceLock::get))
            .chain(self.overflow.iter())
            .map(|x| x.load(Relaxed))
            .sum()
    }
}

// Geometric buckets like thread_local, but indexed by CPU and synchronized
// for concurrent initialization. All layouts use the same high-ID fallback.
pub struct Exponential {
    buckets: [OnceLock<Box<[OnceLock<Counter>]>>; 13],
    overflow: Overflow<Counter>,
}

impl Default for Exponential {
    fn default() -> Self {
        Self {
            buckets: Default::default(),
            overflow: Overflow::new(),
        }
    }
}

impl Table for Exponential {
    fn slot(&self, cpu: u32) -> &Counter {
        if cpu >= 4096 {
            return self.overflow.get_or_init(cpu, Counter::default);
        }
        let n = cpu as usize + 1;
        let bucket = n.ilog2() as usize;
        let len = 1 << bucket;
        let slots =
            self.buckets[bucket].get_or_init(|| (0..len).map(|_| OnceLock::new()).collect());
        slots[n - len].get_or_init(Counter::default)
    }

    fn sum(&self) -> u64 {
        self.buckets
            .iter()
            .filter_map(OnceLock::get)
            .flat_map(|leaf| leaf.iter().filter_map(OnceLock::get))
            .chain(self.overflow.iter())
            .map(|x| x.load(Relaxed))
            .sum()
    }
}

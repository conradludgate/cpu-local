//! Shared storage for counters and other concurrent updates.
//!
//! Use [`Sharded`] for a fixed number of cache-padded values, or [`CpuLocal`]
//! for lazily initialized storage indexed by logical CPU.
//!
//! A thread can migrate between selecting a slot and updating it. Use atomics
//! or other synchronization even if there is only one worker per CPU.
//!
//! ```
//! use cpu_local::CpuLocal;
//! use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
//!
//! let requests = CpuLocal::<AtomicU64>::new();
//! # #[cfg(target_os = "linux")]
//! # {
//! requests.get_or_default()?.fetch_add(1, Relaxed);
//! assert_eq!(requests.iter().map(|x| x.load(Relaxed)).sum::<u64>(), 1);
//! # }
//! # Ok::<(), std::io::Error>(())
//! ```
#![deny(unsafe_code)]

#[cfg(all(
    cpu_local_glibc_rseq,
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64",
    target_pointer_width = "64"
))]
#[allow(unsafe_code)]
mod rseq;

mod sharded;
mod storage;
#[cfg(target_os = "linux")]
mod topology;

pub use sharded::{Sharded, ShardedBuilder, Strategy};

use std::io;
use storage::{Leaf, Overflow};

/// The calling thread's current logical CPU, which can change immediately.
///
/// The `cpu_local_glibc_rseq` cfg requires glibc 2.35 or newer on x86-64
/// Linux GNU. If registration is unavailable, this uses `sched_getcpu()`.
#[cfg(target_os = "linux")]
#[inline]
pub fn current_cpu() -> io::Result<u32> {
    #[cfg(all(
        cpu_local_glibc_rseq,
        target_env = "gnu",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ))]
    if let Some(cpu) = rseq::current_cpu() {
        return Ok(cpu);
    }
    nix::sched::sched_getcpu()
        .map(|id| id as u32)
        .map_err(io::Error::from)
}

#[cfg(not(target_os = "linux"))]
/// CPU detection is currently only implemented on Linux.
pub fn current_cpu() -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

/// A shared slot per observed CPU. Slots live until the container is dropped,
/// even if that CPU goes offline. Sharing the table requires `T: Send + Sync`.
pub struct CpuLocal<T> {
    root: Leaf<Box<Leaf<T, 64>>, 64>,
    overflow: Overflow<T>,
}

impl<T> CpuLocal<T> {
    /// Creates an empty table without allocating any leaves.
    pub const fn new() -> Self {
        Self {
            root: Leaf::new(),
            overflow: Overflow::new(),
        }
    }

    /// Selects the current CPU and initializes its slot if needed.
    /// Propagates CPU detection errors without invoking the initializer.
    ///
    /// The initializer must not recursively initialize the same slot.
    #[inline]
    pub fn get_or_init(&self, init: impl FnOnce() -> T) -> io::Result<&T> {
        Ok(self.get_or_init_at(current_cpu()?, init))
    }

    /// Like [`Self::get_or_init`], using [`Default`] for initialization.
    #[inline]
    pub fn get_or_default(&self) -> io::Result<&T>
    where
        T: Default,
    {
        self.get_or_init(T::default)
    }

    /// Looks up an explicit CPU ID, including offline or synthetic CPUs.
    /// Concurrent callers share the first successful initialization.
    /// Recursively initializing the same slot may deadlock.
    #[inline]
    pub fn get_or_init_at(&self, cpu: u32, init: impl FnOnce() -> T) -> &T {
        if cpu >= 4096 {
            return self.overflow.get_or_init(cpu, init);
        }
        let leaf = self
            .root
            .get_or_init((cpu >> 6) as usize, || Box::new(Leaf::new()));
        leaf.get_or_init((cpu & 63) as usize, init)
    }

    /// Visits initialized slots at most once in unspecified order.
    /// Concurrent initializations can be missed. This is not an atomic snapshot.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.root
            .iter()
            .flat_map(|leaf| leaf.iter())
            .chain(self.overflow.iter())
    }
}

impl<T> Default for CpuLocal<T> {
    fn default() -> Self {
        Self::new()
    }
}

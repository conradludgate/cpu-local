use crate::current_cpu;
use crossbeam_utils::CachePadded;
use std::{
    env, io,
    marker::PhantomData,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
};

/// How a [`Sharded`] value selects a shard. All strategies allow collisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Strategy {
    /// Resolve to the library default (currently [`Thread`](Self::Thread)).
    Auto,
    /// Assign each thread a stable index shared across all sharded values.
    Thread,
    /// Use the logical CPU ID modulo the shard count.
    Cpu,
    /// Group CPUs by shared L3 cache and keep SMT siblings together (Linux).
    /// The mapping reflects the constructing thread's affinity at build time.
    Topology,
}

/// A fixed array of cache-padded values shared by concurrent writers.
///
/// Each shard is initialized once at construction. Memory use is independent
/// of the number of threads that subsequently access this value. Pack related
/// counters into the same `T` to share padding and selection costs.
///
/// [`Self::new`] and [`Self::builder`] resolve configuration when constructing the value.
/// Explicit builder options override the corresponding environment variables.
///
/// - `CPU_LOCAL_STRATEGY` accepts `auto` (default), `thread`, `cpu` or `topology`.
/// - `CPU_LOCAL_SHARDS` accepts `auto` (default), a positive integer, or a
///   positive multiplier like `2x`. The automatic count uses
///   [`thread::available_parallelism`] or one if unavailable. Counts round
///   up to a power of two after multiplication.
///
/// ```
/// use cpu_local::{Sharded, Strategy};
/// use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
///
/// let requests = Sharded::builder()
///     .strategy(Strategy::Thread)
///     .shards(8)
///     .build(AtomicU64::default)?;
/// requests.get().fetch_add(1, Relaxed);
/// let total: u64 = requests.iter().map(|s| s.load(Relaxed)).sum();
/// assert_eq!(total, 1);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct Sharded<T> {
    shards: Box<[CachePadded<T>]>,
    selector: Selector,
}

enum Selector {
    Thread,
    Cpu,
    Topology(Box<[usize]>),
}

#[inline]
fn thread_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! { static ID: usize = NEXT.fetch_add(1, Relaxed); }
    ID.with(|id| *id)
}

impl<T> Sharded<T> {
    /// Builds from the environment and defaults. See [`ShardedBuilder::build`]
    /// for possible errors.
    pub fn new(init: impl FnMut() -> T) -> io::Result<Self> {
        Self::builder().build(init)
    }

    /// Configure strategy and shard count independently.
    pub fn builder() -> ShardedBuilder<T> {
        ShardedBuilder {
            strategy: None,
            shards: None,
            marker: PhantomData,
        }
    }

    /// Selects one shared shard. Use atomics or other synchronization for writes.
    ///
    /// Both CPU strategies fall back to the thread index if CPU detection
    /// fails. CPUs outside the topology snapshot use their raw CPU ID.
    #[inline]
    pub fn get(&self) -> &T {
        let key = match &self.selector {
            Selector::Thread => thread_id(),
            Selector::Cpu => current_cpu().map_or_else(|_| thread_id(), |id| id as usize),
            Selector::Topology(map) => current_cpu().map_or_else(
                |_| thread_id(),
                |id| {
                    let cpu = id as usize;
                    map.get(cpu).copied().unwrap_or(cpu)
                },
            ),
        };
        &self.shards[key & (self.shards.len() - 1)]
    }

    /// Visits every shard, including unused ones. Concurrent updates can
    /// occur between reads.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &T> {
        self.shards.iter().map(|shard| &**shard)
    }

    /// The selection policy resolved at construction.
    pub fn strategy(&self) -> Strategy {
        match self.selector {
            Selector::Thread => Strategy::Thread,
            Selector::Cpu => Strategy::Cpu,
            Selector::Topology(_) => Strategy::Topology,
        }
    }

    /// The allocated number of shards, including rounding.
    pub fn shard_count(&self) -> usize {
        self.shards.len()
    }
}

/// Configuration for [`Sharded`]. Created by [`Sharded::builder`].
pub struct ShardedBuilder<T> {
    strategy: Option<Strategy>,
    shards: Option<usize>,
    marker: PhantomData<fn() -> T>,
}

impl<T> ShardedBuilder<T> {
    /// Override `CPU_LOCAL_STRATEGY`, including with [`Strategy::Auto`].
    pub fn strategy(mut self, strategy: Strategy) -> Self {
        self.strategy = Some(strategy);
        self
    }

    /// Override `CPU_LOCAL_SHARDS`. The positive count rounds up to a power of two.
    pub fn shards(mut self, shards: usize) -> Self {
        self.shards = Some(shards);
        self
    }

    /// Calls `init` once per shard. Invalid settings return
    /// [`io::ErrorKind::InvalidInput`]. Explicit topology selection requires
    /// Linux affinity and readable unified L3 and SMT information in sysfs.
    pub fn build(self, mut init: impl FnMut() -> T) -> io::Result<Sharded<T>> {
        let count = match self.shards {
            Some(n) => n,
            None => shard_count(&setting("CPU_LOCAL_SHARDS")?)?,
        };
        let count = count
            .checked_next_power_of_two()
            .filter(|_| count != 0)
            .ok_or_else(invalid_count)?;
        let strategy = match self.strategy {
            Some(s) => s,
            None => match setting("CPU_LOCAL_STRATEGY")?.as_str() {
                "auto" => Strategy::Auto,
                "thread" => Strategy::Thread,
                "cpu" => Strategy::Cpu,
                "topology" => Strategy::Topology,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid CPU_LOCAL_STRATEGY",
                    ));
                }
            },
        };
        let selector = match strategy {
            Strategy::Auto | Strategy::Thread => Selector::Thread,
            Strategy::Cpu => Selector::Cpu,
            Strategy::Topology => Selector::Topology(topology(count)?),
        };
        let mut shards = Vec::new();
        shards.try_reserve_exact(count).map_err(io::Error::other)?;
        shards.resize_with(count, || CachePadded::new(init()));
        Ok(Sharded {
            shards: shards.into_boxed_slice(),
            selector,
        })
    }
}

fn setting(name: &str) -> io::Result<String> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok("auto".into()),
        Err(e) => Err(io::Error::new(io::ErrorKind::InvalidInput, e)),
    }
}

fn invalid_count() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected a positive, representable shard count",
    )
}

fn shard_count(value: &str) -> io::Result<usize> {
    let parallelism = || thread::available_parallelism().map_or(1, usize::from);
    if value == "auto" {
        Ok(parallelism())
    } else if let Some(factor) = value.strip_suffix('x') {
        factor
            .parse::<usize>()
            .ok()
            .and_then(|f| f.checked_mul(parallelism()))
            .ok_or_else(invalid_count)
    } else {
        value.parse().map_err(|_| invalid_count())
    }
}

#[cfg(target_os = "linux")]
fn topology(count: usize) -> io::Result<Box<[usize]>> {
    use nix::{
        sched::{CpuSet, sched_getaffinity},
        unistd::Pid,
    };
    let affinity = sched_getaffinity(Pid::from_raw(0))?;
    let mut cpus = Vec::new();
    for cpu in 0..CpuSet::count() {
        if affinity.is_set(cpu)? {
            cpus.push(cpu);
        }
    }
    let mut map: Box<[_]> = (0..=cpus.last().copied().unwrap_or(0)).collect();
    crate::topology::Topology::detect(&cpus)?.distribute(count, |cpu, id| map[cpu] = id);
    Ok(map)
}

#[cfg(not(target_os = "linux"))]
fn topology(_: usize) -> io::Result<Box<[usize]>> {
    Err(io::ErrorKind::Unsupported.into())
}

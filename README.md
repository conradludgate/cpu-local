# cpu-local

A Rust design experiment in making counters cheap to update and cheap to scrape.

**Status** — Initial Linux prototype. The first experiment compares a sparse radix trie with the exponential buckets used by [`thread_local`](https://docs.rs/thread_local/latest/src/thread_local/lib.rs.html).

## Why shard by CPU?

Consider a service with 1,000 threads sharing 32 logical CPUs. A global request counter makes writers compete for one cache line. A counter per thread lets each writer own its slot, but a scrape may need to visit 1,000 slots. If the service stays on those 32 CPUs, we could aggregate just 32 active slots instead.

There’s a cost. A thread can read CPU 7, get descheduled, and resume on CPU 12 while another thread updates slot 7. **A CPU ID is a placement hint. It confers no exclusive access.** Two relaxed loads followed by two stores can lose an increment. The portable counter uses a relaxed atomic read-modify-write.

## API

```rust
use cpu_local::CpuLocal;
use crossbeam_utils::CachePadded;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
struct Metrics {
    requests: AtomicU64,
    errors: AtomicU64,
}

let metrics = CpuLocal::<CachePadded<Metrics>>::new();

let local = metrics.get_or_default()?;
local.requests.fetch_add(1, Relaxed);

let total: u64 = metrics.iter()
    .map(|m| m.requests.load(Relaxed))
    .sum();
assert_eq!(total, 1);
Ok::<(), std::io::Error>(())
```

On Linux, `get_or_init` and `get_or_default` default to `sched_getcpu()` and propagate errors. Other platforms return `Unsupported`. Use `get_or_init_at` for explicit IDs on any platform with 64-bit atomics. The prototype uses 64-entry leaves and an append-only list above ID 4095. Lookup in that list is linear in the number of distinct high IDs.

Building with `RUSTFLAGS="--cfg cpu_local_glibc_rseq"` reads the CPU ID from [glibc’s restartable sequences area](https://sourceware.org/glibc/manual/2.44/html_node/Restartable-Sequences.html) on x86-64 Linux with the GNU ABI. It requires glibc 2.35 or later at link time and runtime. If registration is disabled or the ID is invalid, it falls back to `sched_getcpu()`. Other targets keep their default behaviour. This uses one inline assembly load and leaves registration to glibc. All updates still require synchronization.

Group counters updated together so they share a lookup, a directory and padding. With one worker per CPU, this may save more memory than changing the shard selector.

- Sharing the container across threads requires `T: Send + Sync`. A lookup returns a shared reference tied to the container. It stays valid after migration, though the next lookup may select a different slot.
- Iteration visits initialised entries at most once. It may miss concurrent initialisations and samples counters at different instants. After all writers join, a scrape must include every completed increment, subject to integer overflow.

### Fixed sharding

Use `Sharded<T>` when you need a total and want to bound storage independently of the number of writers. Each shard is cache-padded and initialized at construction. Multiple writers can select the same shard, so increments still need an atomic read-modify-write.

```rust
use cpu_local::{Sharded, Strategy};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

let requests = Sharded::builder()
    .strategy(Strategy::Thread)
    .shards(8)
    .build(AtomicU64::default)?;

requests.get().fetch_add(1, Relaxed);
let total: u64 = requests.iter().map(|v| v.load(Relaxed)).sum();
assert_eq!(total, 1);
Ok::<(), std::io::Error>(())
```

`Sharded::new(AtomicU64::default)` reads both settings from the environment. Each explicit builder option overrides its corresponding setting. Configuration is fixed for the life of the instance.

| Variable | Default | Values |
| --- | --- | --- |
| `CPU_LOCAL_STRATEGY` | `auto` | `auto` currently selects `thread`. Other choices are `cpu` and `topology`. |
| `CPU_LOCAL_SHARDS` | `auto` | Available parallelism (fallback 1), a positive integer, or a multiplier such as `2x` applied to available parallelism. |

Counts round up to the next power of two. For example, requesting five shards allocates eight. Use `shard_count()` and `strategy()` to inspect the resolved configuration. Invalid settings return an error before initialization.

`thread` caches a thread index. `cpu` uses the current logical CPU ID. Both wrap indices modulo the shard count. `topology` reads Linux affinity and sysfs once per construction and keeps SMT siblings together. It allocates an additional lookup table through the highest allowed CPU ID. Discovery errors fail construction. A CPU outside that snapshot uses its ID modulo the count. Both CPU strategies fall back to the thread index if the current CPU is unavailable.

## How much does a sparse ID cost?

Suppose a container can run only on CPUs 1020–1023. A table sized by the number of available CPUs would have four entries, yet its smallest index would be 1020.

With exponential buckets, bucket 9 covers 511–1022 and bucket 10 covers 1023–2046. Touching those four CPUs allocates **1,536 slots**. A radix trie with 16 entries per leaf allocates **16 slots**. That difference reverses for some small dense sets.

| IDs touched | Exponential buckets | 64-entry leaves | 16-entry leaves |
| --- | ---: | ---: | ---: |
| 0–7 | 15 | 64 | 16 |
| 0–63 | 127 | 64 | 64 |
| 1020–1023 | 1,536 | 64 | 16 |
| 4095 alone | 4,096 | 64 | 16 |

Counts include unused slots in allocated leaves. Directory space, initialisation flags and allocator overhead are extra.

### First prototype

Try a two-level radix table for the first 4,096 IDs. Split the ID into a directory index and an offset within a leaf.

```rust
fn locate(cpu: u32) -> Option<(usize, usize)> {
    if cpu >= 4096 {
        return None; // Use the sparse overflow map.
    }
    Some(((cpu >> 6) as usize, (cpu & 63) as usize))
}
```

A 64-pointer root costs 512 bytes on a 64-bit target. The common case needs one dependent pointer load before accessing the entry. Compare that with a 16 × 16 × 16 trie, which has a 128-byte root and one more dependent load. Both need an overflow path. Keep high IDs distinct, even when the machine grows beyond the initial range.

Start with safe, one-time initialisation for both leaves and entries. Concurrent callers can race on the same entry. Keep published storage stable until the container drops, including entries in the overflow map. A growable map can hold owned allocations, but its lookup API must preserve the lifetime of returned references. For a safe baseline, an append-only chain of overflow pages avoids borrowing through a map lock.

### Hotplug and scraping

Allocate on first use. If CPU 7 goes offline after recording 100,000 requests, every later scrape must still include them. Reuse the entry if CPU 7 comes back. No topology watcher is needed for cumulative counters.

Scanning every allocated slot may erase the savings for sparse IDs. Compare a linear leaf scan with a presence bitmap per leaf. Set the bit after initialisation and keep the bitmap off the steady-state write path.

## Getting a CPU ID

| Target | Candidate | What to check |
| --- | --- | --- |
| Linux | [glibc rseq area](https://sourceware.org/glibc/manual/2.44/html_node/Restartable-Sequences.html) or `sched_getcpu()` | Check registration and field availability. On musl, start with libc and investigate coordinated registration separately. |
| Windows | [GetCurrentProcessorNumberEx](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getcurrentprocessornumberex) | Preserve both group and processor number. |
| FreeBSD | [sched_getcpu](https://man.freebsd.org/cgi/man.cgi?query=sched_getcpu&sektion=3) | Check for errors before converting to an unsigned index. |
| NetBSD | [\_lwp_ctl](https://man.netbsd.org/_lwp_ctl.2) | Cache the communication area per thread and validate the CPU field. |
| Apple Silicon | [XNU register layout](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/arm64/machine_machdep.h) | Private ABI. Restrict experiments to collision-tolerant sharding. |

Linux restartable sequences also offer a separate experiment for a specialised counter. A correct implementation must restart on preemption or migration, commit with one final store and keep concurrent reads sound. Never mix unlocked increments with ordinary atomic increments on the same slot without proving that protocol safe. Keep arbitrary Rust callbacks outside restartable sections.

## What would justify the complexity?

Measure the **whole increment**, including selection and the dependent load. A loop of independent CPU ID reads measures throughput and can hide latency.

1. Compare a global atomic, a single-writer per-thread counter, fixed shards, exponential buckets and both radix layouts. Use identical padding where applicable.
2. Vary thread count, affinity, sparse IDs and scrape frequency. Separate first touch from warmed-up updates. Record throughput, scrape time, allocated bytes and resident memory.
3. Force two writers onto the same slot, race initialisation with iteration, and simulate CPU removal and return. Check totals after joining writers. Include IDs 63, 64, 4095, 4096 and a large sparse ID.
4. Compare a directory per metric with a directory per metrics group. If fixed sharding wins at the same memory budget, keep it as the simple default.

## Running the experiments

On Linux, run `cargo bench --bench counters` for concurrent updates and scrapes,
and `cargo bench --bench storage` for synthetic CPU IDs, first touch and memory.
See [initial measurements and methodology](BENCHMARKS.md).

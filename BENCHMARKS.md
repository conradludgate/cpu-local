# CPU-local counter experiments

For a counter that only needs a total, fixed shards are a strong baseline.
On this machine they were cheaper to update than CPU-local storage and
had similar scrape times. CPU-local storage kept scrape time roughly flat
as the number of writers increased, while preserving distinct CPU IDs.

## Concurrent counters

Run `cargo bench --bench counters` on Linux. Set `MS` to change the duration
of each case, for example `MS=1000 cargo bench --bench counters`.

The `sharded` row measures the public `Sharded<AtomicU64>` API with the
current environment. For example, set `CPU_LOCAL_STRATEGY=cpu` and
`CPU_LOCAL_SHARDS=8` to measure CPU selection with eight padded shards.

These are medians of three runs on a Ryzen AI 9 HX 470 with rustc 1.99.1.
Throughput includes shard selection and the increment. Scrape timing
includes reading and summing the slots, without formatting or I/O.
Periodic scrapes sleep 1 ms between samples.

| Counter | 12 writers, M updates/s | Scrape p99, ns | 192 writers, M updates/s | Scrape p99, ns |
| --- | ---: | ---: | ---: | ---: |
| Global atomic | 119 | 1,342 | 124 | 1,362 |
| Per-thread load/store | 15,923 | 1,062 | 15,920 | 2,875 |
| Per-thread fetch_add | 2,313 | 661 | 2,301 | 2,394 |
| 64 fixed shards | 2,314 | 601 | 2,222 | 721 |
| 128 fixed shards | 2,317 | 661 | 2,270 | 752 |
| CPU exponential | 1,626 | 712 | 1,624 | 812 |
| CPU radix 16 | 1,573 | 882 | 1,570 | 912 |
| CPU radix 64 | 1,639 | 741 | 1,626 | 762 |

Workers were pinned round-robin to logical CPUs 0–11. The scraper ran on
CPU 23, which shares a physical core with a writer. The harness uses the
first 12 allowed CPUs or fewer if restricted, and pins the scraper to the
last remaining CPU when possible. A separate unpinned case reports zero
pinned CPUs. The default window is 200 ms per case after 10,000 warmup
updates per worker. Workers check the clock every 256 increments.
Every run checks the total after joining all workers, including warmup.
The suite also runs without scrapes and with a continuous scraper.

All counters use the same cache padding. The single-writer version uses
`thread_local` and a relaxed load/store pair. Every other version uses
relaxed `fetch_add`. Fixed shards cache a thread index modulo the shard
count. CPU variants call `sched_getcpu()` for each update. The exponential
variant uses the bucket sizes from `thread_local` with CPU IDs and
synchronized initialization. Tight loops, short windows and fixed test
order make these exploratory numbers. In particular, the per-thread
load/store result measures repeated writes to a hot, single-writer slot.

## Storage

Run `cargo bench --bench storage`. Each layout and ID set runs in a fresh
process. The harness measures first touch across 32 tables, then times
warmed explicit-ID increments and idle scrapes. CPU selection is excluded.
Retained bytes include the inline table and net requested heap bytes from
`stats_alloc`. The Linux RSS delta per table is a separate noisy estimate
that includes allocator and page effects.

| IDs | Exponential bytes | Radix 16 bytes | Radix 64 bytes |
| --- | ---: | ---: | ---: |
| 0–7 | 4,168 | 4,768 | 17,560 |
| 0–63 | 32,840 | 17,440 | 17,560 |
| 1020–1023 | 393,544 | 4,768 | 17,560 |
| 4095 | 1,048,904 | 4,768 | 17,560 |

The 64-way root uses 64 `OnceLock<Box<_>>` entries plus a bitmap.
On this build a padded atomic occupies 128 bytes and its `OnceLock`
occupies 256 bytes. Grouping eight counters in one padded slot on
IDs 0–11 took 17,560 bytes versus 140,480 bytes for eight directories.

The bitmap helped sparse scrapes. For IDs 1020–1023, a 64-way scrape
took 6.7 ns with the bitmap and 51 ns scanning linearly. For IDs 0–63
the linear scan won at 59 ns versus 181 ns. These are medians of three
runs. The linear variant maintains the same bitmap on initialization
so that only the scan strategy changes. All layouts share the linear
overflow list for IDs above 4095.

## CPU selection and slot allocation

Compare `cargo bench --bench counters` with
`RUSTFLAGS="--cfg cpu_local_glibc_rseq" cargo bench --bench counters` on x86-64 GNU/Linux
with glibc 2.35 or later. Run the second command with
`GLIBC_TUNABLES=glibc.pthread.rseq=0` to exercise the fallback on glibc
builds that honour the tunable. The selector reads the current thread's
CPU hint on every update. It never caches an ID across calls.

The `boxed64` case uses `CpuLocal<Box<CachePadded<AtomicU64>>>`. Only
the pointers and their initialization state are reserved up front in
each leaf. Use `cargo bench --bench storage` to compare the heap costs.
The following numbers include the table itself and requested live heap
bytes. The allocation counts cover the heap only.

| CPU IDs | Inline bytes | Boxed bytes | Inline allocations | Boxed allocations |
| --- | ---: | ---: | ---: | ---: |
| 4095 | 17,560 | 2,208 | 1 | 2 |
| 1020–1023 | 17,560 | 2,592 | 1 | 5 |
| 0–7 | 17,560 | 3,104 | 1 | 9 |
| 0–63 | 17,560 | 10,272 | 1 | 65 |

For four sparse IDs, the median per-table RSS delta fell from 20,736
to 5,120 bytes. For 64 dense IDs it only fell from 21,120 to 20,352.
Allocator overhead, alignment and page rounding matter when each slot
gets a separate allocation.

On the same Zen 5 host with glibc 2.42, four runs per build in alternating
order (`MS=120`) gave the following medians. The first two throughput
columns have no scraper. The last two use 192 workers on 12 logical CPUs
with periodic scrapes. Each rate is millions of updates per second.

| Layout and selector | 1 writer | 12 writers | 192 writers | Scrape p99, ns |
| --- | ---: | ---: | ---: | ---: |
| Inline, default | 184 | 1,381 | 1,615 | 817 |
| Inline, glibc rseq | 233 | 1,756 | 2,084 | 807 |
| Boxed, default | 184 | 1,379 | 1,600 | 1,428 |
| Boxed, glibc rseq | 233 | 1,742 | 2,070 | 1,473 |
| Fixed 64, default build | 256 | 1,937 | 2,227 | 817 |

Reading the CPU ID inline improved update throughput by 27% with 12
writers. Boxing had little effect on warmed updates here, but made the
periodic scrape substantially slower. Use inline storage for frequent
scrapes and consider boxing large values when most slots will stay empty.

## Flat CPU and TLS sharding

Run `cargo bench --bench counters -- --flat` for a matched comparison.
Pass `--reverse` after `--flat` to put the CPU selector first in each
pair. Set `RUSTFLAGS="--cfg cpu_local_glibc_rseq"` for inline selection
on supported hosts.

Both variants use a fixed array of 4, 16 or 64 cache-padded counters.
Both increment with relaxed `fetch_add` and scrape the entire array.
The only difference is the key used for `shards[key % N]`.

- TLS assigns each thread a consecutive ID on first use. Two workers
  that run simultaneously can collide when their IDs differ by N.
- CPU selection reads the logical CPU ID on each increment. Workers
  time-sharing the same CPU can reuse its counter. Distinct CPUs can
  still collide, and a worker can migrate after reading its ID.

The following rates are millions of increments per second on the same
Zen 5 host. Medians cover six passes per build, alternating the build
and selector order, with 150 ms per case. Workers used CPUs 0–11
round-robin. The 12-worker case ran without scrapes, and the 48- and
192-worker cases used a periodic scraper on CPU 23. Each TLS number
comes from the same binary as the CPU number beside it.

| Workers | Shards | TLS | CPU default | TLS in rseq build | CPU rseq |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 12 | 4 | 340 | 265 | 342 | 343 |
| 12 | 16 | 1,939 | 1,496 | 1,936 | 1,937 |
| 12 | 64 | 1,940 | 1,495 | 1,938 | 1,939 |
| 48 | 4 | 384 | 260 | 371 | 330 |
| 48 | 16 | 1,293 | 1,407 | 1,287 | 1,810 |
| 48 | 64 | 1,921 | 1,488 | 1,940 | 1,926 |
| 192 | 4 | 485 | 328 | 486 | 430 |
| 192 | 16 | 1,572 | 1,754 | 1,568 | 2,301 |
| 192 | 64 | 2,171 | 1,754 | 2,187 | 2,296 |

With 16 shards, inline CPU selection won all six paired runs at both
48 and 192 workers. At 192 workers, median scrape p99 fell from 832 ns
to 601 ns. Four shards forced CPUs in different L3 groups to share
counters. TLS won all six oversubscribed pairs with that budget.

### Sparse CPU IDs

On this host, `taskset -c 0-3,16-19` selects eight distinct physical
cores. With eight pinned workers and no scrapes, CPU IDs 0 and 16 both
map to shard 0 for N = 16, and similarly for the other three pairs.
Only four shards were active. Across six 100 ms passes, CPU rseq reached
401 M/s versus 1,481 M/s for TLS. At 64 shards the same comparison
was 1,480 versus 1,482 M/s. Counting the allowed CPUs alone cannot
predict the collisions introduced by taking the ID modulo N.

## L3-aware sharding

Run on Linux with unified L3 caches visible in sysfs. When the budget is
smaller than the number of domains, whole domains share shards.

```sh
MS=120 cargo bench --bench counters -- --topology
MS=120 RUSTFLAGS='--cfg cpu_local_glibc_rseq' cargo bench --bench counters -- --topology
```

The benchmark groups allowed CPUs by L3 sharing set and SMT sibling set
from sysfs at startup. With enough shards, each L3 gets a disjoint range proportional
to its physical core count, with a minimum of one. Cores cycle through
that range and SMT siblings share a shard. On this Ryzen AI 9 HX 470,
four cores share one L3 and eight share the other. A budget of six gives
them two and four shards respectively. The machine has one NUMA node,
so this experiment only measures cache locality within one socket.

The lookup control uses the same CPU-indexed table as the L3 case,
filled with `cpu % N`. Comparing those columns isolates placement.
Direct modulo skips the table. TLS assigns a stable ID per worker and
uses `id % N`. Each shard holds a padded atomic counter.

Median throughput in millions of updates per second across six 120 ms
runs with the glibc rseq cfg, alternating strategy order with `--reverse`.
The 12 pinned CPUs are one per physical core. The 24 CPU case uses both
SMT siblings. Oversubscribed cases scrape every millisecond.

| Workers | Pinning | Shards | TLS | Direct modulo | Lookup modulo | L3 lookup |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 12 | 12 CPUs | 3 | 276 | 278 | 294 | 354 |
| 12 | 12 CPUs | 6 | 620 | 595 | 587 | 680 |
| 12 | 12 CPUs | 12 | 1,966 | 2,055 | 2,143 | 2,291 |
| 24 | 24 CPUs | 6 | 445 | 330 | 340 | 441 |
| 24 | 24 CPUs | 12 | 1,130 | 1,148 | 1,179 | 1,158 |
| 48 | 12 CPUs | 6 | 571 | 524 | 551 | 668 |
| 48 | Unpinned | 6 | 488 | 339 | 352 | 458 |
| 192 | 12 CPUs | 6 | 581 | 530 | 557 | 673 |
| 192 | 12 CPUs | 12 | 1,423 | 1,937 | 1,930 | 1,938 |

With six shards, L3 placement beat the modulo table in every paired run,
including continuous scraping with 12 writers. With 48 pinned writers
the median scrape p99 increased from 802 to 1,132 ns. With the default
CPU selector the same workload reached 535 M/s for L3, 441 M/s for
the modulo table and 601 M/s for TLS.

At 12 shards the tables are identical on this host, so their differences
reflect run variability. With all 24 logical CPUs active, a separate flat
array with one counter per logical CPU reached 2,984 M/s, about 2.6 times
the throughput of sharing one counter per physical core.

With `taskset -c 0-2,6-8`, six pinned writers and six shards, direct
modulo used only three counters. L3 placement used all six and reached
1,251 M/s versus 353 M/s for modulo and 1,250 M/s for TLS (six 75 ms
rseq runs without scrapes). Dense CPU numbering alone would resolve
these collisions.

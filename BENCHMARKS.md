# CPU-local counter experiments

For a counter that only needs a total, fixed shards are a strong baseline.
On this machine they were cheaper to update than CPU-local storage and
had similar scrape times. CPU-local storage kept scrape time roughly flat
as the number of writers increased, while preserving distinct CPU IDs.

## Concurrent counters

Run `cargo bench --bench counters` on Linux. Set `MS` to change the duration
of each case, for example `MS=1000 cargo bench --bench counters`.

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

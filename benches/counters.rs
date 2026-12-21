//! Linux throughput and concurrent scrape benchmark.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod common;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The CPU selection benchmark needs Linux.");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run();
}

#[cfg(target_os = "linux")]
mod linux {
    use super::common::*;
    use nix::{
        sched::{CpuSet, sched_getaffinity, sched_setaffinity},
        unistd::Pid,
    };
    use std::{
        hint::black_box,
        sync::{
            Barrier, OnceLock,
            atomic::{AtomicUsize, Ordering::Relaxed},
        },
        thread,
        time::{Duration, Instant},
    };
    use thread_local::ThreadLocal;

    trait Metric: Sync {
        fn increment(&self);
        fn total(&self) -> u64;
    }

    impl Metric for Counter {
        fn increment(&self) {
            self.fetch_add(1, Relaxed);
        }
        fn total(&self) -> u64 {
            self.load(Relaxed)
        }
    }

    struct PerThread<const RMW: bool>(ThreadLocal<Counter>);

    impl<const RMW: bool> Metric for PerThread<RMW> {
        fn increment(&self) {
            let c = self.0.get_or_default();
            // Only this thread updates its slot. Scrapers still need atomic loads.
            if RMW {
                c.fetch_add(1, Relaxed);
            } else {
                c.store(c.load(Relaxed).wrapping_add(1), Relaxed);
            }
        }
        fn total(&self) -> u64 {
            self.0.iter().map(|c| c.load(Relaxed)).sum()
        }
    }

    struct Fixed<const N: usize, const CPU: bool = false>([Counter; N]);

    impl<const N: usize, const CPU: bool> Default for Fixed<N, CPU> {
        fn default() -> Self {
            Self(std::array::from_fn(|_| Counter::default()))
        }
    }

    impl<const N: usize, const CPU: bool> Metric for Fixed<N, CPU> {
        fn increment(&self) {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            thread_local! { static ID: usize = NEXT.fetch_add(1, Relaxed); }
            let key = if CPU {
                cpu_local::current_cpu().unwrap() as usize
            } else {
                ID.with(|id| *id)
            };
            self.0[key % N].fetch_add(1, Relaxed);
        }
        fn total(&self) -> u64 {
            self.0.iter().map(|c| c.load(Relaxed)).sum()
        }
    }

    struct PerCpu<T>(T);
    impl<T: Table> Metric for PerCpu<T> {
        fn increment(&self) {
            self.0
                .slot(cpu_local::current_cpu().unwrap())
                .fetch_add(1, Relaxed);
        }
        fn total(&self) -> u64 {
            self.0.sum()
        }
    }

    fn pin(cpu: usize) {
        let mut mask = CpuSet::new();
        mask.set(cpu).unwrap();
        sched_setaffinity(Pid::from_raw(0), &mask).unwrap();
    }

    fn measure(
        name: &str,
        metric: impl Metric,
        workers: usize,
        cpus: &[usize],
        scrape: &str,
        duration: Duration,
    ) {
        let ready = Barrier::new(workers + 1);
        let start = OnceLock::<Instant>::new();
        let mut latencies = Vec::new();
        let results = thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|id| {
                    let metric = &metric;
                    let ready = &ready;
                    let start = &start;
                    scope.spawn(move || {
                        if !cpus.is_empty() {
                            pin(cpus[id % cpus.len()]);
                        }
                        for _ in 0..10000 {
                            metric.increment();
                        }
                        ready.wait();
                        let begin = *start.wait();
                        let mut n = 0u64;
                        loop {
                            for _ in 0..256 {
                                metric.increment();
                            }
                            n += 256;
                            let elapsed = begin.elapsed();
                            if elapsed >= duration {
                                return (n, elapsed);
                            }
                        }
                    })
                })
                .collect();
            let mask = sched_getaffinity(Pid::from_raw(0)).unwrap();
            if !cpus.is_empty()
                && let Some(cpu) = (0..CpuSet::count())
                    .rev()
                    .find(|i| mask.is_set(*i).unwrap() && !cpus.contains(i))
            {
                pin(cpu);
            }
            ready.wait();
            let begin = Instant::now();
            start.set(begin).unwrap();
            let mut previous = 0;
            while scrape != "off" && begin.elapsed() < duration {
                let t = Instant::now();
                let count = black_box(metric.total());
                latencies.push(t.elapsed().as_nanos());
                assert!(count >= previous);
                previous = count;
                if scrape == "periodic" {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            sched_setaffinity(Pid::from_raw(0), &mask).unwrap();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        let count: u64 = results.iter().map(|r| r.0).sum();
        let elapsed = results.iter().map(|r| r.1).max().unwrap().as_secs_f64();
        assert_eq!(metric.total(), count + workers as u64 * 10000);
        latencies.sort_unstable();
        let pct = |p: usize| {
            latencies
                .get((latencies.len() * p).saturating_sub(1) / 100)
                .copied()
                .unwrap_or(0)
        };
        println!(
            "{name},{workers},{},{scrape},{:.2},{},{},{}",
            cpus.len(),
            count as f64 / elapsed / 1e6,
            latencies.len(),
            pct(50),
            pct(99)
        );
    }

    pub fn run() {
        let mask = sched_getaffinity(Pid::from_raw(0)).unwrap();
        let available: Vec<_> = (0..CpuSet::count())
            .filter(|&i| mask.is_set(i).unwrap())
            .collect();
        let n = available.len().min(12);
        let flat = std::env::args().any(|arg| arg == "--flat");
        let reverse = std::env::args().any(|arg| arg == "--reverse");
        let duration =
            Duration::from_millis(std::env::var("MS").map_or(200, |v| v.parse().unwrap()));
        println!("metric,workers,pinned_cpus,scrape,mops,samples,p50_ns,p99_ns");
        for (workers, width, scrape) in [
            (1, 1, "off"),
            (4, n.min(4), "off"),
            (n, n, "off"),
            (n, n, "periodic"),
            (n, n, "busy"),
            (4 * n, n, "periodic"),
            (4 * n, 0, "periodic"),
            (16 * n, n, "periodic"),
        ] {
            let cpus = &available[..width];
            macro_rules! bench {
                ($name:expr, $metric:expr) => {
                    measure($name, $metric, workers, cpus, scrape, duration)
                };
            }
            if flat {
                macro_rules! compare {
                    ($n:literal) => {
                        if reverse {
                            bench!(concat!("cpu", $n), Fixed::<$n, true>::default());
                            bench!(concat!("tls", $n), Fixed::<$n>::default());
                        } else {
                            bench!(concat!("tls", $n), Fixed::<$n>::default());
                            bench!(concat!("cpu", $n), Fixed::<$n, true>::default());
                        }
                    };
                }
                compare!(4);
                compare!(16);
                compare!(64);
                continue;
            }
            bench!("global", Counter::default());
            bench!("thread", PerThread::<false>(ThreadLocal::new()));
            bench!("thread-rmw", PerThread::<true>(ThreadLocal::new()));
            bench!("fixed64", Fixed::<64>::default());
            bench!("fixed128", Fixed::<128>::default());
            bench!("exp", PerCpu(Exponential::default()));
            bench!("radix16", PerCpu(Radix16::default()));
            bench!("radix64", PerCpu(Radix64::default()));
            bench!("boxed64", PerCpu(Boxed64::default()));
            bench!("linear64", PerCpu(Linear64::default()));
        }
    }
}

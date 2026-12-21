//! Synthetic IDs isolate storage costs from CPU selection and migration.
#![forbid(unsafe_code)]

mod common;

use common::*;
use cpu_local::CpuLocal;
use crossbeam_utils::CachePadded;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    hint::black_box,
    process::Command,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

#[global_allocator]
static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn rss_bytes() -> Option<usize> {
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    let line = rollup.lines().find(|line| line.starts_with("Rss:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<usize>().ok()? * 1024)
}

fn measure<T: Table>(name: &str, case: &str, ids: &[u32]) {
    // Each case runs in a new process. Batching reduces page rounding noise.
    let mut tables = Vec::<T>::with_capacity(32);
    let before = rss_bytes();
    let region = Region::new(ALLOCATOR);
    let start = Instant::now();
    for _ in 0..32 {
        let table = T::default();
        for &id in ids {
            table.slot(id).fetch_add(1, Relaxed);
        }
        tables.push(table);
    }
    let first = start.elapsed().as_nanos() / 32;
    let bytes = region.change();
    let rss = before
        .zip(rss_bytes())
        .map(|(a, b)| b.saturating_sub(a) / 32);
    let allocations = bytes.allocations / 32;
    let retained = size_of::<T>() + (bytes.bytes_allocated - bytes.bytes_deallocated) / 32;
    let table = &tables[0];
    let start = Instant::now();
    for _ in 0..10000 {
        for &id in ids {
            table.slot(black_box(id)).fetch_add(1, Relaxed);
        }
    }
    let update = start.elapsed().as_secs_f64() * 1e9 / (10000 * ids.len()) as f64;
    assert_eq!(table.sum(), 10001 * ids.len() as u64);
    let start = Instant::now();
    for _ in 0..10000 {
        black_box(black_box(table).sum());
    }
    let scrape = start.elapsed().as_secs_f64() * 1e9 / 10000.;
    println!(
        "{name},{case},{first},{update:.2},{scrape:.2},{retained},{allocations},{}",
        rss.map(|x| x.to_string()).unwrap_or_default()
    );
}

fn grouping() {
    let region = Region::new(ALLOCATOR);
    let grouped = CpuLocal::<CachePadded<[AtomicU64; 8]>>::new();
    let separate: [Radix64; 8] = std::array::from_fn(|_| Radix64::new());
    for id in 0..12 {
        grouped.get_or_init_at(id, Default::default);
    }
    let grouped_bytes = size_of_val(&grouped) + region.change().bytes_allocated;
    let region = Region::new(ALLOCATOR);
    for table in &separate {
        for id in 0..12 {
            table.slot(id);
        }
    }
    let separate_bytes = size_of_val(&separate) + region.change().bytes_allocated;
    eprintln!("8 counters on 12 IDs: grouped {grouped_bytes} B, separate {separate_bytes} B");
}

fn main() {
    let cases = ["0-7", "0-63", "1020-1023", "4095", "overflow"];
    let layouts = ["exp", "radix16", "radix64", "boxed64", "linear64"];
    if let Ok(layout) = std::env::var("CPU_LOCAL_LAYOUT") {
        let case = std::env::var("CPU_LOCAL_CASE").unwrap();
        let ids: Vec<_> = match case.as_str() {
            "0-7" => (0..8).collect(),
            "0-63" => (0..64).collect(),
            "1020-1023" => (1020..1024).collect(),
            "4095" => vec![4095],
            "overflow" => vec![4096, 65536, u32::MAX],
            _ => unreachable!(),
        };
        match layout.as_str() {
            "exp" => measure::<Exponential>(&layout, &case, &ids),
            "radix16" => measure::<Radix16>(&layout, &case, &ids),
            "radix64" => measure::<Radix64>(&layout, &case, &ids),
            "boxed64" => measure::<Boxed64>(&layout, &case, &ids),
            "linear64" => measure::<Linear64>(&layout, &case, &ids),
            _ => unreachable!(),
        }
        return;
    }
    println!(
        "layout,ids,first_touch_ns,update_ns,scrape_ns,retained_bytes,allocations,rss_delta_bytes"
    );
    for case in cases {
        for layout in layouts {
            let status = Command::new(std::env::current_exe().unwrap())
                .env("CPU_LOCAL_LAYOUT", layout)
                .env("CPU_LOCAL_CASE", case)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
    grouping();
}

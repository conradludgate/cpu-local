use cpu_local::CpuLocal;
use std::sync::{
    Barrier,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use std::thread;

#[test]
fn distinct_slots_survive_offline_and_return() {
    let table = CpuLocal::new();
    let ids = [0, 15, 16, 63, 64, 1020, 1023, 4095, 4096, 4097, u32::MAX];
    let first = table.get_or_init_at(63, || 63);
    for id in ids {
        assert_eq!(*table.get_or_init_at(id, || id), id);
    }
    let mut seen: Vec<_> = table.iter().copied().collect();
    seen.sort_unstable();
    assert_eq!(seen, ids);
    assert!(std::ptr::eq(first, table.get_or_init_at(63, || panic!())));
}

#[test]
fn collisions_and_concurrent_scrapes() {
    let table = CpuLocal::new();
    let start = Barrier::new(9);
    let initialized = AtomicUsize::new(0);
    let ids = [63, 64, 4095, 4096, u32::MAX];
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                start.wait();
                for _ in 0..1000 {
                    for id in ids {
                        let slot = table.get_or_init_at(id, || {
                            initialized.fetch_add(1, Relaxed);
                            (id, AtomicU64::new(0))
                        });
                        assert_eq!(slot.0, id);
                        slot.1.fetch_add(1, Relaxed);
                    }
                }
            });
        }
        start.wait();
        for _ in 0..1000 {
            let mut seen = Vec::new();
            for (id, count) in table.iter() {
                assert!(!seen.contains(id));
                seen.push(*id);
                assert!(count.load(Relaxed) <= 8000);
            }
        }
    });
    assert_eq!(initialized.load(Relaxed), ids.len());
    assert_eq!(table.iter().count(), ids.len());
    for (_, count) in table.iter() {
        assert_eq!(count.load(Relaxed), 8000);
    }
}

#[test]
fn scrape_does_not_wait_for_initializer() {
    let table = CpuLocal::new();
    for id in [0, 4096] {
        table.get_or_init_at(id, || {
            assert!(!table.iter().any(|&v| v == id));
            id
        });
    }
    assert_eq!(table.iter().count(), 2);
}

#[test]
fn retry_after_panic() {
    let table = CpuLocal::new();
    for id in [64, u32::MAX] {
        assert!(std::panic::catch_unwind(|| table.get_or_init_at(id, || panic!())).is_err());
        assert!(!table.iter().any(|&v| v == id));
        assert_eq!(*table.get_or_init_at(id, || id), id);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn unpinned_writers() {
    let table = CpuLocal::<AtomicU64>::new();
    thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for _ in 0..2000 {
                    table.get_or_default().unwrap().fetch_add(1, Relaxed);
                }
            });
        }
    });
    assert_eq!(table.iter().map(|c| c.load(Relaxed)).sum::<u64>(), 16000);
}

#[cfg(target_os = "linux")]
#[test]
fn follows_affinity_changes() {
    use nix::sched::{CpuSet, sched_getaffinity, sched_setaffinity};
    use nix::unistd::Pid;

    // Keep the runner's affinity unchanged even if the assertions fail.
    thread::spawn(|| {
        let me = Pid::from_raw(0);
        let allowed = sched_getaffinity(me).unwrap();
        let ids: Vec<_> = (0..CpuSet::count())
            .filter(|&id| allowed.is_set(id).unwrap())
            .take(4)
            .collect();
        let table = CpuLocal::new();
        for &id in ids.iter().chain(ids.iter().rev()) {
            let mut mask = CpuSet::new();
            mask.set(id).unwrap();
            sched_setaffinity(me, &mask).unwrap();
            assert_eq!(cpu_local::current_cpu().unwrap(), id as u32);
            assert_eq!(*table.get_or_init(|| id).unwrap(), id);
        }
        assert_eq!(table.iter().count(), ids.len());
    })
    .join()
    .unwrap();
}

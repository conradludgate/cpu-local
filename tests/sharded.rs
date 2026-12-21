use cpu_local::{Sharded, Strategy};
use std::{
    env, io,
    process::Command,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    thread,
};

#[test]
fn initializes_each_shard_once() {
    let mut next = 0;
    let table = Sharded::builder()
        .shards(5)
        .strategy(Strategy::Thread)
        .build(|| {
            next += 1;
            next
        })
        .unwrap();
    assert_eq!(table.shard_count(), 8);
    assert!(table.iter().copied().eq(1..=8));
    assert!(std::ptr::eq(table.get(), table.get()));
    assert_eq!(next, 8);
}

#[test]
fn collisions_preserve_updates() {
    for strategy in [Strategy::Thread, Strategy::Cpu] {
        let table = Sharded::builder()
            .strategy(strategy)
            .shards(2)
            .build(AtomicU64::default)
            .unwrap();
        thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..10_000 {
                        table.get().fetch_add(1, Relaxed);
                    }
                });
            }
        });
        assert_eq!(table.iter().map(|c| c.load(Relaxed)).sum::<u64>(), 160_000);
        assert_eq!(table.shard_count(), 2);
        if strategy == Strategy::Thread {
            assert!(table.iter().all(|c| c.load(Relaxed) > 0));
        }
    }
}

#[test]
fn invalid_counts_fail_before_initialization() {
    for n in [0, usize::MAX] {
        let result = Sharded::<u8>::builder()
            .shards(n)
            .strategy(Strategy::Thread)
            .build(|| panic!());
        assert!(matches!(result,Err(e) if e.kind()==io::ErrorKind::InvalidInput));
    }
}

#[test]
fn environment() {
    // Each child gets its own environment without changing the test runner's.
    if let Ok(case) = env::var("CPU_LOCAL_TEST_CASE") {
        let parallelism = thread::available_parallelism().map_or(1, usize::from);
        match case.as_str() {
            "defaults" => {
                let table = Sharded::new(u32::default).unwrap();
                assert_eq!(table.strategy(), Strategy::Thread);
                assert_eq!(table.shard_count(), parallelism.next_power_of_two());
            }
            "configured" => {
                let table = Sharded::new(u32::default).unwrap();
                assert_eq!(table.strategy(), Strategy::Cpu);
                assert_eq!(table.shard_count(), (parallelism * 2).next_power_of_two());
                let table = Sharded::builder()
                    .strategy(Strategy::Auto)
                    .build(u32::default)
                    .unwrap();
                assert_eq!(table.strategy(), Strategy::Thread);
                assert_eq!(table.shard_count(), (parallelism * 2).next_power_of_two());
            }
            "invalid" => {
                assert!(
                    matches!(Sharded::new(u32::default),Err(e) if e.kind()==io::ErrorKind::InvalidInput)
                );
                let table = Sharded::builder()
                    .strategy(Strategy::Thread)
                    .shards(1)
                    .build(u32::default)
                    .unwrap();
                assert_eq!(table.shard_count(), 1);
            }
            _ => panic!(),
        }
        return;
    }
    for (case, strategy, count) in [
        ("defaults", None, None),
        ("configured", Some("cpu"), Some("2x")),
        ("invalid", Some("unknown"), Some("4")),
        ("invalid", Some("auto"), Some("0x")),
        ("invalid", Some("auto"), Some("bad")),
    ] {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(["--exact", "environment"])
            .env("CPU_LOCAL_TEST_CASE", case)
            .env_remove("CPU_LOCAL_STRATEGY")
            .env_remove("CPU_LOCAL_SHARDS");
        if let Some(value) = strategy {
            cmd.env("CPU_LOCAL_STRATEGY", value);
        }
        if let Some(value) = count {
            cmd.env("CPU_LOCAL_SHARDS", value);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

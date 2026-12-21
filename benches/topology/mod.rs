//! Linux cache and core identities, restricted to CPUs allowed at startup.
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Default)]
pub struct Topology {
    // L3 sharing set -> SMT sibling set -> allowed logical CPUs.
    domains: BTreeMap<String, BTreeMap<String, Vec<usize>>>,
}

impl Topology {
    pub fn detect(cpus: &[usize]) -> Self {
        let mut topology = Self::default();
        for &cpu in cpus {
            let path = Path::new("/sys/devices/system/cpu").join(format!("cpu{cpu}"));
            let cache = fs::read_dir(path.join("cache"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|dir| {
                    fs::read_to_string(dir.join("level")).is_ok_and(|s| s.trim() == "3")
                        && fs::read_to_string(dir.join("type")).is_ok_and(|s| s.trim() == "Unified")
                })
                .expect("expected a unified L3 cache in Linux sysfs");
            let shared = fs::read_to_string(cache.join("shared_cpu_list")).unwrap();
            let siblings = fs::read_to_string(path.join("topology/thread_siblings_list")).unwrap();
            topology
                .domains
                .entry(shared)
                .or_default()
                .entry(siblings)
                .or_default()
                .push(cpu);
        }
        topology
    }

    pub fn primary_cpus(&self) -> Vec<usize> {
        let mut cpus: Vec<_> = self
            .domains
            .values()
            .flat_map(|cores| cores.values().map(|ids| ids[0]))
            .collect();
        cpus.sort_unstable();
        cpus
    }

    pub fn distribute(&self, shards: &mut [u16], budget: usize) {
        assert!(budget >= self.domains.len(), "each L3 domain needs a shard");
        let mut groups: Vec<_> = self.domains.values().collect();
        groups.sort_by_key(|cores| cores.values().flatten().min().copied());
        let total = groups.iter().map(|g| g.len()).sum::<usize>();
        let mut assigned = 0;
        let mut processed = 0;
        // Round cumulative shares, reserving at least one shard per remaining domain.
        for (i, cores) in groups.iter().enumerate() {
            processed += cores.len();
            let end = ((budget * processed + total / 2) / total)
                .clamp(assigned + 1, budget - (groups.len() - i - 1));
            let mut sorted: Vec<_> = cores.values().collect();
            sorted.sort_by_key(|ids| ids[0]);
            for (index, siblings) in sorted.into_iter().enumerate() {
                let shard = assigned + index % (end - assigned);
                for &cpu in siblings {
                    shards[cpu] = shard.try_into().unwrap();
                }
            }
            assigned = end;
        }
    }
}

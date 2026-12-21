//! Linux cache and core identities, restricted to CPUs allowed at startup.
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Default)]
pub struct Topology {
    // L3 sharing set -> SMT sibling set -> allowed logical CPUs.
    pub domains: BTreeMap<String, BTreeMap<String, Vec<usize>>>,
}

impl Topology {
    pub fn detect(cpus: &[usize]) -> io::Result<Self> {
        let mut topology = Self::default();
        for &cpu in cpus {
            let path = Path::new("/sys/devices/system/cpu").join(format!("cpu{cpu}"));
            let cache = fs::read_dir(path.join("cache"))?
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .find(|dir| {
                    fs::read_to_string(dir.join("level")).is_ok_and(|s| s.trim() == "3")
                        && fs::read_to_string(dir.join("type")).is_ok_and(|s| s.trim() == "Unified")
                })
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "no unified L3 cache in sysfs")
                })?;
            let shared = fs::read_to_string(cache.join("shared_cpu_list"))?;
            let siblings = fs::read_to_string(path.join("topology/thread_siblings_list"))?;
            topology
                .domains
                .entry(shared)
                .or_default()
                .entry(siblings)
                .or_default()
                .push(cpu);
        }
        Ok(topology)
    }

    pub fn distribute(&self, budget: usize, mut assign: impl FnMut(usize, usize)) {
        assert!(budget > 0);
        let mut groups: Vec<_> = self.domains.values().collect();
        groups.sort_by_key(|cores| cores.values().flatten().min().copied());
        // When domains must share, keep each domain on a single shard.
        if budget < groups.len() {
            for (i, cores) in groups.iter().enumerate() {
                for &cpu in cores.values().flatten() {
                    assign(cpu, i * budget / groups.len());
                }
            }
            return;
        }
        let total = groups.iter().map(|g| g.len()).sum::<usize>();
        let budget = budget.min(total);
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
                    assign(cpu, shard);
                }
            }
            assigned = end;
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn uneven_domains_and_sparse_siblings() {
        let mut topology = super::Topology::default();
        for (domain, cores) in [("a", vec![1, 3]), ("b", vec![8, 10, 12, 14])] {
            for cpu in cores {
                topology
                    .domains
                    .entry(domain.into())
                    .or_default()
                    .insert(cpu.to_string(), vec![cpu, cpu + 16]);
            }
        }
        for (count, expected) in [
            (1, [0; 6]),
            (3, [0, 0, 1, 2, 1, 2]),
            (8, [0, 1, 2, 3, 4, 5]),
        ] {
            let mut map = [usize::MAX; 32];
            topology.distribute(count, |cpu, id| map[cpu] = id);
            assert_eq!([1, 3, 8, 10, 12, 14].map(|id| map[id]), expected);
            assert_eq!(map[..16], map[16..]);
        }
    }
}

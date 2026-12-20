//! Host work counters. No clock or dispatch changes when collecting them.
use super::{Board, RAM_SIZE};

pub(super) struct Profile {
    pcs: Vec<u64>,
    ops: [u64; 64],
    grants: [u64; 4],
    cycles: u64,
    vu: [u64; 2],
}

impl Profile {
    pub(super) fn new() -> Self {
        Self {
            pcs: vec![0; RAM_SIZE / 64],
            ops: [0; 64],
            grants: [0; 4],
            cycles: 0,
            vu: [0; 2],
        }
    }

    #[inline]
    pub(super) fn visit(&mut self, address: u32, instruction: u32) {
        if let Some(counter) = self.pcs.get_mut(address as usize / 64) {
            *counter += 1;
        }
        self.ops[(instruction >> 26) as usize] += 1;
    }

    pub(super) fn record(&mut self, b: &Board, budget: u32, spent: u32) {
        self.cycles += u64::from(spent);
        self.grants[match budget {
            0..=2 => 0,
            3..=16 => 1,
            17..=128 => 2,
            _ => 3,
        }] += 1;
        self.vu[0] += u64::from(b.vu0.running) * u64::from(spent);
        self.vu[1] += u64::from(b.vu1.running) * u64::from(spent);
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let visits: u64 = self.ops.iter().sum();
        eprintln!(
            "EE cycles={} decoded={visits} budgets={:?} vu={:?}",
            self.cycles, self.grants, self.vu
        );
        for (name, entries, shift) in [("pc", self.pcs.as_slice(), 6), ("op", &self.ops[..], 0)] {
            let mut hotspots: Vec<_> = entries
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, count)| count > 0)
                .collect();
            hotspots.sort_unstable_by_key(|&(_, count)| std::cmp::Reverse(count));
            for (address, count) in hotspots.into_iter().take(24) {
                eprintln!("EE {name} {:#010x} {count}", address << shift);
            }
        }
    }
}

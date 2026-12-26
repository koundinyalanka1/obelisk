//! Host work counters. No clock or dispatch changes when collecting them.
use super::{Board, RAM_SIZE};

pub(super) struct Profile {
    pcs: Vec<u64>,
    ops: [u64; 64],
    grants: [u64; 4],
    short: Vec<u64>,
    cycles: u64,
    vu: [u64; 2],
    vu1_pc: [u64; 2048],
    upper: [u64; 192],
    lower: [u64; 257],
}

impl Profile {
    pub(super) fn new() -> Self {
        Self {
            pcs: vec![0; RAM_SIZE / 64],
            ops: [0; 64],
            grants: [0; 4],
            short: vec![0; 1 << 15],
            cycles: 0,
            vu: [0; 2],
            vu1_pc: [0; 2048],
            upper: [0; 192],
            lower: [0; 257],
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
        if budget <= 2 {
            let flags = u16::from(b.vu1_running())
                | u16::from(b.kick.is_some()) << 1
                | u16::from(b.vif[1].waiting(b.vu1_running(), &b.gif)) << 2
                | u16::from(b.gif.can_drain()) << 3
                | u16::from(b.vu0.running) << 4;
            self.short[usize::from(b.dmac.armed_mask() | flags << 10)] += 1;
        }
        self.grants[match budget {
            0..=2 => 0,
            3..=16 => 1,
            17..=128 => 2,
            _ => 3,
        }] += 1;
        self.vu[0] += u64::from(b.vu0.running) * u64::from(spent);
        self.vu[1] += u64::from(b.vu1_running()) * u64::from(spent);
    }

    // Sample at grant boundaries so profiling does not force single steps.
    // Index both halves of the live pair, including MPG code replacements.
    pub(super) fn sample_vu(&mut self, b: &Board) {
        let pc = b.vu1.pc as usize & 2047;
        let pair = u64::from_le_bytes(b.vu1.code().as_chunks::<8>().0[pc]);
        let (lo, hi) = (pair as u32, (pair >> 32) as u32);
        let sub = |w: u32| (w >> 4 & 0x7c | w & 3) as usize;
        let upper = if hi & 63 >= 60 {
            64 + sub(hi)
        } else {
            (hi & 63) as usize
        };
        let lower = if hi >> 31 != 0 {
            256
        } else if lo >> 25 == 64 && lo & 63 >= 60 {
            128 + sub(lo)
        } else {
            (lo >> 25) as usize
        };
        self.vu1_pc[pc] += 1;
        self.upper[upper] += 1;
        self.lower[lower] += 1;
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let visits: u64 = self.ops.iter().sum();
        eprintln!(
            "EE cycles={} decoded={visits} budgets={:?} vu={:?}",
            self.cycles, self.grants, self.vu
        );
        let mut short: Vec<_> = self
            .short
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, count)| count != 0)
            .collect();
        short.sort_unstable_by_key(|&(_, count)| std::cmp::Reverse(count));
        for (key, count) in short.into_iter().take(8) {
            eprintln!(
                "EE short dma={:#05x} flags={:#04x} grants={count}",
                key & 1023,
                key >> 10
            );
        }
        for (name, entries, shift) in [
            ("pc", self.pcs.as_slice(), 6),
            ("op", &self.ops[..], 0),
            ("vu1_pc", &self.vu1_pc[..], 0),
            ("vu1_upper", &self.upper[..], 0),
            ("vu1_lower", &self.lower[..], 0),
        ] {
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

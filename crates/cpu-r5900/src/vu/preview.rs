//! A speculative VU1 run, owned first by the predictor then by the board.
//! Neither thread holds a reference to the other's memory.
use super::{Flags, Registers, Vu1, Vu1Cache};
use alloc::vec::Vec;

struct Access {
    index: u16,
    before: [u8; 16],
    after: [u8; 16],
}

struct Run {
    epoch: u64,
    top: u16,
    itop: u16,
    before: Registers,
    after: Registers,
    cycles: u32,
    complete: bool,
    efu: u16,
    used: [[u64; 16]; 2],
}

/// A reusable result buffer. Stores retain their inputs too, since writes
/// can touch only part of a quadword and the board may rewind later.
pub struct Preview {
    run: Option<Run>,
    memory: Vec<Access>,
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            run: None,
            memory: Vec::with_capacity(1024),
        }
    }
}

impl Vu1 {
    /// Fork the execution state. The copy keeps its own decode-cache
    /// identity. A program upload on either side invalidates the match.
    pub fn snapshot_from(&mut self, source: &Self) {
        if self.source != Some(source.epoch) {
            self.code_mut().copy_from_slice(source.code());
            self.source = Some(source.epoch);
        }
        self.data.copy_from_slice(&source.data);
        self.restore(source.registers());
        self.cmsar = source.cmsar;
        self.top = source.top;
        self.itop = source.itop;
        self.unmark();
    }
}

impl Preview {
    /// Run the private copy up to a kick, stop, exception or budget.
    /// Exceptions stay on the board's normal interpreter path.
    pub fn predict(
        &mut self,
        shadow: &mut Vu1,
        cache: &mut Vu1Cache,
        limit: u32,
    ) -> Result<u32, u8> {
        self.run = None;
        let Some(epoch) = shadow.source else {
            return Ok(0);
        };
        shadow.efu_seen = 0;
        shadow.mark();
        let (cycles, event) = shadow.run_to_kick(cache, limit);
        let before = shadow.undo.saved.take().unwrap();
        event?;
        if cycles == 0 {
            return Ok(0);
        }
        let used = shadow.undo.used;
        let [reads, writes] = &used;
        let old = shadow.old.as_chunks::<16>().0;
        let data = shadow.data.as_chunks::<16>().0;
        self.memory.clear();
        for i in 0..reads.len() {
            let mut bits = reads[i] | writes[i];
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let at = i * 64 + bit;
                self.memory.push(Access {
                    index: at as u16,
                    before: if writes[i] >> bit & 1 != 0 {
                        old[at]
                    } else {
                        data[at]
                    },
                    after: data[at],
                });
                bits &= bits - 1;
            }
        }
        self.run = Some(Run {
            epoch,
            top: shadow.top,
            itop: shadow.itop,
            before,
            after: shadow.registers(),
            cycles,
            complete: cycles < limit,
            efu: shadow.efu_seen,
            used,
        });
        Ok(cycles)
    }

    /// Commit into a newly marked run. A miss changes nothing. Preserve
    /// the live mark and populate exactly the undo log a local run needs.
    pub fn apply(&self, live: &mut Vu1, limit: u32) -> Option<u32> {
        let run = self.run.as_ref()?;
        if live.pc != run.before.pc
            || live.epoch != run.epoch
            || run.cycles > limit
            || (!run.complete && run.cycles != limit)
            || live.top != run.top
            || live.itop != run.itop
            || !same(&run.before, &live.registers())
        {
            return None;
        }
        let data = live.data.as_chunks_mut::<16>().0;
        if self
            .memory
            .iter()
            .any(|a| data[a.index as usize] != a.before)
        {
            return None;
        }
        let old = live.old.as_chunks_mut::<16>().0;
        for access in &self.memory {
            let at = access.index as usize;
            if run.used[1][at / 64] >> (at % 64) & 1 != 0 {
                old[at] = access.before;
                data[at] = access.after;
            }
        }
        if run.efu != 0 {
            live.note_efu(run.efu);
        }
        live.undo.used = run.used;
        live.restore(run.after);
        Some(run.cycles)
    }
}

// Flags compare architecturally by default. Require their internal
// representation too, including the history of each delayed flag.
fn same(a: &Registers, b: &Registers) -> bool {
    let raw = |f: Flags| (f.since, f.odd);
    a == b && raw(a.flags) == raw(b.flags) && a.flag_pipe.map(raw) == b.flag_pipe.map(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;

    fn program() -> Box<Vu1> {
        let mut vu = Box::<Vu1>::default();
        let code = vu.code_mut().as_chunks_mut::<8>().0;
        code.fill(0x000002ff_8000033cu64.to_le_bytes());
        code[0] = 0x000002ff_03000803u64.to_le_bytes(); // SQ.x vf1, 3(vi0)
        code[1] = 0x000002ff_01e20004u64.to_le_bytes(); // LQ vf2, 4(vi0)
        code[5] = 0x000002ff_800006fcu64.to_le_bytes(); // XGKICK
        vu.data.fill(41);
        vu.vf[1] = [0x12345678; 4];
        vu.start(0);
        vu
    }

    #[test]
    fn commit_checks_inputs_before_stores_and_can_be_rewound() {
        let mut live = program();
        let mut shadow = Box::<Vu1>::default();
        let mut cache = Box::<Vu1Cache>::default();
        let mut result = Preview::default();
        shadow.snapshot_from(&live);
        assert_eq!(result.predict(&mut shadow, &mut cache, 32), Ok(5));
        live.mark();
        // The second access fails. The earlier partial store cannot escape.
        for at in [4 * 16, 3 * 16 + 15] {
            live.data[at] ^= 1;
            assert_eq!(result.apply(&mut live, 32), None);
            assert_eq!(live.data[48], 41);
            assert_eq!(live.pc, 0);
            live.data[at] ^= 1;
        }
        live.data[80] = 9;
        assert_eq!(result.apply(&mut live, 32), Some(5));
        assert!(live.touched(3, 1) && live.touched(4, 1));
        assert!(same(&live.registers(), &shadow.registers()));
        assert_eq!(live.quad(3) as u32, 0x12345678);
        assert_eq!(live.data[80], 9);
        live.rewind(&mut cache, 0);
        assert_eq!(live.data[48], 41);
        assert_eq!(live.data[80], 9);
        assert_eq!(live.pc, 0);
    }

    #[test]
    fn a_private_efu_operation_is_reported_only_after_validation() {
        let mut live = program();
        let mut shadow = Box::<Vu1>::default();
        let mut cache = Box::<Vu1Cache>::default();
        let mut result = Preview::default();
        // ERCPR P,VF01x. Arithmetic and its diagnostic both stay private.
        live.code_mut()[..4].copy_from_slice(&0x80000fbeu32.to_le_bytes());
        live.vf[1][0] = 0x40000000;
        shadow.snapshot_from(&live);
        assert_eq!(result.predict(&mut shadow, &mut cache, 32), Ok(5));
        assert_eq!(shadow.efu_seen, 1 << 10);
        live.mark();
        assert_eq!(result.apply(&mut live, 1), None);
        assert_eq!(live.efu_seen, 0);
        assert_eq!(live.p, 0);
        assert_eq!(result.apply(&mut live, 32), Some(5));
        assert_eq!(live.efu_seen, 1 << 10);
        assert_eq!(live.p, 0x3f000000);
    }

    #[test]
    fn reject_wrong_budget_pipeline_registers_or_program() {
        let mut live = program();
        let mut shadow = Box::<Vu1>::default();
        let mut cache = Box::<Vu1Cache>::default();
        let mut result = Preview::default();
        shadow.snapshot_from(&live);
        assert_eq!(result.predict(&mut shadow, &mut cache, 4), Ok(4));
        live.mark();
        assert_eq!(result.apply(&mut live, 3), None);
        assert_eq!(result.apply(&mut live, 5), None);
        live.pending[0] = 16;
        assert_eq!(result.apply(&mut live, 4), None);
        live.pending[0] = 0;
        live.top = 6;
        assert_eq!(result.apply(&mut live, 4), None);
        live.top = 0;
        live.vf[31][3] = 22;
        assert_eq!(result.apply(&mut live, 4), None);
        live.vf[31][3] = 0;
        live.code_mut()[0] ^= 1;
        assert_eq!(result.apply(&mut live, 4), None);
        assert_eq!(live.pc, 0);
        shadow.snapshot_from(&live);
        shadow.code_mut()[0] ^= 1;
        assert_eq!(result.predict(&mut shadow, &mut cache, 4), Ok(0));
    }
}

//! Settled register behavior, separately from the CPU/port timing tests.
//! Inputs and all expected outputs are independent hardware vectors from
//! JaCzekanski/ps1-tests (MIT). No firmware, host compiler or network required.

use super::*;

const COUNT: usize = 1150;
const RECORD: usize = (64 + 1 + 64) * 4;
const CASES: &[u8; COUNT * RECORD] =
    include_bytes!("../../../../../../tests/bench-suite/fixtures/gte/test-all.le32");

#[test]
fn all_upstream_hardware_register_vectors() {
    let mut groups = [0; 65];
    for (i, record) in CASES.as_chunks::<RECORD>().0.iter().enumerate() {
        let word = |n: usize| u32::from_le_bytes(record.as_chunks::<4>().0[n]);
        let mut g = Gte::default();
        // The upstream runner clears all registers by writing each in order,
        // including LZCS (its resulting LZCR is 32) and FLAG.
        for zero in [true, false] {
            for r in 0..64 {
                let v = if zero { 0 } else { word(r) };
                if r < 32 {
                    g.write_data(r as u8, v);
                } else {
                    g.write_control((r - 32) as u8, v);
                }
            }
        }
        let cmd = word(64);
        if cmd == u32::MAX {
            groups[64] += 1;
        } else {
            assert!(g.command(cmd & 0x01ff_ffff), "case {}, {cmd:08x}", i + 1);
            groups[(cmd & 63) as usize] += 1;
        }
        for r in 0..64 {
            let actual = if r < 32 {
                g.read_data(r as u8)
            } else {
                g.read_control((r - 32) as u8)
            };
            let expect = word(65 + r);
            assert_eq!(
                actual,
                expect,
                "test-all case {}, opcode {cmd:08x}, r{r}: {actual:08x} != {expect:08x}",
                i + 1
            );
        }
    }
    assert_eq!(groups[64], 50);
    assert_eq!(groups.iter().filter(|&&n| n == 50).count(), 23);
}

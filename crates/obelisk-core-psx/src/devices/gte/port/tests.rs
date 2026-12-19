use super::*;
use crate::ps1::{Halt, Machine};
use cpu_r3000a::{Bus, Width};
use obelisk_media::{MediaError, MediaResult, ReadAt};

const ENTRY: u32 = 0x8001_0000;
const SF: u32 = 1 << 19;
const NEW: u32 = 0x0003_0004;
const OLD: u32 = 0x0001_0002;

struct Image([u8; 4096]);

impl ReadAt for Image {
    fn byte_len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        let at = offset as usize;
        dst.copy_from_slice(
            self.0
                .get(at..at + dst.len())
                .ok_or(MediaError::Truncated)?,
        );
        Ok(())
    }
}

fn machine(code: &[u32]) -> Machine {
    let mut image = Image([0; 4096]);
    image.0[..8].copy_from_slice(b"PS-X EXE");
    for (offset, value) in [(0x10, ENTRY), (0x18, ENTRY), (0x1c, 2048)] {
        image.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (dst, word) in image.0[2048..]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([0x4081_6000].iter().chain(code))
    {
        dst.copy_from_slice(&word.to_le_bytes());
    }
    let mut m = Machine::load(&mut image).unwrap();
    m.cpu.set_reg(1, (1 << 30) | 0x401); // CU2, IP2 enabled
    assert_eq!(instruction(&mut m), 1); // MTC0 r1,SR
    m
}

// Use the real scheduler arbitration, bus decoder, CPU and advancing port.
// The tests without DMA request one whole CPU instruction at a time.
fn instruction(m: &mut Machine) -> u32 {
    let start = m.gte.now;
    loop {
        let cost = m.step_devices() as u32;
        m.advance_time(cost);
        assert_eq!(m.halt(), None);
        if m.gte.retry.is_none() {
            return (m.gte.now - start) as u32;
        }
    }
}

fn mov(rs: u32, rt: u32, rd: u8) -> u32 {
    0x4800_0000 | rs << 21 | rt << 16 | u32::from(rd) << 11
}

fn mem(store: bool, reg: u8) -> u32 {
    if store {
        0xe800_0104 | u32::from(reg) << 16
    } else {
        0xc800_0100 | u32::from(reg) << 16
    }
}

fn cmd(word: u32) -> u32 {
    0x4a00_0000 | word
}

#[test]
fn cached_gsd_six_arms_all_five_spacings() {
    // https://psx.wiki/tests/gte-store-delay/ -- each row, not just endpoints.
    for (arm, expected) in [
        ("SQR_M", [3, 4, 9, 9, 9]),
        ("SQR_L", [3, 4, 9, 9, 9]),
        ("OP_C", [5, 5, 7, 7, 7]),
        ("RD_M", [2, 2, 3, 3, 3]),
        ("RD_C", [5, 5, 7, 7, 7]),
        ("SW_M", [2, 2, 3, 3, 3]),
    ] {
        for (gap, want) in expected.into_iter().enumerate() {
            let control = matches!(arm, "OP_C" | "RD_C");
            let (write, reg, old, new) = if control { (6, 2, 5, 7) } else { (4, 9, 2, 3) };
            let mut code = vec![mov(write, 2, reg), 0, 0, 0, 0];
            code.push(if arm == "SQR_L" {
                mem(false, reg)
            } else {
                mov(write, 3, reg)
            });
            code.extend(core::iter::repeat_n(0, gap));
            match arm {
                "SQR_M" | "SQR_L" => code.extend([cmd(0x28), mov(0, 4, 9)]),
                "OP_C" => code.extend([cmd(0x0c), mov(0, 4, 9)]),
                "RD_M" => code.push(mov(0, 4, reg)),
                "RD_C" => code.push(mov(2, 4, reg)),
                _ => code.push(mem(true, reg)),
            }
            code.push(0); // CPU MFC2/CFC2 load delay
            let mut m = machine(&code);
            m.cpu.set_reg(2, old);
            m.cpu.set_reg(3, new);
            m.gte.regs.write_data(11, 1); // OP MAC1 = RT22*IR3 - RT33*IR2
            m.bus.write(0x100, Width::Word, new).unwrap();
            for _ in &code {
                instruction(&mut m);
            }
            let value = if arm == "SW_M" {
                m.bus.read(0x104, Width::Word).unwrap()
            } else {
                m.cpu.reg(4)
            };
            assert_eq!(value, want, "{arm} gap={gap}");
        }
    }
}

#[test]
fn independent_square_operands_and_overlapping_transfers() {
    // Independent combined case (the hardware sweeps vary ONE input at a
    // time). Two queued writes, other signs/magnitudes, distinct MAC and IR.
    for reverse in [false, true] {
        let mut writes = [mov(4, 2, 10), mov(4, 3, 9)];
        if reverse {
            writes.reverse();
        }
        let code = [writes[0], writes[1], cmd(0x28), mov(0, 4, 25), 0];
        let mut m = machine(&code);
        for (r, v) in [(9, 3), (10, 2), (11, -4)] {
            m.gte.regs.write_data(r, v as u32);
        }
        m.cpu.set_reg(2, (-5i32) as u32);
        m.cpu.set_reg(3, 7);
        for _ in &code {
            instruction(&mut m);
        }
        let values = [9, 10, 11, 25, 26, 27].map(|r| m.gte.read_data(r));
        let want = if reverse {
            [9, 4, 16, 9, 4, 16]
        } else {
            [7, 25, 16, 9, 25, 16]
        };
        assert_eq!(values, want);
        assert_eq!(m.cpu.reg(4), 9);
    }
}

#[test]
fn dcpl_keeps_the_next_vertex_color_loaded_during_the_previous_vertex() {
    let code = [
        cmd(SF | 0x29),
        0,
        0,
        0,
        mov(4, 2, 9),
        mov(4, 3, 10),
        mov(4, 4, 11),
        cmd(SF | 0x29),
        mov(0, 5, 22),
        0,
    ];
    let mut m = machine(&code);
    m.gte.regs.write_data(6, 0x00a0_a0a0);
    for (lane, (first, next)) in [(0x200, 0x1000), (0x400, 0x800), (0x600, 0x400)]
        .into_iter()
        .enumerate()
    {
        m.gte.regs.write_data(9 + lane as u8, first);
        m.cpu.set_reg(2 + lane as u8, next);
    }
    for _ in code {
        instruction(&mut m);
    }
    // Each channel is (160 * IR) >> 12 with a zero depth-cue factor.
    assert_eq!(m.gte.read_data(21), 0x003c_2814);
    assert_eq!(m.cpu.reg(5), 0x0028_50a0);
}

#[test]
fn cached_cmd_added_wait_rounded_for_every_measured_opcode() {
    // Cached CMD stall in hundredths, published by GTETIMING.txt. These are
    // differential pair timings, NOT exact counter-loop totals.
    for (word, hundredths) in [
        (0x01, 1493),
        (0x30, 2301),
        (0x06, 793),
        (0x0c, 593),
        (0x10, 793),
        (0x2a, 1693),
        (0x29, 793),
        (0x11, 793),
        (0x12, 793),
        ((2 << 13) | 0x12, 793),
        (0x1e, 1393),
        (0x20, 2993),
        (0x1b, 1693),
        (0x3f, 3893),
        (0x13, 1893),
        (0x16, 4393),
        (0x1c, 1093),
        (0x14, 1293),
        (0x28, 493),
        (0x2d, 493),
        (0x2e, 593),
        (0x3d, 493),
        (0x3e, 493),
    ] {
        let mut m = machine(&[cmd(word), mov(0, 4, 9)]);
        assert_eq!(instruction(&mut m), 1);
        assert_eq!(instruction(&mut m) - 1, (hundredths + 50) / 100, "{word:x}");
    }
    let mut oracle = Gte::default();
    for op in 0..64 {
        assert_eq!(wait_ticks(op) != 0, oracle.command(op), "op {op:x}");
    }
}

#[test]
fn cached_gap_and_who_interlock_classes() {
    // GAP RTPS: deviations from these measured stalls are <1 guest tick.
    for (gap, hundredths) in [
        (0, 1450),
        (1, 1362),
        (2, 1275),
        (3, 1175),
        (4, 1075),
        (6, 875),
        (8, 675),
        (12, 262),
        (16, -62),
        (20, 0),
        (24, 0),
    ] {
        let mut code = vec![cmd(1)];
        code.extend(core::iter::repeat_n(0, gap));
        code.push(mov(0, 4, 9));
        let mut m = machine(&code);
        for _ in 0..=gap {
            assert_eq!(instruction(&mut m), 1);
        }
        let extra = instruction(&mut m) as i32 - 1;
        assert_eq!(extra, (15 - gap as i32).max(0));
        assert!((extra * 100 - hundredths).abs() < 100);
    }
    for (op, wait) in [(0x28, 5), (1, 15), (0x16, 44)] {
        for (next, extra) in [
            (mov(0, 4, 9), wait),
            (mov(0, 4, 0), wait),
            (mov(2, 4, 31), wait),
            (mov(2, 4, 0), wait),
            (mem(true, 9), wait),
            (cmd(6), wait),
            (mov(4, 4, 0), 0),
            (mov(6, 4, 29), 0),
            (mem(false, 0), 5),
        ] {
            let mut m = machine(&[cmd(op), next]);
            instruction(&mut m);
            // WHO: LWC2 has a six-cycle RAM access but no GTE interlock.
            assert_eq!(instruction(&mut m) - 1, extra, "op={op:x} next={next:x}");
        }
    }
}

fn identity(g: &mut Gte, ctrl_base: u8) {
    for i in [0, 2, 4] {
        g.write_control(ctrl_base + i, 4096);
    }
}

// Recreate small register setups for the published readbacks, not the
// original BIOS executable. As in cpu_next3's cached rows, one varying
// transfer carries 00010002h/00030004h; the other operands are settled.
fn observe(
    word: u32,
    reg: u8,
    dst: u8,
    memory: bool,
    after: bool,
    gap: usize,
    setup: fn(&mut Gte),
) -> u32 {
    let w = if memory {
        mem(false, reg)
    } else {
        mov(4, 3, reg)
    };
    let (a, b) = if after {
        (cmd(word), w)
    } else {
        (w, cmd(word))
    };
    let mut code = vec![a];
    code.extend(core::iter::repeat_n(0, gap));
    code.extend([b, mov(0, 4, dst), 0]);
    let mut m = machine(&code);
    setup(&mut m.gte.regs);
    m.gte.regs.write_data(reg, OLD);
    m.bus.write(0x100, Width::Word, NEW).unwrap();
    m.cpu.set_reg(3, NEW);
    for _ in &code {
        instruction(&mut m);
    }
    m.cpu.reg(4)
}

fn light(g: &mut Gte) {
    identity(g, 8);
    identity(g, 16);
    g.write_data(0, 4096);
}

fn bias_light(g: &mut Gte) {
    light(g);
    g.write_control(13, 4096);
    g.write_data(6, 64);
}

fn outer(g: &mut Gte) {
    g.write_control(0, 1);
    g.write_control(4, 1);
    g.write_data(9, 4096);
    g.write_data(11, 4096);
}

fn depths(g: &mut Gte) {
    for r in 16..=19 {
        g.write_data(r, 256);
    }
    g.write_control(29, 4096);
    g.write_control(30, 4096);
}

#[test]
fn consecutive_vector_writes_feed_each_multiply_lane() {
    for op in [0x3d, 0x3e] {
        let code = [
            mov(4, 2, 9),
            mov(4, 3, 10),
            mov(4, 4, 11),
            cmd(op),
            mov(0, 5, 25),
            mov(0, 6, 26),
            mov(0, 7, 27),
            0,
        ];
        let mut m = machine(&code);
        m.gte.regs.write_data(8, 2);
        for lane in 0..3u8 {
            m.cpu.set_reg(2 + lane, 5 + u32::from(lane));
            m.gte.regs.write_data(25 + lane, 13);
        }
        for _ in code {
            instruction(&mut m);
        }
        let addend = if op == 0x3e { 13 } else { 0 };
        assert_eq!(
            [m.cpu.reg(5), m.cpu.reg(6), m.cpu.reg(7)],
            [10, 12, 14].map(|v| v + addend)
        );
        // A transfer immediately before issue lands at +2, after IR2 was sampled.
        assert_eq!(
            observe(op, 10, 26, false, false, 0, |g| g.write_data(8, 1)),
            2
        );
    }
}

#[test]
fn pending_transfers_feed_the_outer_product_and_middle_projected_depth() {
    let rotation: fn(&mut Gte) = |g| identity(g, 0);
    for memory in [false, true] {
        // One instruction between the write and command: the new low half
        // (4) lands one cycle after issue. OP consumes it in X and Z.
        assert_eq!(
            observe(0x0c, 10, 25, memory, false, 1, outer),
            (-4i32) as u32
        );
        assert_eq!(observe(0x0c, 10, 27, memory, false, 1, outer), 4);
        assert_eq!(observe(SF | 0x30, 3, 18, memory, false, 1, rotation), 4);
        // The old input (2) was already sampled by the time these writes land.
        assert_eq!(observe(0x0c, 10, 27, memory, true, 2, outer), 2);
        assert_eq!(observe(SF | 0x30, 3, 18, memory, true, 4, rotation), 2);
    }
}

#[test]
fn cached_gti_gtl_gtz_before_command_selected_readbacks() {
    type Before = (u32, u8, u8, bool, fn(&mut Gte), &'static [u32]);
    let unit: fn(&mut Gte) = |g| g.write_data(9, 4096);
    let rotation: fn(&mut Gte) = |g| identity(g, 0);
    let rows: &[Before] = &[
        (0x28, 10, 26, false, |_| {}, &[4, 16, 16]), // SQR IR2 -> MAC2
        (SF | 0x3d, 8, 25, false, unit, &[2, 2, 4, 4]),
        (SF | 0x3d, 8, 25, true, unit, &[2, 2, 4]),
        (SF | 0x3e, 8, 25, false, unit, &[2, 2, 4]),
        (0x3d, 9, 25, false, |g| g.write_data(8, 1), &[2, 2, 4]),
        (0x3d, 11, 27, false, |g| g.write_data(8, 1), &[4, 4]),
        (0x0c, 11, 26, false, outer, &[0xffc; 4]),
        (0x0c, 9, 26, false, outer, &[0xffff_f004; 2]),
        (SF | (3 << 15) | 0x12, 9, 25, false, rotation, &[2, 2, 4]),
        (SF | (3 << 15) | 0x12, 10, 26, false, rotation, &[4; 3]),
        (SF | (3 << 15) | 0x12, 11, 27, false, rotation, &[4; 3]),
        (SF | 1, 1, 27, true, rotation, &[4, 4, 4]),
        (0x2d, 17, 7, false, depths, &[0x202; 2]),
        (0x2e, 16, 7, false, depths, &[0x304; 2]),
        (SF | 0x10, 6, 25, false, |_| {}, &[0x20, 0x40, 0x40]),
        (SF | 0x10, 6, 25, true, |_| {}, &[0x20, 0x40]),
        (SF | 0x29, 6, 25, false, unit, &[0x20, 0x40, 0x40]),
        (
            SF | 0x1e,
            0,
            25,
            false,
            bias_light,
            &[0x1002, 0x1002, 0x1004, 0x1004],
        ),
        (SF | 0x1b, 0, 25, false, bias_light, &[0x400, 0x400, 0x401]),
        (SF | 0x13, 0, 25, false, bias_light, &[0x400, 0x400, 0x401]),
        (SF | 0x1e, 1, 27, false, light, &[4, 4]),
    ];
    for &(word, reg, dst, memory, setup, expected) in rows {
        for (gap, &want) in expected.iter().enumerate() {
            assert_eq!(
                observe(word, reg, dst, memory, false, gap, setup),
                want,
                "word={word:x} reg={reg} gap={gap}"
            );
        }
    }
}

#[test]
fn cached_gta_after_command_selected_readbacks() {
    type After = (u32, u8, u8, fn(&mut Gte), &'static [(usize, u32)]);
    let rows: &[After] = &[
        (
            SF | 0x30,
            5,
            27,
            |g| identity(g, 0),
            &[(0, 4), (2, 4), (6, 2), (10, 2), (16, 2)],
        ),
        (SF | 0x30, 4, 25, |g| identity(g, 0), &[(0, 4), (6, 2)]),
        (SF | 0x30, 1, 17, |g| identity(g, 0), &[(0, 2)]),
        (SF | 1, 1, 27, |g| identity(g, 0), &[(0, 2)]),
        (
            SF | 0x1b,
            6,
            25,
            light,
            &[(0, 0x40), (4, 0x40), (8, 0x40), (12, 0x20)],
        ),
        (SF | 0x1e, 1, 27, light, &[(0, 4)]),
        (SF | 0x20, 5, 27, light, &[(0, 4), (8, 4)]),
        (
            SF | 0x12,
            1,
            27,
            |g| identity(g, 0),
            &[(0, 4), (1, 4), (2, 2)],
        ),
        (SF | 0x10, 6, 25, |_| {}, &[(0, 0x20)]),
        (
            SF | (3 << 15) | 0x12,
            11,
            27,
            |g| identity(g, 0),
            &[(0, 4), (1, 4), (2, 2), (3, 2)],
        ),
        (SF | 0x3d, 8, 25, |g| g.write_data(9, 4096), &[(0, 2)]),
        (0x28, 11, 27, |_| {}, &[(0, 4)]),
    ];
    for &(word, reg, dst, setup, samples) in rows {
        for &(gap, want) in samples {
            assert_eq!(
                observe(word, reg, dst, false, true, gap, setup),
                want,
                "word={word:x} reg={reg} gap={gap}"
            );
        }
    }
}

#[test]
fn simultaneous_mixed_early_and_late_operands_do_not_undo_cpu_writes() {
    // Not a hardware vector: send three distinct writes during RTPT. The last
    // vector keeps old X, takes new Z, and uses the original translation.
    let code = [
        cmd(SF | 0x30),
        mov(4, 2, 5),
        mov(6, 3, 5),
        mov(4, 4, 4),
        mov(0, 6, 25),
        0,
    ];
    let mut m = machine(&code);
    identity(&mut m.gte.regs, 0);
    m.gte.regs.write_data(4, 7);
    m.gte.regs.write_data(5, 13);
    m.gte.regs.write_control(5, 19);
    m.cpu.set_reg(2, 23);
    m.cpu.set_reg(3, 29);
    m.cpu.set_reg(4, 31);
    for _ in &code {
        instruction(&mut m);
    }
    assert_eq!((m.cpu.reg(6), m.gte.read_data(27)), (26, 23));
    assert_eq!((m.gte.read_data(4), m.gte.read_control(5)), (31, 29));
}

#[test]
fn fifo_aliases_preserve_old_operands_and_complete_each_transfer_once() {
    let code = [
        cmd(6),
        mov(4, 2, 15),
        mov(4, 3, 15),
        mov(4, 4, 28),
        mov(0, 5, 24),
        0,
    ];
    let mut m = machine(&code);
    for (r, xy) in [(12, 0), (13, 5), (14, 7 << 16)] {
        m.gte.regs.write_data(r, xy);
    }
    m.cpu.set_reg(2, 0x1111_2222);
    m.cpu.set_reg(3, 0x3333_4444);
    m.cpu.set_reg(4, 0x7c01);
    for _ in &code {
        instruction(&mut m);
    }
    assert_eq!(m.cpu.reg(5), 35);
    assert_eq!(
        [12, 13, 14, 15].map(|r| m.gte.read_data(r)),
        [7 << 16, 0x1111_2222, 0x3333_4444, 0x3333_4444]
    );
    assert_eq!([9, 10, 11].map(|r| m.gte.read_data(r)), [128, 0, 31 << 7]);
}

#[test]
fn settled_inputs_match_the_immediate_reference_for_every_command() {
    let mut seed = 0x1694_2badu32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for op in (0..64).filter(|&op| wait_ticks(op) != 0) {
        for mode in [0, SF, 1 << 10, SF | (1 << 10)] {
            let word = (next() & 0x1_e000) | mode | op;
            let mut reference = Gte::default();
            let mut port = GtePort::default();
            for r in 0..32 {
                let (d, c) = (next(), next());
                for g in [&mut reference, &mut port.regs] {
                    g.write_data(r, d);
                    g.write_control(r, c);
                }
            }
            assert!(reference.command(word));
            assert!(port.command(word));
            port.advance(1000);
            assert_eq!(port.regs.data, reference.data, "word={word:x}");
            assert_eq!(port.regs.ctrl, reference.ctrl, "word={word:x}");
        }
    }
}

#[test]
fn a_hold_crosses_a_field_without_early_swc2_or_charging_twice() {
    let mut m = machine(&[cmd(0x16), mem(true, 0), 0x0d]);
    for _ in 0..2 {
        m.gte.regs.write_data(0, 0x1234_5678);
        let left = m.bus.io.timing.ticks_to_field_end();
        let boundary = m.gte.now + u64::from(left);
        m.advance_time(left - 2);
        assert_eq!(m.run_frame(), None);
        assert_eq!(
            (m.gte.now, m.overrun, m.cpu.pc()),
            (boundary, 43, ENTRY + 8)
        );
        assert_eq!(m.bus.read(0x104, Width::Word), Ok(0));
        m.bus.write(ENTRY + 8, Width::Word, 0x0d).unwrap(); // do not refetch the held SWC2
        assert_eq!(
            m.run_frame(),
            Some(Halt::Exception {
                pc: ENTRY + 12,
                code: 9
            })
        );
        assert_eq!(m.bus.read(0x104, Width::Word), Ok(0x1234_5678));
        assert_eq!(m.gte.now, boundary + 43 + 1 + 1);
        m.reset();
        assert_eq!(m.gte.read_data(0), 0);
        m.cpu.set_reg(1, 1 << 30);
        instruction(&mut m);
    }
}

#[test]
fn irq_during_delay_slot_hold_is_sampled_after_the_store() {
    let code = [cmd(0x16), 0x1000_0002, mem(true, 0), 0, 0];
    let mut m = machine(&code);
    m.gte.regs.write_data(0, 0xabcd);
    m.bus.write(0x1f80_1128, Width::Half, 9).unwrap();
    m.bus.write(0x1f80_1124, Width::Half, 0x10).unwrap();
    m.bus.write(0x1f80_1074, Width::Half, 1 << 6).unwrap();
    instruction(&mut m); // command
    instruction(&mut m); // branch
    assert_eq!(m.step_devices(), 43);
    assert_eq!(m.cpu.pc(), ENTRY + 12);
    assert_eq!(m.bus.read(0x104, Width::Word), Ok(0));
    m.advance_time(43);
    assert!(m.bus.io.timing.irq_level());
    assert_eq!(instruction(&mut m), 1); // slot completes before next IP2 sample
    assert_eq!(m.bus.read(0x104, Width::Word), Ok(0xabcd));
    assert_eq!(m.cpu.pc(), ENTRY + 20);
    instruction(&mut m);
    assert_eq!((m.cpu.cp0(14), m.cpu.cp0(13)), (ENTRY + 20, 1 << 10));
}

#[test]
fn irq_pending_before_delay_slot_preempts_without_starting_a_hold() {
    let mut m = machine(&[cmd(0x16), 0x1000_0002, mem(true, 0), 0, 0]);
    m.gte.regs.write_data(0, 0xbeef);
    instruction(&mut m);
    instruction(&mut m);
    m.bus.io.timing.dma_irq();
    m.bus.write(0x1f80_1074, Width::Half, 1 << 3).unwrap();
    assert_eq!(instruction(&mut m), 1);
    assert_eq!(
        (m.cpu.cp0(14), m.cpu.cp0(13), m.cpu.cp0(6)),
        (ENTRY + 8, 0xc000_0400, ENTRY + 20)
    );
    assert_eq!(m.bus.read(0x104, Width::Word), Ok(0));
}

#[test]
fn neither_a_wait_nor_a_retry_retires_a_gpr_load_twice() {
    let code = [
        cmd(0x16),
        0x8c05_0100,
        mov(0, 5, 0),
        0x00a0_3021,
        0x00a0_3821,
    ];
    let mut m = machine(&code);
    m.gte.regs.write_data(0, 0xfedc);
    m.cpu.set_reg(5, 0x6789);
    m.bus.write(0x100, Width::Word, 0x1234).unwrap();
    instruction(&mut m);
    assert_eq!(instruction(&mut m), 6); // LW r5 pending
    let cost = m.step_devices() as u32;
    assert_eq!(cost, 44 - 6);
    m.advance_time(cost);
    assert_eq!(m.cpu.reg(5), 0x6789);
    assert_eq!(instruction(&mut m), 1); // held MFC2 supersedes the LW
    instruction(&mut m);
    instruction(&mut m);
    assert_eq!(
        (m.cpu.reg(5), m.cpu.reg(6), m.cpu.reg(7)),
        (0xfedc, 0x6789, 0xfedc)
    );
}

#[test]
fn a_gpu_fill_draws_alongside_the_cpu_and_leaves_a_gte_wait_in_place() {
    let gp0 = 0x1f80_1810;
    let mut m = machine(&[cmd(0x16), mov(4, 2, 0), 0xad03_0000, mov(0, 5, 0), 0]);
    m.cpu.set_reg(2, 0x5c31);
    m.cpu.set_reg(3, 4 << 16 | 16);
    m.cpu.set_reg(8, gp0);
    m.bus.write(gp0, Width::Word, 0x0200_00ff).unwrap();
    m.bus.write(gp0, Width::Word, 0).unwrap();
    instruction(&mut m);
    instruction(&mut m);
    assert_eq!(instruction(&mut m), 1); // the SW only starts the 16x4 fill
    let busy = m.bus.read(gp0 + 4, Width::Word).unwrap() & (1 << 26) == 0;
    assert!(busy);
    assert_eq!(instruction(&mut m), 43); // MFC2 still waits out NCDT
    instruction(&mut m);
    assert_eq!(m.cpu.reg(5), 0x5c31);
}

#[test]
fn dma_clocks_mature_transfers_and_reduce_a_command_wait() {
    let mut m = machine(&[cmd(0x30), mov(4, 2, 0), mov(0, 3, 0), 0]);
    m.cpu.set_reg(2, 0xa53c);
    instruction(&mut m);
    instruction(&mut m);
    // Start DMA6 OTC, then let its five actual RAM writes occupy the bus.
    for (addr, value) in [
        (0x1f80_10f0, 0x0f65_4321),
        (0x1f80_10e0, 0x210),
        (0x1f80_10e4, 5),
        (0x1f80_10e8, 0x1100_0002),
    ] {
        m.bus.write(addr, Width::Word, value).unwrap();
    }
    let pc = m.cpu.pc();
    for _ in 0..5 {
        let cost = m.step_devices();
        assert_eq!((cost, m.cpu.pc()), (1, pc));
        m.advance_time(cost as u32);
    }
    assert_eq!(m.bus.read(0x200, Width::Word), Ok(0x00ff_ffff));
    assert_eq!(m.gte.read_data(0), 0xa53c);
    assert_eq!(instruction(&mut m), 1 + 23 - 1 - 5);
    instruction(&mut m);
    assert_eq!(m.cpu.reg(3), 0xa53c);
}

#[test]
fn reset_with_unfinished_work_clears_the_hold_queue_and_operand_latches() {
    let mut m = machine(&[
        cmd(0x16),
        mov(6, 2, 5),
        mov(4, 3, 6),
        0,
        0,
        mov(4, 2, 9),
        mov(0, 4, 25),
    ]);
    m.cpu.set_reg(2, 123);
    for _ in 0..6 {
        instruction(&mut m);
    }
    assert_ne!(m.gte.valid, 0);
    assert_ne!(m.gte.len, 0);
    assert!(m.step_devices() > 1);
    assert!(m.gte.retry.is_some());
    m.reset();
    assert_eq!(
        (m.gte.now, m.gte.ready, m.gte.valid, m.gte.len),
        (0, 0, 0, 0)
    );
    assert!(m.gte.retry.is_none());
    m.advance_time(100);
    assert_eq!((m.gte.read_control(5), m.gte.read_data(9)), (0, 0));
}

fn cpu_gte_snapshot(m: &mut Machine) -> [u8; 2048] {
    use emu_common::state::{State, Stream};

    let mut bytes = [0; 2048];
    let mut out = Stream::Write(&mut bytes);
    m.cpu.state(&mut out).unwrap();
    m.gte.state(&mut out).unwrap();
    bytes
}

#[test]
fn bursts_match_single_steps_at_each_cop2_transfer_and_interlock() {
    let code = [
        mem(false, 9),
        mov(4, 2, 10),
        mov(6, 3, 4),
        cmd(0x28),
        mov(4, 3, 11), // transfer while SQR runs
        mov(0, 4, 25), // interlocked result
        mov(4, 4, 12), // consumes the old r4 in the load delay slot
        mov(2, 5, 4),
        mem(true, 25),
        cmd(0x01),
        0x1000_0002,
        mem(true, 9), // blocked store in the branch delay slot
        0x0000_000d,
        0,
        0,
        0,
    ];
    let make = || {
        let mut m = machine(&code);
        m.cpu.set_reg(2, 5);
        m.cpu.set_reg(3, 7);
        m.cpu.set_reg(4, 11);
        m.bus.write(0x100, Width::Word, 3).unwrap();
        m
    };
    let mut reference = make();
    let mut elapsed = 0;
    for _ in 0..code.len() - 1 {
        let cost = reference.step_devices();
        reference.advance_time(cost as u32);
        elapsed += cost;
        let mut batched = make();
        let mut left = elapsed;
        assert_eq!(batched.run_budget(&mut left), None);
        assert_eq!(left, 0);
        assert_eq!(batched.halt(), None);
        assert_eq!(batched.overrun, 0);
        assert_eq!(
            cpu_gte_snapshot(&mut batched),
            cpu_gte_snapshot(&mut reference),
            "tick {elapsed}"
        );
        assert_eq!(
            batched.bus.read(0x104, Width::Word),
            reference.bus.read(0x104, Width::Word)
        );
    }
}

#[test]
fn polling_after_a_timer_read_keeps_the_gte_clock_and_load_pipeline_in_step() {
    let make = || {
        let mut m = machine(&[
            cmd(0x28),   // SQR remains in flight across the timer access
            0x8c84_1100, // lw r4,0x1100(r4) requires a scalar timer read
            0x8c02_0100, // poll: lw r2,0x100(zero)
            0,
            0x1440_fffd, // bne r2,zero,poll
            0x2403_0017, // addiu r3,zero,23 in the branch delay slot
            mov(0, 5, 25),
            0,
            mem(true, 25),
        ]);
        m.gte.regs.write_data(9, 7);
        m.cpu.set_reg(4, 0x1f80_0000);
        m.bus.write(0x100, Width::Word, 1).unwrap();
        m
    };

    // Stop in each phase, including the load and branch delay slots. Change
    // RAM at the boundary, then compare the exit with single-step execution.
    for ticks in [6, 7, 8, 9, 126, 127, 128, 129, 1022, 1023, 1024, 1025] {
        let (mut reference, mut batched) = (make(), make());
        for count in [ticks, 12] {
            let mut left = 0;
            for _ in 0..count {
                left += u64::from(instruction(&mut reference));
            }
            assert_eq!(batched.run_budget(&mut left), None);
            assert_eq!((batched.halt(), left, batched.overrun), (None, 0, 0));
            assert_eq!(
                cpu_gte_snapshot(&mut batched),
                cpu_gte_snapshot(&mut reference),
                "{ticks}"
            );
            for m in [&mut reference, &mut batched] {
                m.bus.write(0x100, Width::Word, 0).unwrap();
            }
        }
        assert_eq!(batched.cpu.reg(2), 0);
        assert_eq!(batched.cpu.reg(3), 23);
        assert_eq!(batched.cpu.reg(5), 49);
        assert_eq!(
            batched.bus.read(0x104, Width::Word),
            reference.bus.read(0x104, Width::Word)
        );
    }
}

#[test]
fn cop2_burst_stops_before_mmio_faults_and_busy_reads_without_creating_a_retry() {
    for boundary in [
        0xc846_1100, // lwc2 into register 6 from the timer port
        0xe846_1100, // swc2 to the timer port
        0xc806_0101, // misaligned load
        0xe806_0101, // misaligned store
        0x4804_4801, // invalid mfc2
    ] {
        let mut m = machine(&[mov(4, 3, 9), mov(6, 3, 4), mem(false, 10), boundary]);
        m.cpu.set_reg(2, 0x1f80_0000);
        m.cpu.set_reg(3, 27);
        let now = m.gte.now;
        assert_eq!(
            m.cpu.run_with_cop2(&mut m.bus, 14, &mut m.gte),
            (8, Some(boundary))
        );
        assert_eq!(m.gte.now, now + 8);
        assert_eq!(m.gte.read_data(9), 27);
        assert_eq!(m.cpu.pc(), ENTRY + 16);
        assert!(!m.gte.retry_pending());
    }
    for blocked in [mov(0, 4, 9), mov(2, 4, 4), mem(true, 9), cmd(0x01)] {
        let mut m = machine(&[cmd(0x16), mov(4, 3, 9), blocked]);
        assert_eq!(
            m.cpu.run_with_cop2(&mut m.bus, 8, &mut m.gte),
            (2, Some(blocked))
        );
        assert!(!m.gte.retry_pending());
        assert_eq!(m.step_devices(), 43);
        assert!(m.gte.retry_pending());
    }
}

#[test]
fn burst_refetches_code_written_by_swc2_and_respects_cu2_and_cache_isolation() {
    // The cached and uncached aliases point at the same next instruction.
    let mut m = machine(&[0xe842_0008, 0x0000_000d]);
    m.cpu.set_reg(2, ENTRY | 0x2000_0000);
    m.gte.regs.write_data(2, 0x2403_007b); // addiu r3,zero,123
    assert_eq!(m.cpu.run_with_cop2(&mut m.bus, 2, &mut m.gte), (2, None));
    assert_eq!(m.cpu.reg(3), 123);

    for sr in [0, (1 << 30) | (1 << 16)] {
        for word in [mem(true, 9), mem(false, 9)] {
            let mut m = machine(&[0x4082_6000, word]);
            m.cpu.set_reg(2, sr);
            m.gte.regs.write_data(9, 42);
            instruction(&mut m);
            let now = m.gte.now;
            assert_eq!(
                m.cpu.run_with_cop2(&mut m.bus, 3, &mut m.gte),
                (0, Some(word))
            );
            assert_eq!(m.gte.now, now);
            assert_eq!(m.gte.len, 0);
            assert_eq!(m.bus.read(0x104, Width::Word), Ok(0));
        }
    }
}

#[test]
fn lwc2_cannot_issue_early_or_bypass_the_transfer_pipeline_at_a_deadline() {
    let word = mem(false, 9);
    for budget in 1..=5 {
        let mut m = machine(&[word, 0, 0]);
        m.bus.write(0x100, Width::Word, 13).unwrap();
        let now = m.gte.now;
        assert_eq!(
            m.cpu.run_with_cop2(&mut m.bus, budget, &mut m.gte),
            (0, Some(word))
        );
        assert_eq!((m.gte.now, m.gte.len), (now, 0));
        let mut left = u64::from(budget);
        m.run_budget(&mut left);
        assert_eq!((left, m.overrun), (0, 6 - u64::from(budget)));
        assert_eq!(m.gte.len, 1);
        assert_eq!(m.gte.read_data(9), 0);
        m.begin_field().unwrap();
        assert_eq!(m.gte.now, now + 6);
        assert_eq!(m.overrun, 0);
        assert_eq!(instruction(&mut m), 1);
        assert_eq!(m.gte.read_data(9), 0);
        assert_eq!(instruction(&mut m), 1);
        assert_eq!(m.gte.read_data(9), 13);
    }
}

#[test]
fn burst_interlocks_reserve_the_issue_tick_and_charge_each_clock_once() {
    for word in [mov(0, 4, 25), mov(2, 4, 31), mem(true, 25), cmd(0x01)] {
        for budget in 1..=8 {
            let make = || {
                let mut m = machine(&[cmd(0x28), word, 0, 0]);
                m.gte.regs.write_data(9, 7);
                assert_eq!(instruction(&mut m), 1);
                m
            };
            let (mut m, mut reference) = (make(), make());
            let mut stats = cpu_r3000a::BurstStats::default();
            let result = m
                .cpu
                .run_with_cop2_probe::<true>(&mut m.bus, budget, &mut m.gte, true, &mut stats);
            if budget <= 5 {
                assert_eq!(result, (0, Some(word)));
                assert_eq!((stats.gte_wait_ticks, stats.interlocks), (0, 0));
            } else {
                assert_eq!(result, (budget, None));
                assert_eq!((stats.gte_wait_ticks, stats.interlocks), (5, 1));
                assert_eq!(instruction(&mut reference), 6);
                for _ in 6..budget {
                    instruction(&mut reference);
                }
            }
            assert_eq!(stats.ram_wait_ticks, 0);
            assert_eq!(cpu_gte_snapshot(&mut m), cpu_gte_snapshot(&mut reference));
            assert_eq!(
                m.bus.read(0x104, Width::Word),
                reference.bus.read(0x104, Width::Word)
            );
        }
    }
}

#[test]
fn busy_cop2_validates_before_waiting_and_leaves_device_stores_to_the_board() {
    for word in [
        cmd(0),
        mov(0, 3, 4) | 1,
        mov(1, 3, 4),
        0xe806_0101,
        0xe846_1100,
    ] {
        let mut m = machine(&[cmd(0x28), word]);
        m.cpu.set_reg(2, 0x1f80_0000);
        instruction(&mut m);
        let before = cpu_gte_snapshot(&mut m);
        assert_eq!(
            m.cpu.run_with_cop2(&mut m.bus, 64, &mut m.gte),
            (0, Some(word))
        );
        assert_eq!(cpu_gte_snapshot(&mut m), before);
        if word == 0xe846_1100 {
            assert_eq!(m.step_devices(), 5);
            assert!(m.gte.retry_pending());
        }
    }
    for word in [mov(4, 3, 4), mov(6, 3, 4), 0x4900_0001, 0x4901_0001] {
        let mut m = machine(&[cmd(0x28), word]);
        assert_eq!(m.cpu.run_with_cop2(&mut m.bus, 2, &mut m.gte), (2, None));
        assert_eq!(m.gte.ready - m.gte.now, 4);
    }
    let mut m = machine(&[cmd(0x28), 0x4080_6000, mov(0, 3, 4)]);
    instruction(&mut m);
    instruction(&mut m);
    let before = cpu_gte_snapshot(&mut m);
    assert_eq!(
        m.cpu.run_with_cop2(&mut m.bus, 32, &mut m.gte),
        (0, Some(mov(0, 3, 4)))
    );
    assert_eq!(cpu_gte_snapshot(&mut m), before);
    assert_eq!(m.step_devices(), 1);
    assert!(matches!(m.halt(), Some(Halt::Exception { code: 11, .. })));
}

#[test]
fn swc2_burst_keeps_the_pending_load_base_until_the_store_retires() {
    // RTPS, LW r2,0x100(r0), SWC2 r6,0(r2). The new base is misaligned.
    let mut m = machine(&[cmd(1), 0x8c02_0100, 0xe846_0000]);
    m.cpu.set_reg(2, 0x104);
    m.gte.regs.write_data(6, OLD);
    m.bus.write(0x100, Width::Word, 3).unwrap();
    let mut work = crate::ps1::CpuWork::default();
    assert_eq!(m.run_counted::<true>(&mut 17, &mut work), None);
    assert_eq!(
        (work.ordinary, work.ram_wait_ticks, work.gte_wait_ticks),
        (3, 5, 9)
    );
    assert_eq!(
        (work.scheduler.gte_inline, work.scheduler.gte_scalar),
        (1, 0)
    );
    assert_eq!(m.bus.read(0x104, Width::Word), Ok(OLD));
    assert_eq!(m.cpu.reg(2), 3);
}

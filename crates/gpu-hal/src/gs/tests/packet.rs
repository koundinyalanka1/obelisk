//! GIF packets through the unpacker, on the caller's thread and on the
//! worker.
use super::super::{GsResidency, Quad, Reference, op};
use super::{SoftGpu, backends, fill_with_noise, random, random_work};
use emu_common::state::{State, Stream};
use std::sync::Arc;

fn quad(low: u64, high: u64) -> Quad {
    (u128::from(low) | u128::from(high) << 64).to_le_bytes()
}

/// Recorded commands as packets of A+D writes and image data. An odd last
/// word of image data gets a zero behind it.
fn packets(ops: &[(u16, u64)]) -> Vec<Quad> {
    let mut quads = Vec::new();
    for run in ops.chunk_by(|a, b| (a.0 == op::IMAGE) == (b.0 == op::IMAGE)) {
        if run[0].0 == op::IMAGE {
            for data in run.chunks(2 * 32767) {
                quads.push(quad(2 << 58 | data.len().div_ceil(2) as u64, 0));
                for pair in data.chunks(2) {
                    quads.push(quad(pair[0].1, pair.get(1).map_or(0, |v| v.1)));
                }
            }
        } else {
            for writes in run.chunks(32767) {
                quads.push(quad(1 << 60 | 0x8000 | writes.len() as u64, 14));
                quads.extend(writes.iter().map(|&(id, v)| quad(v, u64::from(id))));
            }
        }
    }
    quads
}

/// What `send` does to a machine, as packets.
pub(super) fn packets_of(send: impl FnOnce(&mut Reference)) -> Vec<Quad> {
    let mut gs = Reference::new().unwrap();
    gs.start_recording();
    send(&mut gs);
    packets(&gs.take_recording().unwrap().ops)
}

/// Random packets, and the commands that the GIF manual derives from them.
struct Packets {
    quads: Vec<Quad>,
    commands: Vec<(u16, u64)>,
}

impl Packets {
    fn new(next: &mut impl FnMut() -> u64, count: usize) -> Self {
        // Small scissors, so that random draws take little time.
        let scissors = [(0x40, 0x000f_0000_000f_0000), (0x41, 0x000f_0000_000f_0000)];
        let mut all = Self {
            quads: packets(&scissors),
            commands: scissors.to_vec(),
        };
        for _ in 0..count {
            all.add(next);
        }
        all
    }

    fn add(&mut self, next: &mut impl FnMut() -> u64) {
        let mode = next() % 4;
        let count = [0, 1, 2, next() % 9, next() % 40][(next() % 5) as usize];
        let descriptors = next();
        let field = next() % 16;
        let registers = if field == 0 { 16 } else { field };
        let (pre, prim, end) = (next() % 2, next() % 2048, next() % 2);
        // The bits in between mean nothing.
        let unused = next() & 0x3fff_ffff_0000;
        self.quads.push(quad(
            count | end << 15 | unused | pre << 46 | prim << 47 | mode << 58 | field << 60,
            descriptors,
        ));
        if pre == 1 && mode == 0 {
            self.commands.push((0, prim));
        }
        let descriptor = |i: u64| descriptors >> (4 * i) & 15;
        match mode {
            0 => {
                let mut q = u64::from(1f32.to_bits());
                for i in (0..count).flat_map(|_| 0..registers) {
                    self.packed(next, descriptor(i), &mut q);
                }
            }
            1 => {
                let mut words = Vec::new();
                for i in (0..count).flat_map(|_| 0..registers) {
                    let word = tame(descriptor(i), next());
                    words.push(word);
                    if descriptor(i) < 14 {
                        self.commands.push((descriptor(i) as u16, word));
                    }
                }
                if words.len() % 2 == 1 {
                    words.push(next());
                }
                self.quads.extend(words.chunks(2).map(|w| quad(w[0], w[1])));
            }
            _ => {
                for _ in 0..count {
                    let words = [next(), next()];
                    self.quads.push(quad(words[0], words[1]));
                    self.commands.extend(words.map(|v| (op::IMAGE, v)));
                }
            }
        }
    }

    fn packed(&mut self, next: &mut impl FnMut() -> u64, descriptor: u64, q: &mut u64) {
        let (mut low, high) = (next(), next());
        if descriptor == 14 {
            low = tame(high & 127, low);
        }
        self.quads.push(quad(low, high));
        let data = u128::from(low) | u128::from(high) << 64;
        let bits = |from: u32, to: u32| (data >> from) as u64 & ((1 << (to - from + 1)) - 1);
        let command = match descriptor {
            0 => (0, bits(0, 10)),
            1 => (
                1,
                bits(0, 7)
                    | bits(32, 39) << 8
                    | bits(64, 71) << 16
                    | bits(96, 103) << 24
                    | *q << 32,
            ),
            2 => {
                *q = bits(64, 95);
                (2, low)
            }
            3 => (3, bits(0, 13) | bits(32, 45) << 16),
            4 | 12 => {
                let kicks = descriptor == 4 && bits(111, 111) == 0;
                (
                    if kicks { 4 } else { 12 },
                    bits(0, 15) | bits(32, 47) << 16 | bits(68, 91) << 32 | bits(100, 107) << 56,
                )
            }
            5 | 13 => {
                let kicks = descriptor == 5 && bits(111, 111) == 0;
                (
                    if kicks { 5 } else { 13 },
                    bits(0, 15) | bits(32, 47) << 16 | bits(64, 95) << 32,
                )
            }
            10 => (10, bits(100, 107) << 56),
            14 => (bits(64, 70) as u16, low),
            15 => return,
            _ => (descriptor as u16, low),
        };
        self.commands.push(command);
    }
}

/// Keep a write to a scissor or to a transfer size from making the test slow.
fn tame(id: u64, value: u64) -> u64 {
    match id {
        0x40 | 0x41 => value & 0x000f_000f_000f_000f,
        0x52 => value & 0x3f_0000_003f,
        _ => value,
    }
}

/// Hand over the packets in pieces of random sizes.
fn send(gs: &mut Reference, mut quads: &[Quad], next: &mut impl FnMut() -> u64) {
    while !quads.is_empty() {
        let n = [1, 1 + next() % 8, 1 + next() % 5000][(next() % 3) as usize] as usize;
        let (part, rest) = quads.split_at(n.min(quads.len()));
        gs.packet(part);
        quads = rest;
    }
}

fn snapshot(gs: &mut Reference) -> Vec<u8> {
    let mut bytes = vec![0; (4 << 20) + 4096];
    let mut out = Stream::Write(&mut bytes);
    gs.state(&mut out).unwrap();
    gs.packet_state(&mut out).unwrap();
    bytes
}

#[test]
fn packets_carry_out_the_commands_of_the_manual_wherever_they_are_cut() {
    let mut next = random(0x6a09_e667_f3bc_c908);
    let packets = Packets::new(&mut next, 3000);
    let mut states = Vec::new();
    for threaded in [false, true] {
        let mut gs = Reference::new().unwrap();
        assert!(!threaded || gs.enable_threaded());
        gs.start_recording();
        send(&mut gs, &packets.quads, &mut next);
        let ops = gs.take_recording().unwrap().ops;
        assert_eq!(ops.len(), packets.commands.len());
        for (i, (ran, expected)) in ops.iter().zip(&packets.commands).enumerate() {
            assert_eq!(ran, expected, "command {i}, threaded: {threaded}");
        }
        states.push(snapshot(&mut gs));
    }
    assert!(states[0] == states[1]);
}

#[test]
fn a_packet_goes_on_after_a_state_was_saved_and_restored_inside_it() {
    let mut next = random(0xbb67_ae85_84ca_a73b);
    let packets = Packets::new(&mut next, 200);
    for i in 0..40 {
        let (before, after) = packets
            .quads
            .split_at((next() % packets.quads.len() as u64) as usize);
        let mut whole = Reference::new().unwrap();
        let mut first = Reference::new().unwrap();
        let mut second = Reference::new().unwrap();
        assert!(first.enable_threaded() && second.enable_threaded());
        // The second machine is itself inside a packet.
        second.packet(&packets.quads[..(next() % 100) as usize]);
        whole.packet(before);
        first.packet(before);
        let state = snapshot(&mut first);
        assert!(state == snapshot(&mut whole), "{i}");
        let mut input = Stream::Read(&state);
        second.state(&mut input).unwrap();
        second.packet_state(&mut input).unwrap();
        for gs in [&mut whole, &mut second] {
            gs.packet(after);
        }
        assert!(snapshot(&mut whole) == snapshot(&mut second), "{i}");
    }
}

#[test]
fn a_dropped_packet_makes_the_next_quadword_a_tag() {
    for threaded in [false, true] {
        for mode in 0..3 {
            let mut gs = Reference::new().unwrap();
            assert!(!threaded || gs.enable_threaded());
            gs.start_recording();
            gs.packet(&[quad(1 << 60 | mode << 58 | 5, 15), quad(0, 0)]);
            gs.drop_packet();
            gs.packet(&[quad(1 << 60 | 0x8001, 14), quad(77, 0x3f)]);
            let ops = gs.take_recording().unwrap().ops;
            assert_eq!(ops.last(), Some(&(0x3f, 77)), "{mode}");
            let mut state = [0; 64];
            let left = gs.packet_state(&mut Stream::Write(&mut state)).unwrap();
            assert_eq!(left.1, 0);
        }
    }
}

/// The worker sends batches to the device, and brings pages back, while the
/// caller goes on. Fields, readbacks and states take the rasterizer back.
#[test]
fn the_worker_with_a_device_matches_scalar_across_random_packets() {
    for (name, backend, mut field) in backends() {
        let mut gpu = Reference::new().unwrap();
        assert!(gpu.enable_threaded());
        gpu.attach_backend(backend);
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        let mut next = random(0x3c6e_f372_fe94_f82b);
        let mut targets = None;
        let mut away = 0;
        for i in 0..12 {
            let quads = packets_of(|gs| {
                let mut other = Reference::new().unwrap();
                for _ in 0..300 {
                    random_work(&mut next, &mut targets, [&mut *gs, &mut other]);
                }
            });
            cpu.packet(&quads);
            for quads in quads.chunks(quads.len() / 3) {
                send(&mut gpu, quads, &mut next);
                away += usize::from(gpu.raster.is_none());
                match next() % 4 {
                    0 => {
                        gpu.finish();
                        field(&mut gpu);
                    }
                    1 => assert!(gpu.frontend_boundary()),
                    _ => (),
                }
            }
            assert!(gpu.debug_vram() == cpu.debug_vram(), "part {i} on {name}");
        }
        assert!(gpu.has_backend(), "{name}");
        assert!(away > 12, "{name}: {away}");
    }
}

/// The device fails while the worker uses it. The worker then goes on alone.
#[test]
fn losing_the_device_under_the_worker_keeps_every_pixel() {
    let mut next = random(0xa54f_f53a_5f1d_36f1);
    for i in 0..12 {
        let device =
            SoftGpu::with([GsResidency::OnContextDestroy, GsResidency::BeforeFrontend][i % 2]);
        let mut gpu = Reference::new().unwrap();
        assert!(gpu.enable_threaded());
        gpu.attach_backend(Box::new(Arc::clone(&device)));
        let mut cpu = Reference::new().unwrap();
        fill_with_noise([&mut gpu, &mut cpu]);
        // From here on the machine has all that the device has.
        assert!(gpu.checkpoint_vram());
        let mut targets = None;
        let quads = packets_of(|gs| {
            let mut other = Reference::new().unwrap();
            for _ in 0..200 {
                random_work(&mut next, &mut targets, [&mut *gs, &mut other]);
            }
        });
        cpu.packet(&quads);
        device.lock().unwrap().lost = true;
        send(&mut gpu, &quads, &mut next);
        assert!(gpu.debug_vram() == cpu.debug_vram(), "{i}");
        assert!(!gpu.has_backend());
    }
}

#[test]
#[should_panic(expected = "finish the GS before you lock its device")]
fn a_caller_that_locked_the_device_does_not_wait_for_the_worker() {
    let device = SoftGpu::new();
    let mut gs = Reference::new().unwrap();
    assert!(gs.enable_threaded());
    gs.attach_backend(Box::new(Arc::clone(&device)));
    gs.packet(&vec![[0; 16]; 10_000]);
    let device = SoftGpu::new();
    device.lock().unwrap().stage(&mut gs);
}

/// Few enough quadwords never leave the caller's buffer. Whoever has locked
/// the device must not wait for them.
#[test]
fn packets_in_the_buffer_count_as_unfinished() {
    let uses: [fn(&mut Reference); 2] = [
        |gs| assert!(!gs.has_backend()),
        |gs| assert_eq!(gs.vram_and_state_mut().0.len(), 4 << 20),
    ];
    for locked in uses {
        let mut gs = Reference::new().unwrap();
        assert!(gs.enable_threaded());
        gs.packet(&[[0; 16]]);
        assert!(gs.raster.is_some());
        let early = std::panic::AssertUnwindSafe(|| locked(&mut gs));
        assert!(std::panic::catch_unwind(early).is_err());
        gs.finish();
        locked(&mut gs);
    }
}

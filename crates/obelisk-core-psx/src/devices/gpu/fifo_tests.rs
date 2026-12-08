use super::*;
use crate::devices::dma::{Dma, Port, Register};

// SCPH-5501 captures: gpu-fifo (FIFO occupancy by opcode), gpustate 05SDR
// (GPUSTAT bits 25-28 by DMA direction) and 06SIR (IRQ1 behind a fill), and
// gputime 01GBS, 10GXF, 11GDM, 13GFF and 15GRS.
// https://psx.wiki/tests/gpu-fifo/ https://psx.wiki/tests/gpu-state/

/// A 1024x511 fill: 511 rows of 4.8 plus 64 blocks of 1.016 ticks.
const BUSY: u32 = 35_666;

/// Starts a 1024x511 fill, which keeps the GPU drawing for `BUSY` ticks.
fn busy_gpu() -> Gpu {
    let mut gpu = Gpu::new().unwrap();
    for word in [0x0200_00ff, 0, xy(1023, 511)] {
        gpu.write_gp0(word).unwrap();
    }
    assert_eq!(gpu.busy_ticks(), BUSY);
    gpu
}

const PORT_BITS: u32 = DMA_REQUEST | COMMAND_READY | READ_READY | WRITE_READY;

#[test]
fn queued_words_wait_for_the_drawing_and_only_captured_opcodes_skip_the_queue() {
    let mut gpu = busy_gpu();
    gpu.write_gp1(0x0400_0001).unwrap();
    assert_eq!(gpu.status() & PORT_BITS, WRITE_READY | DMA_REQUEST);
    // The no-operation opcodes and the drawing area and offset never filled
    // the FIFO while a copy was drawing (gpu-fifo), nor E5h behind a fill
    // (13GFF). Taken at once, they leave it empty.
    for word in [
        0x00ff_ffff,
        0x0400_0000,
        0xe300_0401,
        0xe400_0802,
        0xe500_0003,
    ] {
        gpu.write_gp0(word).unwrap();
        assert_eq!(gpu.status() & PORT_BITS, WRITE_READY | DMA_REQUEST);
    }
    let drawing = |gpu: &Gpu| {
        let regs = &gpu.regs.drawing;
        [regs.top_left, regs.bottom_right, regs.offset]
    };
    assert_eq!(drawing(&gpu), [0x401, 0x802, 3]);
    // GP0(01h), (1Fh), (E1h), (E2h) and (E6h) each took a FIFO place. Once
    // one waits, every later word waits behind it, in order.
    for word in [
        0xe100_0155,
        0xe500_0007,
        0xe205_a5a5,
        0x1f00_0000,
        0xe600_0003,
    ] {
        gpu.write_gp0(word).unwrap();
    }
    assert_eq!(gpu.status() & PORT_BITS, DMA_REQUEST);
    assert_eq!(gpu.status() & 0x1fff, 0);
    assert_eq!(drawing(&gpu), [0x401, 0x802, 3]);
    let left = gpu.busy_ticks();
    gpu.advance(left - 1).unwrap();
    assert_eq!(gpu.status() & (0x1fff | IRQ_REQUEST), 0);
    assert!(!gpu.take_irq_edge());
    gpu.advance(1).unwrap();
    assert_eq!(gpu.status() & 0x1fff, 0x155 | (3 << 11));
    assert_eq!(drawing(&gpu), [0x401, 0x802, 7]);
    assert_eq!(gpu.regs.texture_window, 0x5_a5a5);
    assert!(gpu.take_irq_edge());
    assert_eq!(gpu.status() & PORT_BITS, PORT_BITS & !READ_READY);
}

#[test]
fn a_word_written_to_a_full_fifo_is_refused_without_changing_the_queue() {
    let mut gpu = busy_gpu();
    gpu.write_gp1(0x0400_0001).unwrap();
    for i in 0..fifo::CAPACITY as u32 {
        assert_ne!(gpu.status() & DMA_REQUEST, 0, "{i} words queued");
        gpu.write_gp0(0xe100_0000 | i).unwrap();
    }
    // Direction 1 asks for words only while the FIFO has room.
    assert_eq!(gpu.status() & PORT_BITS, 0);
    assert_eq!(gpu.write_gp0(0xe100_0040), Err(BusFault::Unsupported));
    assert_eq!(gpu.write_gp0(0), Err(BusFault::Unsupported));
    assert_eq!(gpu.finish(), BUSY);
    assert_eq!(gpu.status() & 0x7ff, fifo::CAPACITY as u32 - 1);
}

// 06SIR: GP0(1Fh) written behind a 1008x248 fill set GPUSTAT bit 24 at
// 19,255 cycles, the moment the fill finished. The fill time here is the
// gputime fit, 17,058 ticks: the gpustate program that ran 06SIR measured
// about 2,000 cycles more, which this model does not explain.
#[test]
fn gp0_1f_behind_a_fill_raises_irq1_when_the_gpu_reaches_it() {
    let mut gpu = Gpu::new().unwrap();
    for word in [0x0200_0000, 0, xy(1008, 248), 0x1f00_0000] {
        gpu.write_gp0(word).unwrap();
    }
    let work = gpu.busy_ticks();
    assert_eq!(work, 17_058);
    gpu.advance(work - 1).unwrap();
    assert_eq!(gpu.status() & IRQ_REQUEST, 0);
    assert!(!gpu.take_irq_edge());
    gpu.advance(1).unwrap();
    assert_ne!(gpu.status() & IRQ_REQUEST, 0);
    assert!(gpu.take_irq_edge());
}

fn dma_from(ram: &mut Vec<u8>, words: &[u32]) {
    ram.clear();
    for word in words {
        ram.extend(word.to_le_bytes());
    }
}

fn start(dma: &mut Dma, blocks: u32, block_words: u32) {
    dma.write(Register::Priority, 8 << 8, u32::MAX);
    dma.write(Register::Address(Port::Gpu), 0, u32::MAX);
    dma.write(
        Register::Block(Port::Gpu),
        (blocks << 16) | block_words,
        u32::MAX,
    );
    dma.write(Register::Control(Port::Gpu), 0x0100_0201, u32::MAX);
}

#[test]
fn direction_one_pauses_a_block_on_a_full_fifo_and_resumes_as_the_gpu_drains_it() {
    let mut gpu = busy_gpu();
    gpu.write_gp1(0x0400_0001).unwrap();
    let words: Vec<u32> = (0..20).map(|i| 0xe100_0000 | i).collect();
    let mut ram = Vec::new();
    dma_from(&mut ram, &words);
    let mut dma = Dma::new();
    let mut spu = audio_spu::Spu::new().unwrap();
    let mut mdec = crate::devices::mdec::Mdec::new();
    let mut cd = crate::devices::cdrom::Cdrom::new(crate::devices::cdrom::Tray::Open);
    start(&mut dma, 1, 20);
    for _ in 0..fifo::CAPACITY {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(1))
        );
    }
    // The block pauses on the full FIFO; the CPU runs meanwhile.
    for _ in 0..2 {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(None)
        );
    }
    assert_eq!(dma.read(Register::Block(Port::Gpu)), (1 << 16) | 20);
    let left = gpu.busy_ticks();
    gpu.advance(left).unwrap();
    assert!(!gpu.busy());
    for _ in 16..20 {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(1))
        );
    }
    assert!(!dma.armed());
    assert_eq!(gpu.status() & 0x7ff, 19);
}

#[test]
fn direction_two_starts_each_block_only_with_an_empty_fifo() {
    let mut gpu = busy_gpu();
    gpu.write_gp1(0x0400_0002).unwrap();
    let words: Vec<u32> = (0..8).map(|i| 0xe100_0000 | i).collect();
    let mut ram = Vec::new();
    dma_from(&mut ram, &words);
    let mut dma = Dma::new();
    let mut spu = audio_spu::Spu::new().unwrap();
    let mut mdec = crate::devices::mdec::Mdec::new();
    let mut cd = crate::devices::cdrom::Cdrom::new(crate::devices::cdrom::Tray::Open);
    start(&mut dma, 2, 4);
    for _ in 0..4 {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(1))
        );
    }
    // 11GDM: a list of 64x64 rectangles finished transferring only as the
    // GPU began the last but one. The next block waits for the FIFO.
    for _ in 0..3 {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(None)
        );
    }
    let left = gpu.busy_ticks();
    gpu.advance(left - 1).unwrap();
    assert_eq!(
        dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
        Ok(None)
    );
    gpu.advance(1).unwrap();
    for _ in 0..4 {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(1))
        );
    }
    assert!(!dma.armed());
    assert_eq!(gpu.status() & 0x7ff, 7);
}

// Not captured: what the console does with a direction 2 block or list node
// longer than the FIFO's free room while the GPU draws. The word that would
// overflow it is refused, which stops the transfer.
#[test]
fn direction_two_refuses_a_block_word_that_would_overflow_the_fifo() {
    let mut gpu = busy_gpu();
    gpu.write_gp1(0x0400_0002).unwrap();
    let words: Vec<u32> = (0..17).map(|i| 0xe100_0000 | i).collect();
    let mut ram = Vec::new();
    dma_from(&mut ram, &words);
    let mut dma = Dma::new();
    let mut spu = audio_spu::Spu::new().unwrap();
    let mut mdec = crate::devices::mdec::Mdec::new();
    let mut cd = crate::devices::cdrom::Cdrom::new(crate::devices::cdrom::Tray::Open);
    start(&mut dma, 1, 17);
    for _ in 0..fifo::CAPACITY {
        assert_eq!(
            dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
            Ok(Some(1))
        );
    }
    assert_eq!(
        dma.step(&mut ram, &mut gpu, &mut spu, &mut cd, &mut mdec, false),
        Err(BusFault::Unsupported)
    );
}

#[test]
fn upload_pixels_reach_vram_sixteen_at_a_time_or_at_each_row_end() {
    let mut gpu = Gpu::new().unwrap();
    let written = |gpu: &Gpu, y: usize| {
        let row = &gpu.vram[y * VRAM_WIDTH..y * VRAM_WIDTH + 40];
        row.iter().filter(|&&p| p != 0).count()
    };
    image(&mut gpu, 0xa000_0000, xy(0, 10), xy(40, 1));
    for i in 0..7u32 {
        gpu.write_now(0x0001_0001 + i).unwrap();
    }
    assert_eq!(written(&gpu, 10), 0);
    gpu.write_now(0x0008_0008).unwrap();
    assert_eq!(written(&gpu, 10), 16);
    gpu.write_now(0x0009_0009).unwrap();
    assert_eq!(written(&gpu, 10), 16);
    gpu.write_gp1(0x0100_0000).unwrap();
    assert_eq!(written(&gpu, 10), 16);
    // A row reaches VRAM when it ends, before the next row's first word.
    image(&mut gpu, 0xa000_0000, xy(0, 20), xy(3, 2));
    gpu.write_now(0x0002_0001).unwrap();
    assert_eq!(written(&gpu, 20), 0);
    gpu.write_now(0x0004_0003).unwrap();
    assert_eq!((written(&gpu, 20), written(&gpu, 21)), (3, 0));
    gpu.write_gp1(0).unwrap();
    assert_eq!(&gpu.vram[20 * VRAM_WIDTH..20 * VRAM_WIDTH + 3], &[1, 2, 3]);
    assert_eq!(written(&gpu, 21), 0);
    // The high half of an odd final word is ignored.
    image(&mut gpu, 0xa000_0000, xy(0, 30), xy(3, 1));
    gpu.write_now(0x0002_0001).unwrap();
    gpu.write_now(0x0009_0003).unwrap();
    assert_eq!(
        &gpu.vram[30 * VRAM_WIDTH..30 * VRAM_WIDTH + 4],
        &[1, 2, 3, 0]
    );
    assert_ne!(gpu.status() & COMMAND_READY, 0);
}

// 05SDR: GPUSTAT bits 25-28 while GP0(A0h) 4x1 waits for data, after one of
// its two words, and once done; then while GP0(C0h) 4x1 has data to read,
// after one word and after both. With the FIFO empty, bit 28 is set even
// during the readback. In directions 1 to 3 the console cleared bit 28 after
// one upload word; that is not modeled.
#[test]
fn port_bits_follow_the_05sdr_rows_in_every_direction() {
    let captured: [[u32; 6]; 4] = [
        [
            0x1006_200f,
            0x1006_200f,
            0x1406_200f,
            0x9806_200f,
            0x9806_200f,
            0x9406_200f,
        ],
        [
            0xb206_200f,
            0xa206_200f,
            0xb606_200f,
            0x3a06_200f,
            0x3a06_200f,
            0x3606_200f,
        ],
        [
            0xd206_200f,
            0xc206_200f,
            0xd606_200f,
            0xda06_200f,
            0xda06_200f,
            0xd606_200f,
        ],
        [
            0x7006_200f,
            0x6006_200f,
            0x7406_200f,
            0xfa06_200f,
            0xfa06_200f,
            0xf406_200f,
        ],
    ];
    let bits = PORT_BITS | (3 << 29);
    for (direction, rows) in captured.into_iter().enumerate() {
        let mut gpu = Gpu::new().unwrap();
        gpu.write_gp1(0x0400_0000 | direction as u32).unwrap();
        let mut seen = Vec::new();
        image(&mut gpu, 0xa000_0000, 0, xy(4, 1));
        seen.push(gpu.status());
        gpu.write_now(0x0002_0001).unwrap();
        seen.push(gpu.status());
        gpu.write_now(0x0004_0003).unwrap();
        seen.push(gpu.status());
        image(&mut gpu, 0xc000_0000, 0, xy(4, 1));
        seen.push(gpu.status());
        gpu.read_gp0().unwrap();
        seen.push(gpu.status());
        gpu.read_gp0().unwrap();
        seen.push(gpu.status());
        for (row, (status, expected)) in seen.into_iter().zip(rows).enumerate() {
            let expected = if row == 1 && direction != 0 {
                expected | WRITE_READY
            } else {
                expected
            };
            assert_eq!(
                status & bits,
                expected & bits,
                "direction {direction}, row {row}"
            );
        }
    }
}

/// A small deterministic generator for packet streams.
struct Words(u64);

impl Words {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
}

/// Feeds random packets of every supported opcode one word at a time and
/// checks after each word that the tail framer and the decoder agree on
/// where packets end.
#[test]
fn the_framer_and_the_decoder_agree_on_every_packet_boundary() {
    // E3h-E5h would move the drawing area or offset; the rest are refused.
    let skipped = |op: u32| matches!(op, 0x03 | 0xe3..=0xe5 | 0xf0..=0xff);
    let mut gpu = Gpu::new().unwrap();
    no_work(&mut gpu, &[0xe300_0000, 0xe400_0000 | area(31, 31)]);
    let mut words = Words(0x9e37_79b9_7f4a_7c15);
    let mut seen = [false; 256];
    let mut boundaries = 0;
    for _ in 0..40_000 {
        let at_command = matches!(gpu.regs.packet, Packet::Command);
        assert_eq!(gpu.framer == Framer::Command, at_command);
        if gpu.read_ready() {
            assert_eq!(gpu.framer, Framer::Readback);
            assert_eq!(gpu.write_gp0(0), Err(BusFault::Unsupported));
            while gpu.read_ready() {
                gpu.read_gp0().unwrap();
            }
            continue;
        }
        let mut word = words.next();
        word = match gpu.regs.packet {
            Packet::Command => {
                while skipped(word >> 24) {
                    word = words.next();
                }
                boundaries += 1;
                seen[(word >> 24) as usize] = true;
                word
            }
            // Small, nonzero rectangles keep transfers, fills and copies short.
            Packet::Size { .. } | Packet::Copy(_) => (word & 0x0007_0007) | 0x0001_0001,
            // A terminator pattern: it ends a polyline only as the first word
            // of a vertex.
            Packet::Line(_) if word & 7 == 0 => 0x5555_5555,
            _ => word & 0xf03f_f03f,
        };
        gpu.write_now(word).unwrap();
    }
    assert!(boundaries > 5_000, "{boundaries}");
    let unseen: Vec<u32> = (0..256)
        .filter(|&op| !skipped(op) && !seen[op as usize])
        .collect();
    assert!(unseen.is_empty(), "{unseen:02x?}");
}

#[cfg(not(debug_assertions))]
#[test]
#[ignore = "host GP0 FIFO microbenchmark"]
fn desktop_fifo_microbenchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    let report = |name: &str, words: u64, elapsed: std::time::Duration| {
        let ns = elapsed.as_secs_f64() * 1e9 / words as f64;
        println!("{name}: {ns:.2} host ns/word ({words} words)");
    };

    // Image data to an idle GPU, through the framer and the upload buffer.
    let mut gpu = Gpu::new().unwrap();
    let upload = |gpu: &mut Gpu| {
        for word in [0xa000_0000, 0, xy(256, 256)] {
            gpu.write_gp0(word).unwrap();
        }
        for i in 0..256 * 128 {
            gpu.write_gp0(black_box(0x1234_5678 ^ i)).unwrap();
        }
    };
    for _ in 0..4 {
        upload(&mut gpu);
    }
    const UPLOADS: u64 = 64;
    let start = Instant::now();
    for _ in 0..UPLOADS {
        upload(black_box(&mut gpu));
    }
    report(
        "256x256 upload, idle GPU",
        UPLOADS * (3 + 256 * 128),
        start.elapsed(),
    );
    assert_ne!(gpu.status() & COMMAND_READY, 0);

    // 1x1 rectangles to an idle GPU: each draws its pixel and its 5 ticks
    // pass before the next one arrives.
    let dot = [0x6800_ff00, xy(8, 8)];
    no_work(&mut gpu, &[0xe400_0000 | area(15, 15)]);
    const DOTS: u64 = 1 << 20;
    let start = Instant::now();
    for _ in 0..DOTS {
        for word in dot {
            gpu.write_gp0(black_box(word)).unwrap();
        }
        gpu.advance(black_box(5)).unwrap();
    }
    report("1x1 rectangle, idle GPU", DOTS * 2, start.elapsed());
    assert!(!gpu.busy());

    // A 16x1 fill and fourteen texture page words queued behind it, then
    // the 6 ticks the fill takes.
    const BURSTS: u64 = 1 << 17;
    let start = Instant::now();
    for _ in 0..BURSTS {
        for word in [0x0200_0000, 0, xy(16, 1)] {
            gpu.write_gp0(black_box(word)).unwrap();
        }
        for page in 0..14 {
            gpu.write_gp0(black_box(0xe100_0000 | page)).unwrap();
        }
        gpu.advance(black_box(6)).unwrap();
    }
    report(
        "16x1 fill and 14 queued words",
        BURSTS * 17,
        start.elapsed(),
    );
    assert_eq!(gpu.status() & 0x7ff, 13);
}

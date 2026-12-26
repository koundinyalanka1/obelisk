use super::*;
use core::{mem::MaybeUninit, ptr};
use std::ffi::CStr;

mod composition_workload;
mod indexed_workload;
#[cfg(feature = "diagnostic")]
mod lifecycle;

// Tests using the exported singleton must not mutate it concurrently.
static LIFECYCLE: Mutex<()> = Mutex::new(());

#[test]
fn identity_is_available_before_init_and_no_console_is_faked() {
    let _serial = LIFECYCLE.lock().unwrap();
    let mut info = MaybeUninit::uninit();
    unsafe {
        retro_get_system_info(info.as_mut_ptr());
        let info = info.assume_init();
        assert_eq!(CStr::from_ptr(info.library_name), c"Obelisk PSX");
        assert_eq!(
            CStr::from_ptr(info.valid_extensions),
            c"exe|elf|cue|chd|iso|cso|zso|bin|m3u"
        );
        assert!(info.need_fullpath);
    }
    let game = RetroGameInfo {
        path: c"unknown.iso".as_ptr(),
        data: ptr::null(),
        size: 0,
        meta: ptr::null(),
    };
    assert!(!unsafe { retro_load_game(&game) });
    assert!(!retro_load_game_special(0, &game, 1));
    assert!(retro_get_memory_data(2).is_null());
    assert_eq!(retro_get_memory_size(2), 0);
    assert_eq!(retro_serialize_size(), 0);
    assert!(!retro_unserialize(ptr::null(), 0));
}

#[cfg(not(feature = "diagnostic"))]
#[test]
fn production_core_never_accepts_a_diagnostic_load() {
    let _serial = LIFECYCLE.lock().unwrap();
    unsafe extern "C" fn env(_: c_uint, _: *mut c_void) -> bool {
        true
    }
    unsafe extern "C" fn video(_: *const c_void, _: c_uint, _: c_uint, _: usize) {}
    retro_set_environment(Some(env));
    retro_set_video_refresh(Some(video));
    retro_init();
    assert!(!unsafe { retro_load_game(ptr::null()) });
    retro_deinit();
}

mod diagnostic_tests {
    use super::*;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        cell::Cell,
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };

    thread_local! {
        static ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
    }
    #[test]
    fn ps2_threaded_gs_reuses_command_buffers_after_warmup() {
        let mut gs = gpu_hal::gs::Reference::new().unwrap();
        assert!(gs.enable_threaded());
        let mut draw = || {
            for value in 0..16384 {
                gs.reg(1, value);
            }
            gs.checkpoint();
        };
        draw();
        draw();
        ALLOCATIONS.set(Some(0));
        for _ in 0..8 {
            draw();
        }
        assert_eq!(ALLOCATIONS.replace(None), Some(0));
    }

    #[test]
    fn ps2_warm_frames_and_atomic_state_decode() {
        use crate::playstation_video::{Filter, Output};
        use obelisk_media::{ElfImage, ElfSegment};
        let image = ElfImage {
            entry: 0x100000,
            gp: 0,
            segments: vec![
                ElfSegment {
                    offset: 0,
                    address: 0x100000,
                    file_size: 8,
                    memory_size: 4096,
                    flags: 5,
                },
                ElfSegment {
                    // A BSS-only segment has no backing file range.
                    offset: u32::MAX,
                    address: 0x110000,
                    file_size: 0,
                    memory_size: 4096,
                    flags: 6,
                },
            ],
            bytes: 0x1000ffffu64.to_le_bytes().to_vec(),
        };
        let machine = playstation::GuestMachine::Ps2(ps2::Machine::load_elf(image).unwrap());
        let session = playstation::Session::new(
            machine,
            false,
            None,
            Output::Software(vec![0; 1280 * 1024].into_boxed_slice()),
            Filter::Native,
            None,
            None,
        );
        let ports = Ports::default();
        let run = || session.run(Callbacks::default(), ports, session.generation());
        run();
        ALLOCATIONS.set(Some(0));
        run();
        run();
        assert_eq!(ALLOCATIONS.replace(None), Some(0));

        let mut state = vec![0; session.state_size()];
        assert!(session.write_state(&mut state, ports));
        let ram = session.ram().cast::<u8>();
        let card = session.card().cast::<u8>();
        unsafe {
            ram.write(99);
            card.write(44);
        }
        // A valid checksum with the last device truncated forces a rollback
        // after the reader has already overwritten the EE RAM.
        let len = u32::from_le_bytes(state[12..16].try_into().unwrap()) - 1;
        let crc =
            crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&state[72..72 + len as usize]);
        state[12..16].copy_from_slice(&len.to_le_bytes());
        state[16..20].copy_from_slice(&crc.to_le_bytes());
        let generation = session.generation();
        assert!(!session.read_state(&state, ports));
        assert_eq!(session.generation(), generation);
        assert_eq!(ram, session.ram().cast());
        assert_eq!(card, session.card().cast());
        assert_eq!(unsafe { (ram.read(), card.read()) }, (99, 44));
    }

    struct CountedSystem;
    #[global_allocator]
    static ALLOCATOR: CountedSystem = CountedSystem;

    unsafe impl GlobalAlloc for CountedSystem {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|counter| {
                if let Some(n) = counter.get() {
                    counter.set(Some(n.saturating_add(1)));
                }
            });
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[test]
    fn running_ps1_cpu_and_visible_scanout_allocate_nothing_after_load() {
        use composition_workload::{MEASURED, READBACK_WORDS, WARM};
        use obelisk_media::{MediaError, MediaResult, ReadAt};
        struct Image([u8; 4096]);
        impl ReadAt for Image {
            fn byte_len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> MediaResult<()> {
                let src = self
                    .0
                    .get(offset as usize..)
                    .and_then(|tail| tail.get(..out.len()))
                    .ok_or(MediaError::Truncated)?;
                out.copy_from_slice(src);
                Ok(())
            }
        }
        const OTC_BASE: usize = 0x200;
        const OTC_WORDS: usize = 16;
        const OTC_GUARDS: [u32; 2] = [0xd00d_1234, 0xbeef_5678];
        static SCANS: AtomicUsize = AtomicUsize::new(0);
        static RED_SCANS: AtomicUsize = AtomicUsize::new(0);
        static SILENT_FRAMES: AtomicUsize = AtomicUsize::new(0);
        thread_local! {
            static POLYGON_PIXELS: Cell<[u32; 4]> = const { Cell::new([0; 4]) };
        }
        unsafe extern "C" fn scan(p: *const c_void, width: u32, height: u32, pitch: usize) {
            SCANS.fetch_add(1, Relaxed);
            if (width, height, pitch) == (256, 240, 256 * 4) && !p.is_null() {
                let pixels = unsafe { core::slice::from_raw_parts(p.cast::<u32>(), 256 * 240) };
                if pixels[0] == 0x00ff_0000 {
                    RED_SCANS.fetch_add(1, Relaxed);
                }
                let [x4, x8] = indexed_workload::DRAW_X;
                POLYGON_PIXELS.set([
                    pixels[10 * 256 + 10],
                    pixels[16 * 256 + 97],
                    pixels[x4],
                    pixels[x8],
                ]);
            }
        }
        unsafe extern "C" fn audio(p: *const i16, frames: usize) -> usize {
            if !p.is_null() && (737..=738).contains(&frames) {
                let samples = unsafe { core::slice::from_raw_parts(p, frames * 2) };
                if samples.iter().all(|&s| s == 0) {
                    SILENT_FRAMES.fetch_add(frames, Relaxed);
                }
            }
            frames
        }
        let mut image = Image([0; 4096]);
        image.0[..8].copy_from_slice(b"PS-X EXE");
        for (i, value) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 2048)] {
            image.0[i..i + 4].copy_from_slice(&value.to_le_bytes());
        }
        const PACKET: u32 = 0x10300;
        const SETUP_OFFSET: usize = 0x440;
        const READBACK: u32 = 0x300;
        const BLOCKS: u32 = 4;
        const WORDS_PER_BLOCK: u32 = 20;
        const TEX_X: u32 = indexed_workload::READ_X;
        let xy = |x: u32, y: u32| (y << 16) | x;
        let mut gp0_words = vec![
            0xa000_0000,
            xy(TEX_X, 0),
            xy(2, 1),
            WARM.upload,
            0xe300_0000,
            0xe400_0000 | (79 << 10) | 159,
            0xe100_0200,
            0x20ff_00ff,
            xy(8, 8),
            xy(24, 8),
            xy(8, 24),
            0x3000_0000,
            xy(65, 8),
            0x00e8_e800,
            xy(129, 8),
            0,
            xy(65, 72),
            0x2500_0000,
            xy(TEX_X + 2, 0),
            0,
            xy(TEX_X + 4, 0),
            (((2 << 7) | (TEX_X / 64)) << 16) | 2,
            xy(TEX_X + 2, 1),
            0x0100,
        ];
        let clut_slots = indexed_workload::quads().map(|quad| {
            let first_uv = gp0_words.len() + 2;
            gp0_words.extend(quad);
            first_uv
        });
        let [back, front] = composition_workload::packets();
        gp0_words.extend(back);
        let front_slot = gp0_words.len();
        gp0_words.extend(front);
        // Sample the two live upload texels again, through a variable-size sprite.
        gp0_words.extend([
            0xe100_0100 | (TEX_X / 64),
            0x6500_0000,
            TEX_X + 16,
            0,
            xy(2, 1),
        ]);
        let line_slot = gp0_words.len();
        gp0_words.extend([WARM.line_command(), TEX_X + 18, 0xff00, TEX_X + 19]);
        // Copy the live upload texels beside the line through the copy buffer.
        gp0_words.extend([0x8000_0000, xy(TEX_X, 0), xy(TEX_X + 20, 0), xy(2, 1)]);
        // Request IRQ1 (masked here), then three NOPs with parameter bits set.
        gp0_words.extend([0x1f00_0000, 0x04ff_ffff, 0xe7ff_ffff, 0x1eff_ffff]);
        gp0_words.extend([0xc000_0000, xy(TEX_X, 0), xy(2 * READBACK_WORDS as u32, 1)]);
        assert_eq!(gp0_words.len(), (BLOCKS * WORDS_PER_BLOCK) as usize);
        let transfers = [
            [0x10e0, (OTC_BASE + (OTC_WORDS - 1) * 4) as u32],
            [0x10e4, OTC_WORDS as u32],
            [0x10e8, 0x1100_0002],
            [0x1814, 0x0400_0001],
            [0x10a0, PACKET],
            [0x10a4, (BLOCKS << 16) | WORDS_PER_BLOCK],
            [0x10a8, 0x0100_0201],
            [0x1814, 0x0400_0003],
            [0x10a0, READBACK],
            [0x10a4, 0x0001_0000 | READBACK_WORDS as u32],
            [0x10a8, 0x0100_0200],
        ];
        let main = [
            0x3c08_1f80u32,
            0x3c09_0300,
            0xad09_1814,
            0x3c09_0200,
            0x3529_00ff,
            0xad09_1810,
            0xad00_1810,
            0x3c09_0001,
            0x3529_0010,
            0xad09_1810,
            // Write the indexed sources and palettes to GP0 once, before enabling VBlank.
            0x3c0c_0001, // lui t4, 1
            0x358c_0000 | SETUP_OFFSET as u32,
            0x240d_0000 | indexed_workload::SETUP.len() as u32,
            0x3c0f_1000, // lui t7, 0x1000: GPUSTAT bit 28, FIFO empty
            0x8d18_1814, // loop: lw t8, GPUSTAT(t0)
            0,
            0x030f_c024, // and t8, t8, t7
            0x1300_fffc, // beqz t8, loop
            0x8d8e_0000, // lw t6, 0(t4) (delay slot)
            0x258c_0004, // addiu t4, t4, 4 (load delay)
            0xad0e_1810, // sw t6, GP0(t0)
            0x25ad_ffff,
            0x15a0_fff7, // bnez t5, loop
            0,
            0x3c0b_0800,
            0x3569_0800,
            0xad09_10f0,
            0x356b_4040,
            0xac0b_0080,
            0xac00_0084,
            0x240b_0041,
            0xa50b_1074,
            0x240b_1000,
            0xa50b_1128,
            0x240b_0258,
            0xa50b_1124,
            0x3c0b_4000,
            0x356b_0401,
            0x408b_6000, // CU2, IP2 and IE
            0x240b_1000,
            0x48cb_0000, // identity rotation: RT11/RT22/RT33
            0x48cb_1000,
            0x48cb_2000,
            0x240b_0020,
            0x488b_0800, // VZ0 = 32
            0x240b_0010,
            0x48cb_d000, // H = 16
            0xc800_0108, // loop: LWC2 VXY0, world coordinate in RAM
            0x254a_0001,
            0xac0a_0100,
            0x4a18_0001, // RTPS: screen coordinate = half the world coordinate
            0xe80e_010c, // SWC2 SXY2, projected coordinate in RAM
            0x1000_fffa,
            0,
        ];
        let isr = [
            0x401a_7000,
            0x950f_1070,
            0x277b_0001,
            0x01e0_c027,
            0xa518_1070,
            0x31ef_0001,
            0x11e0_0011, // beqz t7, return
            0xac1b_0104,
            0x3c19_0001,
            0x3739_0200,
            0x2410_0000 | transfers.len() as u32,
            0x8f31_0000, // next: lw s1, 0(t9)
            0x8f32_0004,
            0x0228_8821,
            0xae32_0000, // sw s2, 0(s1)
            // Wait for DMA2 to finish before reprogramming it or the GPU's
            // DMA direction, as software does.
            0x8d0f_10a8, // busy: lw t7, DMA2 CHCR(t0)
            0,
            0x000f_7e02, // srl t7, t7, 24
            0x31ef_0001, // andi t7, t7, 1
            0x15e0_fffb, // bnez t7, busy
            0,
            0x2610_ffff,
            0x1600_fff4, // bnez s0, next
            0x2739_0008,
            0x0340_0008, // return: jr k0
            0x4200_0010,
        ];
        for (section, code) in [
            (0..0x100, &main[..]),
            (0x100..0x200, &isr[..]),
            (0x200..0x300, transfers.as_flattened()),
            (0x300..SETUP_OFFSET, &gp0_words[..]),
            (SETUP_OFFSET..2048, indexed_workload::SETUP),
        ] {
            let words = image.0[2048..][section].as_chunks_mut::<4>().0;
            for (word, value) in words[..code.len()].iter_mut().zip(code) {
                *word = value.to_le_bytes();
            }
        }
        let session = playstation::Session::new(
            crate::ps1::Machine::load(&mut image).unwrap(),
            false,
            None,
            crate::playstation_video::Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        );
        let cb = Callbacks {
            video: Some(scan),
            batch: Some(audio),
            ..Default::default()
        };
        let token = session.generation();
        let ram = session.ram().cast::<u8>();
        let readback = unsafe { ram.add(READBACK as usize).cast::<[u32; READBACK_WORDS]>() };
        let read_source_and_draws = || unsafe { readback.read() }.map(u32::from_le);
        let counts = unsafe { ram.add(0x100).cast::<u32>() };
        let table = unsafe { ram.add(OTC_BASE).cast::<[u32; OTC_WORDS]>() };
        let read_counts = || unsafe {
            (
                u32::from_le(counts.read()),
                u32::from_le(counts.add(1).read()),
            )
        };
        let guards = [OTC_BASE - 4, OTC_BASE + OTC_WORDS * 4]
            .map(|offset| unsafe { ram.add(offset).cast::<u32>() });
        for (guard, value) in guards.into_iter().zip(OTC_GUARDS) {
            unsafe { guard.write(value.to_le()) };
        }
        let world = unsafe { ram.add(0x108).cast::<u32>() };
        let screen = unsafe { ram.add(0x10c).cast::<u32>() };
        unsafe { world.write(0xfff6_000e_u32.to_le()) };
        session.run(cb, Ports::default(), token);
        assert_eq!(u32::from_le(unsafe { screen.read() }), 0xfffb_0007);
        assert_eq!(
            POLYGON_PIXELS.get(),
            [0x00ff_00ff, 0x0000_7373, 0x00ff_0000, 0x00ff_ff00]
        );
        assert_eq!(read_source_and_draws(), WARM.expected_readback(false));
        let (before, irq_before) = read_counts();
        let mut tables = [[0; OTC_WORDS]; 4];
        let polygon_commands: [[u32; 2]; 4] = [
            [0x2000_00ff, 0x0000_e800],
            [0x2000_ff00, 0x00e8_0000],
            [0x20ff_0000, 0x00e8_e8e8],
            [0x20ff_ffff, 0x0000_00e8],
        ];
        let mut readbacks = [[0; READBACK_WORDS]; 4];
        let mut polygon_scans = [[0; 4]; 4];
        let mut projections = [0; 4];
        let vertices = [0x0006_0010_u32, 0x000a_ffec, 0xfff8_0002, 0xfffa_fffc];
        let packet = unsafe { ram.add(PACKET as usize).cast::<u32>() };
        let [upload, flat_command, gouraud_vertex_rgb] =
            [3, 7, 13].map(|i| unsafe { packet.add(i) });
        let front_command = unsafe { packet.add(front_slot) };
        let line_command = unsafe { packet.add(line_slot) };
        let clut_uvs = clut_slots.map(|i| unsafe { packet.add(i) });
        ALLOCATIONS.set(Some(0));
        for (i, observed) in tables.iter_mut().enumerate() {
            let field = MEASURED[i];
            unsafe {
                world.write(vertices[i].to_le());
                table.write([0xa5a5_a5a5; OTC_WORDS]);
                upload.write(field.upload.to_le());
                readback.write([(!field.upload).to_le(); READBACK_WORDS]);
                flat_command.write(polygon_commands[i][0].to_le());
                gouraud_vertex_rgb.write(polygon_commands[i][1].to_le());
                front_command.write(field.front_command.to_le());
                line_command.write(field.line_command().to_le());
                for (uv, value) in clut_uvs
                    .into_iter()
                    .zip(indexed_workload::first_uvs(i.is_multiple_of(2)))
                {
                    uv.write(value.to_le());
                }
            }
            session.run(cb, Ports::default(), token);
            projections[i] = u32::from_le(unsafe { screen.read() });
            *observed = unsafe { table.read() }.map(u32::from_le);
            readbacks[i] = read_source_and_draws();
            polygon_scans[i] = POLYGON_PIXELS.get();
        }
        let allocations = ALLOCATIONS.replace(None);
        assert_eq!(
            projections,
            [0x0003_0008, 0x0005_fff6, 0xfffc_0001, 0xfffd_fffe]
        );
        for (i, observed) in readbacks.into_iter().enumerate() {
            assert_eq!(
                observed,
                MEASURED[i].expected_readback(i.is_multiple_of(2)),
                "DMA readback in measured field {}",
                i + 1
            );
        }
        assert_eq!(
            polygon_scans,
            [
                [0x00ff_0000, 0x0000_7300, 0x0000_00ff, 0x00ff_00ff],
                [0x0000_ff00, 0x0000_0073, 0x00ff_0000, 0x00ff_ff00],
                [0x0000_00ff, 0x0073_7373, 0x0000_00ff, 0x00ff_00ff],
                [0x00ff_ffff, 0x0073_0000, 0x00ff_0000, 0x00ff_ff00],
            ]
        );
        assert_eq!(
            guards.map(|p| u32::from_le(unsafe { p.read() })),
            OTC_GUARDS
        );
        let (after, irq_after) = read_counts();
        let expected: [u32; OTC_WORDS] = std::array::from_fn(|i| match i {
            0 => 0x00ff_ffff,
            _ => (OTC_BASE + 4 * (i - 1)) as u32,
        });
        assert_eq!(allocations, Some(0));
        for (i, observed) in tables.into_iter().enumerate() {
            assert_eq!(observed, expected, "OTC table in measured field {}", i + 1);
        }
        assert_eq!(SCANS.load(Relaxed), 5);
        assert_eq!(RED_SCANS.load(Relaxed), 5);
        let audio_quota = 5 * 44_100u64 * 23_933 / 1_431_818;
        assert_eq!(SILENT_FRAMES.load(Relaxed) as u64, audio_quota);
        assert!(before > 0 && after > before);
        assert!(irq_before > 1 && irq_after > irq_before + 4);
    }

    /// A guest that switches the display mode at every VBlank: 640x480
    /// interlaced 24-bit, PAL 256x313, PAL 320x240, then NTSC 256x240.
    #[test]
    fn display_mode_changes_and_their_announcements_allocate_nothing() {
        use obelisk_abi::raw::{ENVIRONMENT_SET_GEOMETRY, ENVIRONMENT_SET_SYSTEM_AV_INFO};
        use obelisk_media::{MediaError, MediaResult, ReadAt};
        struct Image([u8; 4096]);
        impl ReadAt for Image {
            fn byte_len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> MediaResult<()> {
                let src = self
                    .0
                    .get(offset as usize..)
                    .and_then(|tail| tail.get(..out.len()))
                    .ok_or(MediaError::Truncated)?;
                out.copy_from_slice(src);
                Ok(())
            }
        }
        static AV_INFOS: AtomicUsize = AtomicUsize::new(0);
        static GEOMETRIES: AtomicUsize = AtomicUsize::new(0);
        static AREA: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn env(cmd: c_uint, data: *mut c_void) -> bool {
            assert!(!data.is_null());
            match cmd {
                ENVIRONMENT_SET_SYSTEM_AV_INFO => AV_INFOS.fetch_add(1, Relaxed),
                ENVIRONMENT_SET_GEOMETRY => GEOMETRIES.fetch_add(1, Relaxed),
                _ => return false,
            };
            true
        }
        unsafe extern "C" fn scan(p: *const c_void, width: u32, height: u32, pitch: usize) {
            assert!(!p.is_null() && pitch == width as usize * 4);
            AREA.fetch_add((width * height) as usize, Relaxed);
        }
        unsafe extern "C" fn audio(_: *const i16, frames: usize) -> usize {
            frames
        }

        let i = |op: u32, rs: u32, rt: u32, imm: i32| {
            (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
        };
        let (lui, ori, addiu, andi, beq, lhu, lw, sh, sw) =
            (0x0f, 0x0d, 0x09, 0x0c, 0x04, 0x25, 0x23, 0x29, 0x2b);
        let (io, table, index, t0, t1, t2, t3) = (16, 17, 18, 8, 9, 10, 11);
        let program = [
            i(lui, 0, io, 0x1f80),
            i(ori, io, io, 0x1000),
            i(lui, 0, table, 0x8000),
            i(ori, table, table, 0x0100),
            i(addiu, 0, index, 0),
            i(lui, 0, t0, 0x0300),
            i(sw, io, t0, 0x814), // display on
            i(lhu, io, t0, 0x70), // wait for IRQ0
            0,
            i(andi, t0, t0, 1),
            i(beq, t0, 0, -4),
            0,
            i(addiu, 0, t1, -2),
            i(sh, io, t1, 0x70),
            i(andi, index, t2, 0xc),
            (table << 21) | (t2 << 16) | (t2 << 11) | 0x21, // addu
            i(lw, t2, t3, 0),
            0,
            i(sw, io, t3, 0x814), // GP1(08h)
            i(lw, t2, t3, 0x10),
            0,
            i(sw, io, t3, 0x814), // GP1(07h)
            i(addiu, index, index, 4),
            i(beq, 0, 0, -17),
            0,
        ];
        let mut image = Image([0; 4096]);
        image.0[..8].copy_from_slice(b"PS-X EXE");
        for (at, value) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 2048)] {
            image.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (word, value) in image.0[2048..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(program)
        {
            *word = value.to_le_bytes();
        }
        let session = playstation::Session::new(
            crate::ps1::Machine::load(&mut image).unwrap(),
            false,
            None,
            crate::playstation_video::Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        );
        let ntsc = 0x0700_0000 | (256 << 10) | 16;
        let modes = [
            0x0800_0037,
            0x0800_0008,
            0x0800_0009,
            0x0800_0000,
            ntsc,
            0x0700_0000 | (1_000 << 10),
            ntsc,
            ntsc,
        ];
        let ram = session.ram().cast::<u32>();
        for (k, mode) in modes.into_iter().enumerate() {
            unsafe { ram.add(0x40 + k).write(u32::to_le(mode)) };
        }
        let cb = Callbacks {
            environment: Some(env),
            video: Some(scan),
            batch: Some(audio),
            ..Default::default()
        };
        let token = session.generation();
        for _ in 0..8 {
            session.run(cb, Ports::default(), token);
        }
        let warm = (AV_INFOS.load(Relaxed), GEOMETRIES.load(Relaxed));
        AREA.store(0, Relaxed);
        ALLOCATIONS.set(Some(0));
        for _ in 0..8 {
            session.run(cb, Ports::default(), token);
        }
        let allocations = ALLOCATIONS.replace(None);
        assert_eq!(allocations, Some(0));
        // Each cycle of four fields: three new rates and one new size alone.
        assert_eq!(AV_INFOS.load(Relaxed) - warm.0, 6);
        assert_eq!(GEOMETRIES.load(Relaxed) - warm.1, 2);
        assert_eq!(
            AREA.load(Relaxed),
            2 * (640 * 480 + 256 * 313 + 320 * 240 + 256 * 240)
        );
    }

    /// A guest that round-trips 64 bytes through sound RAM by DMA4 in a
    /// loop, acknowledging the IRQ9 each read raises, then polls a Getstat
    /// from the CD controller and the pad in port 1 through SIO0.
    #[test]
    fn spu_dma_round_trips_irq9_cd_getstat_and_pad_polls_allocate_nothing() {
        use obelisk_media::{MediaError, MediaResult, ReadAt};
        struct Image([u8; 4096]);
        impl ReadAt for Image {
            fn byte_len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> MediaResult<()> {
                let src = self
                    .0
                    .get(offset as usize..)
                    .and_then(|tail| tail.get(..out.len()))
                    .ok_or(MediaError::Truncated)?;
                out.copy_from_slice(src);
                Ok(())
            }
        }
        unsafe extern "C" fn scan(_: *const c_void, _: u32, _: u32, _: usize) {}
        unsafe extern "C" fn audio(_: *const i16, frames: usize) -> usize {
            frames
        }
        static QUERIES: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn input_poll() {}
        /// Cross and Up held on the first pad.
        unsafe extern "C" fn input(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16 {
            QUERIES.fetch_add(1, Relaxed);
            use obelisk_abi::raw::{DEVICE_ID_JOYPAD_B, DEVICE_ID_JOYPAD_UP};
            i16::from(
                (port, device, index) == (0, DEVICE_JOYPAD, 0)
                    && [DEVICE_ID_JOYPAD_B, DEVICE_ID_JOYPAD_UP].contains(&id),
            )
        }

        const SOURCE: usize = 0x2000;
        const BACK: usize = 0x3000;
        let i = |op: u32, rs: u32, rt: u32, imm: i32| {
            (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
        };
        let srl = |rd: u32, rt: u32, sa: u32| (rt << 16) | (rd << 11) | (sa << 6) | 0x02;
        let (lui, ori, addiu, andi, beq, bne, lhu, lw, sh, sw) =
            (0x0f, 0x0d, 0x09, 0x0c, 0x04, 0x05, 0x25, 0x23, 0x29, 0x2b);
        let (io, ram, t0, t1, t2, t3) = (16, 17, 8, 9, 10, 11);
        let mut p = vec![
            i(lui, 0, io, 0x1f80),
            i(ori, io, io, 0x1000),
            i(lui, 0, ram, 0x8000),
            // The SPU_DELAY DMA timing override software sets for DMA4 reads.
            i(lui, 0, t0, 0x2209),
            i(ori, t0, t0, 0x31e1),
            i(sw, io, t0, 0x014),
            i(lui, 0, t0, 0x076d),
            i(ori, t0, t0, 0x4321),
            i(sw, io, t0, 0x0f0), // DPCR: enable DMA4
            i(addiu, 0, t0, 4),
            i(sh, io, t0, 0xdac), // RAM_CONTROL: normal transfers
            i(addiu, 0, t0, 0x202),
            i(sh, io, t0, 0xda4), // IRQ address: sound RAM 0x1010
            i(addiu, 0, t0, 0x0d),
            i(sh, io, t0, 0x048), // SIO0: 8-bit characters, factor 1
            i(addiu, 0, t0, 0x88),
            i(sh, io, t0, 0x04e), // the standard 250 kHz rate
        ];
        let top = p.len();
        // Branch offsets count instructions from the delay slot.
        let back_to = |p: &Vec<u32>, target: usize| target as i32 - p.len() as i32 - 1;
        let wait_mode = |p: &mut Vec<u32>, mode: i32| {
            let at = p.len();
            p.extend([
                i(lhu, io, t1, 0xdae),
                0,
                i(andi, t1, t1, 0x3f),
                i(addiu, 0, t2, mode),
            ]);
            p.push(i(bne, t1, t2, back_to(p, at)));
            p.push(0);
        };
        let start_dma = |p: &mut Vec<u32>, madr: usize, chcr_low: i32| {
            p.extend([
                i(ori, 0, t0, madr as i32),
                i(sw, io, t0, 0x0c0),
                i(lui, 0, t0, 1),
                i(ori, t0, t0, 16),
                i(sw, io, t0, 0x0c4), // one block of 16 words
                i(lui, 0, t0, 0x0100),
                i(ori, t0, t0, chcr_low),
                i(sw, io, t0, 0x0c8),
            ]);
            let at = p.len();
            p.extend([i(lw, io, t1, 0x0c8), 0, srl(t1, t1, 24), i(andi, t1, t1, 1)]);
            p.push(i(bne, t1, 0, back_to(p, at)));
            p.push(0);
        };
        // Write: the address is set once the mode applies with an empty FIFO,
        // then the loop waits for the SPU to store the last halfword.
        p.extend([i(ori, 0, t0, 0x8020), i(sh, io, t0, 0xdaa)]);
        wait_mode(&mut p, 0x20);
        p.extend([i(addiu, 0, t0, 0x200), i(sh, io, t0, 0xda6)]);
        start_dma(&mut p, SOURCE, 0x0201);
        let drain = p.len();
        p.extend([i(lhu, io, t1, 0xdae), 0, i(andi, t1, t1, 0x400)]);
        p.push(i(bne, t1, 0, back_to(&p, drain)));
        p.push(0);
        // Read with IRQ9 enabled: the address is set before the mode, which
        // starts prefetching at once.
        p.extend([
            i(addiu, 0, t0, 0x200),
            i(sh, io, t0, 0xda6),
            i(ori, 0, t0, 0x8070),
            i(sh, io, t0, 0xdaa),
        ]);
        wait_mode(&mut p, 0x30);
        start_dma(&mut p, BACK, 0x0200);
        // Count and acknowledge IRQ9, then count the round trip and change
        // the first source word to the count.
        p.extend([i(lhu, io, t1, 0x070), 0, i(andi, t1, t1, 0x200)]);
        p.push(i(beq, t1, 0, 7));
        p.extend([
            0,
            i(addiu, 0, t1, !0x200),
            i(sh, io, t1, 0x070),
            i(lw, ram, t2, 0x104),
            0,
            i(addiu, t2, t2, 1),
            i(sw, ram, t2, 0x104),
            i(lw, ram, t3, 0x100),
            0,
            i(addiu, t3, t3, 1),
            i(sw, ram, t3, 0x100),
            i(sw, ram, t3, SOURCE as i32),
        ]);
        // A Getstat on the open-lid drive: count its stat byte when it is
        // the expected 10h, then acknowledge the controller and IRQ2.
        let (sb, lbu) = (0x28, 0x24);
        p.extend([
            i(sb, io, 0, 0x800),
            i(addiu, 0, t0, 1),
            i(sb, io, t0, 0x801),
            i(sb, io, t0, 0x800),
        ]);
        let poll = p.len();
        p.extend([i(lbu, io, t1, 0x803), 0, i(andi, t1, t1, 7)]);
        p.push(i(beq, t1, 0, back_to(&p, poll)));
        p.extend([
            0,
            i(lbu, io, t1, 0x801),
            i(addiu, 0, t2, 0x10),
            i(bne, t1, t2, 4),
            i(addiu, 0, t0, 0x1f),
            i(lw, ram, t3, 0x108),
            0,
            i(addiu, t3, t3, 1),
            i(sw, ram, t3, 0x108),
            i(sb, io, t0, 0x803),
            i(addiu, 0, t1, !0x4),
            i(sh, io, t1, 0x070),
        ]);
        // Read the pad as the kernel does: select port 1 with the /ACK
        // interrupt, send each byte, and after each /ACK wait for the line
        // to rise before acknowledging IRQ7 and the port. Keep the switch
        // bytes and count the poll.
        p.extend([i(addiu, 0, t0, 0x1003), i(sh, io, t0, 0x04a)]);
        for (k, tx) in [0x01, 0x42, 0, 0, 0].into_iter().enumerate() {
            p.extend([i(addiu, 0, t0, tx), i(sb, io, t0, 0x040)]);
            let rx = p.len();
            p.extend([i(lhu, io, t1, 0x044), 0, i(andi, t1, t1, 2)]);
            p.push(i(beq, t1, 0, back_to(&p, rx)));
            p.extend([0, i(lbu, io, t2, 0x040), 0]);
            if k >= 3 {
                p.push(i(sb, ram, t2, 0x10c + k as i32 - 3));
            }
            if k == 4 {
                break;
            }
            let irq = p.len();
            p.extend([i(lhu, io, t1, 0x070), 0, i(andi, t1, t1, 0x80)]);
            p.push(i(beq, t1, 0, back_to(&p, irq)));
            p.push(0);
            let high = p.len();
            p.extend([i(lhu, io, t1, 0x044), 0, i(andi, t1, t1, 0x80)]);
            p.push(i(bne, t1, 0, back_to(&p, high)));
            p.extend([
                0,
                i(addiu, 0, t1, !0x80),
                i(sh, io, t1, 0x070),
                i(addiu, 0, t0, 0x1013),
                i(sh, io, t0, 0x04a),
            ]);
        }
        p.extend([
            i(sh, io, 0, 0x04a),
            i(lw, ram, t3, 0x110),
            0,
            i(addiu, t3, t3, 1),
            i(sw, ram, t3, 0x110),
        ]);
        p.push(i(beq, 0, 0, back_to(&p, top)));
        p.push(0);

        let mut image = Image([0; 4096]);
        image.0[..8].copy_from_slice(b"PS-X EXE");
        for (at, value) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 2048)] {
            image.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (word, value) in image.0[2048..].as_chunks_mut::<4>().0.iter_mut().zip(&p) {
            *word = value.to_le_bytes();
        }
        let session = playstation::Session::new(
            crate::ps1::Machine::load(&mut image).unwrap(),
            false,
            None,
            crate::playstation_video::Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        );
        let ram = session.ram().cast::<u32>();
        let word = |offset: usize| u32::from_le(unsafe { ram.add(offset / 4).read() });
        for k in 1..16 {
            unsafe {
                ram.add(SOURCE / 4 + k)
                    .write((0x5a5a_0000 | k as u32).to_le())
            };
        }
        let cb = Callbacks {
            video: Some(scan),
            batch: Some(audio),
            poll: Some(input_poll),
            input: Some(input),
            ..Default::default()
        };
        let token = session.generation();
        for _ in 0..4 {
            session.run(cb, Ports::default(), token);
        }
        let warm = (word(0x100), word(0x104), word(0x108), word(0x110));
        let queries = QUERIES.load(Relaxed);
        ALLOCATIONS.set(Some(0));
        for _ in 0..4 {
            session.run(cb, Ports::default(), token);
        }
        let allocations = ALLOCATIONS.replace(None);
        assert_eq!(allocations, Some(0));
        // Sixteen buttons for each of the two default joypads every frame.
        assert_eq!(QUERIES.load(Relaxed) - queries, 4 * 2 * 16);
        let (trips, irqs, stats, polls) = (
            word(0x100) - warm.0,
            word(0x104) - warm.1,
            word(0x108) - warm.2,
            word(0x110) - warm.3,
        );
        assert!((trips - 1..=trips + 1).contains(&stats), "{stats} Getstats");
        assert!(
            (trips - 1..=trips + 1).contains(&polls),
            "{polls} pad polls"
        );
        // Cross and Up pressed: switch bytes EFh, BFh.
        assert_eq!(word(0x10c) & 0xffff, 0xbfef);
        assert!(trips > 40, "{trips} round trips in four fields");
        assert!((trips - 1..=trips + 1).contains(&irqs), "{irqs} IRQ9s");
        for k in 1..16 {
            assert_eq!(word(BACK + 4 * k), 0x5a5a_0000 | k as u32);
        }
        // The last completed read returned the count before it.
        assert!(word(0x100) - word(BACK) <= 2);
    }

    /// A guest that writes sector 3Fh of memory card 1 and reads it back in
    /// a loop, as the kernel would, changing the first byte each time.
    #[test]
    fn memory_card_writes_and_reads_allocate_nothing() {
        use obelisk_media::{MediaError, MediaResult, ReadAt};
        struct Image([u8; 4096]);
        impl ReadAt for Image {
            fn byte_len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> MediaResult<()> {
                let src = self
                    .0
                    .get(offset as usize..)
                    .and_then(|tail| tail.get(..out.len()))
                    .ok_or(MediaError::Truncated)?;
                out.copy_from_slice(src);
                Ok(())
            }
        }
        unsafe extern "C" fn scan(_: *const c_void, _: u32, _: u32, _: usize) {}
        unsafe extern "C" fn audio(_: *const i16, frames: usize) -> usize {
            frames
        }

        const ENTRY: u32 = 0x8001_0000;
        const SOURCE: usize = 0x2000;
        const BACK: usize = 0x3000;
        const SECTOR: usize = 0x3f;
        let i = |op: u32, rs: u32, rt: u32, imm: i32| {
            (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
        };
        let r =
            |funct: u32, rs: u32, rt: u32, rd: u32| (rs << 21) | (rt << 16) | (rd << 11) | funct;
        let (lui, ori, addiu, andi, beq, bne, lbu, lhu, lw, sb, sh, sw) = (
            0x0f, 0x0d, 0x09, 0x0c, 0x04, 0x05, 0x24, 0x25, 0x23, 0x28, 0x29, 0x2b,
        );
        let (xor, jr) = (0x26, 0x08);
        let (io, ram, ptr, chk, cnt, t0, t1, t3) = (16, 17, 18, 19, 20, 8, 9, 11);
        let (a0, a1, v0, ra) = (4, 5, 2, 31);
        let back_to = |p: &Vec<u32>, target: usize| target as i32 - p.len() as i32 - 1;
        let mut p = vec![
            i(lui, 0, io, 0x1f80),
            i(ori, io, io, 0x1000),
            i(lui, 0, ram, 0x8000),
            i(sh, io, 0, 0x074),
            i(addiu, 0, t0, 0x0d),
            i(sh, io, t0, 0x048),
            i(addiu, 0, t0, 0x88),
            i(sh, io, t0, 0x04e),
        ];
        let top = p.len();
        let mut calls = Vec::new();
        let call = |p: &mut Vec<u32>, calls: &mut Vec<usize>, load: u32, ack: bool| {
            p.push(load);
            calls.push(p.len());
            p.extend([0, i(addiu, 0, a1, i32::from(ack))]);
        };
        let select = [i(addiu, 0, t0, 0x1003), i(sh, io, t0, 0x04a)];
        // Write: address, 128 bytes from SOURCE with their checksum, then
        // keep the end byte.
        p.extend(select);
        for tx in [0x81, 0x57, 0, 0, 0, SECTOR as i32] {
            call(&mut p, &mut calls, i(addiu, 0, a0, tx), true);
        }
        p.extend([
            i(addiu, 0, chk, SECTOR as i32),
            i(ori, ram, ptr, SOURCE as i32),
            i(addiu, 0, cnt, 128),
        ]);
        let data = p.len();
        p.extend([i(lbu, ptr, a0, 0), 0, r(xor, chk, a0, chk)]);
        calls.push(p.len());
        p.extend([
            0,
            i(addiu, 0, a1, 1),
            i(addiu, ptr, ptr, 1),
            i(addiu, cnt, cnt, -1),
        ]);
        p.push(i(bne, cnt, 0, back_to(&p, data)));
        p.push(0);
        call(&mut p, &mut calls, r(0x21, chk, 0, a0), true);
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), true);
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), true);
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), false);
        p.extend([i(sb, ram, v0, 0x10c), i(sh, io, 0, 0x04a)]);
        // Read it back into BACK.
        p.extend(select);
        for tx in [0x81, 0x52, 0, 0, 0, SECTOR as i32, 0, 0, 0, 0] {
            call(&mut p, &mut calls, i(addiu, 0, a0, tx), true);
        }
        p.extend([i(ori, ram, ptr, BACK as i32), i(addiu, 0, cnt, 128)]);
        let read = p.len();
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), true);
        p.extend([
            i(sb, ptr, v0, 0),
            i(addiu, ptr, ptr, 1),
            i(addiu, cnt, cnt, -1),
        ]);
        p.push(i(bne, cnt, 0, back_to(&p, read)));
        p.push(0);
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), true);
        call(&mut p, &mut calls, i(addiu, 0, a0, 0), false);
        // Count the round trip and make the next write differ.
        p.extend([
            i(sh, io, 0, 0x04a),
            i(lw, ram, t3, 0x100),
            0,
            i(addiu, t3, t3, 1),
            i(sw, ram, t3, 0x100),
            i(sb, ram, t3, SOURCE as i32),
        ]);
        p.push(i(beq, 0, 0, back_to(&p, top)));
        p.push(0);
        // The exchange: send a0; unless a1 is zero, wait for IRQ7 and the
        // rising /ACK, then acknowledge both.
        let xfer = p.len();
        p.push(i(sb, io, a0, 0x040));
        let rx = p.len();
        p.extend([i(lhu, io, t0, 0x044), 0, i(andi, t0, t0, 2)]);
        p.push(i(beq, t0, 0, back_to(&p, rx)));
        p.extend([0, i(lbu, io, v0, 0x040), 0]);
        let skip = p.len();
        p.extend([0, 0]);
        let irq = p.len();
        p.extend([i(lhu, io, t0, 0x070), 0, i(andi, t0, t0, 0x80)]);
        p.push(i(beq, t0, 0, back_to(&p, irq)));
        p.push(0);
        let high = p.len();
        p.extend([i(lhu, io, t0, 0x044), 0, i(andi, t0, t0, 0x80)]);
        p.push(i(bne, t0, 0, back_to(&p, high)));
        p.extend([
            0,
            i(addiu, 0, t1, !0x80),
            i(sh, io, t1, 0x070),
            i(addiu, 0, t0, 0x1013),
            i(sh, io, t0, 0x04a),
        ]);
        let end = p.len();
        p.extend([r(jr, ra, 0, 0), 0]);
        p[skip] = i(beq, a1, 0, (end - skip - 1) as i32);
        let jal = 0x0c00_0000 | ((ENTRY + 4 * xfer as u32) >> 2 & 0x03ff_ffff);
        for at in calls {
            p[at] = jal;
        }
        assert!(p.len() * 4 <= 2048);

        let mut image = Image([0; 4096]);
        image.0[..8].copy_from_slice(b"PS-X EXE");
        for (at, value) in [(0x10, ENTRY), (0x18, ENTRY), (0x1c, 2048)] {
            image.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (word, value) in image.0[2048..].as_chunks_mut::<4>().0.iter_mut().zip(&p) {
            *word = value.to_le_bytes();
        }
        let session = playstation::Session::new(
            crate::ps1::Machine::load(&mut image).unwrap(),
            false,
            None,
            crate::playstation_video::Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        );
        let ram = session.ram().cast::<u8>();
        let card = session.card().cast::<u8>();
        for k in 1..128 {
            unsafe { ram.add(SOURCE + k).write((k as u8).wrapping_mul(29)) };
        }
        let cb = Callbacks {
            video: Some(scan),
            batch: Some(audio),
            ..Default::default()
        };
        let token = session.generation();
        let trips = || u32::from_le_bytes(unsafe { ram.add(0x100).cast::<[u8; 4]>().read() });
        for _ in 0..4 {
            session.run(cb, Ports::default(), token);
        }
        let warm = trips();
        ALLOCATIONS.set(Some(0));
        for _ in 0..4 {
            session.run(cb, Ports::default(), token);
        }
        assert_eq!(ALLOCATIONS.replace(None), Some(0));
        let done = trips() - warm;
        assert!(
            done >= 3,
            "{done} write and read round trips in four fields"
        );
        assert_eq!(unsafe { ram.add(0x10c).read() }, 0x47);
        let written = unsafe { core::slice::from_raw_parts(card.add(SECTOR * 128), 128) };
        let read_back = unsafe { core::slice::from_raw_parts(ram.add(BACK), 128) };
        assert_eq!(written[1..], read_back[1..]);
        for (k, &byte) in written.iter().enumerate().skip(1) {
            assert_eq!(byte, (k as u8).wrapping_mul(29));
        }
        // The last write carried the count from before it.
        assert!(trips().wrapping_sub(u32::from(written[0])) & 0xff <= 1);
    }

    /// A guest that reads a DualShock in analog mode as the kernel would,
    /// nine bytes at a time, with the small motor on in even fields and off
    /// in odd ones: the frontend hears one rumble call a field.
    #[test]
    fn dualshock_analog_reads_and_rumble_allocate_nothing() {
        use obelisk_abi::raw::{DEVICE_ANALOG, DEVICE_ID_JOYPAD_L3, RUMBLE_WEAK, device_subclass};
        use obelisk_media::{MediaError, MediaResult, ReadAt};
        struct Image([u8; 4096]);
        impl ReadAt for Image {
            fn byte_len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_exact_at(&mut self, offset: u64, out: &mut [u8]) -> MediaResult<()> {
                let src = self
                    .0
                    .get(offset as usize..)
                    .and_then(|tail| tail.get(..out.len()))
                    .ok_or(MediaError::Truncated)?;
                out.copy_from_slice(src);
                Ok(())
            }
        }
        unsafe extern "C" fn scan(_: *const c_void, _: u32, _: u32, _: usize) {}
        unsafe extern "C" fn audio(_: *const i16, frames: usize) -> usize {
            frames
        }
        static QUERIES: AtomicUsize = AtomicUsize::new(0);
        static RUMBLES: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn input_poll() {}
        /// L3 held on the first pad; its axes at -2000h, -1000h, 0, 1000h
        /// for left X, left Y, right X, right Y.
        unsafe extern "C" fn input(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16 {
            QUERIES.fetch_add(1, Relaxed);
            if device == DEVICE_ANALOG {
                return (index * 2 + id) as i16 * 0x1000 - 0x2000;
            }
            i16::from((port, device, id) == (0, DEVICE_JOYPAD, DEVICE_ID_JOYPAD_L3))
        }
        unsafe extern "C" fn rumble(port: c_uint, effect: c_uint, _: u16) -> bool {
            assert_eq!((port, effect), (0, RUMBLE_WEAK));
            RUMBLES.fetch_add(1, Relaxed);
            true
        }

        let i = |op: u32, rs: u32, rt: u32, imm: i32| {
            (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xffff)
        };
        let (lui, ori, addiu, andi, beq, bne, lhu, lbu, lw, sb, sh, sw) = (
            0x0f, 0x0d, 0x09, 0x0c, 0x04, 0x05, 0x25, 0x24, 0x23, 0x28, 0x29, 0x2b,
        );
        let (io, ram, motor, t0, t1, t2, t3) = (16, 17, 18, 8, 9, 10, 11);
        let mut p = vec![
            i(lui, 0, io, 0x1f80),
            i(ori, io, io, 0x1000),
            i(lui, 0, ram, 0x8000),
            i(sh, io, 0, 0x074),
            i(addiu, 0, t0, 0x0d),
            i(sh, io, t0, 0x048),
            i(addiu, 0, t0, 0x88),
            i(sh, io, t0, 0x04e),
        ];
        let top = p.len();
        let back_to = |p: &Vec<u32>, target: usize| target as i32 - p.len() as i32 - 1;
        // Sample a field-stable motor request. A serial transaction can
        // straddle VBlank, so toggling in the guest's IRQ polling loop can
        // otherwise miss the frontend's end-of-field sample.
        p.extend([i(lw, ram, motor, 0x118), 0]);
        // 42h with 40h and the motor byte: the one-motor method.
        p.extend([i(addiu, 0, t0, 0x1003), i(sh, io, t0, 0x04a)]);
        for k in 0..9 {
            match k {
                4 => p.push(i(sb, io, motor, 0x040)),
                _ => {
                    let tx = [0x01, 0x42, 0, 0x40, 0, 0, 0, 0, 0][k];
                    p.extend([i(addiu, 0, t0, tx), i(sb, io, t0, 0x040)]);
                }
            }
            let rx = p.len();
            p.extend([i(lhu, io, t1, 0x044), 0, i(andi, t1, t1, 2)]);
            p.push(i(beq, t1, 0, back_to(&p, rx)));
            p.extend([0, i(lbu, io, t2, 0x040), 0]);
            if k >= 3 {
                p.push(i(sb, ram, t2, 0x10c + k as i32 - 3));
            }
            if k == 8 {
                break;
            }
            let irq = p.len();
            p.extend([i(lhu, io, t1, 0x070), 0, i(andi, t1, t1, 0x80)]);
            p.push(i(beq, t1, 0, back_to(&p, irq)));
            p.push(0);
            let high = p.len();
            p.extend([i(lhu, io, t1, 0x044), 0, i(andi, t1, t1, 0x80)]);
            p.push(i(bne, t1, 0, back_to(&p, high)));
            p.extend([
                0,
                i(addiu, 0, t1, !0x80),
                i(sh, io, t1, 0x070),
                i(addiu, 0, t0, 0x1013),
                i(sh, io, t0, 0x04a),
            ]);
        }
        p.extend([
            i(sh, io, 0, 0x04a),
            i(lw, ram, t3, 0x114),
            0,
            i(addiu, t3, t3, 1),
            i(sw, ram, t3, 0x114),
        ]);
        p.push(i(beq, 0, 0, back_to(&p, top)));
        p.push(0);

        let mut image = Image([0; 4096]);
        image.0[..8].copy_from_slice(b"PS-X EXE");
        for (at, value) in [(0x10, 0x8001_0000u32), (0x18, 0x8001_0000), (0x1c, 2048)] {
            image.0[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (word, value) in image.0[2048..].as_chunks_mut::<4>().0.iter_mut().zip(&p) {
            *word = value.to_le_bytes();
        }
        let session = playstation::Session::new(
            crate::ps1::Machine::load(&mut image).unwrap(),
            true,
            Some(rumble),
            crate::playstation_video::Output::pixels().unwrap(),
            crate::playstation_video::Filter::Native,
            None,
            None,
        );
        let ram = session.ram().cast::<u8>();
        let word = |offset: usize| u32::from_le(unsafe { ram.add(offset).cast::<u32>().read() });
        let cb = Callbacks {
            video: Some(scan),
            batch: Some(audio),
            poll: Some(input_poll),
            input: Some(input),
            ..Default::default()
        };
        let mut ports = Ports::default();
        ports.0[0] = device_subclass(DEVICE_ANALOG, 1);
        let token = session.generation();
        for motor in [1u8, 0, 1, 0] {
            unsafe { ram.add(0x118).write(motor) };
            session.run(cb, ports, token);
        }
        let (polls, queries, rumbles) = (word(0x114), QUERIES.load(Relaxed), RUMBLES.load(Relaxed));
        ALLOCATIONS.set(Some(0));
        for motor in [1u8, 0, 1, 0] {
            unsafe { ram.add(0x118).write(motor) };
            session.run(cb, ports, token);
        }
        assert_eq!(ALLOCATIONS.replace(None), Some(0));
        // Sixteen buttons for each port and four axes for the DualShock.
        assert_eq!(QUERIES.load(Relaxed) - queries, 4 * (16 + 4 + 16));
        assert_eq!(RUMBLES.load(Relaxed) - rumbles, 4);
        let polls = word(0x114) - polls;
        assert!(polls > 40, "{polls} reads in four fields");
        // L3 reported in analog mode, then right X, right Y, left X, left Y.
        assert_eq!(word(0x10c), 0x9080_fffd);
        assert_eq!(word(0x110) & 0xffff, 0x7060);
    }

    #[cfg(feature = "diagnostic")]
    #[test]
    fn cancelled_negotiation_recovers_and_warmed_frames_allocate_nothing() {
        let _serial = LIFECYCLE.lock().unwrap();
        use std::sync::atomic::AtomicU8;

        static RESPONSE: AtomicU8 = AtomicU8::new(0);
        static FRAMES: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn env(cmd: c_uint, _: *mut c_void) -> bool {
            match cmd {
                ENVIRONMENT_SET_SUPPORT_NO_GAME => true,
                ENVIRONMENT_SET_PIXEL_FORMAT => match RESPONSE.load(Relaxed) {
                    0 => false,
                    1 => {
                        retro_unload_game();
                        true
                    }
                    _ => true,
                },
                _ => false,
            }
        }
        unsafe extern "C" fn video(_: *const c_void, _: c_uint, _: c_uint, _: usize) {
            FRAMES.fetch_add(1, Relaxed);
        }

        retro_set_environment(Some(env));
        retro_set_video_refresh(Some(video));
        assert!(!unsafe { retro_load_game(ptr::null()) });
        retro_init();
        assert!(!unsafe { retro_load_game(ptr::null()) });
        RESPONSE.store(1, Relaxed);
        assert!(!unsafe { retro_load_game(ptr::null()) });
        RESPONSE.store(2, Relaxed);
        assert!(unsafe { retro_load_game(ptr::null()) });
        retro_run();
        ALLOCATIONS.set(Some(0));
        for _ in 0..128 {
            retro_run();
        }
        let count = ALLOCATIONS.replace(None);
        retro_unload_game();
        retro_run();
        retro_deinit();
        assert_eq!(count, Some(0));
        assert_eq!(FRAMES.load(Relaxed), 129);
    }
}

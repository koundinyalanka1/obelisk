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
        assert_eq!(CStr::from_ptr(info.valid_extensions), c"exe");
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
        const SETUP_OFFSET: usize = 0x400;
        const READBACK: u32 = 0x300;
        const BLOCKS: u32 = 7;
        const WORDS_PER_BLOCK: u32 = 9;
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
            0x8d8e_0000, // loop: lw t6, 0(t4)
            0x258c_0004, // addiu t4, t4, 4 (load delay)
            0xad0e_1810, // sw t6, GP0(t0)
            0x25ad_ffff,
            0x15a0_fffb, // bnez t5, loop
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
            0x11e0_000b,
            0xac1b_0104,
            0x3c19_0001,
            0x3739_0200,
            0x2410_0000 | transfers.len() as u32,
            0x8f31_0000,
            0x8f32_0004,
            0x0228_8821,
            0xae32_0000,
            0x2610_ffff,
            0x1600_fffa,
            0x2739_0008,
            0x0340_0008,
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
        let session =
            playstation::Session::new(ps1_core::Machine::load(&mut image).unwrap()).unwrap();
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
        session.run(cb, token);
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
                for (uv, value) in clut_uvs
                    .into_iter()
                    .zip(indexed_workload::first_uvs(i.is_multiple_of(2)))
                {
                    uv.write(value.to_le());
                }
            }
            session.run(cb, token);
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

//! Run an operator-supplied ROM0 through the reference PS2 board.
#[path = "shared/pad.rs"]
mod pad;
#[path = "shared/png.rs"]
mod png;

use obelisk_media::{MediaError, MediaResult, ReadAt, Source};
use obelisk_psx_libretro::ps2::bringup::Probe;
use std::{
    env,
    ffi::{CStr, CString},
    fs::File,
    io::{Read, Seek, SeekFrom},
    time::Instant,
};

fn stick_script(text: &str) -> Result<Vec<(u32, [u8; 4])>, &'static str> {
    let mut events = Vec::new();
    if text.is_empty() {
        return Ok(events);
    }
    for event in text.split(',') {
        let (at, value) = event.split_once(':').ok_or("expected FIELD:RXRYLXLY")?;
        let field = at.parse().map_err(|_| "invalid stick field")?;
        if value.len() != 8 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("expected four hexadecimal stick bytes");
        }
        let axes = u32::from_str_radix(value, 16).map_err(|_| "invalid stick values")?;
        events.push((field, axes.to_be_bytes()));
    }
    Ok(events)
}

struct Files {
    trace_reads: bool,
}
struct Local {
    file: File,
    len: u64,
    trace_reads: bool,
}
impl ReadAt for Local {
    fn byte_len(&self) -> u64 {
        self.len
    }
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> MediaResult<()> {
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.read_exact(buf))
            .map_err(|_| MediaError::Io)?;
        if cfg!(feature = "ps2-debug") && self.trace_reads {
            eprintln!("media-read {offset} {}", buf.len());
        }
        Ok(())
    }
}
impl Source for Files {
    type File = Local;
    fn open(&self, path: &CStr) -> MediaResult<Local> {
        let f = File::open(path.to_str().map_err(|_| MediaError::Invalid)?)
            .map_err(|_| MediaError::Io)?;
        let len = f.metadata().map_err(|_| MediaError::Io)?.len();
        Ok(Local {
            file: f,
            len,
            trace_reads: self.trace_reads,
        })
    }
}
fn main() -> Result<(), String> {
    emu_common::probe::enable();
    if !cfg!(feature = "ps2-debug") && env::var_os("OBELISK_PS2_LOCKSTEP").is_some() {
        return Err("OBELISK_PS2_LOCKSTEP requires --features reference,ps2-debug".into());
    }
    let args: Vec<_> = env::args().collect();
    if !(2..=6).contains(&args.len()) {
        return Err(
            "usage: ps2_bringup ROM0 [disc|-] [fields] [frame.png|-|--trace] [FIELD:BUTTONS,...]"
                .into(),
        );
    }
    let path = CString::new(args[1].as_bytes()).map_err(|e| e.to_string())?;
    let disc = if let Some(name) = args.get(2).filter(|s| *s != "-") {
        let name = CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
        let files = Files {
            trace_reads: cfg!(feature = "ps2-debug")
                && env::var_os("OBELISK_PS2_MEDIA_READS").is_some(),
        };
        Some(
            obelisk_media::open_disc(&files, &name)
                .map_err(|e| format!("Cannot open disc ({e:?})"))?,
        )
    } else {
        None
    };
    #[cfg(feature = "ps2-debug")]
    if args.get(4).is_some_and(|p| p == "--trace") {
        // SAFETY: The process is single-threaded until boot starts the GS worker.
        unsafe {
            env::set_var("OBELISK_PS2_TRACE", "1");
        }
    }
    let mut probe = Probe::boot(&Files { trace_reads: false }, &path, disc)?;
    let fields: u32 = args
        .get(3)
        .map_or(Ok(600), |s| s.parse())
        .map_err(|_| "Invalid field count")?;
    let script = pad::script(args.get(5))?;
    let sticks = stick_script(&env::var("OBELISK_PS2_STICKS").unwrap_or_default())?;
    let mut other_ports = Vec::new();
    for number in 2..=8 {
        let text = env::var(format!("OBELISK_PS2_PAD{number}")).ok();
        let axes = env::var(format!("OBELISK_PS2_STICKS{number}")).ok();
        if text.is_some() || axes.is_some() {
            other_ports.push((
                number,
                pad::script(text.as_ref())?,
                stick_script(axes.as_deref().unwrap_or_default())?,
            ));
        }
    }
    println!("ROM0 {:04} {:?}", probe.version, probe.region);
    let verify_gpu = env::var_os("OBELISK_PS2_VERIFY_GPU").is_some();
    let metal_mode = env::var_os("OBELISK_PS2_METAL");
    let use_metal = verify_gpu || metal_mode.is_some();
    // Leave up to two pictures on the device while the guest runs on, as a
    // frontend with a queue does.
    let queued = env::var_os("OBELISK_PS2_QUEUED").is_some();
    if queued && (!use_metal || verify_gpu || env::var_os("OBELISK_PS2_BENCH").is_none()) {
        return Err("OBELISK_PS2_QUEUED needs METAL and BENCH, without VERIFY_GPU".into());
    }
    let mut shadow_cpu = if verify_gpu {
        let shadow_disc = if let Some(name) = args.get(2).filter(|s| *s != "-") {
            let name = CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
            Some(
                obelisk_media::open_disc(&Files { trace_reads: false }, &name)
                    .map_err(|e| format!("Cannot open shadow disc ({e:?})"))?,
            )
        } else {
            None
        };
        Some(Probe::boot(
            &Files { trace_reads: false },
            &path,
            shadow_disc,
        )?)
    } else {
        None
    };
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    let metal_gs = if use_metal {
        // 64 selects the draw kernel for devices with small workgroups.
        let lanes = if metal_mode.is_some_and(|v| v == "64") {
            64
        } else {
            gpu_hal::gs::GS_DRAW_LANES
        };
        let mut scanout = gpu_hal::metal::Scanout::new_headless_gs_with_lanes(false, lanes)
            .ok_or("Cannot initialize headless Metal GS renderer")?;
        if env::var_os("OBELISK_PS2_BENCH").is_some() {
            scanout.enable_gs_timing();
        }
        let scanout = std::sync::Arc::new(std::sync::Mutex::new(scanout));
        probe
            .gs_mut()
            .attach_backend(Box::new(std::sync::Arc::clone(&scanout)));
        Some(scanout)
    } else {
        None
    };
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    if use_metal {
        return Err("OBELISK_PS2_METAL/VERIFY_GPU requires Apple Metal".into());
    }
    if !use_metal && env::var_os("OBELISK_PS2_GPU_CASE").is_some() {
        probe.enable_compute();
    }
    // Never swap the card underneath live guest filesystem caches.
    let card_in = env::var_os("OBELISK_PS2_CARD_IN");
    let card_out = env::var_os("OBELISK_PS2_CARD_OUT");
    let mut paired = card_in.is_some() || card_out.is_some();
    if let Some(path) = card_in {
        if env::var_os("OBELISK_PS2_LOAD").is_some() {
            return Err(
                "Use OBELISK_PS2_CARD_IN only at power-on. A snapshot must use its own card."
                    .into(),
            );
        }
        let mut file = File::open(path).map_err(|e| format!("Cannot open card: {e}"))?;
        let bytes = file.metadata().map_err(|e| e.to_string())?.len();
        if bytes != probe.card().len() as u64 {
            return Err(format!(
                "Expected an 8 MiB data-only card, got {bytes} bytes"
            ));
        }
        file.read_exact(probe.card_mut())
            .map_err(|e| format!("Cannot read card: {e}"))?;
        if let Some(cpu) = shadow_cpu.as_mut() {
            cpu.card_mut().copy_from_slice(probe.card());
        }
    }
    if card_out
        .as_ref()
        .is_some_and(|p| std::path::Path::new(p).exists())
    {
        return Err("Card output already exists. Choose a new path.".into());
    }
    let mut buttons = 0;
    let mut prev_sectors = 0;
    let first = if let Ok(spec) = env::var("OBELISK_PS2_LOAD") {
        let (at, path) = spec.split_once(':').ok_or("Expected FIELD:STATE")?;
        paired = probe.load_state(path)?;
        if !paired && card_out.is_some() {
            return Err(
                "Cannot export a card from an unpaired snapshot. Boot with a card first.".into(),
            );
        }
        if let Some(cpu) = shadow_cpu.as_mut()
            && (cpu.load_state(path)? != paired || cpu.card() != probe.card())
        {
            return Err("CPU and GPU snapshots have different cards".into());
        }
        at.parse().map_err(|_| "Invalid starting field")?
    } else {
        0
    };
    // Capture the reference GS input from the resume point (ps2-debug).
    #[cfg(feature = "ps2-debug")]
    let record_dir = env::var("OBELISK_PS2_GPU_RECORD").ok();
    #[cfg(feature = "ps2-debug")]
    if record_dir.is_some() {
        match shadow_cpu.as_mut() {
            Some(cpu) => cpu.gs_mut().start_recording(),
            None => probe.gs_mut().start_recording(),
        }
    }
    let save = env::var("OBELISK_PS2_SAVE").ok();
    let every: Option<(u32, String)> = env::var("OBELISK_PS2_EVERY").ok().and_then(|s| {
        s.split_once(':')
            .map(|(n, d)| (n.parse().unwrap(), d.to_string()))
    });
    let mut benchmark = env::var_os("OBELISK_PS2_BENCH").map(|_| Benchmark::new());
    let field_hashes = env::var_os("OBELISK_PS2_FIELD_HASHES").is_some();
    if queued && field_hashes {
        return Err("OBELISK_PS2_FIELD_HASHES needs each picture in its own field".into());
    }
    let trace_sectors = cfg!(feature = "ps2-debug") && env::var_os("OBELISK_PS2_TRACE").is_some();
    #[cfg(feature = "ps2-metrics")]
    let mut groups: [Vec<u64>; 2] =
        std::array::from_fn(|_| Vec::with_capacity(fields.saturating_sub(first) as usize));
    if let Some(stats) = benchmark.as_mut() {
        stats
            .milliseconds
            .reserve_exact(fields.saturating_sub(first) as usize);
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    let mut verify_pixels = vec![0u32; if use_metal { 1280 * 1024 } else { 0 }];
    let start = Instant::now();
    for field in first..fields {
        if let Some((n, dir)) = &every
            && field > first
            && field % n == 0
        {
            std::fs::create_dir_all(dir).unwrap();
            probe
                .save_state(&format!("{dir}/f{field}.state"), paired)
                .map_err(|e| format!("Cannot write state: {e}"))?;
            let (w, h, pixels) = probe.frame();
            let visible = pixels.iter().filter(|&&p| p & 0xffffff != 0).count();
            std::fs::write(format!("{dir}/f{field}.png"), png::png(w, h, &pixels)).unwrap();
            let (ee, iop) = probe.pcs();
            eprintln!(
                "[snapshot {field}] sectors={} EE={ee:#010x} IOP={iop:#010x} {w}x{h} nonblack={visible}",
                probe.sectors
            );
        }
        if let Some((at, path)) = save.as_deref().and_then(|s| s.split_once(':'))
            && at.parse::<u32>().ok() == Some(field)
        {
            probe
                .save_state(path, paired)
                .map_err(|e| format!("Cannot write state: {e}"))?;
        }
        for &(at, mask) in &script {
            if at == field {
                buttons = mask;
            }
        }
        for &(at, axes) in &sticks {
            if at == field {
                probe.sticks = axes;
                if let Some(cpu) = shadow_cpu.as_mut() {
                    cpu.sticks = axes;
                }
            }
        }
        for (number, keys, sticks) in &other_ports {
            let slot = if *number == 2 {
                &mut probe.second_pad
            } else {
                &mut probe.extra_pads[number - 3]
            };
            let (mask, axes) = slot.get_or_insert((0, [128; 4]));
            for &(at, value) in keys {
                if at == field {
                    *mask = value;
                }
            }
            for &(at, value) in sticks {
                if at == field {
                    *axes = value;
                }
            }
        }
        if let Some(cpu) = shadow_cpu.as_mut() {
            cpu.second_pad = probe.second_pad;
            cpu.extra_pads = probe.extra_pads;
        }
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        let run_metal_scanout = |probe: &mut Probe<Local>,
                                 metal: &std::sync::Mutex<gpu_hal::metal::Scanout>|
         -> Result<(usize, usize), &'static str> {
            let bob = probe.bob();
            let gs = probe.gs_mut();
            let (w, h) = gs.size();
            let flags = (w as u32) << 8 | (h as u32) << 20;
            let field_bits = if gs.display[2] & 3 == 3 {
                4
            } else if bob && gs.display[2] & 1 != 0 {
                1 | (gs.csr >> 12) as u32 & 2
            } else {
                0
            };
            let display = [0, gs.display[0] as u32, field_bits, flags];
            // The worker may need the device for that.
            gs.finish();
            let mut m = metal.lock().unwrap();
            if !m.stage_gs(gs) {
                return Err("Metal stage_gs failed");
            }
            if !m.present(w as u32, h as u32, display) {
                return Err("Metal present failed");
            }
            Ok((w, h))
        };
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        let take_picture = |metal: &std::sync::Mutex<gpu_hal::metal::Scanout>, out: &mut [u32]| {
            let picture = metal.lock().unwrap().take_picture(out);
            picture.ok_or("Metal picture is missing or too large")
        };
        if let Some(stats) = benchmark.as_mut() {
            let timer = Instant::now();
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            let (pixels, samples, rate) = if let Some(metal) = metal_gs.as_ref() {
                let rate = probe.picture_rate();
                let count = probe.step_field(buttons, &mut stats.audio)?;
                let (w, h) = run_metal_scanout(&mut probe, metal)?;
                if queued {
                    // The time of the last field includes all device work.
                    let mut picture = 0;
                    if field + 1 == fields {
                        metal.lock().unwrap().finish();
                    } else if field - first >= 2 {
                        picture = take_picture(metal, &mut stats.pixels)?;
                    }
                    stats.time(timer.elapsed(), rate);
                    stats.sound(count, rate);
                    if picture != 0 {
                        stats.picture(picture);
                    }
                    #[cfg(feature = "ps2-metrics")]
                    eprintln!("metrics field={field} {:?}", probe.take_metrics());
                    continue;
                }
                take_picture(metal, &mut stats.pixels)?;
                let elapsed = timer.elapsed();
                if let Some(cpu) = shadow_cpu.as_mut() {
                    let mut cpu_audio = [[0i16; 2]; 1024];
                    let (cpu_px, _, _) =
                        cpu.measure_field(buttons, &mut verify_pixels, &mut cpu_audio)?;
                    if cpu_px != w * h || stats.pixels[..w * h] != verify_pixels[..w * h] {
                        return Err(scanout_mismatch(
                            field,
                            w,
                            &stats.pixels[..w * h],
                            &verify_pixels[..w * h],
                            metal,
                            cpu,
                        ));
                    }
                }
                let (video, audio) = stats.record(elapsed, w * h, count, rate);
                #[cfg(feature = "ps2-metrics")]
                {
                    let m = probe.take_metrics();
                    let us = (stats.milliseconds.last().unwrap() * 1000.0).round() as u64;
                    groups[usize::from(m.gs.draws > 0)].push(us);
                    eprintln!("metrics field={field} us={us} {m:?}");
                }
                if field_hashes {
                    eprintln!(
                        "field={field} hz={rate:.3} pixels={} video={video:016x} samples={count} audio={audio:016x}",
                        w * h
                    );
                }
                continue;
            } else {
                probe.measure_field(buttons, &mut stats.pixels, &mut stats.audio)?
            };
            #[cfg(not(any(target_os = "ios", target_os = "macos")))]
            let (pixels, samples, rate) =
                probe.measure_field(buttons, &mut stats.pixels, &mut stats.audio)?;
            let (video, audio) = stats.record(timer.elapsed(), pixels, samples, rate);
            #[cfg(feature = "ps2-metrics")]
            {
                let m = probe.take_metrics();
                let us = (stats.milliseconds.last().unwrap() * 1000.0).round() as u64;
                groups[usize::from(m.gs.draws > 0)].push(us);
                eprintln!("metrics field={field} us={us} {m:?}");
            }
            if field_hashes {
                eprintln!(
                    "field={field} hz={rate:.3} pixels={pixels} video={video:016x} samples={samples} audio={audio:016x}"
                );
            }
        } else {
            probe.field(buttons)?;
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            if let Some(metal) = metal_gs.as_ref() {
                if let Some(cpu) = shadow_cpu.as_mut() {
                    cpu.field(buttons)?;
                    let (w, h) = run_metal_scanout(&mut probe, metal)?;
                    take_picture(metal, &mut verify_pixels)?;
                    let (_, _, cpu_pixels) = cpu.frame();
                    if &verify_pixels[..w * h] != cpu_pixels.as_slice() {
                        return Err(scanout_mismatch(
                            field,
                            w,
                            &verify_pixels[..w * h],
                            &cpu_pixels,
                            metal,
                            cpu,
                        ));
                    }
                } else {
                    run_metal_scanout(&mut probe, metal)?;
                    take_picture(metal, &mut verify_pixels)?;
                }
            }
        }
        if trace_sectors && probe.sectors != prev_sectors {
            eprintln!(
                "[field {}] sectors={} EE={:#010x} IOP={:#010x}",
                field + 1,
                probe.sectors,
                probe.pcs().0,
                probe.pcs().1
            );
            prev_sectors = probe.sectors;
        }
    }
    let elapsed = start.elapsed();
    #[cfg(feature = "ps2-debug")]
    if let Some(dir) = &record_dir {
        let gs = match shadow_cpu.as_mut() {
            Some(cpu) => cpu.gs_mut(),
            None => probe.gs_mut(),
        };
        if let Some(recording) = gs.take_recording() {
            recording.write_to(dir).map_err(|e| e.to_string())?;
            eprintln!("GS recording: {} entries in {dir}", recording.ops.len());
        }
    }
    #[cfg(feature = "ps2-metrics")]
    for (name, mut times) in ["idle", "active"].into_iter().zip(groups) {
        if !times.is_empty() {
            times.sort_unstable();
            let n = times.len();
            let [p50, p95, p99] = [50, 95, 99].map(|q| times[(n * q).div_ceil(100) - 1]);
            eprintln!("render={name} fields={n} p50_us={p50} p95_us={p95} p99_us={p99}");
        }
    }
    if let Some(stats) = benchmark {
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        let mut stats = stats;
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        let n = stats.milliseconds.len().max(1) as f64;
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        if let Some(metal) = metal_gs.as_ref() {
            let mut metal = metal.lock().unwrap();
            while let Some(pixels) = metal.take_picture(&mut stats.pixels) {
                stats.picture(pixels);
            }
        }
        stats.report();
        // Device time of every GS command buffer since the snapshot loaded.
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        if let Some(metal) = metal_gs.as_ref() {
            let (nanos, buffers) = metal.lock().unwrap().take_gs_time();
            let ms = nanos as f64 / 1e6;
            println!(
                "metal gs_buffers={buffers} gs_gpu_ms={ms:.2} gs_gpu_ms_per_field={:.2}",
                ms / n
            );
        }
    }
    #[cfg(feature = "ps2-debug")]
    if let Ok(dir) = env::var("OBELISK_PS2_DUMP") {
        print!("{}", probe.dump(&dir));
    }
    let (ee, iop) = probe.pcs();
    let (w, h, pixels) = probe.frame();
    let visible = pixels.iter().filter(|&&p| p & 0xffffff != 0).count();
    println!(
        "{} fields in {elapsed:.2?} (through field {fields}), EE {ee:#010x}, IOP {iop:#010x}, {} guest sector reads, {} audio frames, {w}x{h} with {visible} nonblack pixels",
        fields.saturating_sub(first),
        probe.sectors,
        probe.audio_frames
    );
    if let Some(file) = args.get(4).filter(|p| *p != "-" && *p != "--trace") {
        std::fs::write(file, png::png(w, h, &pixels)).map_err(|e| e.to_string())?;
    }
    if let Some(path) = card_out {
        use std::io::Write;
        if shadow_cpu
            .as_ref()
            .is_some_and(|cpu| cpu.card() != probe.card())
        {
            return Err("CPU and GPU runs produced different cards".into());
        }
        // Never truncate an existing card, including one created after
        // the preflight check. Keep the output private on shared hosts.
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(path)
            .map_err(|e| format!("Cannot create card: {e}"))?;
        file.write_all(probe.card())
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("Cannot finish writing card: {e}"))?;
    }
    Ok(())
}

/// Describe the first scanout difference. With `ps2-debug`, also list the
/// 8 KiB GS memory pages where the Metal buffer and the CPU shadow differ,
/// which separates drawing faults from scanout faults.
#[cfg(any(target_os = "ios", target_os = "macos"))]
#[cfg_attr(not(feature = "ps2-debug"), allow(unused_variables))]
fn scanout_mismatch(
    field: u32,
    width: usize,
    gpu: &[u32],
    cpu: &[u32],
    metal: &std::sync::Mutex<gpu_hal::metal::Scanout>,
    shadow: &mut Probe<Local>,
) -> String {
    let at = gpu.iter().zip(cpu).position(|(a, b)| a != b).unwrap_or(0);
    let value = |pixels: &[u32]| pixels.get(at).copied().unwrap_or_default();
    #[allow(unused_mut)]
    let mut text = format!(
        "Metal GPU scanout mismatch at field {field} pixel ({}, {}): gpu={:#010x} cpu={:#010x}, {} of {} pixels differ",
        at % width.max(1),
        at / width.max(1),
        value(gpu),
        value(cpu),
        gpu.iter().zip(cpu).filter(|(a, b)| a != b).count() + gpu.len().abs_diff(cpu.len()),
        gpu.len(),
    );
    #[cfg(feature = "ps2-debug")]
    {
        let mut metal = metal.lock().unwrap();
        let gpu_vram = metal.gs_vram();
        let cpu_vram = shadow.gs_mut().debug_vram();
        let mut words = 0usize;
        let mut pages: Vec<usize> = Vec::new();
        let pairs = gpu_vram
            .as_chunks::<4>()
            .0
            .iter()
            .zip(cpu_vram.as_chunks::<4>().0);
        for (i, (a, b)) in pairs.enumerate() {
            if a != b {
                words += 1;
                if pages.last() != Some(&(i >> 11)) {
                    pages.push(i >> 11);
                }
            }
        }
        let shown = &pages[..pages.len().min(24)];
        text += &format!(
            "; GS memory: {words} words differ in {} pages, first {shown:?}",
            pages.len()
        );
        drop(metal);
        if let Ok(dir) = env::var("OBELISK_PS2_GPU_RECORD")
            && let Some(recording) = shadow.gs_mut().take_recording()
        {
            match recording.write_to(&dir) {
                Ok(()) => {
                    text += &format!("; {} GS entries recorded in {dir}", recording.ops.len())
                }
                Err(e) => text += &format!("; cannot write the GS recording ({e})"),
            }
        }
    }
    text
}

struct Benchmark {
    pixels: Vec<u32>,
    audio: [[i16; 2]; 1024],
    milliseconds: Vec<f64>,
    video_hash: u64,
    previous: Option<(usize, u64)>,
    changes: usize,
    repeats: usize,
    longest_repeat: usize,
    audio_hash: u64,
    samples: usize,
    audible: usize,
    peak: u16,
    late: usize,
    late_run: usize,
    longest_late: usize,
    min_samples: usize,
    max_samples: usize,
    irregular: usize,
    silent: usize,
    longest_silence: usize,
    last_pair: u32,
    constant_run: usize,
    longest_constant: usize,
    constant_fields: usize,
    budget: f64,
}

impl Benchmark {
    fn new() -> Self {
        Self {
            pixels: vec![0; 1280 * 1024],
            audio: [[0; 2]; 1024],
            milliseconds: Vec::new(),
            video_hash: 0,
            previous: None,
            changes: 0,
            repeats: 0,
            longest_repeat: 0,
            audio_hash: 0,
            samples: 0,
            audible: 0,
            peak: 0,
            late: 0,
            late_run: 0,
            longest_late: 0,
            min_samples: usize::MAX,
            max_samples: 0,
            irregular: 0,
            silent: 0,
            longest_silence: 0,
            last_pair: 0,
            constant_run: 0,
            longest_constant: 0,
            constant_fields: 0,
            budget: 0.0,
        }
    }
    // Fingerprint each field outside the measured interval.
    fn record(
        &mut self,
        elapsed: std::time::Duration,
        pixels: usize,
        samples: usize,
        rate: f64,
    ) -> (u64, u64) {
        self.time(elapsed, rate);
        (self.picture(pixels), self.sound(samples, rate))
    }
    fn time(&mut self, elapsed: std::time::Duration, rate: f64) {
        let ms = elapsed.as_secs_f64() * 1000.;
        self.milliseconds.push(ms);
        if ms > 1000. / rate {
            self.late += 1;
            self.late_run += 1;
            self.longest_late = self.longest_late.max(self.late_run);
        } else {
            self.late_run = 0;
        }
        self.budget += 1000. / rate;
    }
    fn mix(hash: u64, x: u32) -> u64 {
        (hash ^ u64::from(x)).wrapping_mul(0x100000001b3)
    }
    fn picture(&mut self, pixels: usize) -> u64 {
        let mut frame = 0u64;
        for &p in &self.pixels[..pixels] {
            self.video_hash = Self::mix(self.video_hash, p);
            frame = Self::mix(frame, p);
        }
        let current = (pixels, frame);
        if let Some(previous) = self.previous.replace(current) {
            if previous == current {
                self.repeats += 1;
                self.longest_repeat = self.longest_repeat.max(self.repeats);
            } else {
                self.changes += 1;
                self.repeats = 0;
            }
        }
        frame
    }
    fn sound(&mut self, samples: usize, rate: f64) -> u64 {
        // A whole number of stereo frames has to cover a fractional
        // field. Silent samples still count toward this duration.
        let nominal = 48_000. / rate;
        self.irregular +=
            usize::from(!(nominal.floor()..=nominal.ceil()).contains(&(samples as f64)));
        self.min_samples = self.min_samples.min(samples);
        self.max_samples = self.max_samples.max(samples);
        self.samples += samples;
        let mut stereo = 0u64;
        for &[l, r] in &self.audio[..samples] {
            let pair = l as u16 as u32 | (r as u32) << 16;
            self.audio_hash = Self::mix(self.audio_hash, pair);
            stereo = Self::mix(stereo, pair);
            // A held output can be nonzero. Compare both channels and
            // keep the run across buffer boundaries, including rate changes.
            if pair != self.last_pair {
                self.last_pair = pair;
                self.constant_run = 0;
            }
            self.constant_run += 1;
            self.longest_constant = self.longest_constant.max(self.constant_run);
            if pair == 0 {
                self.silent += 1;
                self.longest_silence = self.longest_silence.max(self.silent);
            } else {
                self.audible += 1;
                self.silent = 0;
            }
            self.peak = self.peak.max(l.unsigned_abs()).max(r.unsigned_abs());
        }
        // A run ending at this boundary covers the entire buffer
        // exactly when it is at least as long as that buffer.
        self.constant_fields += usize::from(samples != 0 && self.constant_run >= samples);
        stereo
    }
    fn report(mut self) {
        let n = self.milliseconds.len();
        if n == 0 {
            return;
        }
        self.milliseconds.sort_unstable_by(f64::total_cmp);
        let total: f64 = self.milliseconds.iter().sum();
        let percentile = |q: usize| self.milliseconds[(q * n).div_ceil(100) - 1];
        println!(
            "scanout transitions={} changed={} longest_repeat={}",
            n - 1,
            self.changes,
            self.longest_repeat
        );
        println!(
            "delivery p99_ms={:.2} max_ms={:.2} longest_late={} pcm_min={} pcm_max={} irregular_fields={} longest_silence={} constant_fields={} longest_constant={}",
            percentile(99),
            self.milliseconds[n - 1],
            self.longest_late,
            self.min_samples,
            self.max_samples,
            self.irregular,
            self.longest_silence,
            self.constant_fields,
            self.longest_constant
        );
        println!(
            "bench fields={n} fields/s={:.2} speed={:.1}% p50_ms={:.2} p95_ms={:.2} late={} audio_frames={} nonzero={} peak={} video={:016x} audio={:016x}",
            n as f64 * 1000. / total,
            100. * self.budget / total,
            percentile(50),
            percentile(95),
            self.late,
            self.samples,
            self.audible,
            self.peak,
            self.video_hash,
            self.audio_hash
        );
    }
}

#[cfg(test)]
#[test]
fn analog_events_preserve_wire_order_and_reject_incomplete_axes() {
    assert_eq!(
        stick_script("12:00ff80a0,20:80808080").unwrap(),
        [(12, [0, 255, 128, 160]), (20, [128; 4])]
    );
    for bad in ["12:00ff", "12:1ff000000", "x:00000000", "10:+1111111"] {
        assert!(stick_script(bad).is_err());
    }
}

#[cfg(test)]
#[test]
fn field_fingerprints_are_independent_of_previous_fields_and_unused_samples() {
    let mut stats = Benchmark::new();
    let record = |stats: &mut Benchmark| stats.record(std::time::Duration::ZERO, 1, 1, 50.);
    stats.pixels[0] = 42;
    stats.audio[0] = [-1, 2];
    let first = record(&mut stats);
    assert_eq!(first, (stats.video_hash, stats.audio_hash));
    stats.pixels[0] = 7;
    stats.audio[0] = [2, -1];
    let second = record(&mut stats);
    assert_ne!(first.0, second.0);
    assert_ne!(first.1, second.1);
    stats.pixels[0] = 42;
    stats.audio[0] = [-1, 2];
    stats.pixels[1] = 8;
    stats.audio[1] = [9, 10];
    assert_eq!(record(&mut stats), first);
    assert_ne!(first, (stats.video_hash, stats.audio_hash));
}

#[cfg(test)]
#[test]
fn repeated_scanouts_exclude_the_first_observation() {
    let mut stats = Benchmark::new();
    for p in [0, 0, 0, 1, 1, 0] {
        stats.pixels[0] = p;
        stats.record(std::time::Duration::ZERO, 1, 0, 50.);
    }
    assert_eq!((stats.changes, stats.longest_repeat), (2, 2));
}

#[cfg(test)]
#[test]
fn deadlines_and_pcm_accounting_span_fields_and_rate_changes() {
    use std::time::Duration;
    let mut stats = Benchmark::new();
    // Two consecutive NTSC misses. A nonzero right channel ends silence.
    stats.audio[797] = [0, 1];
    stats.record(Duration::from_millis(17), 0, 800, 60_000. / 1001.);
    stats.audio[797] = [0, 0];
    stats.audio[5] = [1, 0];
    stats.audio[800] = [0, -1];
    stats.record(Duration::from_millis(17), 0, 801, 60_000. / 1001.);
    assert_eq!(stats.longest_silence, 797);
    assert_eq!((stats.audible, stats.silent), (3, 0));
    stats.audio.fill([0, 0]);
    // Exactly on the PAL deadline. A silent buffer is still a full buffer.
    stats.record(Duration::from_millis(20), 0, 960, 50.);
    assert_eq!(stats.irregular, 0);
    stats.record(Duration::from_millis(21), 0, 959, 50.);
    assert_eq!((stats.late, stats.longest_late), (3, 2));
    assert_eq!((stats.min_samples, stats.max_samples), (800, 960));
    assert_eq!((stats.irregular, stats.longest_silence), (1, 1919));
}

#[cfg(test)]
#[test]
fn constant_stereo_runs_span_fields_and_stop_on_either_channel() {
    let mut stats = Benchmark::new();
    stats.audio.fill([-35, 11]);
    stats.sound(960, 50.);
    stats.sound(800, 60_000. / 1001.);
    assert_eq!((stats.constant_fields, stats.longest_constant), (2, 1760));
    assert_eq!(stats.longest_silence, 0);

    stats.audio[1] = [-35, 12];
    stats.audio[2] = [-34, 12];
    stats.sound(3, 50.);
    assert_eq!((stats.constant_fields, stats.longest_constant), (2, 1761));
    assert_eq!(stats.constant_run, 1);
    stats.sound(0, 50.);
    assert_eq!(stats.constant_fields, 2);
    stats.audio.fill([0, 0]);
    stats.sound(960, 50.);
    assert_eq!((stats.constant_fields, stats.longest_silence), (3, 960));
    assert_eq!(stats.audible, 1763);
}

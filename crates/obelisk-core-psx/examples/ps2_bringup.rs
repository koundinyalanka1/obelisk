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

#[cfg(feature = "ps2-debug")]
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
    #[cfg(feature = "ps2-debug")]
    let sticks = stick_script(&env::var("OBELISK_PS2_STICKS").unwrap_or_default())?;
    #[cfg(feature = "ps2-debug")]
    let (second_buttons, second_sticks) = {
        let text = env::var("OBELISK_PS2_PAD2").ok();
        let axes = env::var("OBELISK_PS2_STICKS2").ok();
        if text.is_some() || axes.is_some() {
            probe.second_pad = Some((0, [128; 4]));
        }
        (
            pad::script(text.as_ref())?,
            stick_script(axes.as_deref().unwrap_or_default())?,
        )
    };
    println!("ROM0 {:04} {:?}", probe.version, probe.region);
    #[cfg(feature = "ps2-debug")]
    if env::var_os("OBELISK_PS2_GPU_CASE").is_some() {
        probe.enable_compute();
    }
    let mut buttons = 0;
    // The `ps2-debug` feature enables the hooks below and the core's
    // traces. See docs/README.md#ps2-debug-build.
    let mut prev_sectors = 0;
    #[cfg(feature = "ps2-debug")]
    let first = env::var("OBELISK_PS2_LOAD").map_or(0, |spec| {
        let (at, path) = spec.split_once(':').unwrap();
        probe.load_state(path);
        at.parse().unwrap()
    });
    #[cfg(not(feature = "ps2-debug"))]
    let first = 0;
    #[cfg(feature = "ps2-debug")]
    let save = env::var("OBELISK_PS2_SAVE").ok();
    #[cfg(feature = "ps2-debug")]
    let every: Option<(u32, String)> = env::var("OBELISK_PS2_EVERY").ok().and_then(|s| {
        s.split_once(':')
            .map(|(n, d)| (n.parse().unwrap(), d.to_string()))
    });
    #[cfg(feature = "ps2-debug")]
    let mut benchmark = env::var_os("OBELISK_PS2_BENCH").map(|_| Benchmark::new());
    #[cfg(feature = "ps2-debug")]
    let field_hashes = env::var_os("OBELISK_PS2_FIELD_HASHES").is_some();
    #[cfg(feature = "ps2-metrics")]
    let mut groups: [Vec<u64>; 2] =
        std::array::from_fn(|_| Vec::with_capacity(fields.saturating_sub(first) as usize));
    #[cfg(feature = "ps2-debug")]
    if let Some(stats) = benchmark.as_mut() {
        stats
            .milliseconds
            .reserve_exact(fields.saturating_sub(first) as usize);
    }
    let start = Instant::now();
    for field in first..fields {
        #[cfg(feature = "ps2-debug")]
        if let Some((n, dir)) = &every
            && field > first
            && field % n == 0
        {
            std::fs::create_dir_all(dir).unwrap();
            probe.save_state(&format!("{dir}/f{field}.state"));
            let (w, h, pixels) = probe.frame();
            let visible = pixels.iter().filter(|&&p| p & 0xffffff != 0).count();
            std::fs::write(format!("{dir}/f{field}.png"), png::png(w, h, &pixels)).unwrap();
            let (ee, iop) = probe.pcs();
            eprintln!(
                "[snapshot {field}] sectors={} EE={ee:#010x} IOP={iop:#010x} {w}x{h} nonblack={visible}",
                probe.sectors
            );
        }
        #[cfg(feature = "ps2-debug")]
        if let Some((at, path)) = save.as_deref().and_then(|s| s.split_once(':'))
            && at.parse::<u32>().ok() == Some(field)
        {
            probe.save_state(path);
        }
        for &(at, mask) in &script {
            if at == field {
                buttons = mask;
            }
        }
        #[cfg(feature = "ps2-debug")]
        for &(at, axes) in &sticks {
            if at == field {
                probe.sticks = axes;
            }
        }
        #[cfg(feature = "ps2-debug")]
        if let Some((mask, axes)) = &mut probe.second_pad {
            for &(at, value) in &second_buttons {
                if at == field {
                    *mask = value;
                }
            }
            for &(at, value) in &second_sticks {
                if at == field {
                    *axes = value;
                }
            }
        }
        #[cfg(feature = "ps2-debug")]
        if let Some(stats) = benchmark.as_mut() {
            let timer = Instant::now();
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
        }
        #[cfg(not(feature = "ps2-debug"))]
        probe.field(buttons)?;
        if cfg!(feature = "ps2-debug")
            && env::var_os("OBELISK_PS2_TRACE").is_some()
            && probe.sectors != prev_sectors
        {
            eprintln!(
                "[field {}] sectors={} EE={:#010x} IOP={:#010x}",
                field + 1,
                probe.sectors,
                probe.pcs().0,
                probe.pcs().1
            );
            prev_sectors = probe.sectors;
        }
        if let Some(cmd) = probe.take_unsupported_drive_command() {
            eprintln!(
                "Field {}: unsupported CDVD command {cmd:#04x} after {} guest sector reads",
                field + 1,
                probe.sectors,
            );
        }
    }
    let elapsed = start.elapsed();
    #[cfg(feature = "ps2-debug")]
    #[cfg(feature = "ps2-metrics")]
    for (name, mut times) in ["idle", "active"].into_iter().zip(groups) {
        if !times.is_empty() {
            times.sort_unstable();
            let n = times.len();
            let [p50, p95, p99] = [50, 95, 99].map(|q| times[(n * q).div_ceil(100) - 1]);
            eprintln!("render={name} fields={n} p50_us={p50} p95_us={p95} p99_us={p99}");
        }
    }
    #[cfg(feature = "ps2-debug")]
    if let Some(stats) = benchmark {
        stats.report();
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
    Ok(())
}

#[cfg(feature = "ps2-debug")]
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
    budget: f64,
}

#[cfg(feature = "ps2-debug")]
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
            budget: 0.0,
        }
    }
    fn record(
        &mut self,
        elapsed: std::time::Duration,
        pixels: usize,
        samples: usize,
        rate: f64,
    ) -> (u64, u64) {
        let ms = elapsed.as_secs_f64() * 1000.;
        self.milliseconds.push(ms);
        self.late += usize::from(ms > 1000. / rate);
        self.budget += 1000. / rate;
        self.samples += samples;
        // Fingerprint each field outside the measured interval.
        let mix = |h: u64, x: u32| (h ^ u64::from(x)).wrapping_mul(0x100000001b3);
        let mut frame = 0u64;
        for &p in &self.pixels[..pixels] {
            self.video_hash = mix(self.video_hash, p);
            frame = mix(frame, p);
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
        let mut stereo = 0u64;
        for &[l, r] in &self.audio[..samples] {
            let pair = l as u16 as u32 | (r as u32) << 16;
            self.audio_hash = mix(self.audio_hash, pair);
            stereo = mix(stereo, pair);
            self.audible += usize::from(l != 0 || r != 0);
            self.peak = self.peak.max(l.unsigned_abs()).max(r.unsigned_abs());
        }
        (frame, stereo)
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

#[cfg(all(test, feature = "ps2-debug"))]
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

#[cfg(all(test, feature = "ps2-debug"))]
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

#[cfg(all(test, feature = "ps2-debug"))]
#[test]
fn repeated_scanouts_exclude_the_first_observation() {
    let mut stats = Benchmark::new();
    for p in [0, 0, 0, 1, 1, 0] {
        stats.pixels[0] = p;
        stats.record(std::time::Duration::ZERO, 1, 0, 50.);
    }
    assert_eq!((stats.changes, stats.longest_repeat), (2, 2));
}

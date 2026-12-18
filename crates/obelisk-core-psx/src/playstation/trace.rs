//! Session-local observation of completed fields. No trace state is serialized.
use crate::playstation_video::Output;
use crate::ps1::{CpuWork, Machine, identify};
use core::ffi::CStr;
use core::ptr;
use obelisk_abi::raw::{
    ENVIRONMENT_GET_LOG_INTERFACE, EnvironmentFn, GET_VARIABLE, LOG_INFO, LogPrintf,
    RetroLogCallback, Variable,
};
use std::io::Write;
use std::time::Duration;

pub(crate) const OPTION: &CStr = c"obelisk_ps1_trace";
const FIELDS: usize = 120;

pub(super) fn logger(env: EnvironmentFn) -> Option<LogPrintf> {
    let mut var = Variable {
        key: OPTION.as_ptr(),
        value: ptr::null(),
    };
    if !unsafe { env(GET_VARIABLE, (&raw mut var).cast()) }
        || var.value.is_null()
        || unsafe { CStr::from_ptr(var.value) } != c"enabled"
    {
        return None;
    }
    let mut cb = RetroLogCallback { log: None };
    unsafe { env(ENVIRONMENT_GET_LOG_INTERFACE, (&raw mut cb).cast()) }
        .then_some(cb.log)
        .flatten()
}

const LINE_BYTES: usize = 896;
pub(super) struct Line([u8; LINE_BYTES]);
impl Line {
    fn new(args: std::fmt::Arguments<'_>) -> Self {
        let mut line = Self([0; LINE_BYTES]);
        let _ = line.0[..LINE_BYTES - 1].as_mut().write_fmt(args);
        line
    }
    pub(super) fn emit(&self, log: LogPrintf) {
        unsafe {
            log(
                LOG_INFO,
                c"PS1Trace %s".as_ptr(),
                self.0.as_ptr().cast::<core::ffi::c_char>(),
            )
        }
    }
}

#[derive(Default)]
pub(super) struct FieldWork {
    pub cpu: CpuWork,
    pub board_us: u64,
    pub triangle_setup_ns: u64,
    pub timing_waits: [u64; 7],
    pub present_us: u64,
    pub read_us: u64,
    pub reads: u32,
    pub read_errors: u32,
    pub last_lba: Option<u32>,
}

#[derive(Default)]
pub(super) struct Window {
    field: u64,
    halted: bool,
    count: usize,
    samples: Samples,
    totals: FieldWork,
    audio_frames: u64,
    audible_frames: u64,
    peak: u16,
}

struct Samples([u32; FIELDS]);
impl Default for Samples {
    fn default() -> Self {
        Self([0; FIELDS])
    }
}

impl Window {
    pub(super) fn completed_fields(&self) -> u64 {
        self.field
    }

    pub(super) fn restart(&mut self) {
        *self = Self::default();
    }

    pub(super) fn field(
        &mut self,
        generation: u64,
        elapsed: Duration,
        work: FieldWork,
        pcm: &[[i16; 2]],
        machine: &mut Machine,
        output: &mut Output,
    ) -> Option<[Line; 4]> {
        self.field += 1;
        self.samples.0[self.count] = elapsed.as_micros().min(u128::from(u32::MAX)) as u32;
        self.count += 1;
        let sum = &mut self.totals;
        sum.cpu.ram_wait_ticks += work.cpu.ram_wait_ticks;
        sum.cpu.ordinary += work.cpu.ordinary;
        sum.cpu.scalar_retired += work.cpu.scalar_retired;
        sum.cpu.exceptions += work.cpu.exceptions;
        sum.cpu.dma_steps += work.cpu.dma_steps;
        sum.cpu.dma_grouped_steps += work.cpu.dma_grouped_steps;
        sum.cpu.gte_wait_ticks += work.cpu.gte_wait_ticks;
        sum.cpu.plain.add(work.cpu.plain);
        sum.cpu.scalar.add(work.cpu.scalar);
        for (total, n) in sum.timing_waits.iter_mut().zip(work.timing_waits) {
            *total += n;
        }
        sum.triangle_setup_ns += work.triangle_setup_ns;
        sum.board_us += work.board_us;
        sum.present_us += work.present_us;
        sum.read_us += work.read_us;
        sum.reads += work.reads;
        sum.read_errors += work.read_errors;
        if work.last_lba.is_some() {
            sum.last_lba = work.last_lba;
        }
        self.audio_frames += pcm.len() as u64;
        for &[l, r] in pcm {
            self.peak = self.peak.max(l.unsigned_abs()).max(r.unsigned_abs());
            self.audible_frames += u64::from(l != 0 || r != 0);
        }
        let halted = machine.halt().is_some();
        if self.field != 1 && self.count != FIELDS && halted == self.halted {
            return None;
        }

        let n = self.count;
        let samples = &mut self.samples.0[..n];
        samples.sort_unstable();
        let quantile = |p: usize| samples[(n * p).div_ceil(100) - 1];
        let picture = machine.picture();
        let (vram, display) = machine.scanout_source();
        // Sample the current guest pixels once per reported window.
        let vram_signature = vram.iter().step_by(509).fold(2166136261u32, |hash, word| {
            (hash ^ u32::from(*word)).wrapping_mul(16777619)
        });
        let gpu = output.take_stats();
        let field = self.field;
        let revision = option_env!("OBELISK_REVISION").unwrap_or("unversioned");
        let firmware = identify(&machine.identity).map_or("direct-exe", |f| f.name);
        let lines = [
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=cpu ordinary={} ram_wait_ticks={} scalar_retired={} exceptions={} dma_steps={} dma_grouped_steps={} gte_wait_ticks={} board_us={} present_call_us={} field_p50_us={} field_p95_us={} field_p99_us={} field_max_us={} pc={:08x} halted={}",
                sum.cpu.ordinary,
                sum.cpu.ram_wait_ticks,
                sum.cpu.scalar_retired,
                sum.cpu.exceptions,
                sum.cpu.dma_steps,
                sum.cpu.dma_grouped_steps,
                sum.cpu.gte_wait_ticks,
                sum.board_us,
                sum.present_us,
                quantile(50),
                quantile(95),
                quantile(99),
                samples[n - 1],
                machine.pc(),
                u8::from(halted)
            )),
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=gpu draws={} fills={} copies={} spans={} span_pixels={} batch_bytes={} upload_bytes={} download_bytes={} stage_bytes={} draw_gpu_ns={} draws_timed={} scanout_gpu_ns={} scanout_wait_host_ns={} scanouts_timed={} vram_sample={vram_signature:08x} gpustat={:08x} origin={},{} rgb24={} display_on={} timing_lists={} timing_list_texels={} serial_timing_texels={} timing_commands={} largest_timing_list={} queued_uploads={} queued_upload_bytes={} shade_only_lists={}",
                gpu.draws,
                gpu.fills,
                gpu.copies,
                gpu.spans,
                gpu.span_pixels,
                gpu.batch_bytes,
                gpu.upload_bytes,
                gpu.download_bytes,
                gpu.stage_bytes,
                gpu.draw_ns,
                gpu.timed_draws,
                gpu.scanout_ns,
                gpu.scanout_wait_host_ns,
                gpu.timed_scanouts,
                machine.gpu_status(),
                display[0],
                display[1],
                display[2],
                display[3],
                gpu.timing_lists,
                gpu.timing_list_texels,
                gpu.serial_timing_texels,
                gpu.timing_commands,
                gpu.largest_timing_list,
                gpu.queued_uploads,
                gpu.queued_upload_bytes,
                gpu.shade_only_lists
            )),
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=work plain_calls={} plain_timed={} plain_sample_ns={} scalar_calls={} scalar_timed={} scalar_sample_ns={} triangle_setup_ns={} enqueue_host_ns={} resolve_host_ns={} wait_host_ns={} vram_copy_host_ns={} enclosing_bytes={} fence_calls={} timing_fifo={} timing_gp0={} timing_status={} timing_field={} timing_hazard={} timing_standalone={} timing_replay={} mid_pending={} field_pending={} mid_wait_ns={} field_wait_ns={} poll_unknown={}",
                sum.cpu.plain.calls,
                sum.cpu.plain.timed,
                sum.cpu.plain.ns,
                sum.cpu.scalar.calls,
                sum.cpu.scalar.timed,
                sum.cpu.scalar.ns,
                sum.triangle_setup_ns,
                gpu.enqueue_host_ns,
                gpu.resolve_host_ns,
                gpu.wait_host_ns,
                gpu.vram_copy_host_ns,
                gpu.enclosing_bytes,
                gpu.fence_calls,
                sum.timing_waits[0],
                sum.timing_waits[1],
                sum.timing_waits[2],
                sum.timing_waits[3],
                sum.timing_waits[4],
                sum.timing_waits[5],
                sum.timing_waits[6],
                gpu.timing_unfinished[0],
                gpu.timing_unfinished[1],
                gpu.timing_wait_ns[0],
                gpu.timing_wait_ns[1],
                gpu.timing_poll_unknown
            )),
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=av width={} height={} target_hz={:.4} reads={} read_errors={} read_us={} last_lba={} stereo_frames={} nonzero_frames={} peak={} revision={revision} firmware=\"{firmware}\"",
                picture.width,
                picture.height,
                picture.field_rate,
                sum.reads,
                sum.read_errors,
                sum.read_us,
                sum.last_lba.map_or(-1, i64::from),
                self.audio_frames,
                self.audible_frames,
                self.peak
            )),
        ];
        self.count = 0;
        self.halted = halted;
        self.totals = FieldWork::default();
        self.peak = 0;
        self.audio_frames = 0;
        self.audible_frames = 0;
        Some(lines)
    }
}

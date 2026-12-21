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
    pub(super) fn emit(&self, log: LogPrintf, ps2: bool) {
        unsafe {
            log(
                LOG_INFO,
                if ps2 { c"PS2Trace %s" } else { c"PS1Trace %s" }.as_ptr(),
                self.0.as_ptr().cast::<core::ffi::c_char>(),
            )
        }
    }
}

#[derive(Default)]
pub(super) struct FieldWork {
    pub cpu: CpuWork,
    pub board_us: u64,
    pub finish_to_stage_ns: u64,
    pub stage_to_present_ns: u64,
    pub triangle_setup_ns: u64,
    pub ordered_prepare_ns: u64,
    pub timing_waits: [u64; 7],
    pub present_us: u64,
    pub read_us: u64,
    pub reads: u32,
    pub cached_reads: u32,
    pub read_errors: u32,
    pub last_lba: Option<u32>,
}

impl FieldWork {
    pub(super) fn sector(&mut self, lba: u32, cached: bool, ok: bool) {
        self.reads += 1;
        self.cached_reads += u32::from(cached);
        self.read_errors += u32::from(!ok);
        self.last_lba = Some(lba);
    }
}

#[derive(Default)]
pub(super) struct Window {
    #[cfg(feature = "ps2-metrics")]
    draw_samples: [(Samples, usize); 2],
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

    pub(super) fn ps2(
        &mut self,
        m: &mut crate::ps2::Machine,
        work: FieldWork,
        frames: usize,
    ) -> Option<[Line; 6]> {
        self.field += 1;
        self.totals.board_us += work.board_us;
        self.totals.present_us += work.present_us;
        self.totals.reads += work.reads;
        self.audio_frames += frames as u64;
        #[cfg(feature = "ps2-metrics")]
        {
            let metrics = m.take_metrics();
            let (samples, n) = &mut self.draw_samples[usize::from(metrics.gs.draws != 0)];
            samples.0[*n] = (work.board_us + work.present_us).min(u64::from(u32::MAX)) as u32;
            *n += 1;
        }
        if !self.field.is_multiple_of(FIELDS as u64) {
            return None;
        }
        #[cfg(feature = "ps2-metrics")]
        let split = self.draw_samples.each_mut().map(|(samples, n)| {
            let times = &mut samples.0[..std::mem::take(n)];
            times.sort_unstable();
            let len = times.len();
            let [p50, p95, p99] = [50, 95, 99].map(|q| {
                if len == 0 {
                    0
                } else {
                    times[(len * q).div_ceil(100) - 1]
                }
            });
            (len, p50, p95, p99)
        });
        #[cfg(not(feature = "ps2-metrics"))]
        let read_line = Line::new(format_args!("reads={}", self.totals.reads));
        #[cfg(feature = "ps2-metrics")]
        let read_line = Line::new(format_args!(
            "reads={} idle_active_n_p50_p95_p99_us={split:?}",
            self.totals.reads
        ));
        Some([
            Line::new(format_args!("fields={} pc={:#x}", self.field, m.pc())),
            Line::new(format_args!(
                "ee_ticks={} burst_ticks={}",
                m.ticks, m.skipped
            )),
            Line::new(format_args!("board_us={}", self.totals.board_us)),
            Line::new(format_args!("present_us={}", self.totals.present_us)),
            read_line,
            Line::new(format_args!("audio_frames={}", self.audio_frames)),
        ])
    }

    pub(super) fn field(
        &mut self,
        generation: u64,
        elapsed: Duration,
        work: FieldWork,
        pcm: &[[i16; 2]],
        machine: &mut Machine,
        output: &mut Output,
    ) -> Option<[Line; 6]> {
        self.field += 1;
        self.samples.0[self.count] = elapsed.as_micros().min(u128::from(u32::MAX)) as u32;
        self.count += 1;
        let sum = &mut self.totals;
        sum.cpu.ram_wait_ticks += work.cpu.ram_wait_ticks;
        sum.cpu.scheduler.add(work.cpu.scheduler);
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
        sum.ordered_prepare_ns += work.ordered_prepare_ns;
        sum.triangle_setup_ns += work.triangle_setup_ns;
        sum.board_us += work.board_us;
        sum.finish_to_stage_ns += work.finish_to_stage_ns;
        sum.stage_to_present_ns += work.stage_to_present_ns;
        sum.present_us += work.present_us;
        sum.read_us += work.read_us;
        sum.reads += work.reads;
        sum.cached_reads += work.cached_reads;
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
        let stats = &sum.cpu.scheduler;
        let lines = [
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=scheduler turns={} dma_attempts={} dma_grants={} gte_scalar={} gte_inline={} inline_ticks={} deadline_exit={} cop2_exit={} memory_exit={} other_exit={} fetch_or_irq_exit={} period_attempts={} period_hits={} period_ticks={} counted_attempts={} counted_hits={} counted_ticks={} mmio_gpu={} mmio_spu={} mmio_cd={} mmio_dma={} mmio_timer={} mmio_sio={} mmio_mdec={} mmio_other={}",
                stats.turns,
                stats.dma_attempts,
                stats.dma_grants,
                stats.gte_scalar,
                stats.gte_inline,
                stats.inline_ticks,
                stats.deadline_exit,
                stats.cop2_exit,
                stats.memory_exit,
                stats.other_exit,
                stats.fetch_or_irq_exit,
                stats.period_attempts,
                stats.period_hits,
                stats.period_ticks,
                stats.counted_attempts,
                stats.counted_hits,
                stats.counted_ticks,
                stats.mmio[0],
                stats.mmio[1],
                stats.mmio[2],
                stats.mmio[3],
                stats.mmio[4],
                stats.mmio[5],
                stats.mmio[6],
                stats.mmio[7],
            )),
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
                display[3] & 1,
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
                "field={field} gen={generation} n={n} kind=submit slot_wait_ns={} upload_wait_ns={} readback_wait_ns={} finish_to_stage_ns={} stage_to_present_ns={} enqueue_active_ns={} enqueue_wait_ns={} batch_copy_ns={} slot_calls={} slot_age_fields={} prior_slot_calls={} queue_call_ns={} stage_to_queue_ns={} queue_to_encode_ns={} encoded_to_scan_ns={} paired_scans={} last_draw_ns={} paired_scan_ns={} draw_tail_ns={} draw_to_scan_gap_ns={} before_draw_ns={} ordered_prepare_ns={}",
                gpu.wait_by_reason_ns[0],
                gpu.wait_by_reason_ns[1],
                gpu.wait_by_reason_ns[2],
                sum.finish_to_stage_ns,
                sum.stage_to_present_ns,
                gpu.enqueue_host_ns.saturating_sub(gpu.enqueue_wait_ns),
                gpu.enqueue_wait_ns,
                gpu.batch_copy_ns,
                gpu.slot_calls,
                gpu.slot_age_fields,
                gpu.prior_slot_calls,
                gpu.queue_call_ns,
                gpu.stage_to_queue_ns,
                gpu.queue_to_encode_ns,
                gpu.encoded_to_scan_ns,
                gpu.paired_scans,
                gpu.last_draw_ns,
                gpu.paired_scan_ns,
                gpu.draw_tail_ns,
                gpu.draw_to_scan_gap_ns,
                gpu.before_draw_ns,
                sum.ordered_prepare_ns,
            )),
            Line::new(format_args!(
                "field={field} gen={generation} n={n} kind=av width={} height={} target_hz={:.4} reads={} read_errors={} read_us={} last_lba={} cached_reads={} stereo_frames={} nonzero_frames={} peak={} revision={revision} firmware=\"{firmware}\"",
                picture.width,
                picture.height,
                picture.field_rate,
                sum.reads,
                sum.read_errors,
                sum.read_us,
                sum.last_lba.map_or(-1, i64::from),
                sum.cached_reads,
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

#[test]
fn cached_sector_errors_advance_the_guest_trace_without_adding_io_time() {
    let mut work = FieldWork {
        read_us: 53,
        ..Default::default()
    };
    work.sector(9, false, true);
    work.sector(10, true, true);
    work.sector(11, true, false);
    assert_eq!((work.reads, work.cached_reads, work.read_errors), (3, 2, 1));
    assert_eq!(work.last_lba, Some(11));
    assert_eq!(work.read_us, 53);
}

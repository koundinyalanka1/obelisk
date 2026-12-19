//! Predict only native GPU work. FIFO service, DMA reads, IRQs and guest
//! clocks still use the command stream actually written to GP0.
use super::{Gpu, Packet, Submission, raster};

/// Hardware timing receipts are needed only while two possible completion
/// times produce different guest state. Both bounds include the same setup
/// and rounding as the exact meter. No guest pixels or cache tags are read.
enum Receipt {
    Ordered(usize, u32),
    Serial,
}

struct Clock {
    command: Receipt,
    fixed: u64,
    low: u32,
    high: u32,
    exact: Option<u32>,
}

fn bounds(draw: &raster::Batch, rates: [u32; 8]) -> (u64, u64) {
    let [
        base,
        written,
        skipped,
        floor,
        shade,
        shade_pixel,
        miss,
        clut,
    ] = rates.map(u64::from);
    let palette = match (draw.mode >> 7) & 3 {
        0 => 16,
        1 => 256,
        _ => 0,
    };
    let mut low = 0;
    let mut high = palette * clut;
    for row in &draw.rows[..draw.count as usize] {
        let width = u64::from(row.length);
        let floor = floor.max(shade + shade_pixel * width);
        low += floor.max(base + width * skipped.min(written));
        high += floor.max(base + width * skipped.max(written)) + width * miss;
    }
    (low, high)
}

#[derive(Clone, Copy, Default)]
pub(super) enum Boundary {
    Fifo,
    Write,
    Status,
    Field,
    #[default]
    Hazard,
    Standalone,
    Replay,
}
impl Boundary {
    fn record(
        self,
        counts: &mut [u64; WAIT_COUNTERS],
        renderer: &mut dyn raster::Rasterizer,
        tracing: bool,
    ) {
        counts[self as usize] += 1;
        if tracing {
            renderer.trace_timing_wait(matches!(self, Self::Field));
        }
    }
}
pub(crate) const WAIT_COUNTERS: usize = 7;

pub(super) struct Preview {
    pub(super) draws: raster::OrderedDraws,
    pub(super) can_retry: bool,
    pixels: Vec<u16>,
    clock: Option<Clock>,
    deferred_command: Option<Receipt>,
    serial: bool,
    boundary: Boundary,
    waits: [u64; WAIT_COUNTERS],
    pending: Option<core::ops::Range<usize>>,
}

impl Preview {
    pub(super) fn has_work(&self) -> bool {
        self.clock.is_some() || self.serial || !self.draws.is_empty()
    }
    pub(super) fn new() -> Self {
        Self {
            draws: raster::OrderedDraws::default(),
            clock: None,
            deferred_command: None,
            serial: false,
            boundary: Boundary::Hazard,
            waits: [0; WAIT_COUNTERS],
            pixels: vec![0; 1024 * 512],
            can_retry: true,
            pending: None,
        }
    }
}

impl Gpu {
    pub(crate) fn take_timing_waits(&mut self) -> [u64; WAIT_COUNTERS] {
        self.render
            .preview
            .as_mut()
            .map_or([0; WAIT_COUNTERS], |p| core::mem::take(&mut p.waits))
    }

    fn earliest_completion(&self) -> Option<u32> {
        let c = self.render.preview.as_ref()?.clock.as_ref()?;
        Some(self.busy.saturating_sub(c.high - c.low))
    }

    pub(super) fn observe_clock(&mut self, reason: Boundary) {
        let Some(c) = self.render.preview.as_ref().and_then(|p| p.clock.as_ref()) else {
            return;
        };
        if c.exact.is_none() {
            self.render.await_preview(reason);
        }
        let c = self.render.preview.as_mut().unwrap().clock.take().unwrap();
        let ticks = super::cost::Meter::ticks(c.fixed + u64::from(c.exact.unwrap()));
        debug_assert!((c.low..=c.high).contains(&ticks));
        self.busy = ticks.saturating_sub(c.high - self.busy);
    }

    pub(super) fn observe_if_uncertain(&mut self, reason: Boundary) {
        if self.earliest_completion() == Some(0) {
            self.observe_clock(reason);
        }
    }

    pub(super) fn fifo_deadline(&self) -> Option<u32> {
        if self.fifo.is_empty() {
            None
        } else {
            self.earliest_completion()
        }
    }

    pub(super) fn forget_clock(&mut self) {
        if let Some(p) = &mut self.render.preview {
            p.clock = None;
        }
    }

    pub(crate) fn finish_field_draws(&mut self) -> Result<(), cpu_r3000a::BusFault> {
        if let Some(p) = &mut self.render.preview {
            p.boundary = Boundary::Field;
        }
        let result = self.finish_draws();
        if let Some(p) = &mut self.render.preview {
            p.boundary = Boundary::Hazard;
        }
        result
    }

    pub(super) fn preview_dma_words(&mut self, words: impl Iterator<Item = u32>) {
        let Some(decoder) = &mut self.preview_decoder else {
            return;
        };
        let render = &mut self.render;
        render.preview.as_mut().unwrap().can_retry = false;
        decoder.regs = self.regs;
        decoder.field = self.field;
        decoder.second_megabyte = self.second_megabyte;
        decoder.render.stop_recording = false;
        decoder.render.recording.as_mut().unwrap().reset();
        let mut fifo = self.fifo.clone();
        for word in std::iter::from_fn(|| fifo.pop()).chain(words) {
            match decoder.regs.packet {
                Packet::Command if matches!(word >> 24, 0x00..=0x01 | 0x04..=0x7f | 0xe0..=0xef) => {
                }
                Packet::Polygon(_) | Packet::Line(_) | Packet::Rectangle(_) => {}
                _ => break,
            }
            if decoder.execute(word).is_err() || decoder.render.stop_recording {
                break;
            }
        }
        let record = decoder.render.recording.as_mut().unwrap();
        if record.len() < 2 || record.batch.count == 0 {
            return;
        }
        render.flush(&mut self.vram);
        let preview = render.preview.as_mut().unwrap();
        core::mem::swap(record, &mut preview.draws);
        preview.draws.prepare();
        let batch = &mut preview.draws.batch;
        batch.copy_cache_from(&render.batch);
        // A newly recreated native context can request all VRAM even when
        // the guest hasn't written anything. Always upload from the canonical
        // image; the speculative image is exclusively a readback destination.
        batch.clear_upload();
        batch.take_upload_from(&mut render.batch);
        preview.pending = render
            .renderer
            .as_mut()
            .unwrap()
            .enqueue_timing(&self.vram, batch);
        if preview.pending.is_none() {
            preview.draws.reset();
            render.batch.upload_all();
        }
    }
}

impl Submission {
    pub(super) fn time_texture(
        &mut self,
        vram: &mut [u16],
        polygon: bool,
        reads: bool,
        meter: &mut super::cost::Meter,
    ) -> bool {
        if self.recording.is_none() && self.preview.is_none() {
            return false;
        }
        let indexed = self.batch.mode & (1 << 8) == 0;
        let rates = super::cost::native_texture_rates(polygon, indexed, reads);
        self.batch.set_texture_rates(rates);
        self.submit(vram);
        if let Some(p) = &mut self.preview
            && let Some(command) = p.deferred_command.take()
        {
            let (low, high) = bounds(&self.batch, rates);
            let fixed = meter.units();
            let low_ticks = super::cost::Meter::ticks(fixed + low);
            let high_ticks = super::cost::Meter::ticks(fixed + high);
            if low_ticks != high_ticks {
                debug_assert!(p.clock.is_none());
                p.clock = Some(Clock {
                    command,
                    fixed,
                    low: low_ticks,
                    high: high_ticks,
                    exact: None,
                });
            }
            meter.add(high);
        } else {
            meter.add(self.batch.texture_duration());
        }
        true
    }
    /// A draw outside a predicted DMA list has already been accepted by the
    /// guest. Keep its native receipt in flight just like a verified list.
    pub(super) fn start_texture(&mut self, vram: &mut [u16]) -> bool {
        if self.preview.is_none()
            || self.batch.kind != raster::DRAW
            || self.batch.flags & raster::TEXTURED == 0
        {
            return false;
        }
        self.flush(vram);
        if self.batch.count == 0 && !self.batch.needs_palette() {
            return true;
        }
        let p = self.preview.as_mut().unwrap();
        let list = &mut p.draws;
        let large = self.batch.rows[..self.batch.count as usize]
            .iter()
            .map(|r| r.length)
            .sum::<u32>()
            >= 1024
            && !self.batch.writes_texture_source();
        let mut next = 0;
        let mut prefix_cost = 0;
        loop {
            let receipt = if large {
                next = list.single_chunk(&self.batch, next);
                list.consumed = 1;
                Receipt::Ordered(0, prefix_cost)
            } else {
                list.batch.copy_texture_command(&self.batch);
                next = self.batch.count as usize;
                p.serial = true;
                Receipt::Serial
            };
            list.batch.copy_cache_from(&self.batch);
            list.batch.clear_upload();
            list.batch.take_upload_from(&mut self.batch);
            if next == self.batch.count as usize {
                p.pending = self
                    .renderer
                    .as_mut()
                    .unwrap()
                    .enqueue_timing(vram, &mut list.batch);
                if p.pending.is_some() {
                    p.deferred_command = Some(receipt);
                } else {
                    self.failed = true;
                    p.serial = false;
                    list.reset();
                }
                break;
            }
            // Consecutive chunks share the guest texture cache. The next
            // native dispatch needs the exact final tags of this one.
            Boundary::Standalone.record(
                &mut p.waits,
                self.renderer.as_deref_mut().unwrap(),
                self.triangle_setup_ns.is_some(),
            );
            if !self
                .renderer
                .as_mut()
                .unwrap()
                .execute(vram, &mut list.batch)
            {
                self.failed = true;
                list.reset();
                break;
            }
            prefix_cost += list.duration(0);
            self.batch.copy_cache_from(&list.batch);
        }
        true
    }

    fn await_preview(&mut self, reason: Boundary) {
        if let Some(p) = &mut self.preview
            && let Some(written) = p.pending.take()
        {
            let reason = if matches!(p.boundary, Boundary::Field) {
                Boundary::Field
            } else {
                reason
            };
            reason.record(
                &mut p.waits,
                self.renderer.as_deref_mut().unwrap(),
                self.triangle_setup_ns.is_some(),
            );
            self.failed |= !self.renderer.as_mut().unwrap().resolve_timing(
                &mut p.pixels,
                written,
                &mut p.draws.batch,
            );
            if let Some(c) = &mut p.clock
                && c.exact.is_none()
            {
                c.exact = Some(match c.command {
                    Receipt::Ordered(i, prefix) => prefix + p.draws.duration(i),
                    Receipt::Serial => p.draws.batch.texture_duration() as u32,
                });
            }
        }
    }

    pub(super) fn consume_preview(&mut self, vram: &mut [u16]) -> bool {
        if self.preview.as_ref().is_some_and(|p| p.serial) {
            self.finish_preview(vram);
            return false;
        }
        let Some(preview) = self.preview.as_mut().filter(|p| !p.draws.is_empty()) else {
            return false;
        };
        let accepted = preview.draws.consume(&mut self.batch);
        if accepted && preview.pending.is_some() && self.batch.flags & raster::TEXTURED != 0 {
            preview.deferred_command = Some(Receipt::Ordered(preview.draws.consumed - 1, 0));
        } else if !accepted || preview.draws.consumed == preview.draws.len() {
            self.finish_preview(vram);
        }
        accepted
    }

    pub(super) fn finish_preview(&mut self, vram: &mut [u16]) {
        self.await_preview(Boundary::Hazard);
        let Some(preview) = self
            .preview
            .as_mut()
            .filter(|p| p.serial || !p.draws.is_empty())
        else {
            return;
        };
        let draws = &mut preview.draws;
        if draws.consumed == draws.len() {
            // Publish only the verified writes. The host mirror can be sparse
            // on Vulkan. Copying the bounding rectangle would expose old bytes.
            for row in &draws.batch.rows[..draws.batch.count as usize] {
                let start = row.address as usize;
                let range = start..start + row.length as usize;
                vram[range.clone()].copy_from_slice(&preview.pixels[range]);
            }
            self.batch.copy_cache_from(&draws.batch);
        } else {
            // A real command or an observation interrupted the prediction.
            // Rebuild the exact consumed prefix against the original VRAM/cache.
            self.batch.upload_all();
            if draws.consumed != 0 {
                let reason = if matches!(preview.boundary, Boundary::Field) {
                    Boundary::Field
                } else {
                    Boundary::Replay
                };
                reason.record(
                    &mut preview.waits,
                    self.renderer.as_deref_mut().unwrap(),
                    self.triangle_setup_ns.is_some(),
                );
                draws.keep_consumed_prefix();
                draws.prepare();
                draws.batch.copy_cache_from(&self.batch);
                draws.batch.take_upload_from(&mut self.batch);
                self.failed |= !self
                    .renderer
                    .as_mut()
                    .unwrap()
                    .execute(vram, &mut draws.batch);
                self.batch.copy_cache_from(&draws.batch);
            }
        }
        preview.serial = false;
        draws.reset();
        preview.can_retry = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raster::{Batch, Rasterizer};
    use std::sync::{Arc, Mutex};

    struct OneCacheMiss;

    impl Rasterizer for OneCacheMiss {
        fn uses_batch_cache(&self) -> bool {
            true
        }
        fn supports_texture_timing(&self) -> bool {
            true
        }
        fn execute(&mut self, _: &mut [u16], _: &mut Batch) -> bool {
            panic!("unexpected synchronous draw")
        }
        fn enqueue_timing(
            &mut self,
            _: &[u16],
            batch: &mut Batch,
        ) -> Option<core::ops::Range<usize>> {
            batch.written()
        }
        fn resolve_timing(
            &mut self,
            _: &mut [u16],
            _: core::ops::Range<usize>,
            batch: &mut Batch,
        ) -> bool {
            assert_eq!((batch.kind, batch.count), (raster::DRAW, 1));
            batch.set_texture_duration(294 + 602);
            true
        }
    }

    fn single_texel() -> Gpu {
        let mut gpu = Gpu::new().unwrap();
        gpu.set_renderer(Box::new(OneCacheMiss));
        for word in [0xe100_0100, 0xe407_ffff, 0x6d80_8080, (400 << 16) | 10, 0] {
            gpu.write_gp0(word).unwrap();
        }
        assert_eq!((gpu.earliest_completion(), gpu.busy), (Some(5), 14));
        gpu
    }

    fn command_ready(gpu: &mut Gpu) -> bool {
        let beam = crate::devices::raster::Beam {
            field: false,
            row: None,
        };
        gpu.status_at(beam) & super::super::COMMAND_READY != 0
    }

    #[test]
    fn status_needs_a_receipt_only_inside_the_timing_envelope() {
        let mut gpu = single_texel();
        gpu.advance(4).unwrap();
        assert!(!command_ready(&mut gpu));
        assert_eq!(gpu.take_timing_waits(), [0; WAIT_COUNTERS]);
        gpu.advance(10).unwrap();
        assert!(command_ready(&mut gpu));
        assert_eq!(gpu.take_timing_waits(), [0; WAIT_COUNTERS]);
        gpu.finish_field_draws().unwrap();
        assert_eq!(gpu.take_timing_waits()[Boundary::Field as usize], 1);

        let mut gpu = single_texel();
        gpu.advance(5).unwrap();
        assert!(!command_ready(&mut gpu));
        assert_eq!(gpu.take_timing_waits()[Boundary::Status as usize], 1);
        gpu.advance(8).unwrap();
        assert!(!command_ready(&mut gpu));
        gpu.advance(1).unwrap();
        assert!(command_ready(&mut gpu));
        assert_eq!(gpu.take_timing_waits(), [0; WAIT_COUNTERS]);
    }

    #[test]
    fn queued_irq_and_reset_observe_the_correct_completion_boundary() {
        let mut gpu = single_texel();
        gpu.write_gp0(0x1f00_0000).unwrap();
        assert_eq!(gpu.ticks_to_event(), 5);
        gpu.advance(13).unwrap();
        assert!(!gpu.take_irq_edge());
        assert_eq!(gpu.take_timing_waits()[Boundary::Fifo as usize], 1);
        gpu.advance(1).unwrap();
        assert!(gpu.take_irq_edge());
        let mut gpu = single_texel();
        gpu.write_gp0(0x1f00_0000).unwrap();
        gpu.write_gp1(0x0100_0000).unwrap();
        gpu.advance(14).unwrap();
        assert!(command_ready(&mut gpu));
        assert!(!gpu.take_irq_edge());
        assert_eq!(gpu.take_timing_waits(), [0; WAIT_COUNTERS]);
    }

    #[test]
    fn bounds_cover_all_transparency_mixes_cache_and_palette_charges() {
        use super::super::cost::{self, Pixels, TextureLoads};
        let mut draw = Batch::new();
        for depth in [0, 1, 2, 3] {
            draw.begin(raster::DRAW, depth << 7, 0);
            let palette = [16, 256, 0, 0][depth as usize];
            for poly in [false, true] {
                for reads in [false, true] {
                    let rates = cost::native_texture_rates(poly, depth < 2, reads);
                    draw.count = 0;
                    assert_eq!(bounds(&draw, rates), (0, u64::from(palette * rates[7])));
                    draw.push(raster::Span::new(0, 17));
                    let (lo, hi) = bounds(&draw, rates);
                    for transparent in 0..=17 {
                        let pixels = Pixels {
                            reads,
                            shaded: poly,
                        };
                        let row = if poly {
                            cost::polygon_row(pixels, 17 - transparent, transparent)
                        } else {
                            cost::rect_row(pixels, 17 - transparent, transparent)
                        };
                        for lines in [0, 1, 17] {
                            for clut_entries in [0, palette] {
                                let exact = row
                                    + cost::texture(
                                        TextureLoads {
                                            lines,
                                            clut_entries,
                                        },
                                        depth < 2,
                                        poly,
                                        reads,
                                    );
                                assert!((lo..=hi).contains(&exact));
                            }
                        }
                    }
                }
            }
        }
    }

    #[derive(Default)]
    struct RecreatedContext {
        submissions: u32,
        completions: u32,
        replayed_spans: u32,
    }

    impl Rasterizer for RecreatedContext {
        fn uses_batch_cache(&self) -> bool {
            true
        }
        fn supports_texture_timing(&self) -> bool {
            true
        }
        fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
            assert_eq!(
                batch.drain_uploads(|range| assert_eq!(range, 0..1024 * 512)),
                2 * 1024 * 512
            );
            assert_eq!(vram[480 * 1024], 0x4321);
            for span in &batch.rows[..batch.count as usize] {
                assert_eq!(vram[span.address as usize], 0);
                vram[span.address as usize] = 0x8001;
                self.replayed_spans += 1;
            }
            true
        }
        fn enqueue_timing(
            &mut self,
            source: &[u16],
            batch: &mut Batch,
        ) -> Option<core::ops::Range<usize>> {
            // Context recreation can need the entire image even when the
            // core's tracker has no dirty rows. The speculative buffer is empty.
            assert!(!batch.has_upload());
            assert_eq!(source[480 * 1024], 0x4321);
            self.submissions += 1;
            batch.written()
        }
        fn resolve_timing(
            &mut self,
            output: &mut [u16],
            _: core::ops::Range<usize>,
            batch: &mut Batch,
        ) -> bool {
            for span in &batch.rows[..batch.count as usize] {
                output[span.address as usize] = 0x8001;
            }
            self.completions += 1;
            true
        }
    }

    #[test]
    fn fresh_context_reads_canonical_vram_and_only_verified_draws_become_visible() {
        let mut gpu = Gpu::new().unwrap();
        let context = Arc::new(Mutex::new(RecreatedContext::default()));
        gpu.set_renderer(Box::new(Arc::clone(&context)));
        gpu.regs.drawing.bottom_right = 10;
        gpu.vram[480 * 1024] = 0x4321;
        gpu.render.batch.clear_upload();
        let stream = [0x6800_0080, 1, 0x6800_0080, 2];
        gpu.preview_dma_words(stream.into_iter());
        let mut bytes = [0x12; 8];
        assert_eq!(
            emu_common::state::State::state(
                &mut gpu,
                &mut emu_common::state::Stream::Write(&mut bytes)
            ),
            Err(emu_common::state::InvalidState)
        );
        assert_eq!(bytes, [0x12; 8]);
        assert_eq!(context.lock().unwrap().submissions, 1);
        assert_eq!(context.lock().unwrap().completions, 0);
        assert_eq!(gpu.vram[1..3], [0, 0]);
        for word in stream {
            gpu.write_now(word).unwrap();
        }
        assert_eq!(context.lock().unwrap().completions, 1);
        assert_eq!(gpu.vram[1..3], [0x8001, 0x8001]);
        assert_eq!(gpu.vram[480 * 1024], 0x4321);

        gpu.preview_dma_words([0x6800_0080, 4, 0x6800_0080, 5].into_iter());
        gpu.finish_draws().unwrap();
        assert_eq!(gpu.vram[4..6], [0, 0]);
        assert_eq!(
            gpu.render
                .batch
                .drain_uploads(|range| assert_eq!(range, 0..1024 * 512)),
            2 * 1024 * 512
        );

        // A writer changed the second DMA destination after the preview.
        // Replay only the first draw; the real second draw enters the usual queue.
        gpu.preview_dma_words([0x6800_0080, 4, 0x6800_0080, 5].into_iter());
        for word in [0x6800_0080, 4, 0x6800_0080, 7] {
            gpu.write_now(word).unwrap();
        }
        assert_eq!(context.lock().unwrap().replayed_spans, 1);
        assert_eq!(gpu.vram[4..8], [0x8001, 0, 0, 0]);
        assert_eq!(gpu.render.queued.as_ref().unwrap().rows[0].address, 7);
    }
}

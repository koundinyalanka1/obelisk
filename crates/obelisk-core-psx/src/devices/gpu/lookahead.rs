//! Predict only native GPU work. FIFO service, DMA reads, IRQs and guest
//! clocks still use the command stream actually written to GP0.
use super::{Gpu, Packet, Submission, raster};

pub(super) struct Preview {
    pub(super) draws: raster::OrderedDraws,
    pub(super) can_retry: bool,
    pixels: Vec<u16>,
    pending: Option<core::ops::Range<usize>>,
}

impl Preview {
    pub(super) fn new() -> Self {
        Self {
            draws: raster::OrderedDraws::default(),
            pixels: vec![0; 1024 * 512],
            can_retry: true,
            pending: None,
        }
    }
}

impl Gpu {
    pub(super) fn preview_dma_words(&mut self, words: &[u32]) {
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
        for word in std::iter::from_fn(|| fifo.pop()).chain(words.iter().copied()) {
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
        batch.take_upload();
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
        self.batch
            .set_texture_rates(super::cost::native_texture_rates(polygon, indexed, reads));
        self.submit(vram);
        meter.add(self.batch.texture_duration());
        true
    }
    pub(super) fn draw_large_texture(&mut self, vram: &mut [u16]) -> bool {
        let draw = &self.batch;
        if self.preview.is_none()
            || draw.kind != raster::DRAW
            || draw.flags & raster::TEXTURED == 0
            || draw.rows[..draw.count as usize]
                .iter()
                .map(|r| r.length)
                .sum::<u32>()
                < 1024
            || draw.writes_texture_source()
        {
            return false;
        }
        self.flush(vram);
        let list = &mut self.preview.as_mut().unwrap().draws;
        let mut next = 0;
        let mut duration = 0;
        while next < self.batch.count as usize {
            next = list.single_chunk(&self.batch, next);
            list.batch.copy_cache_from(&self.batch);
            list.batch.take_upload();
            list.batch.take_upload_from(&mut self.batch);
            if !self
                .renderer
                .as_mut()
                .unwrap()
                .execute(vram, &mut list.batch)
            {
                self.failed = true;
                break;
            }
            duration += list.duration(0);
            self.batch.copy_cache_from(&list.batch);
        }
        list.reset();
        self.batch.set_texture_duration(duration);
        true
    }

    fn await_preview(&mut self) {
        if let Some(p) = &mut self.preview
            && let Some(written) = p.pending.take()
        {
            self.failed |= !self.renderer.as_mut().unwrap().resolve_timing(
                &mut p.pixels,
                written,
                &mut p.draws.batch,
            );
        }
    }

    pub(super) fn consume_preview(&mut self, vram: &mut [u16]) -> bool {
        if self.batch.flags & raster::TEXTURED != 0 {
            self.await_preview();
        }
        let Some(preview) = self.preview.as_mut().filter(|p| !p.draws.is_empty()) else {
            return false;
        };
        let accepted = preview.draws.consume(&mut self.batch);
        if !accepted || preview.draws.consumed == preview.draws.len() {
            self.finish_preview(vram);
        }
        accepted
    }

    pub(super) fn finish_preview(&mut self, vram: &mut [u16]) {
        self.await_preview();
        let Some(preview) = self.preview.as_mut().filter(|p| !p.draws.is_empty()) else {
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
        draws.reset();
        preview.can_retry = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raster::{Batch, Rasterizer};
    use std::sync::{Arc, Mutex};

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
            assert_eq!(batch.take_upload(), 0..1024 * 512);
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
            assert!(batch.take_upload().is_empty());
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
        gpu.render.batch.take_upload();
        let stream = [0x6800_0080, 1, 0x6800_0080, 2];
        gpu.preview_dma_words(&stream);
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

        gpu.preview_dma_words(&[0x6800_0080, 4, 0x6800_0080, 5]);
        gpu.finish_draws().unwrap();
        assert_eq!(gpu.vram[4..6], [0, 0]);
        assert_eq!(gpu.render.batch.take_upload(), 0..1024 * 512);

        // A writer changed the second DMA destination after the preview.
        // Replay only the first draw; the real second draw enters the usual queue.
        gpu.preview_dma_words(&[0x6800_0080, 4, 0x6800_0080, 5]);
        for word in [0x6800_0080, 4, 0x6800_0080, 7] {
            gpu.write_now(word).unwrap();
        }
        assert_eq!(context.lock().unwrap().replayed_spans, 1);
        assert_eq!(gpu.vram[4..8], [0x8001, 0, 0, 0]);
        assert_eq!(gpu.render.queued.as_ref().unwrap().rows[0].address, 7);
    }
}

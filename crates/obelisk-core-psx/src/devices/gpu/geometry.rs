use super::{Gpu, Span, Submission, UploadBuffer, X_MASK, raster};
pub(crate) const WAIT_COUNTERS: usize = 7;
pub(super) struct Preview {
    pub(super) draws: raster::OrderedDraws,
}
impl Preview {
    pub(super) fn new() -> Self {
        Self {
            draws: Default::default(),
        }
    }
    pub(super) fn has_work(&self) -> bool {
        !self.draws.is_empty()
    }
}
impl Gpu {
    pub(crate) fn take_timing_waits(&mut self) -> [u64; WAIT_COUNTERS] {
        [0; WAIT_COUNTERS]
    }
    pub(crate) fn finish_field_draws(&mut self) -> Result<(), cpu_r3000a::BusFault> {
        self.frontend_boundary()
    }
}
/// A pair of opaque pixels with the same output mask can use one span.
/// Untextured RGB is 8.12 fixed point. Shifting the guest channels by
/// 15 makes quantization exact, including zero and descending gradients.
fn upload_span(address: usize, pixels: &[u16], mask: u32) -> (Span, u32) {
    let style = |p: u16| mask | u32::from(p >> 15);
    let first = pixels[0];
    let flags = style(first);
    let pair = address & X_MASK != X_MASK && pixels.len() > 1 && style(pixels[1]) == flags;
    let mut span = Span::new(address, if pair { 2 } else { 1 });
    for c in 0..3 {
        let channel = |p: u16| i32::from((p >> (5 * c)) & 31) << 15;
        span.base[c] = channel(first);
        if pair {
            span.step[c] = channel(pixels[1]) - span.base[c];
        }
    }
    (span, flags)
}

impl Submission {
    pub(super) fn try_ordered_upload(
        &mut self,
        vram: &mut [u16],
        u: &UploadBuffer,
        mask: u32,
    ) -> bool {
        let Some(p) = &self.preview else { return false };
        let overlaps = |tiles: &raster::VramTiles| tiles.overlaps_upload(u.row, u.x, u.len);
        if !(overlaps(p.draws.written_tiles()) || self.in_flight.is_some() && overlaps(&self.dirty))
        {
            return false;
        }
        // This is a backend encoding of an already charged GP0 transfer.
        // Bypass primitive setup, clipping and timing. The normal row links
        // order writes, and later texture reads see the destination hazard.
        let mut i = 0;
        while i < u.len {
            let address = u.row | ((u.x + i) & X_MASK);
            let (span, style) = upload_span(address, &u.pixels[i..u.len], mask);
            if i == 0 || self.batch.mask != style {
                if i != 0 {
                    self.issue_draw(vram);
                }
                self.batch.begin(raster::DRAW, 0, style);
            }
            self.batch.push(span);
            i += span.length as usize;
        }
        self.issue_draw(vram);
        true
    }

    pub(super) fn time_texture(
        &mut self,
        vram: &mut [u16],
        polygon: bool,
        reads: bool,
        meter: &mut super::cost::Meter,
    ) -> bool {
        if self.preview.is_none() {
            return false;
        }
        // A contiguous stream fills one four-word cache line per 4/8/16
        // covered texels. Reuse between rows and transparent pixels are
        // deliberately outside this geometry estimate.
        let indexed = self.batch.mode & (1 << 8) == 0;
        let rates = super::cost::native_texture_rates(polygon, indexed, reads);
        let texels_per_line = 16 >> ((self.batch.mode >> 7) & 3).min(2);
        for row in &self.batch.rows[..self.batch.count as usize] {
            let width = u64::from(row.length);
            let floor = u64::from(rates[3]);
            let write = u64::from(rates[0]) + width * u64::from(rates[1]);
            let shade = u64::from(rates[4]) + width * u64::from(rates[5]);
            meter.add(
                floor.max(write).max(shade) + width.div_ceil(texels_per_line) * u64::from(rates[6]),
            );
        }
        self.submit(vram);
        true
    }
    fn execute_list(&mut self, vram: &mut [u16]) {
        let list = &mut self.preview.as_mut().unwrap().draws;
        list.batch.clear_upload();
        list.batch.take_upload_from(&mut self.batch);
        // A frontend may have recreated the native device since the last submit.
        // Give the backend the last published cache to seed its first command.
        list.batch.copy_cache_from(&self.batch);
        list.batch.seed_cache = core::mem::take(&mut self.cache_seed);
        if let Some(range) = self
            .renderer
            .as_mut()
            .unwrap()
            .enqueue(vram, &mut list.batch)
        {
            self.dirty.merge(list.written_tiles());
            self.in_flight = Some((raster::VramTiles::default(), range));
        } else {
            self.failed = true;
        }
        list.reset();
    }

    pub(super) fn issue_draw(&mut self, vram: &mut [u16]) {
        if self.pending_clear != 0 && self.batch.flags & raster::TEXTURED != 0 {
            let all = self.pending_clear == 2;
            if !self.preview.as_mut().unwrap().draws.append_clear(all) {
                self.finish_preview(vram);
                assert!(self.preview.as_mut().unwrap().draws.append_clear(all));
            }
            self.pending_clear = 0;
        }
        if self.preview.as_mut().unwrap().draws.append(&self.batch) {
            return;
        }
        self.finish_preview(vram);
        if self.preview.as_mut().unwrap().draws.append(&self.batch) {
            return;
        }
        if self.batch.writes_texture_source() {
            self.enqueue_transfer(vram);
            self.batch.seed_cache = false;
            return;
        }
        let mut first = 0;
        while first < self.batch.count as usize {
            first = self
                .preview
                .as_mut()
                .unwrap()
                .draws
                .single_chunk(&self.batch, first);
            self.execute_list(vram);
        }
    }
    /// Submit all previously issued GP0 commands in guest order.
    pub(super) fn finish_preview(&mut self, vram: &mut [u16]) {
        if let Some(p) = &mut self.preview
            && !p.draws.is_empty()
        {
            let start = self.triangle_setup_ns.map(|_| std::time::Instant::now());
            p.draws.prepare();
            if let Some(start) = start {
                self.ordered_prepare_ns += start.elapsed().as_nanos() as u64;
            }
            self.execute_list(vram);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raster::{Batch, Rasterizer, Reference};

    #[test]
    fn upload_spans_preserve_masked_pixels_wrapped_edges_and_pair_neighbors() {
        let mut batch = Batch::new();
        let mut reference = Reference::default();
        let mut expected = vec![0u16; 1024 * 512];
        let mut actual = expected.clone();
        let base = 511 * 1024;
        let pixels = [
            0, 0x7fff, 0x001f, 0x83e0, 0xfc00, 0xffff, 0x8000, 0x1234, 0x4210, 1, 0, 0x7c00, 0x3e0,
            0x801f, 0x7fff, 0x420,
        ];
        for mask in 0..4 {
            for x in [0, 1, 14, 15, 1009, 1023] {
                for n in 1..=pixels.len() {
                    for (i, p) in expected[base..].iter_mut().enumerate() {
                        *p = if i % 3 == 0 { 0x8123 } else { 0x4567 };
                    }
                    actual[base..].copy_from_slice(&expected[base..]);
                    for (i, pixel) in pixels[..n].iter().enumerate() {
                        let dest = &mut expected[base + ((x + i) & X_MASK)];
                        if mask & 2 == 0 || *dest & 0x8000 == 0 {
                            *dest = *pixel | ((mask as u16 & 1) << 15);
                        }
                    }
                    let mut i = 0;
                    while i < n {
                        let (span, style) =
                            upload_span(base + ((x + i) & X_MASK), &pixels[i..n], mask);
                        batch.begin(raster::DRAW, 0, style);
                        batch.push(span);
                        assert!(reference.execute(&mut actual, &mut batch));
                        i += span.length as usize;
                    }
                    assert_eq!(
                        &expected[base..],
                        &actual[base..],
                        "x={x} n={n} mask={mask}"
                    );
                }
            }
        }
    }
}

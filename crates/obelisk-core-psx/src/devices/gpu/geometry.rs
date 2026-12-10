use super::{Gpu, Submission, raster};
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
impl Submission {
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
        list.batch.take_upload();
        list.batch.take_upload_from(&mut self.batch);
        // A frontend may have recreated the native device since the last submit.
        // Give the backend the last published cache to seed its first command.
        list.batch.copy_cache_from(&self.batch);
        list.batch.seed_cache = core::mem::take(&mut self.cache_seed);
        let mut writes = raster::VramTiles::default();
        writes.mark(&list.batch);
        if let Some(range) = self
            .renderer
            .as_mut()
            .unwrap()
            .enqueue(vram, &mut list.batch)
        {
            self.native_writes = true;
            self.dirty.merge(&writes);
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
            if self.in_flight.is_none() && self.preview.as_ref().unwrap().draws.batch.count >= 192 {
                self.finish_preview(vram);
            }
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
            p.draws.prepare();
            self.execute_list(vram);
        }
    }
}

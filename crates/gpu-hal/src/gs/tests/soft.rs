//! A GS device in host memory. It runs a submission dispatch by dispatch, so
//! that it finds mistakes in what the submission holds and in its order. The
//! software rasterizer draws the records.
use super::super::{
    Batch, GS_BUFFER_SIZE, GsBackend, GsResidency, Raster, Reference, Submission, copy_dirty_pages,
};
use core::ops::Range;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const PAGE: usize = 8192;
const LOCAL: usize = 4 << 20;
const SLOTS: u32 = 3 << 20;

pub(in crate::gs) struct SoftGpu {
    /// Has the device's local memory.
    raster: Box<Raster>,
    /// The rest of its buffer, at the same offsets.
    pub buffer: Vec<u8>,
    submission: Submission,
    residency: GsResidency,
    /// The dispatches of every submission with commands.
    pub batches: Vec<Vec<[u32; 4]>>,
    pub copied_pages: usize,
    /// Blocks that went to a slot, and entries after the first for a block.
    pub kept: usize,
    pub followers: usize,
    pub lost: bool,
}

impl SoftGpu {
    pub fn new() -> Arc<Mutex<Self>> {
        Self::with(GsResidency::OnContextDestroy)
    }

    pub fn with(residency: GsResidency) -> Arc<Mutex<Self>> {
        let mut raster = Reference::new().unwrap().raster.take().unwrap();
        raster.dirty.0.fill(0);
        Arc::new(Mutex::new(Self {
            raster,
            buffer: vec![0; GS_BUFFER_SIZE],
            submission: Submission::default(),
            residency,
            batches: Vec::new(),
            copied_pages: 0,
            kept: 0,
            followers: 0,
            lost: false,
        }))
    }

    pub fn memory(&self) -> &[u8] {
        self.raster.vram.as_slice()
    }

    /// Run staged work, whose bytes are already in the buffer.
    pub fn run(&mut self, s: &Submission) {
        let (copies, passes) = s.work();
        for copy in copies {
            let [from, to, size] = copy.map(|v| v as usize);
            let vram = self.raster.vram.as_mut_slice();
            vram[to..to + size].copy_from_slice(&self.buffer[from..from + size]);
        }
        for &pass in passes {
            if pass[3] & 32768 != 0 {
                self.write_blocks(pass);
            } else {
                self.draw(pass);
            }
        }
    }

    /// Take over from a device that is gone, with everything in the batch.
    pub fn restage(&mut self, s: &mut Submission, gs: &mut Reference) {
        s.stage(gs, true, |offset, bytes| {
            self.buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
        });
        self.run(s);
    }

    /// Start the work of a field, as the backends do.
    pub fn stage(&mut self, gs: &mut Reference) {
        let resident = self.residency == GsResidency::OnContextDestroy && gs.has_backend();
        let (vram, dirty, gpu_unmirrored, batch, _) = gs.vram_and_state_mut();
        self.submit(vram, dirty, batch);
        if resident {
            self.mark(batch, gpu_unmirrored);
            batch.clear();
        }
    }

    fn submit(&mut self, vram: &[u8], dirty: &mut [u64; 8], batch: &mut Batch) {
        let mut s = core::mem::take(&mut self.submission);
        if s.is_due(dirty, batch, false) {
            s.stage_parts(vram, dirty, batch, false, |offset, bytes| {
                self.buffer[offset..offset + bytes.len()].copy_from_slice(bytes);
            });
            self.run(&s);
            if !s.work().1.is_empty() {
                self.batches.push(s.passes());
            }
            s.commit();
        }
        self.submission = s;
    }

    /// Only the pages that the work wrote are newer here. A real device does
    /// not report them, and takes all that the batch may write.
    fn mark(&mut self, batch: &Batch, gpu_unmirrored: &mut [u64; 8]) {
        let mut marked = [0; 8];
        batch.mark(&mut marked);
        for (i, written) in self.raster.dirty.0.iter_mut().enumerate() {
            assert_eq!(
                *written & !marked[i],
                0,
                "a page that the batch did not mark"
            );
            gpu_unmirrored[i] |= core::mem::take(written);
        }
    }

    fn word(&self, at: u32) -> u32 {
        let at = 4 * at as usize;
        let memory = if at < LOCAL {
            self.memory()
        } else {
            &self.buffer
        };
        u32::from_le_bytes(memory[at..at + 4].try_into().unwrap())
    }

    fn set_word(&mut self, at: u32, value: u32) {
        let at = 4 * at as usize;
        let memory = if at < LOCAL {
            self.raster.vram.as_mut_slice()
        } else {
            &mut self.buffer
        };
        memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// As ps2_gs_upload.comp, but the last workgroup runs first.
    fn write_blocks(&mut self, [first, count, transfers, size]: [u32; 4]) {
        assert_eq!(size, 32768 | count | 1 << 16);
        let mut seen = HashSet::new();
        let mut taken = 0;
        for group in (0..count).rev() {
            let mut at = first + 2 * group;
            let mut entry = self.word(at);
            if entry & 16384 != 0 {
                self.followers += 1;
                continue;
            }
            let block = entry & 16383;
            assert!(seen.insert(block), "two groups for block {block:#x}");
            let mut words: [u32; 64] = core::array::from_fn(|i| self.word(64 * block + i as u32));
            loop {
                assert_eq!(entry & 16383, block);
                taken += 1;
                let [more, target] = [self.word(at + 1), entry >> 16];
                if entry & 32768 != 0 {
                    self.kept += 1;
                    for (i, &word) in words.iter().enumerate() {
                        let at = SLOTS + 2048 * target + block % 32 * 64 + i as u32;
                        self.set_word(at, word);
                    }
                } else {
                    let corner = [more & 255, more >> 8 & 255].map(|v| 8 * v);
                    self.transfer(transfers + 8 * target, corner, &mut words);
                    self.raster.dirty.mark(64 * block as usize);
                }
                if more >> 16 == 0 {
                    break;
                }
                at = first + 2 * (more >> 16);
                entry = self.word(at);
            }
            for (i, &word) in words.iter().enumerate() {
                self.set_word(64 * block + i as u32, word);
            }
        }
        assert_eq!(taken, count, "an entry that no group takes");
    }

    /// Put the pixels of a transfer into the words of a block.
    fn transfer(&self, descriptor: u32, corner: [u32; 2], words: &mut [u32; 64]) {
        let [data, before, count, start, size, shape] =
            core::array::from_fn(|i| self.word(descriptor + i as u32));
        let (bits, pixels) = (shape & 255, shape >> 8 & 255);
        let (first, columns) = (shape >> 16 & 255, shape >> 24 != 0);
        let pixel_mask = u32::MAX >> (32 - bits);
        for (lane, word) in words.iter_mut().enumerate() {
            let lane = lane as u32;
            let px = lane & 1 | lane >> 1 & 6;
            let mut py = lane >> 1 & 1 | lane >> 3 & 6;
            if columns {
                py = py & 1 | (py & 6) << 1;
            }
            for i in 0..pixels {
                let (mut x, mut y) = (px, py);
                if columns {
                    y |= (i & 1) << 1;
                    x = (x ^ ((y >> 1 ^ y >> 2) & 1) << 2) | (i >> 1) << 3;
                } else {
                    x |= i << 3;
                }
                let u = (x + corner[0]).wrapping_sub(start & 65535) & 2047;
                let v = (y + corner[1]).wrapping_sub(start >> 16) & 2047;
                let n = (v * (size & 65535) + u).wrapping_sub(before);
                if u >= size & 65535 || v >= size >> 16 || n >= count {
                    continue;
                }
                let (source, shift) = (data + ((n * bits) >> 5), (n * bits) & 31);
                let mut value = self.word(source) >> shift;
                if shift + bits > 32 {
                    value |= self.word(source + 1) << (32 - shift);
                }
                let to = first + i * (32 / pixels);
                *word = *word & !(pixel_mask << to) | (value & pixel_mask) << to;
            }
        }
    }

    fn draw(&mut self, [first, count, ..]: [u32; 4]) {
        for i in 0..count {
            let record: [u32; 42] = core::array::from_fn(|n| self.word(first + 42 * i + n as u32));
            // Put the copies that it samples in the places of their pages.
            let mut places = Vec::new();
            let pages = self.raster.record_pages(&record);
            let copy = |page: usize| match record[41] {
                0 => page * PAGE,
                map => self.word(map + page as u32) as usize * 4,
            };
            let mut texture = pages.texture;
            texture.remove(pages.high);
            for page in texture.iter().filter(|&page| copy(page) != page * PAGE) {
                places.push((page, self.buffer[copy(page)..][..PAGE].to_vec()));
            }
            // These stay, because the draw also has its depth there. It
            // samples only the high bits, which it keeps, and perhaps a
            // palette in blocks without depth.
            for page in pages.high.iter() {
                assert_ne!(copy(page), page * PAGE, "samples depth that it writes");
                let palette = pages.texture.iter().any(|p| p == page);
                let sampled = |bytes: &[u8]| -> Vec<u8> {
                    let [skip, step] = if palette { [0, 1] } else { [3, 4] };
                    bytes.iter().skip(skip).step_by(step).copied().collect()
                };
                let place = &self.memory()[Self::page(page)];
                let copy = &self.buffer[copy(page)..][..PAGE];
                assert!(sampled(copy) == sampled(place), "the copy of page {page}");
            }
            let mut swap = |raster: &mut Raster| {
                for (page, bytes) in &mut places {
                    raster.vram.as_mut_slice()[Self::page(*page)].swap_with_slice(bytes);
                }
            };
            let written = core::mem::take(&mut self.raster.dirty.0);
            swap(&mut self.raster);
            self.raster.replay_record(&record);
            swap(&mut self.raster);
            for (page, _) in &places {
                let changed = self.raster.dirty.0[page / 64] >> (page % 64) & 1 != 0;
                assert!(!changed, "a draw into a page that it samples in a copy");
            }
            for (all, written) in self.raster.dirty.0.iter_mut().zip(written) {
                *all |= written;
            }
        }
    }

    fn page(page: usize) -> Range<usize> {
        page * PAGE..(page + 1) * PAGE
    }
}

impl GsBackend for SoftGpu {
    fn residency(&self) -> GsResidency {
        self.residency
    }

    fn resolve_gs(
        &mut self,
        vram: &mut [u8],
        dirty: &mut [u64; 8],
        gpu_unmirrored: &mut [u64; 8],
        batch: &mut Batch,
        need_pages: [u64; 8],
    ) -> bool {
        if self.lost {
            return false;
        }
        self.submit(vram, dirty, batch);
        self.mark(batch, gpu_unmirrored);
        batch.clear();
        let pages = match self.residency {
            GsResidency::OnContextDestroy => need_pages,
            GsResidency::BeforeFrontend => [u64::MAX; 8],
        };
        self.copied_pages += copy_dirty_pages(self.memory(), vram, gpu_unmirrored, pages) / PAGE;
        true
    }
}

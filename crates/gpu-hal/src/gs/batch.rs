//! Ordered draws for a single, non-aliasing framebuffer.
//! Keep the commands until a guest read, transfer or state capture needs
//! CPU pixels. A replacement context can rebuild VRAM without the old GPU.
use super::footprint::{BANDS, DrawPages, Pages};
use super::{Raster, Surface, Vertex};
use core::ops::Range;

const PASS_CAPACITY: usize = 4096;
const CAPACITY: usize = 16384;
/// Raw 64-bit IMAGE words. One submission can replace all of local memory.
const IMAGE_CAPACITY: usize = (4 << 20) / 8;
const TRANSFER_CAPACITY: usize = 4096;
/// Blocks that the transfers of one submission cover and that it keeps. The
/// device counts them in 15 bits.
const BLOCK_CAPACITY: usize = 32767;
/// A pass writes blocks and then draws. Each of the two is one dispatch, with
/// the word address of its first record, their count, packed origin and packed
/// grid. Bit 14 of the grid width marks a 16-bit color or depth target. Bit 15
/// marks a dispatch that writes blocks, which has the address and count of its
/// entries and the address of the transfers.
pub(crate) const PASSES: usize = 64;
/// 32-bit words per 256-byte block, the unit of GS base pointers.
const BLOCK_WORDS: usize = 64;
const BLOCK_COUNT: usize = (4 << 20) / 4 / BLOCK_WORDS;
// The first word of an entry in `Batch::blocks` has the block, these flags and
// the index of a transfer. The second has the block's first column and row in
// the transfer's surface, in units of eight. Its high half is the next entry
// for the same block, counted from the first of the dispatch.
/// An earlier entry leads to this one.
const FOLLOWS: u32 = 1 << 14;
/// Copy the block to the slot that takes the place of the transfer.
const KEEP: u32 = 1 << 15;
const WORDS: usize = 42;
pub(super) const RECORD_BYTES: usize = WORDS * 4;
const PAGE: usize = 8192;
/// The word address of every page.
const MAP_BYTES: usize = 512 * 4;
const HISTORY: usize = 256;
const MAP_CAPACITY: usize = 256;
const TRANSFER_WORDS: usize = 8;
// Only the device writes the start of its buffer: local memory, then one bit
// per primitive of the current pass in each 16x16 tile, then the pages that
// the pass keeps.
const BINS: usize = 4 << 20;
const SLOTS: usize = BINS + 128 * 128 * (PASS_CAPACITY / 8);
const SLOT_COUNT: usize = 512;
const REGION: usize = SLOTS + SLOT_COUNT * PAGE;
/// Submissions that can be on the device while the host writes the next one.
/// The host writes each into a region of its own.
pub(crate) const REGIONS: usize = 2;
// Offsets in a region. It starts with new contents for pages of local memory,
// which the device copies before the first pass.
const RECORDS: usize = 4 << 20;
const MAPS: usize = RECORDS + CAPACITY * RECORD_BYTES;
const SAVED: usize = MAPS + MAP_CAPACITY * MAP_BYTES;
const IMAGES: usize = SAVED + HISTORY * PAGE;
const TRANSFERS: usize = IMAGES + IMAGE_CAPACITY * 8;
const BLOCKS: usize = TRANSFERS + TRANSFER_CAPACITY * TRANSFER_WORDS * 4;
const REGION_BYTES: usize = BLOCKS + (BLOCK_CAPACITY + 1) * 8;
pub const GS_BUFFER_SIZE: usize = REGION + REGIONS * REGION_BYTES;
/// Lanes in the draw kernel where the device can run them, one per pixel of a
/// 16 x 16 tile. The kernel's default is 64.
pub const GS_DRAW_LANES: u32 = 256;

/// The products of a triangle's edges fit in 32 bits: its coordinates fit in
/// 16 and their differences in 15. Twice its area is then below 2^30.
pub(super) fn near(corners: &[Vertex]) -> bool {
    let axis = |at: fn(&Vertex) -> i32| {
        let (mut low, mut high) = (i32::MAX, i32::MIN);
        for corner in corners {
            (low, high) = (low.min(at(corner)), high.max(at(corner)));
        }
        low >= -32768 && high <= 32767 && high - low <= 32767
    };
    axis(|v| v.x) && axis(|v| v.y)
}

#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
pub(crate) fn copy_dirty_pages(
    src_vram: &[u8],
    dst_vram: &mut [u8],
    gpu_unmirrored: &mut [u64; 8],
    need_pages: [u64; 8],
) -> usize {
    let mut bytes = 0;
    let mut start = None;
    for page in 0..=512 {
        let take = page < 512 && {
            let w = page / 64;
            let b = 1u64 << (page % 64);
            let hit = (gpu_unmirrored[w] & need_pages[w] & b) != 0;
            if hit {
                gpu_unmirrored[w] &= !b;
            }
            hit
        };
        if take {
            start.get_or_insert(page * PAGE);
        } else if let Some(offset) = start.take() {
            let end = page * PAGE;
            dst_vram[offset..end].copy_from_slice(&src_vram[offset..end]);
            bytes += end - offset;
        }
    }
    bytes
}

/// Where a HOST -> LOCAL transfer goes.
#[derive(Clone, Copy)]
struct Target {
    dst: Surface,
    start: [usize; 2],
    size: [usize; 2],
}

impl Target {
    /// Every pixel has its own address. If two share one, the order of the
    /// writes matters, and the device does not keep it. The size is not zero.
    fn distinct(self) -> bool {
        let (bw, bh) = self.dst.block();
        let (pw, ph) = self.dst.page();
        // Coordinates wrap at 2048. Return how many pages the rectangle
        // spans, unless its two ends meet in the same block.
        let span = |i: usize, block: usize, page: usize| {
            let (first, last) = (self.start[i], self.start[i] + self.size[i] - 1);
            if last / block - first / block >= 2048 / block {
                None
            } else if last > 2047 {
                Some(2048 / page - 1)
            } else {
                Some(last / page - first / page)
            }
        };
        let (Some(across), Some(down)) = (span(0, bw, pw), span(1, bh, ph)) else {
            return false;
        };
        self.dst.distinct(across, down)
    }

    /// Corners of the blocks from pixel row `from` on, in transfer order.
    fn blocks(self, from: usize) -> impl ExactSizeIterator<Item = (usize, usize)> + Clone {
        let (bw, bh) = self.dst.block();
        let left = self.start[0] / bw;
        let top = (self.start[1] + from) / bh;
        let across = (self.start[0] + self.size[0] - 1) / bw - left + 1;
        let down = (self.start[1] + self.size[1] - 1) / bh - top + 1;
        (0..across * down).map(move |i| {
            (
                ((left + i % across) * bw) & 2047,
                ((top + i / across) * bh) & 2047,
            )
        })
    }
}

/// A HOST -> LOCAL transfer that the device writes, or the rest of one that a
/// draw or a flush interrupted. Its IMAGE words end where the next one's start.
#[derive(Clone, Copy)]
struct Transfer {
    target: Target,
    /// Its first IMAGE word, and the pixels of the rectangle before it.
    word: usize,
    pixel: usize,
    /// Records of the batch before it.
    record: usize,
}

impl Transfer {
    /// Bits per pixel, pixels per 32-bit word, the position of the first and
    /// whether the block has the column layout of PSMT8 and PSMT4.
    fn layout(&self) -> [u32; 4] {
        match self.target.dst.format {
            19 => [8, 4, 0, 1],
            20 => [4, 8, 0, 1],
            27 => [8, 1, 24, 0],
            36 => [4, 1, 24, 0],
            44 => [4, 1, 28, 0],
            _ => {
                let bits = self.target.dst.bits() as u32;
                [bits, 32 / bits, 0, 0]
            }
        }
    }

    /// Pixels that `words` IMAGE words complete.
    fn pixels(&self, words: usize) -> usize {
        let [w, h] = self.target.size;
        (words * 64 / self.target.dst.bits()).min(w * h - self.pixel)
    }

    /// The descriptor in ps2_gs_upload.comp. IMAGE data starts at `images`.
    fn descriptor(&self, images: usize, words: usize) -> [u32; TRANSFER_WORDS] {
        let pack = |[x, y]: [usize; 2]| (x | y << 16) as u32;
        let [bits, pixels, shift, columns] = self.layout();
        [
            (images / 4 + 2 * self.word) as u32,
            self.pixel as u32,
            self.pixels(words) as u32,
            pack(self.target.start),
            pack(self.target.size),
            bits | pixels << 8 | shift << 16 | columns << 24,
            0,
            0,
        ]
    }
}

/// A page that a pass copies to a slot before it draws. The records of the
/// pass before `record` sample the copy.
struct Kept {
    record: usize,
    page: usize,
    slot: usize,
}
/// Every record of the pass.
const ALL: usize = usize::MAX;

/// The memory that the draws of a pass use.
#[derive(Default)]
struct Used {
    color: Pages,
    depth: Pages,
    /// Pages that draws sample in place.
    texture: Pages,
    /// Pages that draws sample in a copy because they also write depth there.
    high: Pages,
    zbase: Option<u32>,
    slots: usize,
    /// The last column and row of any draw.
    last: [usize; 2],
}

pub struct Batch {
    records: Vec<[u32; WORDS]>,
    // Transfers that the device writes. Their IMAGE words stay as the guest
    // sent them. `blocks` lists in guest order what a pass does to 256-byte
    // blocks before it draws.
    image: Vec<u64>,
    transfers: Vec<Transfer>,
    blocks: Vec<[u32; 2]>,
    kept: Vec<Kept>,
    // The CPU also overwrites sampled pages, before the first pass can run.
    // Each time it saves just the pages that would be lost. The boundary is
    // the first record that sees the replacement data.
    versions: Vec<(usize, usize)>,
    saved: Vec<u8>,
    /// Maps that the records can need. See `PageMap`.
    maps: usize,
    /// Pages that draws read in local memory.
    live: Pages,
    /// Depth buffers of all passes, even if no draw writes them.
    depth: Pages,
    pub(super) transfer_checked: bool,
    pub(super) gpu_transfer: bool,
    #[cfg(feature = "ps2-metrics")]
    pub(super) samples: u64,
    #[cfg(feature = "ps2-metrics")]
    pub(super) staged_bytes: core::cell::Cell<u64>,
    base: u64,
    base_uploads: u64,
    /// The first of `records`, `blocks` and `kept` in each pass.
    starts: [[usize; 3]; PASSES],
    pass: usize,
    targets: Pages,
    used: Used,
}
impl Default for Batch {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            image: Vec::new(),
            transfers: Vec::new(),
            blocks: Vec::new(),
            kept: Vec::new(),
            versions: Vec::new(),
            saved: Vec::new(),
            maps: 0,
            live: Pages::default(),
            depth: Pages::default(),
            transfer_checked: false,
            gpu_transfer: false,
            #[cfg(feature = "ps2-metrics")]
            samples: 0,
            #[cfg(feature = "ps2-metrics")]
            staged_bytes: Default::default(),
            base: 0,
            base_uploads: 0,
            starts: [[0; 3]; PASSES],
            pass: 0,
            targets: Pages::default(),
            used: Used::default(),
        }
    }
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.blocks.is_empty()
    }

    /// IMAGE words of a queued transfer.
    fn image(&self, transfer: usize) -> &[u64] {
        let end = self
            .transfers
            .get(transfer + 1)
            .map_or(self.image.len(), |next| next.word);
        &self.image[self.transfers[transfer].word..end]
    }

    #[cfg(test)]
    pub(super) fn records(&self) -> &[[u32; WORDS]] {
        &self.records
    }

    /// The first record of each pass so far.
    #[cfg(test)]
    pub(super) fn passes(&self) -> Vec<usize> {
        let starts = &self.starts[..=self.pass];
        starts.iter().map(|start| start[0]).collect()
    }

    /// Pages that the CPU saved, and those that a pass keeps.
    #[cfg(test)]
    pub(super) fn copies(&self) -> [usize; 2] {
        [self.versions.len(), self.kept.len()]
    }

    #[cfg(feature = "ps2-metrics")]
    pub(super) fn pending(&self) -> u64 {
        self.records.len() as u64
    }
    fn lengths(&self) -> [usize; 3] {
        [self.records.len(), self.blocks.len(), self.kept.len()]
    }
    /// Later commands run after everything recorded so far.
    fn next_pass(&mut self) {
        self.pass += 1;
        self.starts[self.pass] = self.lengths();
        self.used = Used::default();
    }
    /// The records, the block entries and the kept pages of a pass.
    fn parts(&self, pass: usize) -> [Range<usize>; 3] {
        let all = self.lengths();
        let end = self.starts[..=self.pass].get(pass + 1).unwrap_or(&all);
        core::array::from_fn(|i| self.starts[pass][i]..end[i])
    }
    /// Whether there is room to keep some pages and write some blocks.
    fn has_room(&self, pages: usize, blocks: usize) -> bool {
        self.blocks.len() + 32 * pages + blocks <= BLOCK_CAPACITY && self.maps + 2 <= MAP_CAPACITY
    }
    /// Copy pages before the pass draws, in the state that they have after the
    /// transfers so far. Records of the pass before `record` sample the copy.
    fn keep(&mut self, pages: Pages, record: usize) {
        if pages.is_empty() {
            return;
        }
        // One map for these records and one for the passes before.
        self.maps += 1 + usize::from(self.used.slots == 0);
        for page in pages.iter() {
            let slot = self.used.slots;
            self.used.slots += 1;
            self.kept.push(Kept { record, page, slot });
            let blocks = 32 * page as u32..32 * (page as u32 + 1);
            let entry = KEEP | (slot as u32) << 16;
            self.blocks.extend(blocks.map(|block| [block | entry, 0]));
        }
    }
    /// Count every page that the batch may write as newer on the device.
    pub(crate) fn mark(&self, gpu_unmirrored: &mut [u64; 8]) {
        for (unmirrored, &written) in gpu_unmirrored.iter_mut().zip(&self.targets.0) {
            *unmirrored |= written;
        }
    }
    pub fn clear(&mut self) {
        #[cfg(feature = "ps2-metrics")]
        {
            self.samples = 0;
        }
        self.base = self.base.wrapping_add(self.records.len() as u64);
        self.base_uploads = self.base_uploads.wrapping_add(self.blocks.len() as u64);
        self.records.clear();
        self.image.clear();
        self.transfers.clear();
        self.blocks.clear();
        self.kept.clear();
        self.versions.clear();
        self.saved.clear();
        self.maps = 0;
        self.live = Pages::default();
        self.depth = Pages::default();
        self.targets = Pages::default();
        self.pass = 0;
        self.starts = [[0; 3]; PASSES];
        self.transfer_checked = false;
        self.gpu_transfer = false;
        self.used = Used::default();
    }
}

#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
/// Where a record finds the pages that it samples: in local memory or in a
/// copy. The records of a submission are staged from the last to the first,
/// so each change applies to those before it.
struct PageMap {
    /// Word addresses in the order of the device's bytes.
    pages: [[u8; 4]; 512],
    /// Pages with a copy.
    moved: Pages,
    changed: bool,
    written: usize,
    /// Word address of the map that the device has last.
    pointer: u32,
}
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
impl PageMap {
    fn new() -> Self {
        Self {
            pages: core::array::from_fn(|page| Self::address(page * PAGE)),
            moved: Pages::EMPTY,
            changed: false,
            written: 0,
            pointer: 0,
        }
    }

    fn address(offset: usize) -> [u8; 4] {
        ((offset / 4) as u32).to_le_bytes()
    }

    /// Send lookups in a page to a byte offset.
    fn set(&mut self, page: usize, offset: usize) {
        let bit = 1 << (page % 64);
        self.pages[page] = Self::address(offset);
        self.moved.0[page / 64] &= !bit;
        if offset != page * PAGE {
            self.moved.0[page / 64] |= bit;
        }
        self.changed = true;
    }

    /// The map for a record that samples some groups of pages, in a region at
    /// `base`. Zero stands for one that moves none of them, which saves the
    /// record a lookup for each texel.
    fn pointer(&mut self, groups: u32, base: usize, copy: &mut impl FnMut(usize, &[u8])) -> u32 {
        if groups & self.moved.groups() == 0 {
            return 0;
        }
        if core::mem::take(&mut self.changed) {
            debug_assert!(self.written < MAP_CAPACITY);
            let offset = base + MAPS + self.written * MAP_BYTES;
            copy(offset, self.pages.as_flattened());
            self.pointer = (offset / 4) as u32;
            self.written += 1;
        }
        self.pointer
    }
}

#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
pub(crate) struct Submission {
    completed: u64,
    staged: u64,
    completed_uploads: u64,
    staged_uploads: u64,
    /// Where the staged work is, or the next one goes.
    region: usize,
    /// The dispatches of all passes.
    passes: [[u32; 4]; 2 * PASSES],
    count: usize,
    copies: [[u32; 3]; 256],
    copy_count: usize,
    /// The last entry for each block, as `chain` found it.
    last: Box<[u16; BLOCK_COUNT]>,
}
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
impl Default for Submission {
    fn default() -> Self {
        Self {
            completed: 0,
            staged: 0,
            completed_uploads: 0,
            staged_uploads: 0,
            region: 0,
            passes: [[0; 4]; 2 * PASSES],
            count: 0,
            copies: [[0; 3]; 256],
            copy_count: 0,
            last: Box::new([0; BLOCK_COUNT]),
        }
    }
}
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference"),
    test
))]
impl Submission {
    pub fn region(&self) -> usize {
        self.region
    }

    /// What the device runs, in this order: the copies of [source,
    /// destination, size] in bytes, which are disjoint, then the dispatches.
    pub fn work(&self) -> (&[[u32; 3]], &[[u32; 4]]) {
        (&self.copies[..self.copy_count], &self.passes[..self.count])
    }

    /// The staged work is on the device. The next one goes to the region that
    /// has waited longest.
    pub fn commit(&mut self) {
        self.completed = self.staged;
        self.completed_uploads = self.staged_uploads;
        self.region = (self.region + 1) % REGIONS;
        self.count = 0;
        self.copy_count = 0;
    }

    /// Records and blocks of the batch that the device already has.
    fn sent(&self, batch: &Batch, full: bool) -> (usize, usize) {
        if full {
            return (0, 0);
        }
        let sent = |completed: u64, base: u64| completed.saturating_sub(base) as usize;
        (
            sent(self.completed, batch.base).min(batch.records.len()),
            sent(self.completed_uploads, batch.base_uploads).min(batch.blocks.len()),
        )
    }

    /// Whether [`Self::stage_parts`] would send anything.
    pub fn is_due(&self, dirty: &[u64; 8], batch: &Batch, full: bool) -> bool {
        let all = (batch.records.len(), batch.blocks.len());
        full || *dirty != [0; 8] || self.sent(batch, false) != all
    }

    /// Run the staged copies on a buffer in host memory.
    #[cfg(any(test, feature = "ps2-debug"))]
    pub fn copy_pages(&self, buffer: &mut [u8]) {
        for &[from, to, size] in &self.copies[..self.copy_count] {
            let from = from as usize;
            buffer.copy_within(from..from + size as usize, to as usize);
        }
    }

    /// The staged dispatches, with the first record of each one that draws as
    /// an index into the staged records.
    #[cfg(test)]
    pub fn passes(&self) -> Vec<[u32; 4]> {
        let records = (REGION + self.region * REGION_BYTES + RECORDS) as u32 / 4;
        let mut passes = self.passes[..self.count].to_vec();
        for pass in passes.iter_mut().filter(|pass| pass[3] & 32768 == 0) {
            pass[0] = (pass[0] - records) / WORDS as u32;
        }
        passes
    }

    /// Tiles of the last dispatch, which draws.
    #[cfg(test)]
    pub fn grid(&self) -> [u32; 2] {
        let last = self.passes[..self.count].last();
        last.map_or([0; 2], |pass| [pass[3] & 16383, pass[3] >> 16])
    }

    // Only `Reference::debug_submission` stages a whole device outside tests.
    #[cfg(any(test, feature = "ps2-debug"))]
    pub fn stage(&mut self, gs: &mut super::Reference, full: bool, copy: impl FnMut(usize, &[u8])) {
        gs.finish();
        let r = gs.raster.as_mut().unwrap();
        self.stage_parts(r.vram.as_slice(), &mut r.dirty.0, &mut r.batch, full, copy);
    }

    /// Link the entries of a dispatch that share a block. One workgroup takes
    /// them all in guest order, so that the others can run in any order.
    fn chain(&mut self, blocks: &mut [[u32; 2]]) {
        for i in 0..blocks.len() {
            let block = blocks[i][0] as usize % BLOCK_COUNT;
            blocks[i][0] &= !FOLLOWS;
            blocks[i][1] &= 0xffff;
            // This may be left from another dispatch. Then the entry there
            // comes later or has another block, because an equal one before
            // this would have replaced it.
            let last = usize::from(self.last[block]);
            if last < i && blocks[last][0] as usize % BLOCK_COUNT == block {
                blocks[last][1] |= (i as u32) << 16;
                blocks[i][0] |= FOLLOWS;
            }
            self.last[block] = i as u16;
        }
    }

    /// Write the pages of local memory in `dirty` and the work that the
    /// device does not have yet to a region, which no submission may use.
    pub fn stage_parts(
        &mut self,
        vram: &[u8],
        dirty: &mut [u64; 8],
        batch: &mut Batch,
        full: bool,
        mut copy: impl FnMut(usize, &[u8]),
    ) {
        // IMAGE words that arrive later belong to another submission, even
        // when the owner keeps this batch.
        batch.transfer_checked = false;
        batch.gpu_transfer = false;
        let (first, first_block) = self.sent(batch, full);
        for pass in 0..=batch.pass {
            let [_, blocks, _] = batch.parts(pass);
            self.chain(
                &mut batch.blocks[blocks.start.max(first_block)..blocks.end.max(first_block)],
            );
        }
        let batch = &*batch;
        #[cfg(feature = "ps2-metrics")]
        let mut copy = |offset: usize, bytes: &[u8]| {
            let staged = &batch.staged_bytes;
            staged.set(staged.get() + bytes.len() as u64);
            copy(offset, bytes);
        };
        let base = REGION + self.region * REGION_BYTES;
        if full {
            dirty.fill(u64::MAX);
        }
        self.copy_count = 0;
        let mut start = None;
        for page in 0..=512 {
            if page < 512 && dirty[page / 64] & (1 << (page % 64)) != 0 {
                start.get_or_insert(page * PAGE);
            } else if let Some(offset) = start.take() {
                let size = page * PAGE - offset;
                copy(base + offset, &vram[offset..offset + size]);
                self.copies[self.copy_count] = [base + offset, offset, size].map(|v| v as u32);
                self.copy_count += 1;
            }
        }
        dirty.fill(0);
        self.staged = batch.base.wrapping_add(batch.records.len() as u64);
        self.staged_uploads = batch.base_uploads.wrapping_add(batch.blocks.len() as u64);
        self.count = 0;
        let blocks = &batch.blocks[first_block..];
        if first == batch.records.len() && blocks.is_empty() {
            return;
        }
        // Transfers keep their places in every region, so that a descriptor
        // or a block needs no new index when only some of them are unsent.
        if let Some(&[entry, _]) = blocks.iter().find(|entry| entry[0] & KEEP == 0) {
            let transfer = (entry >> 16) as usize;
            let word = batch.transfers[transfer].word;
            let image = &batch.image[word..];
            #[cfg(target_endian = "little")]
            // SAFETY: The type has no padding, and this host already stores
            // it in the buffer's little-endian order.
            copy(base + IMAGES + 8 * word, unsafe {
                core::slice::from_raw_parts(image.as_ptr().cast(), 8 * image.len())
            });
            #[cfg(target_endian = "big")]
            for (i, v) in image.iter().enumerate() {
                copy(base + IMAGES + 8 * (word + i), &v.to_le_bytes());
            }
            for (i, t) in batch.transfers.iter().enumerate().skip(transfer) {
                let words = t.descriptor(base + IMAGES, batch.image(i).len());
                let words = words.map(u32::to_le_bytes);
                copy(
                    base + TRANSFERS + 4 * TRANSFER_WORDS * i,
                    words.as_flattened(),
                );
            }
        }
        if !blocks.is_empty() {
            #[cfg(target_endian = "little")]
            // SAFETY: As above.
            copy(base + BLOCKS + 8 * first_block, unsafe {
                core::slice::from_raw_parts(blocks.as_ptr().cast(), 8 * blocks.len())
            });
            #[cfg(target_endian = "big")]
            for (i, v) in blocks.as_flattened().iter().enumerate() {
                copy(base + BLOCKS + 8 * first_block + 4 * i, &v.to_le_bytes());
            }
        }

        let bytes = |word: &[u32; WORDS]| {
            let mut bytes = [0; RECORD_BYTES];
            for (dst, w) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(word) {
                *dst = w.to_le_bytes();
            }
            bytes
        };
        let mut map = PageMap::new();
        let mut version = batch.versions.len();
        for pass in (0..=batch.pass).rev() {
            let [records, _, kept] = batch.parts(pass);
            let kept = &batch.kept[kept];
            let slot = |k: &Kept| SLOTS + k.slot * PAGE;
            for k in kept.iter().filter(|k| k.record == ALL) {
                map.set(k.page, slot(k));
            }
            let mut replaced = kept.iter().rev().filter(|k| k.record != ALL).peekable();
            for i in (records.start.max(first)..records.end).rev() {
                while let Some(k) = replaced.next_if(|k| k.record > i) {
                    map.set(k.page, slot(k));
                }
                while version > 0 && batch.versions[version - 1].0 > i {
                    version -= 1;
                    let offset = base + SAVED + version * PAGE;
                    copy(offset, &batch.saved[version * PAGE..(version + 1) * PAGE]);
                    map.set(batch.versions[version].1, offset);
                }
                let mut record = batch.records[i];
                record[41] = map.pointer(record[41], base, &mut copy);
                copy(base + RECORDS + RECORD_BYTES * (i - first), &bytes(&record));
            }
            // The passes before have these pages in place, unless the CPU
            // has replaced them as well.
            for k in kept {
                if map.pages[k.page] == PageMap::address(slot(k)) {
                    map.set(k.page, k.page * PAGE);
                }
            }
        }
        // A retry can begin inside a pass. Recompute bounds only from
        // unsent commands and rebase their indices to this submission.
        for pass in 0..=batch.pass {
            let [records, blocks, _] = batch.parts(pass);
            let begin = blocks.start.max(first_block);
            if blocks.end > begin {
                let count = (blocks.end - begin) as u32;
                self.passes[self.count] = [
                    ((base + BLOCKS) / 4 + 2 * begin) as u32,
                    count,
                    ((base + TRANSFERS) / 4) as u32,
                    32768 | count | 1 << 16,
                ];
                self.count += 1;
            }
            let (begin, end) = (records.start.max(first), records.end);
            if end <= begin {
                continue;
            }
            debug_assert!(end - begin <= PASS_CAPACITY);
            let mut lo = [2048; 2];
            let mut hi = [0; 2];
            let mut paired = false;
            for record in &batch.records[begin..end] {
                for axis in 0..2 {
                    let shift = 16 * axis;
                    lo[axis] = lo[axis].min((record[0] >> shift) & 65535);
                    hi[axis] = hi[axis].max((record[1] >> shift) & 65535);
                }
                // A 16-bit color or depth word holds the pixels at X and X + 8.
                paired |= matches!(record[2] >> 24 & 15, 2 | 10)
                    || record[4] & 65536 != 0 && matches!(record[15] >> 11 & 15, 2 | 10);
            }
            // The same invocation must own both halves of a 16-bit word.
            lo[0] &= !15;
            let grid: [u32; 2] = core::array::from_fn(|i| (hi[i] - lo[i]).div_ceil(16));
            self.passes[self.count] = [
                ((base + RECORDS) / 4 + WORDS * (begin - first)) as u32,
                (end - begin) as u32,
                lo[0] | lo[1] << 16,
                grid[0] | u32::from(paired) << 14 | grid[1] << 16,
            ];
            self.count += 1;
        }
    }
}

/// Reasons a draw stays on the CPU, counted in `Activity::rejected`.
pub const CPU_ONLY: usize = 0;
pub const ANTIALIAS: usize = 1;
pub const TARGET_FORMAT: usize = 2;
pub const NON_FINITE: usize = 3;
pub const TARGET_WRAP: usize = 4;
pub const DEPTH_ALIAS: usize = 5;
pub const FEEDBACK: usize = 6;
#[cfg(feature = "ps2-metrics")]
pub const REJECT_REASONS: usize = 7;

macro_rules! reject {
    ($raster:ident, $reason:expr) => {{
        #[cfg(feature = "ps2-metrics")]
        {
            $raster.activity.rejected[$reason] += 1;
        }
        #[cfg(not(feature = "ps2-metrics"))]
        let _: usize = $reason;
        return false;
    }};
}

impl Raster {
    pub(super) fn transfer_footprint(&self, dst: bool) -> Pages {
        let size = self.regs[0x52];
        let width = size as usize & 4095;
        let height = (size >> 32) as usize & 4095;
        if width == 0 || height == 0 {
            return Pages::EMPTY;
        }
        let shift = if dst { 32 } else { 0 };
        let pos = self.regs[0x51] >> shift;
        let x = pos as usize & 2047;
        let y = (pos >> 16) as usize & 2047;
        let span = |a, n| {
            if a + n > 2048 {
                (0, 2047)
            } else {
                (a, a + n - 1)
            }
        };
        let (x, right) = span(x, width);
        let (y, bottom) = span(y, height);
        let surface = Surface::transfer(self.regs[0x50] >> shift);
        Pages::rect(surface, [(x, right), (y, bottom)])
    }

    fn upload_target(&self) -> Target {
        let (pos, size) = (self.regs[0x51] >> 32, self.regs[0x52]);
        Target {
            dst: Surface::transfer(self.regs[0x50] >> 32),
            start: [pos as usize & 2047, (pos >> 16) as usize & 2047],
            size: [size as usize & 4095, (size >> 32) as usize & 4095],
        }
    }

    fn can_queue_gpu_upload(&self, dst_pages: Pages) -> bool {
        self.backend.is_some()
            && self.batch.image.capacity() != 0
            // A pixel may already have half of its bits.
            && self.held == 0
            // Without pending GPU work on these pages the CPU path needs no sync.
            && (dst_pages.intersects(self.batch.targets)
                || dst_pages.intersects(Pages(self.gpu_unmirrored))
                || dst_pages.intersects(self.batch.live))
    }

    /// Queue the transfer from the cursor on, with no IMAGE words yet. It
    /// runs before all draws of its pass. Those that the pass already has
    /// must not write to its pages, and sample a copy of them.
    fn open_gpu_upload(&mut self, target: Target, dst_pages: Pages) {
        let [w, h] = target.size;
        let pixel = self.cursor;
        let blocks = target.blocks(pixel / w);
        let words = ((w * h - pixel) * target.dst.bits()).div_ceil(64);
        let batch = &self.batch;
        let sampled = dst_pages.common(batch.used.texture).count();
        // Reserve room for all of it, so that no word has to check.
        if batch.image.len() + words > IMAGE_CAPACITY
            || batch.transfers.len() == TRANSFER_CAPACITY
            || !batch.has_room(sampled, blocks.len())
        {
            self.flush_batch();
        }
        let used = &self.batch.used;
        if dst_pages.intersects(used.color)
            || dst_pages.intersects(used.depth)
            || used.slots + sampled > SLOT_COUNT
        {
            self.end_pass();
        }
        let batch = &mut self.batch;
        let sampled = dst_pages.common(batch.used.texture);
        batch.keep(sampled, batch.records.len());
        batch.used.texture.remove(sampled);
        let transfer = (batch.transfers.len() as u32) << 16;
        batch.blocks.extend(blocks.map(|(x, y)| {
            let block = target.dst.address(x, y).0 / BLOCK_WORDS;
            [block as u32 | transfer, ((x / 8) | ((y / 8) << 8)) as u32]
        }));
        batch.transfers.push(Transfer {
            target,
            word: batch.image.len(),
            pixel,
            record: batch.records.len(),
        });
        batch.targets.insert(dst_pages);
        batch.live.remove(dst_pages);
        batch.gpu_transfer = true;
        batch.transfer_checked = true;
    }

    /// Queue words of the open transfer and move the cursor as if their
    /// pixels had been written. Return the words past the rectangle's end.
    pub(super) fn upload_gpu<'a>(&mut self, words: &'a [[u8; 8]]) -> &'a [[u8; 8]] {
        let left = self.pixels_left();
        let bits = Surface::transfer(self.regs[0x50] >> 32).bits();
        // The bits of a split pixel have already arrived.
        let missing = (left * bits).saturating_sub(self.held);
        let count = words.len().min(missing.div_ceil(64));
        let (words, rest) = words.split_at(count);
        let Some(&last) = words.last() else {
            return rest;
        };
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.gpu_upload_words += count as u64;
        }
        let words = words.iter().map(|&v| u64::from_le_bytes(v));
        self.batch.image.extend(words);
        let held = self.held + 64 * count;
        let pixels = (held / bits).min(left);
        self.cursor += pixels;
        self.held = held - pixels * bits;
        self.pack = 0;
        if self.held >= bits {
            self.held = 0; // The rectangle is complete.
        } else if self.held != 0 {
            self.pack = u128::from(u64::from_le_bytes(last) >> (64 - self.held));
        }
        rest
    }

    /// Write the pixels of a queued transfer on the CPU.
    fn replay_transfer(&mut self, t: &Transfer, image: &[u64]) {
        let Target { dst, start, size } = t.target;
        let bits = dst.bits();
        for i in 0..t.pixels(image.len()) {
            let n = t.pixel + i;
            let x = (start[0] + n % size[0]) & 2047;
            let y = (start[1] + n / size[0]) & 2047;
            let (at, shift) = (i * bits / 64, i * bits % 64);
            let next = image.get(at + 1).map_or(0, |&w| u128::from(w));
            let pair = u128::from(image[at]) | next << 64;
            self.raw_write(dst, x, y, (pair >> shift) as u32);
        }
    }

    pub(super) fn prepare_transfer(&mut self, blit: bool) {
        if self.batch.transfer_checked {
            return;
        }
        // No queued work and no device-only data can alias the transfer.
        // A queued draw or a change to BITBLTBUF, TRXPOS, TRXREG or
        // TRXDIR invalidates this decision before the next IMAGE word.
        if self.backend.is_none() && self.batch.is_empty() {
            self.batch.gpu_transfer = false;
            self.batch.transfer_checked = true;
            return;
        }
        let dst = self.transfer_footprint(true);
        if dst.is_empty() {
            return;
        }
        if !blit && self.can_queue_gpu_upload(dst) {
            let target = self.upload_target();
            if target.distinct() {
                self.open_gpu_upload(target, dst);
                return;
            }
            #[cfg(feature = "ps2-metrics")]
            {
                self.activity.aliased_uploads += 1;
            }
        }
        self.batch.gpu_transfer = false;
        let src = if blit {
            self.transfer_footprint(false)
        } else {
            Pages::EMPTY
        };
        let mut needed = dst;
        needed.insert(src);
        // Pending draws use a depth buffer in place even if they only read it.
        let target = needed.intersects(self.batch.targets) || dst.intersects(self.batch.depth);
        if self.backend.is_some() {
            let unmirrored = needed.intersects(Pages(self.gpu_unmirrored));
            if target || unmirrored {
                self.sync_for_cpu(src, dst);
            }
            if self.batch.is_empty() {
                self.batch.transfer_checked = true;
                return;
            }
        } else if target {
            self.checkpoint();
            return;
        }
        // Disjoint writes go straight to the dirty-page staging path.
        // A changed texture must retain its pre-upload value for all
        // pending consumers, including CPU replay after context loss.
        let sampled = dst.common(self.batch.live);
        let batch = &self.batch;
        if batch.versions.len() + sampled.count() > HISTORY || batch.maps == MAP_CAPACITY {
            self.flush_batch();
        } else if !sampled.is_empty() {
            let batch = &mut self.batch;
            batch.maps += 1;
            for page in sampled.iter() {
                batch.versions.push((batch.records.len(), page));
                batch
                    .saved
                    .extend_from_slice(&self.vram.as_slice()[page * PAGE..(page + 1) * PAGE]);
            }
            batch.live.remove(sampled);
            batch.used.texture.remove(sampled);
        }
        self.batch.transfer_checked = true;
    }

    /// PSMCT32 copies with an in-bounds, increasing texture footprint.
    /// Word 15 selects integer texel strides (0), fixed-point nearest (1)
    /// or fixed-point bilinear (2). Scaled copies retain the full UV delta
    /// so clipped draws can divide once using the original sprite extent.
    pub(super) fn sprite_copy(&self, a: Vertex, b: Vertex) -> Option<[u32; 5]> {
        let prim = self.prim();
        let ctx = (prim >> 9) as usize & 1;
        let frame = self.regs[0x4c + ctx];
        let test = self.regs[0x47 + ctx];
        let tex = self.regs[6 + ctx];
        let src = Surface::texture(tex);
        if self.uses_lod(ctx)
            || prim & (7 | 16 | 32 | 128 | 256) != 6 | 16 | 256
            || (a.x | a.y | b.x | b.y) & 15 != 0
            || !matches!(Surface::frame(frame).format, 0 | 1 | 2 | 10)
            || src.format != 0
            || src.base & 31 != 0
            || self.regs[0x22] & 2 != 0
            || test & 0x4000 != 0
            || test & 1 != 0 && test & 15 != 3
            || test & 65536 != 0 && (test >> 17 & 3 != 1 || self.regs[0x4e + ctx] >> 32 & 1 == 0)
        {
            return None;
        }
        let mask = match tex >> 34 & 7 {
            0 if b.rgba & 0xffffff == 0x808080 => 0xffffff,
            1 if b.rgba == 0x80808080 => u32::MAX,
            2 => 0xffffff,
            3 => u32::MAX,
            _ => return None,
        };
        let linear = self.linear_filter(ctx);
        let mut scaled = false;
        let mut origin = 0;
        let mut stride = 0;
        let mut fixed = 0;
        let mut extent = 0;
        for (i, span) in [b.x - a.x, b.y - a.y].into_iter().enumerate() {
            let start = i32::from(a.uv[i]) - if linear { 8 } else { 0 };
            let delta = i32::from(b.uv[i]) - i32::from(a.uv[i]);
            if span <= 0 || start < 0 || delta < 0 {
                return None;
            }
            scaled |= delta % span != 0 || linear && start & 15 != 0;
            let pixels = span / 16;
            let last = start + (pixels - 1) * delta / pixels;
            let end = (last + if linear { 15 } else { 0 }) >> 4;
            let clamp = self.regs[8 + ctx];
            let (min, max) = match clamp >> (2 * i) & 3 {
                0 | 1 => (0, (1 << (tex >> (26 + 4 * i) & 15)) - 1),
                2 => (
                    (clamp >> (4 + 20 * i)) as i32 & 1023,
                    (clamp >> (14 + 20 * i)) as i32 & 1023,
                ),
                _ => return None,
            };
            if start >> 4 < min || end > max {
                return None;
            }
            if i == 0 && end as usize >= src.width * 64
                || i == 1 && src.base / 32 + (end as usize / 32 + 1) * src.width > 512
            {
                return None;
            }
            origin |= (start as u32 >> 4) << (16 * i);
            stride |= ((delta / span) as u32) << (16 * i);
            fixed |= (start as u32) << (16 * i);
            extent |= (delta as u32) << (16 * i);
        }
        if scaled {
            Some([tex as u32, fixed, extent, mask, 1 + u32::from(linear)])
        } else {
            Some([tex as u32, origin, stride, mask, 0])
        }
    }

    /// Enable the bounded GPU command stream. Allocation failure leaves
    /// the CPU renderer usable with the existing scanout backend.
    pub fn enable_compute(&mut self) {
        if self.batch.records.capacity() == 0 {
            // No allocations on the rendering thread after setup.
            if self.batch.saved.try_reserve_exact(PAGE * HISTORY).is_ok()
                && self.batch.versions.try_reserve_exact(HISTORY).is_ok()
                && self
                    .batch
                    .transfers
                    .try_reserve_exact(TRANSFER_CAPACITY)
                    .is_ok()
                && self.batch.blocks.try_reserve_exact(BLOCK_CAPACITY).is_ok()
                && self
                    .batch
                    .kept
                    .try_reserve_exact(BLOCK_CAPACITY / 32)
                    .is_ok()
                && self.batch.image.try_reserve_exact(IMAGE_CAPACITY).is_ok()
            {
                let _ = self.batch.records.try_reserve_exact(CAPACITY);
            }
        }
    }

    pub(super) fn defer(&mut self, kind: u64, v: [Vertex; 3]) -> bool {
        #[cfg(feature = "ps2-metrics")]
        let samples = if self.batch.records.capacity() != 0 {
            let samples = self.coverage(kind, v);
            self.activity.covered += samples;
            samples
        } else {
            0
        };
        if self.batch.records.capacity() == 0 || !matches!(kind, 0..=6) {
            reject!(self, CPU_ONLY);
        }
        let prim = self.prim();
        let ctx = ((prim >> 9) & 1) as usize;
        let last = match kind {
            0 => 0,
            1 | 2 | 6 => 1,
            _ => 2,
        };
        if prim & 16 != 0 && self.uses_lod(ctx) {
            reject!(self, CPU_ONLY);
        }
        let verts = &v[..=last];
        // Other draws are resolved in guest order through the scalar pixel
        // pipeline. Never read a stale CPU page.
        let draw = self.draw(kind, verts);
        let (fb, depth, z_write) = (draw.color, draw.depth.is_some(), draw.z_write);
        let target = |s: Surface| s.is_target() && s.width != 0;
        // A triangle fringe extrapolates STQ. Each negative weight is
        // bounded by an edge width (16 * 65535) divided by at least
        // one unit of area. Keep enough headroom for binary32 conversion.
        let aa_triangle = kind >= 3 && self.aa1(kind);
        if aa_triangle
            && prim & (16 | 256) == 16
            && verts
                .iter()
                .any(|v| v.stq.iter().any(|x| x >> 23 & 255 > 227))
        {
            reject!(self, ANTIALIAS);
        }
        if !target(fb) || !draw.depth.is_none_or(target) {
            reject!(self, TARGET_FORMAT);
        }
        if draw.texture.is_some_and(|t| !t.finite) {
            reject!(self, NON_FINITE);
        }
        let Some(area @ [(left, right), (top, bottom)]) = self.pixels(kind, verts) else {
            return true;
        };
        // Pixels beyond the width of the buffer have the addresses of others
        // further down. One lane has to draw both, or two passes.
        let [x, y] = self.batch.used.last;
        let joins = draw.distinct([right.max(x), bottom.max(y)]);
        if !joins && !draw.distinct([right, bottom]) {
            reject!(self, TARGET_WRAP);
        }
        let whole = draw.footprint(area, false).pages();
        // A different Z mapping can send two screen coordinates to one
        // address, and a draw can sample its own target.
        let exact = whole.meet(z_write);
        let (ends, bands) = if !exact {
            ([bottom; BANDS], 1)
        } else if let Some(cuts) = draw.bands(area) {
            cuts
        } else if whole.color.intersects(whole.depth) {
            reject!(self, DEPTH_ALIAS);
        } else {
            reject!(self, FEEDBACK);
        };
        let copy = if prim & 16 != 0 {
            self.sprite_copy(v[0], v[1])
        } else {
            None
        };
        let gouraud =
            prim & 8 != 0 && matches!(kind, 1..=5) && verts.iter().any(|p| p.rgba != v[last].rgba);
        let frame = self.regs[0x4c + ctx];
        let zbuf = self.regs[0x4e + ctx];
        let zbase = zbuf as u32 & 511 | ((zbuf >> 24 & 15) as u32) << 11;
        let alpha = self.regs[0x42 + ctx];
        let flags = (prim as u32 & 2047 & !8)
            | (u32::from(gouraud) << 3)
            | (u32::from(depth) << 16)
            | (u32::from(copy.is_some()) << 17)
            | (u32::from(self.linear_filter(ctx)) << 18)
            | ((self.regs[0x45] as u32 & 1) << 19)
            | (u32::from(matches!(kind, 1..=5) && depth && verts.iter().any(|p| p.z != v[last].z))
                << 20)
            | ((self.regs[0x22] as u32 & 3) << 11)
            | ((self.regs[0x4a + ctx] as u32 & 1) << 13)
            | ((self.regs[0x49] as u32 & 1) << 14)
            | ((self.regs[0x46] as u32 & 1) << 15)
            | (u32::from(matches!(kind, 3..=5) && !aa_triangle && near(verts)) << 21);
        // 0..16 retain the flat/sprite prefix. 16..30 hold vertex
        // attributes, 30..41 the texture, fog and dither registers. 41 has
        // the sampled groups of pages until the record gets its page map.
        let mut record = [0; WORDS];
        record[..9].copy_from_slice(&[
            0, // The first and last pixel come with each band.
            0,
            frame as u32,
            (frame >> 32) as u32,
            flags,
            v[last].rgba,
            alpha as u32,
            (alpha >> 32) as u32,
            self.regs[0x47 + ctx] as u32,
        ]);
        let packed_verts = [v[0], v[1], if last < 2 { v[last] } else { v[2] }];
        record[38] = (self.regs[0x3d] as u32) & 0x00ff_ffff;
        for (n, p) in packed_verts[..=last.max(if matches!(kind, 1 | 2) { 2 } else { last })]
            .iter()
            .enumerate()
        {
            record[9 + n] = (p.x as u32 & 0xffff) | ((p.y as u32 & 0xffff) << 16);
            record[37] |= (((p.x as u32) >> 16) & 3) << (24 + 2 * n);
            record[38] |= (((p.y as u32) >> 16) & 3) << (24 + 2 * n);
            record[18 + n] = u32::from(p.uv[0]) | u32::from(p.uv[1]) << 16;
            record[21 + 3 * n..24 + 3 * n].copy_from_slice(&p.stq);
            record[37] |= u32::from(p.fog) << (8 * n);
        }
        record[16] = v[0].z;
        record[17] = v[1].z;
        for (at, reg) in [
            (30, self.regs[6 + ctx]),
            (32, self.regs[8 + ctx]),
            (34, self.regs[0x3b]),
            (39, self.regs[0x44]),
        ] {
            record[at] = reg as u32;
            record[at + 1] = (reg >> 32) as u32;
        }
        record[36] = self.regs[0x1c] as u32;
        if let Some(copy) = copy {
            record[11..16].copy_from_slice(&copy);
        } else {
            record[12] = v[0].rgba;
            record[13] = v[1].rgba;
            record[14] = v[last].z;
            record[15] = zbase | ((zbuf >> 24 & 1) as u32) << 9 | ((zbuf >> 32 & 1) as u32) << 10;
        }
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.queued += 1;
            self.batch.samples += samples;
        }
        if !joins {
            self.end_pass();
        }
        let mut top = top;
        for &end in &ends[..bands] {
            record[0] = (left | top << 16) as u32;
            record[1] = ((right + 1) | ((end + 1) << 16)) as u32;
            let pages = if exact {
                let band = [(left, right), (top, end)];
                draw.footprint(band, true).pages()
            } else {
                whole
            };
            record[41] = pages.texture.groups() | pages.high.groups();
            self.queue(&record, &pages, depth.then_some(zbase), z_write);
            top = end + 1;
        }
        true
    }

    /// Add a record to the pass, or to a new one if it depends on this one.
    /// Its own pixels are independent.
    fn queue(
        &mut self,
        record: &[u32; WORDS],
        pages: &DrawPages,
        zbase: Option<u32>,
        z_write: bool,
    ) {
        let &DrawPages {
            color,
            depth: z,
            texture,
            high,
        } = pages;
        let written = if z_write { z } else { Pages::EMPTY };
        if self.batch.records.len() == CAPACITY || !self.batch.has_room(high.count(), 0) {
            self.flush_batch();
        }
        let batch = &self.batch;
        let used = &batch.used;
        let first = batch.starts[batch.pass][0];
        // One lane draws all colors of a pixel, and compares and writes its
        // depth, in guest order. Every other use of a page that the pass
        // changes needs a pass of its own.
        if batch.records.len() - first == PASS_CAPACITY
            || used.slots + high.count() > SLOT_COUNT
            || batch.records.get(first).is_some_and(|r| r[2] != record[2])
            || zbase.is_some() && used.zbase.is_some() && used.zbase != zbase
            || color.intersects(used.depth)
            || z.intersects(used.color)
            || texture.intersects(used.color)
            || texture.intersects(used.depth)
            || used.texture.intersects(color)
            || used.texture.intersects(written)
        {
            self.end_pass();
        }
        let batch = &mut self.batch;
        // The pass writes only the low 24 bits of the words in `high`, and the
        // draw uses only the others. They are the same before all draws.
        let mut fresh = high;
        fresh.remove(batch.used.high);
        batch.keep(fresh, ALL);
        batch.targets.insert(color);
        batch.targets.insert(written);
        batch.depth.insert(z);
        batch.live.insert(texture);
        batch.live.insert(z);
        let used = &mut batch.used;
        used.color.insert(color);
        used.depth.insert(z);
        used.texture.insert(texture);
        used.high.insert(high);
        used.zbase = zbase.or(used.zbase);
        let [x, y] = [record[1] & 0xffff, record[1] >> 16].map(|end| end as usize - 1);
        used.last = [used.last[0].max(x), used.last[1].max(y)];
        batch.transfer_checked = false;
        batch.gpu_transfer = false;
        batch.records.push(*record);
    }

    /// Start another pass, in a new batch if this one has no more.
    fn end_pass(&mut self) {
        if self.batch.pass + 1 == PASSES {
            self.flush_batch();
        } else {
            self.batch.next_pass();
        }
    }

    pub(super) fn flush_batch(&mut self) {
        if !self.batch.is_empty() {
            self.resolve(Pages::EMPTY);
        }
    }

    /// Send the batch to the device and read back the pages in `need`. If
    /// there is no device or it fails, the CPU draws the batch and goes on
    /// without one.
    fn resolve(&mut self, need: Pages) {
        if let Some(backend) = &mut self.backend {
            // The CPU reads a page back before it writes there.
            debug_assert!(!Pages(self.dirty.0).intersects(Pages(self.gpu_unmirrored)));
            if backend.resolve_gs(
                self.vram.as_mut_slice(),
                &mut self.dirty.0,
                &mut self.gpu_unmirrored,
                &mut self.batch,
                need.0,
            ) {
                #[cfg(feature = "ps2-metrics")]
                {
                    self.activity.gpu_resolves += 1;
                }
                return;
            }
            self.backend = None;
        }
        self.checkpoint_software();
    }

    pub(super) fn sync_for_cpu(&mut self, read_pages: Pages, write_pages: Pages) {
        let mut all = read_pages;
        all.insert(write_pages);
        let batch = &self.batch;
        let pending = all.intersects(batch.targets) || write_pages.intersects(batch.live);
        let resolve = self.backend.is_none() || !batch.is_empty() && pending;
        if !resolve && !all.intersects(Pages(self.gpu_unmirrored)) {
            return;
        }
        if resolve {
            self.resolve(all);
        } else if let Some(backend) = &mut self.backend {
            // The batch can wait. Only the results of earlier ones are needed.
            let ok = backend.resolve_gs(
                self.vram.as_mut_slice(),
                &mut [0; 8],
                &mut self.gpu_unmirrored,
                &mut Batch::default(),
                all.0,
            );
            if !ok {
                self.backend = None;
                self.checkpoint_software();
            }
        }
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.readback_syncs += u64::from(self.backend.is_some());
        }
    }

    /// Resolve all pending GPU draws and synchronize every unmirrored GPU
    /// page into the CPU mirror. Used before software scanout, state saves,
    /// and controlled device teardown.
    pub fn checkpoint(&mut self) {
        self.sync_for_cpu(Pages::ALL, Pages::EMPTY);
    }

    /// Reconstruct the CPU mirror through the same primitive code as the
    /// software backend. Replay never changes the guest's vertex assembly.
    pub(super) fn checkpoint_software(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let registers = self.regs;
        #[cfg(feature = "ps2-metrics")]
        {
            self.activity.replayed += self.batch.records.len() as u64;
        }
        let mut batch = core::mem::take(&mut self.batch);
        // Undo the overwrites by the CPU, then swap them back at each draw
        // boundary. Saved pages never overlap a color or depth target.
        let swap = |gs: &mut Self, saved: &mut [u8], i: usize| {
            let page = batch.versions[i].1;
            saved[i * PAGE..(i + 1) * PAGE]
                .swap_with_slice(&mut gs.vram.as_mut_slice()[page * PAGE..(page + 1) * PAGE]);
        };
        for i in (0..batch.versions.len()).rev() {
            swap(self, &mut batch.saved, i);
        }
        let (mut version, mut transfer) = (0, 0);
        for index in 0..=batch.records.len() {
            // A transfer to a page that the CPU replaced before the same draw
            // came later. The other way around, the CPU waits for the device.
            while version < batch.versions.len() && batch.versions[version].0 == index {
                swap(self, &mut batch.saved, version);
                version += 1;
            }
            while let Some(t) = batch.transfers.get(transfer).filter(|t| t.record == index) {
                self.replay_transfer(t, batch.image(transfer));
                transfer += 1;
            }
            if let Some(r) = batch.records.get(index) {
                self.replay_record(r);
            }
        }
        self.regs = registers;
        batch.clear();
        self.batch = batch;
    }

    /// The pages that a record uses. This changes the registers.
    #[cfg(test)]
    pub(super) fn record_pages(&mut self, r: &[u32; WORDS]) -> DrawPages {
        let v = self.load_record(r);
        let kind = u64::from(r[4] & 7);
        let count = [1, 2, 2, 3, 3, 3, 2][kind as usize];
        let [first, end] = [r[0], r[1]].map(|v| [v & 65535, v >> 16].map(|v| v as usize));
        let area = [(first[0], end[0] - 1), (first[1], end[1] - 1)];
        self.draw(kind, &v[..count]).footprint(area, true).pages()
    }

    /// Draw a record on the CPU. This changes the registers.
    pub(super) fn replay_record(&mut self, r: &[u32; WORDS]) {
        let v = self.load_record(r);
        if r[4] & (1 << 17) != 0 {
            let range =
                |shift: u32| ((r[0] >> shift) & 65535) as i32..((r[1] >> shift) & 65535) as i32;
            self.copy_sprite(
                Surface::frame(self.regs[0x4c + (r[4] >> 9) as usize % 2]),
                v[0],
                v[1],
                range(0),
                range(16),
                r[11..16].try_into().unwrap(),
            );
        } else {
            self.primitive(u64::from(r[4] & 7), v);
        }
    }

    /// Set the registers to the state of a record and return its vertices.
    fn load_record(&mut self, r: &[u32; WORDS]) -> [Vertex; 3] {
        let flags = r[4];
        let prim = flags as u64 & 2047;
        let ctx = (prim >> 9) as usize & 1;
        self.regs[0] = prim;
        self.regs[0x1a] = 1;
        self.regs[0x22] = (flags as u64 >> 11) & 3;
        self.regs[0x4a + ctx] = (flags as u64 >> 13) & 1;
        self.regs[0x49] = (flags as u64 >> 14) & 1;
        self.regs[0x46] = (flags as u64 >> 15) & 1;
        let sc_end = r[1] - 0x10001;
        self.regs[0x40 + ctx] = (r[0] & 65535) as u64
            | ((sc_end & 65535) as u64) << 16
            | ((r[0] >> 16) as u64) << 32
            | ((sc_end >> 16) as u64) << 48;
        self.regs[0x4c + ctx] = r[2] as u64 | (r[3] as u64) << 32;
        self.regs[0x42 + ctx] = r[6] as u64 | (r[7] as u64) << 32;
        self.regs[0x47 + ctx] = r[8] as u64;
        self.regs[0x4e + ctx] = if flags & 65536 != 0 {
            u64::from(r[15] & 511)
                | (u64::from(r[15] >> 11 & 15) << 24)
                | (u64::from(r[15] >> 10 & 1) << 32)
        } else {
            1 << 32
        };
        let pair = |i: usize| u64::from(r[i]) | u64::from(r[i + 1]) << 32;
        self.regs[6 + ctx] = pair(30);
        self.regs[8 + ctx] = pair(32);
        // The record already resolved the filter. A fixed negative
        // bias uses this bit even when the original Q was small.
        self.regs[0x14 + ctx] = 1 | 1 << 43 | ((flags as u64 >> 13) & 32);
        self.regs[0x1c] = u64::from(r[36]);
        self.regs[0x3b] = pair(34);
        self.regs[0x3d] = u64::from(r[38] & 0x00ff_ffff);
        self.regs[0x44] = pair(39);
        self.regs[0x45] = u64::from(flags >> 19 & 1);
        core::array::from_fn(|n| {
            let lo = r[9 + n];
            let hx = (r[37] >> (24 + 2 * n)) & 3;
            let hy = (r[38] >> (24 + 2 * n)) & 3;
            let x = (((lo & 0xffff) | (hx << 16)) << 14) as i32 >> 14;
            let y = (((lo >> 16) | (hy << 16)) << 14) as i32 >> 14;
            Vertex {
                x,
                y,
                rgba: if prim & 8 != 0 && n < 2 {
                    r[12 + n]
                } else {
                    r[5]
                },
                z: if n < 2 { r[16 + n] } else { r[14] },
                uv: [r[18 + n] as u16, (r[18 + n] >> 16) as u16],
                stq: r[21 + 3 * n..24 + 3 * n].try_into().unwrap(),
                fog: (r[37] >> (8 * n)) as u8,
            }
        })
    }
}

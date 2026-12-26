//! Fixed-size PS1 primitive submission. A span describes one scanline in
//! guest VRAM. Attribute values and increments have 12 fractional bits.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Span {
    pub address: u32,
    pub length: u32,
    pub base: [i32; 5], // R, G, B, U, V
    pub step: [i32; 5],
    pub transparent: u32,
}

impl Span {
    pub fn new(address: usize, length: usize) -> Self {
        Self {
            address: address as u32,
            length: length as u32,
            ..Self::default()
        }
    }
}

// Four style words followed by the 256-entry palette, matching std430 Material.
type Material = [u32; 260];

// The native draw shader binds this region separately from the spans. The
// alignment accommodates Vulkan storage-buffer offsets on mobile devices.
#[repr(C, align(256))]
struct DrawMaterials {
    indices: [u32; 4096],
    entries: [Material; 256],
}

pub const FILL: u32 = 0;
pub const COPY: u32 = 1;
pub const DRAW: u32 = 2;
pub const TEXTURED: u32 = 1;
pub const RAW: u32 = 2;
pub const SEMI: u32 = 4;
pub const DITHER: u32 = 8;
pub const SPRITE: u32 = 16;

#[repr(C)]
pub struct Batch {
    pub kind: u32,
    pub mode: u32,
    pub mask: u32,
    pub window: u32,
    pub clut: u32,
    pub flags: u32,
    pub color: u32,
    pub count: u32,
    pub misses: u32,
    pub palette_entries: u32,
    tags: [u32; 256],
    texels: [u32; 1024],
    palette: [u32; 256],
    prefix: u32,
    tail: u32,
    heads: [u32; 512],
    pub rows: [Span; 4096],
    materials: DrawMaterials,
    // Host-only, excluded from byte_len(). CPU uploads and resets change VRAM
    // independently of GPU writes. Track their extent across GP0 commands.
    pub seed_cache: bool,
    // One bit per 16-pixel run on a physical scanline. CPU edits to
    // disjoint columns and rows must never stage stale pixels in the gap.
    upload_columns: [u64; 512],
    upload_start: u32,
    upload_end: u32,
    pub(crate) draw_groups: u32,
    material_count: usize,
    #[cfg(any(test, feature = "reference"))]
    reference_invalidation: u32,
}

impl Batch {
    pub const CACHE_START: usize = core::mem::offset_of!(Self, tags);
    pub const CACHE_END: usize = core::mem::offset_of!(Self, heads);
    pub(crate) const MATERIAL_OFFSET: usize = core::mem::offset_of!(Self, materials);

    pub fn new() -> Box<Self> {
        // Every field is an integer and zero is a valid initial value.
        let mut storage = Box::<Self>::new_uninit();
        let mut batch = unsafe {
            storage.as_mut_ptr().write_bytes(0, 1);
            storage.assume_init()
        };
        batch.upload_all();
        batch.clear_cache();
        batch
    }

    pub fn clear_texels(&mut self) {
        self.tags.fill(u32::MAX);
        #[cfg(any(test, feature = "reference"))]
        {
            self.reference_invalidation = self.reference_invalidation.max(1);
        }
    }
    pub fn clear_cache(&mut self) {
        self.clear_texels();
        self.prefix = u32::MAX;
        self.tail = u32::MAX;
        #[cfg(any(test, feature = "reference"))]
        {
            self.reference_invalidation = 2;
        }
    }

    pub fn begin(&mut self, kind: u32, mode: u32, mask: u32) {
        self.kind = kind;
        self.mode = mode;
        self.mask = mask;
        self.count = 0;
        self.misses = 0;
        self.palette_entries = 0;
        self.flags = 0;
        self.draw_groups = 0;
        self.material_count = 0;
    }

    pub fn push(&mut self, span: Span) {
        self.rows[self.count as usize] = span;
        self.count += 1;
    }

    pub fn upload_all(&mut self) {
        self.upload_columns.fill(u64::MAX);
        self.upload_start = 0;
        self.upload_end = 512;
    }

    pub fn upload_span(&mut self, row_start: usize, x: usize, len: usize) {
        assert!(row_start < 1024 * 512 && row_start.is_multiple_of(1024));
        assert!(x < 1024 && (1..=1024).contains(&len));
        let y = row_start / 1024;
        self.upload_columns[y] |= VramTiles::columns(x as u32, len as u32);
        self.upload_start = self.upload_start.min(y as u32);
        self.upload_end = self.upload_end.max(y as u32 + 1);
    }

    pub fn has_upload(&self) -> bool {
        self.upload_start < self.upload_end
    }

    // Pack CPU edits into the unused tail of the selected native slot.
    // The slot must have retired, and no live row, material or anchor can
    // overlap this range. Neither the Batch layout nor its bindings change.
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference"),
        test
    ))]
    fn upload_offset(&self) -> usize {
        // Each logical edit covers an aligned 16-pixel block. Use only
        // the unused suffix after the last live row, material or anchor.
        self.byte_len().next_multiple_of(32)
    }
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference"),
        test
    ))]
    pub(crate) const MAX_UPLOAD_RUNS: usize = 256;

    /// Bound both the bytes and the region descriptors for a queued copy.
    /// Count full rows separately here. Draining can coalesce them further.
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference"),
        test
    ))]
    pub(crate) fn queued_upload_runs(&self) -> Option<usize> {
        if !self.has_upload() {
            return None;
        }
        let capacity = size_of::<Self>().checked_sub(self.upload_offset())? / 32;
        let mut blocks = 0;
        let mut runs = 0;
        for &row in &self.upload_columns[self.upload_start as usize..self.upload_end as usize] {
            blocks += row.count_ones();
            runs += (row & !(row << 1)).count_ones() as usize;
            if blocks as usize > capacity || runs > Self::MAX_UPLOAD_RUNS {
                return None;
            }
        }
        Some(runs)
    }

    /// Emit (slot offset, VRAM offset, byte count) for each updated range.
    /// Only the packed source is contiguous. Gaps may contain GPU-only data.
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference"),
        test
    ))]
    pub(crate) fn packed_uploads(&mut self, mut copy: impl FnMut(usize, usize, usize)) -> usize {
        debug_assert!(self.queued_upload_runs().is_some());
        let mut offset = self.upload_offset();
        self.drain_uploads(|range| {
            let bytes = range.len() * size_of::<u16>();
            assert!(offset + bytes <= size_of::<Self>());
            copy(offset, range.start * size_of::<u16>(), bytes);
            offset += bytes;
        })
    }

    pub fn clear_upload(&mut self) {
        if self.has_upload() {
            self.upload_columns[self.upload_start as usize..self.upload_end as usize].fill(0);
        }
        self.upload_start = 512;
        self.upload_end = 0;
    }

    // Coalesce consecutive full rows (including boot and restore) into one
    // copy. A partial upload never crosses an unmodified 16-pixel run.
    pub fn drain_uploads(&mut self, mut copy: impl FnMut(core::ops::Range<usize>)) -> usize {
        let mut y = self.upload_start as usize;
        let mut pixels = 0;
        while y < self.upload_end as usize {
            let base = y * 1024;
            let mut bits = core::mem::take(&mut self.upload_columns[y]);
            y += 1;
            if bits == u64::MAX {
                while y < self.upload_end as usize && self.upload_columns[y] == u64::MAX {
                    self.upload_columns[y] = 0;
                    y += 1;
                }
                pixels += y * 1024 - base;
                copy(base..y * 1024);
                continue;
            }
            while bits != 0 {
                let x = bits.trailing_zeros();
                let width = (bits >> x).trailing_ones();
                let start = base + x as usize * 16;
                let len = width as usize * 16;
                copy(start..start + len);
                pixels += len;
                bits &= !(((1u64 << width) - 1) << x);
            }
        }
        self.upload_start = 512;
        self.upload_end = 0;
        pixels * size_of::<u16>()
    }

    /// Transfer pending CPU uploads to the next GPU submission.
    pub fn take_upload_from(&mut self, source: &mut Self) {
        if source.has_upload() {
            for y in source.upload_start as usize..source.upload_end as usize {
                self.upload_columns[y] |= core::mem::take(&mut source.upload_columns[y]);
            }
            self.upload_start = self.upload_start.min(source.upload_start);
            self.upload_end = self.upload_end.max(source.upload_end);
            source.upload_start = 512;
            source.upload_end = 0;
        }
        #[cfg(any(test, feature = "reference"))]
        {
            self.reference_invalidation = 0;
        }
    }

    pub fn copy_cache_from(&mut self, source: &Self) {
        self.tags = source.tags;
        self.texels = source.texels;
        self.palette = source.palette;
        self.prefix = source.prefix;
        self.tail = source.tail;
    }

    /// Group disjoint physical rows. The shader walks each list in submission
    /// order. The temporary links reuse the queued copy of the timing results.
    pub fn group_draw_rows(&mut self) {
        self.heads.fill(0);
        for (i, span) in self.rows[..self.count as usize]
            .iter_mut()
            .enumerate()
            .rev()
        {
            let head = &mut self.heads[(span.address >> 10) as usize];
            span.transparent = *head;
            *head = i as u32 + 1;
        }
        let mut groups = 0;
        for i in 0..self.heads.len() {
            if self.heads[i] != 0 {
                self.heads[groups] = self.heads[i];
                groups += 1;
            }
        }
        self.draw_groups = groups as u32;
    }

    fn texture_page(mode: u32) -> (u32, u32, u32) {
        let depth = ((mode >> 7) & 3).min(2);
        ((mode & 15) * 64, (mode & 16) * 16, 64 << depth)
    }

    /// Pixel sources for the shader and the guest texture cache. Packed texture
    /// pages occupy 64, 128 or 256 halfwords per row and may wrap horizontally.
    fn sources(&self) -> [(u32, u32, u32, u32); 2] {
        let depth = (self.mode >> 7) & 3;
        let (x, y, width) = Self::texture_page(self.mode);
        [
            (x, y, if self.count == 0 { 0 } else { width }, 256),
            (
                (self.clut & 63) * 16,
                (self.clut >> 6) & 511,
                [16, 256, 0, 0][depth as usize],
                1,
            ),
        ]
    }

    pub fn writes_texture_source(&self) -> bool {
        self.sources().into_iter().any(|(sx, sy, width, height)| {
            width != 0
                && self.rows[..self.count as usize].iter().any(|row| {
                    let y = row.address >> 10;
                    let x = row.address & 1023;
                    y.wrapping_sub(sy) < height
                        && ((x.wrapping_sub(sx) & 1023) < width
                            || (sx.wrapping_sub(x) & 1023) < row.length)
                })
        })
    }

    pub fn needs_palette(&self) -> bool {
        match (self.mode >> 7) & 3 {
            0 => self.prefix != self.clut,
            1 => self.prefix != self.clut || self.tail != self.clut,
            _ => false,
        }
    }

    pub fn written(&self) -> Option<core::ops::Range<usize>> {
        self.written_with(|_| {})
    }

    fn written_with(&self, mut visit: impl FnMut(&Span)) -> Option<core::ops::Range<usize>> {
        let rows = self.rows.get(..self.count as usize)?;
        let mut start = 1024 * 512;
        let mut end = 0;
        for row in rows {
            if row.address >= 1024 * 512
                || row.length > 1024
                || (self.kind == COPY && !(0..1024 * 512).contains(&row.base[0]))
            {
                return None;
            }
            let base = (row.address as usize) & !1023;
            start = start.min(base);
            end = end.max(base + 1024);
            visit(row);
        }
        Some(start.min(end)..end)
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn timing_groups(&self) -> Option<[u32; 4]> {
        #[cfg(feature = "gpu-timing")]
        if self.kind == ordered::PARALLEL_ORDERED {
            if cfg!(feature = "geometry-timing") {
                let shade = self.mask.div_ceil(4);
                // A list with no covered texels, palette transitions or
                // invalidations leaves the cache completely untouched. The
                // row groups still handle ordering, blending and mask tests.
                if shade != 0 && self.window == 0 && self.mode == 0 && self.color == 0 {
                    return Some([0, 0, 0, shade]);
                }
                return Some([
                    if self.mode == 0 { 8 } else { 9 },
                    self.window.div_ceil(32),
                    0,
                    // Four row lists per group, followed by the eight cache groups.
                    shade + 8,
                ]);
            }
            return Some([
                self.window.div_ceil(32) + 1,
                if self.mode > 1 { 8 } else { 0 },
                8 * self.mode,
                self.mask,
            ]);
        }
        None
    }

    /// Byte extent of the populated native submission, including fixed
    /// binding gaps. The individual staging copies may cover fewer bytes.
    pub fn byte_len(&self) -> usize {
        self.uploads()
            .into_iter()
            .map(|[offset, length]| offset + length)
            .max()
            .unwrap_or(0)
    }

    /// The native binding offsets stay fixed while only populated elements
    /// cross into the GPU staging buffer. Each pair is [byte offset, length].
    pub(crate) fn uploads(&self) -> [[usize; 2]; 3] {
        let count = self.count as usize;
        let mut parts = [
            [
                0,
                core::mem::offset_of!(Self, rows) + count * size_of::<Span>(),
            ],
            [0; 2],
            [0; 2],
        ];
        #[cfg(feature = "gpu-timing")]
        if self.kind == ordered::PARALLEL_ORDERED {
            parts[1] = [Self::MATERIAL_OFFSET, count * 4];
            parts[2] = [
                Self::MATERIAL_OFFSET + core::mem::offset_of!(DrawMaterials, entries),
                self.clut as usize * size_of::<ordered::Command>()
                    + if cfg!(feature = "geometry-timing") {
                        self.window.div_ceil(32) as usize * size_of::<ordered::Anchor>()
                    } else {
                        0
                    },
            ];
            return parts;
        }
        if self.material_count != 0 {
            parts[1] = [Self::MATERIAL_OFFSET, count * 4];
            parts[2] = [
                Self::MATERIAL_OFFSET + core::mem::offset_of!(DrawMaterials, entries),
                self.material_count * size_of::<Material>(),
            ];
        }
        parts
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn result_len(&self) -> usize {
        #[cfg(feature = "gpu-timing")]
        if self.kind == ordered::PARALLEL_ORDERED
            || (self.kind == DRAW && self.flags & TEXTURED != 0)
        {
            return core::mem::offset_of!(Self, rows);
        }
        core::mem::offset_of!(Self, rows) + self.count as usize * size_of::<Span>()
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn receipt_range(&self) -> [usize; 2] {
        #[cfg(feature = "gpu-timing")]
        if self.kind == ordered::PARALLEL_ORDERED {
            return self.uploads()[2];
        }
        [0, 0]
    }

    /// Return one group per independent destination row. The serial shader
    /// preserves guest order for overlapping copies and unpacked edges.
    #[cfg(any(
        test,
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn parallel_transfer_rows(&self) -> u32 {
        if self.count == 0 || self.count > 512 {
            return 0;
        }
        if self.kind == COPY {
            return self.parallel_copy_rows();
        }
        if self.kind != FILL || self.color > u32::from(u16::MAX) {
            return 0;
        }
        let mut seen = [0u64; 8];
        for span in &self.rows[..self.count as usize] {
            let y = (span.address >> 10) as usize;
            let bit = 1u64 << (y & 63);
            if y >= 512
                || span.length > 1024
                || (span.address | span.length) & 1 != 0
                || seen[y / 64] & bit != 0
                || span.transparent != 0
            {
                return 0;
            }
            seen[y / 64] |= bit;
        }
        self.count
    }

    #[cfg(any(
        test,
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    fn parallel_copy_rows(&self) -> u32 {
        const VRAM_MASK: u32 = 1024 * 512 - 1;
        let first = &self.rows[0];
        let src = first.base[0] as u32;
        let dst = first.address;
        let width = first.length;
        if src > VRAM_MASK || dst > VRAM_MASK || width > 1024 || (src | dst | width) & 1 != 0 {
            return 0;
        }
        // On either circular axis, both starts must lie outside the other's extent.
        let disjoint = |a: u32, b: u32, len: u32, mask: u32| {
            (a.wrapping_sub(b) & mask) >= len && (b.wrapping_sub(a) & mask) >= len
        };
        if !disjoint(src, dst, width, 1023) && !disjoint(src >> 10, dst >> 10, self.count, 511) {
            return 0;
        }
        for (i, row) in self.rows[..self.count as usize].iter().enumerate() {
            let step = i as u32 * 1024;
            if row.length != width
                || row.address != (dst + step) & VRAM_MASK
                || row.base[0] as u32 != (src + step) & VRAM_MASK
                || row.transparent != 0
            {
                return 0;
            }
        }
        self.count
    }
}

#[cfg(any(test, feature = "reference"))]
mod color;
mod draw_list;
#[cfg(feature = "gpu-timing")]
mod ordered;
#[cfg(feature = "gpu-timing")]
pub use ordered::OrderedDraws;
#[cfg(all(
    feature = "gpu-timing",
    any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    )
))]
pub(crate) use ordered::SCRATCH_BYTES;
#[cfg(any(
    test,
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference")
))]
mod readback;
#[cfg(feature = "vulkan")]
pub(crate) use readback::Readback;
#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference")
))]
pub(crate) use readback::copy_vram;
#[cfg(any(test, feature = "reference"))]
mod reference;
mod texture;
pub use draw_list::{DrawList, VramTiles};
#[cfg(any(test, feature = "reference"))]
pub use reference::Reference;
pub use texture::TextureTiming;
const VRAM_WIDTH: usize = 1024;
const X_MASK: usize = 1023;
const Y_MASK: usize = 511;

emu_common::state_fields!(Batch, tags, texels, palette, prefix, tail ; |b|
    b.tags.iter().chain([&b.prefix, &b.tail])
        .all(|&tag| tag == u32::MAX || tag < u32::from(u16::MAX))
    && b.texels.iter().chain(&b.palette).all(|&word| u16::try_from(word).is_ok()));

#[cfg(any(
    feature = "vulkan",
    target_os = "ios",
    all(target_os = "macos", feature = "reference")
))]
#[derive(Clone, Copy)]
pub(crate) enum DrawWait {
    Current,
    Upload,
    Readback,
}

/// Completed work in an opt-in playtest window. GPU durations sum command
/// intervals on the core queue. Counts distinguish unavailable timestamps.
#[derive(Default, Debug)]
pub struct DrawStats {
    pub draws: u64,
    pub fills: u64,
    pub copies: u64,
    pub spans: u64,
    pub span_pixels: u64,
    pub timing_lists: u64,
    pub timing_commands: u64,
    pub largest_timing_list: u32,
    pub timing_list_texels: u64,
    pub serial_timing_texels: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub batch_bytes: u64,
    pub draw_ns: u64,
    pub timed_draws: u64,
    pub enqueue_host_ns: u64,
    pub wait_by_reason_ns: [u64; 3],
    pub enqueue_wait_ns: u64,
    pub batch_copy_ns: u64,
    pub slot_calls: u64,
    pub slot_age_fields: u64,
    pub prior_slot_calls: u64,
    pub queue_call_ns: u64,
    pub stage_to_queue_ns: u64,
    pub queue_to_encode_ns: u64,
    pub encoded_to_scan_ns: u64,
    pub paired_scans: u64,
    pub last_draw_ns: u64,
    pub paired_scan_ns: u64,
    pub draw_tail_ns: u64,
    pub before_draw_ns: u64,
    pub draw_to_scan_gap_ns: u64,

    pub resolve_host_ns: u64,
    pub wait_host_ns: u64,
    pub fence_calls: u64,
    // Index 0 is a mid-field timing collection, index 1 is field completion.
    pub timing_unfinished: [u64; 2],
    pub timing_wait_ns: [u64; 2],
    pub timing_poll_unknown: u64,
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) timing_field_end: Option<bool>,
    pub vram_copy_host_ns: u64,
    pub enclosing_bytes: u64,
    pub stage_bytes: u64,
    pub queued_uploads: u64,
    pub queued_upload_bytes: u64,
    pub shade_only_lists: u64,
    pub scanout_ns: u64,
    pub scanout_wait_host_ns: u64,
    pub timed_scanouts: u64,
}

impl DrawStats {
    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn begin_enqueue(&self) -> (u64, std::time::Instant) {
        (
            self.wait_host_ns + self.scanout_wait_host_ns,
            std::time::Instant::now(),
        )
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn end_enqueue(&mut self, (prior, start): (u64, std::time::Instant)) {
        self.enqueue_host_ns += start.elapsed().as_nanos() as u64;
        self.enqueue_wait_ns += self.wait_host_ns + self.scanout_wait_host_ns - prior;
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn record_wait(
        &mut self,
        ns: u64,
        unfinished: Option<bool>,
        reason: DrawWait,
        age: u64,
    ) {
        self.wait_by_reason_ns[reason as usize] += ns;
        if matches!(reason, DrawWait::Current) {
            self.slot_calls += 1;
            self.slot_age_fields += age;
            self.prior_slot_calls += u64::from(age != 0);
        }
        self.fence_calls += 1;
        self.wait_host_ns += ns;
        if let Some(field_end) = self.timing_field_end.take() {
            let i = usize::from(field_end);
            self.timing_wait_ns[i] += ns;
            match unfinished {
                Some(value) => self.timing_unfinished[i] += u64::from(value),
                None => self.timing_poll_unknown += 1,
            }
        }
    }

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    pub(crate) fn submitted(&mut self, batch: &Batch, upload: usize, parts: [[usize; 2]; 3]) {
        match batch.kind {
            FILL => self.fills += 1,
            COPY => self.copies += 1,
            _ => self.draws += 1,
        }
        self.spans += u64::from(batch.count);
        let covered = batch.rows[..batch.count as usize]
            .iter()
            .map(|span| u64::from(span.length))
            .sum::<u64>();
        self.span_pixels += covered;
        #[cfg(feature = "gpu-timing")]
        if batch.kind == ordered::PARALLEL_ORDERED {
            self.timing_lists += 1;
            #[cfg(any(
                feature = "vulkan",
                target_os = "ios",
                all(target_os = "macos", feature = "reference")
            ))]
            if batch.timing_groups().is_some_and(|groups| groups[0] == 0) {
                self.shade_only_lists += 1;
            }
            self.timing_commands += u64::from(batch.clut);
            self.largest_timing_list = self.largest_timing_list.max(batch.clut);
            self.timing_list_texels += u64::from(batch.window);
        } else if batch.kind == DRAW && batch.flags & TEXTURED != 0 && batch.draw_groups == 0 {
            self.serial_timing_texels += covered;
        }
        self.batch_bytes += parts.into_iter().map(|p| p[1] as u64).sum::<u64>();
        self.upload_bytes += upload as u64;
    }
}

/// Exact GPU timing receipts own a separate, speculative view of memory.
pub const RESIDENT_VRAM: bool = cfg!(all(
    feature = "resident-vram",
    any(not(feature = "gpu-timing"), feature = "geometry-timing")
));
#[cfg_attr(
    not(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    )),
    allow(dead_code)
)]
pub(crate) const DRAW_SLOTS: usize = if cfg!(feature = "geometry-timing") {
    8
} else {
    1
};

/// When a completed draw's pixels must also be present in the machine mirror.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VramVisibility {
    Immediate,
    /// Preserve guest VRAM across an unannounced frontend Vulkan context loss.
    BeforeFrontend,
    OnCpuRead,
    /// Queue-ordered scanout, with a live checkpoint on controlled teardown.
    OnContextDestroy,
}

pub trait Rasterizer: Send {
    fn snapshot_cache(&mut self, _batch: &mut Batch) -> bool {
        true
    }
    fn vram_visibility(&self) -> VramVisibility {
        VramVisibility::Immediate
    }

    /// Gather retired GPU tiles, preserving newer unstaged CPU edits.
    fn read_tiles(&mut self, _vram: &mut [u16], _tiles: &VramTiles, _edits: &Batch) -> bool {
        false
    }

    /// Tag the next native completion for the optional trace. Called only
    /// when tracing is enabled and immediately before the corresponding wait.
    #[cfg(feature = "gpu-timing")]
    fn trace_timing_wait(&mut self, _field_end: bool) {}

    /// This backend implements native timing results for ordered draws.
    #[cfg(feature = "gpu-timing")]
    fn supports_texture_timing(&self) -> bool {
        false
    }

    /// The hardware shader takes the starting guest cache from Batch and
    /// returns its final contents there. Independent oracles may own their cache.
    fn uses_batch_cache(&self) -> bool {
        false
    }
    /// Save or restore the guest texture and palette caches at a field boundary.
    fn cache_state(
        &mut self,
        batch: &mut Batch,
        stream: &mut emu_common::state::Stream<'_>,
    ) -> emu_common::state::Result {
        emu_common::state::State::state(batch, stream)
    }

    /// Submit in guest order and return after VRAM and counters are visible.
    fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool;

    /// The GPU may keep working on an independent draw list after this returns.
    /// Implementations must own all in-flight storage and retain no Rust borrows.
    fn enqueue(&mut self, vram: &mut [u16], batch: &mut Batch) -> Option<core::ops::Range<usize>> {
        let written = batch.written()?;
        self.execute(vram, batch).then_some(written)
    }
    /// Submit against canonical guest VRAM without publishing speculative
    /// writes. The backend owns all outstanding storage until resolve_timing.
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn enqueue_timing(
        &mut self,
        _source: &[u16],
        _batch: &mut Batch,
    ) -> Option<core::ops::Range<usize>> {
        None
    }

    /// Complete a GPU-timed list and copy its guest cache and command durations.
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn resolve_timing(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        _batch: &mut Batch,
    ) -> bool {
        self.resolve(vram, written)
    }
    /// Complete the single outstanding list and make the indicated pixels visible.
    fn resolve(&mut self, _vram: &mut [u16], _written: core::ops::Range<usize>) -> bool {
        true
    }
}

impl<T: Rasterizer> Rasterizer for std::sync::Arc<std::sync::Mutex<T>> {
    fn snapshot_cache(&mut self, batch: &mut Batch) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_cache(batch)
    }
    fn vram_visibility(&self) -> VramVisibility {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .vram_visibility()
    }

    fn read_tiles(&mut self, vram: &mut [u16], tiles: &VramTiles, edits: &Batch) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .read_tiles(vram, tiles, edits)
    }

    #[cfg(feature = "gpu-timing")]
    fn trace_timing_wait(&mut self, field_end: bool) {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .trace_timing_wait(field_end);
    }
    #[cfg(feature = "gpu-timing")]
    fn supports_texture_timing(&self) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .supports_texture_timing()
    }
    fn uses_batch_cache(&self) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .uses_batch_cache()
    }
    fn cache_state(
        &mut self,
        batch: &mut Batch,
        stream: &mut emu_common::state::Stream<'_>,
    ) -> emu_common::state::Result {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cache_state(batch, stream)
    }
    fn execute(&mut self, vram: &mut [u16], batch: &mut Batch) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .execute(vram, batch)
    }
    fn enqueue(&mut self, vram: &mut [u16], batch: &mut Batch) -> Option<core::ops::Range<usize>> {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enqueue(vram, batch)
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn enqueue_timing(
        &mut self,
        source: &[u16],
        batch: &mut Batch,
    ) -> Option<core::ops::Range<usize>> {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enqueue_timing(source, batch)
    }
    #[cfg(all(feature = "gpu-timing", not(feature = "geometry-timing")))]
    fn resolve_timing(
        &mut self,
        vram: &mut [u16],
        written: core::ops::Range<usize>,
        batch: &mut Batch,
    ) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve_timing(vram, written, batch)
    }
    fn resolve(&mut self, vram: &mut [u16], written: core::ops::Range<usize>) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve(vram, written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(
        feature = "vulkan",
        target_os = "ios",
        all(target_os = "macos", feature = "reference")
    ))]
    #[test]
    fn enqueue_excludes_only_the_waits_inside_its_interval() {
        let mut stats = DrawStats::default();
        stats.record_wait(100, None, DrawWait::Readback, 0);
        stats.scanout_wait_host_ns = 321;
        let start = stats.begin_enqueue();
        stats.record_wait(20, None, DrawWait::Current, 3);
        stats.record_wait(10, None, DrawWait::Current, 0);
        stats.record_wait(40, None, DrawWait::Upload, 0);
        stats.scanout_wait_host_ns += 5;
        stats.end_enqueue(start);
        stats.record_wait(50, None, DrawWait::Readback, 0);
        assert_eq!(stats.enqueue_wait_ns, 75);
        assert_eq!(stats.wait_by_reason_ns, [30, 40, 150]);
        assert_eq!(stats.wait_host_ns, 220);
        assert_eq!(
            (
                stats.slot_calls,
                stats.prior_slot_calls,
                stats.slot_age_fields
            ),
            (2, 1, 3)
        );
    }

    #[test]
    fn packed_edits_respect_capacity_slot_contents_and_wrapped_gaps() {
        let mut batch = Batch::new();
        batch.clear_upload();
        // 128 wrapped rows, each with two 128-byte pieces. The untouched
        // middle is GPU-owned, and must never be replaced by the CPU mirror.
        for y in 384..512 {
            batch.upload_span(y * 1024, 960, 128);
        }
        assert_eq!(batch.queued_upload_runs(), Some(256));
        let source: Vec<_> = (0..1024 * 512 * 2).map(|i| (i % 251) as u8).collect();
        let mut slot = vec![0xa5; size_of::<Batch>()];
        let mut vram = vec![0xff; source.len()];
        let mut regions = Vec::new();
        let offset = batch.upload_offset();
        let bytes = batch.packed_uploads(|src, dst, size| {
            assert_eq!(src, offset + regions.len() * 128);
            assert_eq!((src | dst | size) & 31, 0);
            slot[src..src + size].copy_from_slice(&source[dst..dst + size]);
            regions.push((src, dst, size));
        });
        assert_eq!(bytes, 32768);
        assert_eq!(regions.len(), 256);
        assert!(!batch.has_upload());
        assert!(slot[..offset].iter().all(|&v| v == 0xa5));
        for (src, dst, size) in regions {
            vram[dst..dst + size].copy_from_slice(&slot[src..src + size]);
        }
        for (i, &actual) in vram.iter().enumerate() {
            let touched = i / 2048 >= 384 && !(128..1920).contains(&(i % 2048));
            assert_eq!(actual, if touched { source[i] } else { 0xff });
        }
    }

    #[cfg(feature = "geometry-timing")]
    #[test]
    fn a_full_background_uses_only_the_retired_slot_suffix() {
        let mut list = OrderedDraws::default();
        let mut draw = Batch::new();
        draw.begin(DRAW, 1 << 8, 0);
        draw.flags = TEXTURED;
        draw.push(Span::new(300 * 1024, 32));
        assert!(list.append(&draw));
        list.prepare();
        let batch = &mut list.batch;
        batch.clear_upload();
        for y in 0..240 {
            batch.upload_span(y * 1024, 320, 320);
        }
        let live = batch.byte_len();
        assert_eq!(batch.queued_upload_runs(), Some(240));
        let mut row = 0;
        let bytes = batch.packed_uploads(|src, dst, size| {
            assert!(src >= live && src + size <= size_of::<Batch>());
            assert_eq!(src % 32, 0);
            assert_eq!((dst, size), (row * 2048 + 640, 640));
            row += 1;
        });
        assert_eq!((bytes, row), (153600, 240));
    }

    #[test]
    fn queued_edits_leave_oversized_or_occupied_slots_for_the_fallback() {
        let mut batch = Batch::new();
        assert!(batch.queued_upload_runs().is_none());
        batch.clear_upload();
        for y in 0..257 {
            batch.upload_span(y * 1024, 64, 1);
        }
        assert!(batch.queued_upload_runs().is_none());
        assert_eq!(batch.drain_uploads(|_| {}), 257 * 32);
        for y in 0..32 {
            batch.upload_span(y * 1024, 0, 1024);
        }
        batch.material_count = 256;
        assert!(batch.queued_upload_runs().is_none());
        batch.material_count = 0;
        assert_eq!(batch.queued_upload_runs(), Some(32));
        assert_eq!(
            batch.packed_uploads(|src, dst, size| {
                assert!(src + size <= size_of::<Batch>());
                assert_eq!((dst, size), (0, 65536));
            }),
            65536
        );
    }

    #[test]
    fn staging_keeps_wrapped_runs_disjoint_and_coalesces_full_rows() {
        let mut batch = Batch::new();
        let mut other = Batch::new();
        let mut ranges = Vec::new();
        assert_eq!(batch.drain_uploads(|r| ranges.push(r)), 1024 * 512 * 2);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0], 0..1024 * 512);
        ranges.clear();
        other.clear_upload();
        batch.upload_span(0, 1020, 12);
        batch.upload_span(0, 0, 1);
        other.upload_span(3 * 1024, 64, 17);
        other.take_upload_from(&mut batch);
        assert!(!batch.has_upload());
        assert_eq!(other.drain_uploads(|r| ranges.push(r)), 128);
        assert_eq!(ranges, [0..16, 1008..1024, 3136..3168]);
        assert!(!other.has_upload());
    }

    #[test]
    fn wrapped_upload_takes_only_intersecting_dirty_tiles() {
        let mut tiles = VramTiles::default();
        let mut batch = Batch::new();
        batch.begin(FILL, 0, 0);
        batch.push(Span::new(1008, 32));
        batch.push(Span::new(64, 16));
        tiles.mark(&batch);
        assert!(tiles.take_upload_tiles(16 * 1024, 0, 1).is_none());
        let mut overlap = tiles.take_upload_tiles(1024, 1020, 12).unwrap();
        assert!(overlap.take_upload_tiles(0, 1008, 1).is_some());
        assert!(overlap.take_upload_tiles(0, 15, 1).is_some());
        assert!(tiles.take_upload_tiles(0, 0, 16).is_none());
        assert!(tiles.take_upload_tiles(0, 64, 1).is_some());
    }

    #[test]
    fn parallel_fills_require_unique_rows_and_whole_pixel_pairs() {
        let mut batch = Batch::new();
        batch.begin(FILL, 0, 0);
        batch.push(Span::new(511 * 1024 + 1008, 32));
        batch.push(Span::new(1008, 32));
        assert_eq!(batch.parallel_transfer_rows(), 2);
        batch.rows[1].length = 31;
        assert_eq!(batch.parallel_transfer_rows(), 0);
        batch.rows[1] = Span::new(1009, 32);
        assert_eq!(batch.parallel_transfer_rows(), 0);
        batch.rows[1] = Span::new(511 * 1024, 32);
        assert_eq!(batch.parallel_transfer_rows(), 0);
    }

    #[test]
    fn parallel_copies_require_disjoint_wrapped_rectangles() {
        let mut batch = Batch::new();
        let mut rows = |src: u32, dst: u32, width: usize, height: u32| {
            batch.begin(COPY, 0, 3);
            for y in 0..height {
                let mut span = Span::new(((dst + y * 1024) % (1024 * 512)) as usize, width);
                span.base[0] = ((src + y * 1024) % (1024 * 512)) as i32;
                batch.push(span);
            }
            batch.parallel_transfer_rows()
        };
        let last = 511 * 1024;
        assert_eq!(rows(last + 1022, 2, 4, 2), 2);
        assert_eq!(rows(last + 1022, 0, 4, 2), 0);
        assert_eq!(rows(last, 1024, 1024, 2), 2);
        assert_eq!(rows(last, 0, 1024, 2), 0);
        assert_eq!(rows(2, 0, 2, 512), 512);
        assert_eq!(rows(0, 0, 2, 1), 0);
        assert_eq!(rows(3, 16, 4, 1), 0);
        assert_eq!(rows(2, 17, 4, 1), 0);
        assert_eq!(rows(2, 16, 3, 1), 0);
        assert_eq!(rows(0, 16, 4, 2), 2);
        batch.rows[1].base[0] = 16;
        assert_eq!(batch.parallel_transfer_rows(), 0);
    }

    #[test]
    fn queued_draws_preserve_wrapped_sources_and_order_overlapping_destinations() {
        let mut list = DrawList::default();
        let mut b = Batch::new();
        b.begin(DRAW, 0, 0);
        b.push(Span::new(50 * 1024 + 32, 1));
        list.append(&b);
        b.begin(DRAW, 15 | 16 | (1 << 7), 0);
        b.flags = TEXTURED;
        b.clut = (50 << 6) | 63;
        b.push(Span::new(64 * 1024, 4));
        assert!(list.writes_source_of(&b)); // 8-bit palette wraps onto x=32
        list.reset();
        list.append(&b);
        b.begin(DRAW, 0, 0);
        b.push(Span::new(300 * 1024 + 32, 1));
        assert!(!list.can_append(&b)); // wrapped texture page
        b.rows[0] = Span::new(50 * 1024 + 32, 1);
        assert!(!list.can_append(&b)); // wrapped palette
        b.rows[0] = Span::new(64 * 1024 + 2, 1);
        assert!(list.can_append(&b));
        list.append(&b);
        list.batch.group_draw_rows();
        assert_eq!(list.batch.draw_groups, 1);
        assert_eq!(list.batch.heads[0], 1);
        assert_eq!(list.batch.rows[0].transparent, 2);
        assert_eq!(list.batch.rows[1].transparent, 0);
        assert_eq!(list.batch.materials.indices[..2], [0, 1]);
    }

    #[test]
    fn texture_timing_keeps_clipped_palette_loads_and_detects_stale_texels() {
        let mut b = Batch::new();
        let mut timing = TextureTiming::default();
        let mut vram = vec![0; 1024 * 512];
        b.begin(DRAW, 1 << 7, 0);
        b.flags = TEXTURED;
        assert!(b.needs_palette());
        timing.begin(&b);
        timing.measure(&vram, &mut b);
        assert_eq!((b.palette_entries, b.misses), (256, 0));
        assert!(timing.finish_parallel(&mut b));
        assert!(!b.needs_palette());
        b.begin(DRAW, 2 << 7, 0);
        b.flags = TEXTURED;
        b.push(Span::new(300 * 1024, 1));
        vram[0] = 0x1234;
        timing.begin(&b);
        timing.measure(&vram, &mut b);
        assert_eq!((b.misses, b.rows[0].transparent), (1, 0));
        assert!(timing.finish_parallel(&mut b));
        vram[0] = 0;
        timing.begin(&b);
        timing.measure(&vram, &mut b);
        assert_eq!((b.misses, b.rows[0].transparent), (0, 0));
        assert!(!timing.finish_parallel(&mut b));
    }
}

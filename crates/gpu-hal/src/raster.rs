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
    pub rows: [Span; 1024],
    // Host-only, excluded from byte_len(). CPU uploads and resets change VRAM
    // independently of GPU writes. Track their extent across GP0 commands.
    upload_start: u32,
    upload_end: u32,
    #[cfg(any(test, feature = "reference"))]
    reference_invalidation: u32,
}

impl Batch {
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
    }

    pub fn push(&mut self, span: Span) {
        self.rows[self.count as usize] = span;
        self.count += 1;
    }

    pub fn upload_all(&mut self) {
        self.upload_start = 0;
        self.upload_end = 1024 * 512;
    }

    pub fn upload_row(&mut self, row_start: usize) {
        assert!(row_start < 1024 * 512 && row_start.is_multiple_of(1024));
        let base = row_start as u32;
        self.upload_start = self.upload_start.min(base);
        self.upload_end = self.upload_end.max(base + 1024);
    }

    pub fn take_upload(&mut self) -> core::ops::Range<usize> {
        let end = self.upload_end as usize;
        let start = (self.upload_start as usize).min(end);
        self.upload_start = 1024 * 512;
        self.upload_end = 0;
        start..end
    }

    /// Use pending CPU uploads for an intervening untextured submission.
    /// Texture-cache invalidations still belong to the next textured batch.
    pub fn take_upload_from(&mut self, source: &mut Self) {
        let changed = source.take_upload();
        if !changed.is_empty() {
            self.upload_start = self.upload_start.min(changed.start as u32);
            self.upload_end = self.upload_end.max(changed.end as u32);
        }
        #[cfg(any(test, feature = "reference"))]
        {
            self.reference_invalidation = 0;
        }
    }

    pub fn written(&self) -> Option<core::ops::Range<usize>> {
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
        }
        Some(start.min(end)..end)
    }

    pub fn byte_len(&self) -> usize {
        core::mem::offset_of!(Self, rows) + self.count as usize * size_of::<Span>()
    }

    /// Each GPU group can fill its row independently when every packed pair
    /// belongs to one invocation. Unaligned or overlapping spans use guest order.
    #[cfg(any(test, feature = "vulkan", target_os = "ios"))]
    pub(crate) fn parallel_fill_rows(&self) -> u32 {
        if self.kind != FILL || self.count > 512 || self.color > u32::from(u16::MAX) {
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
}

#[cfg(any(test, feature = "reference"))]
mod color;
#[cfg(any(test, feature = "reference"))]
mod reference;
#[cfg(any(test, feature = "reference"))]
mod texture;
#[cfg(any(test, feature = "reference"))]
pub use reference::Reference;
#[cfg(any(test, feature = "reference"))]
const VRAM_WIDTH: usize = 1024;
#[cfg(any(test, feature = "reference"))]
const X_MASK: usize = 1023;
#[cfg(any(test, feature = "reference"))]
const Y_MASK: usize = 511;

emu_common::state_fields!(Batch, tags, texels, palette, prefix, tail);

pub trait Rasterizer: Send {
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
}

impl<T: Rasterizer> Rasterizer for std::sync::Arc<std::sync::Mutex<T>> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_fills_require_unique_rows_and_whole_pixel_pairs() {
        let mut batch = Batch::new();
        batch.begin(FILL, 0, 0);
        batch.push(Span::new(511 * 1024 + 1008, 32));
        batch.push(Span::new(1008, 32));
        assert_eq!(batch.parallel_fill_rows(), 2);
        batch.rows[1].length = 31;
        assert_eq!(batch.parallel_fill_rows(), 0);
        batch.rows[1] = Span::new(1009, 32);
        assert_eq!(batch.parallel_fill_rows(), 0);
        batch.rows[1] = Span::new(511 * 1024, 32);
        assert_eq!(batch.parallel_fill_rows(), 0);
    }
}

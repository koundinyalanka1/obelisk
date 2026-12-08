use super::{Gpu, VRAM_WIDTH, X_MASK, Y_MASK, cost, extent};

/// Pixels read before any of them is written back. In the SCPH-5501 14CPY
/// capture, a 129-pixel row copied one pixel right first differs from a
/// buffered copy at pixel 129, which still reads the old pixel 127.
const CHUNK: usize = 128;

/// GP0(80h..9Fh) parameters: source, destination, then the size word.
#[derive(Clone, Copy, Default)]
pub(super) struct CopyPacket {
    source: u32,
    destination: u32,
    received: u8,
}

impl CopyPacket {
    /// Returns the size word once the packet is complete.
    pub(super) fn push(&mut self, word: u32) -> Option<u32> {
        match self.received {
            0 => self.source = word,
            1 => self.destination = word,
            _ => return Some(word),
        }
        self.received += 1;
        None
    }

    /// Copies rows top to bottom, so a downward overlap repeats the first row.
    /// Within a row each chunk is read before it is written, so a rightward
    /// overlap is exact for rows up to 128 pixels wide. Coordinates wrap on
    /// both axes, E6 masks apply, and the drawing area and offset do not.
    pub(super) fn copy(self, gpu: &mut Gpu, size: u32) -> u32 {
        let width = extent(size & 0xffff, X_MASK);
        let height = extent(size >> 16, Y_MASK);
        let (src_x, src_y) = origin(self.source);
        let (dst_x, dst_y) = origin(self.destination);
        // Not qualified by a capture: like an image-transfer header, a copy
        // discards cached texels but keeps the CLUT cache.
        gpu.render.finish_textures(&mut gpu.vram);
        gpu.render.batch.clear_texels();
        let check = gpu.regs.mask_bits & 2 != 0;
        gpu.meter
            .add(cost::copy_row(width, CHUNK, check) * height as u64);
        let pixels = (width * height) as u32;
        // Copying a pixel onto itself can only change it when E6 forces bit 15.
        if (src_x, src_y) == (dst_x, dst_y) && gpu.regs.mask_bits & 1 == 0 {
            return pixels;
        }
        gpu.render
            .batch
            .begin(super::raster::COPY, 0, gpu.regs.mask_bits);
        for row in 0..height {
            let src = ((src_y + row) & Y_MASK) * VRAM_WIDTH + src_x;
            let dst = ((dst_y + row) & Y_MASK) * VRAM_WIDTH + dst_x;
            let mut span = super::Span::new(dst, width);
            span.base[0] = src as i32;
            gpu.render.batch.push(span);
        }
        gpu.render.submit(&mut gpu.vram);
        pixels
    }
}

fn origin(word: u32) -> (usize, usize) {
    (word as usize & X_MASK, (word >> 16) as usize & Y_MASK)
}

emu_common::state_fields!(CopyPacket, source, destination, received ; |s| s.received < 3);

use super::cost::{self, Pixels};
use super::{Gpu, VRAM_WIDTH, Y_MASK, signed11};

#[derive(Clone, Copy)]
pub(super) struct RectanglePacket {
    command: u32,
    xy: u32,
    uv_clut: u32,
    received: u8,
}

impl RectanglePacket {
    pub(super) fn new(command: u32) -> Self {
        Self {
            command,
            xy: 0,
            uv_clut: 0,
            received: 0,
        }
    }

    fn textured(self) -> bool {
        self.command & (1 << 26) != 0
    }

    /// Returns the extent only when the packet is complete.
    pub(super) fn push(&mut self, word: u32) -> Option<(i32, i32)> {
        self.received += 1;
        match self.received {
            1 => {
                self.xy = word;
                if self.textured() {
                    return None;
                }
            }
            2 if self.textured() => self.uv_clut = word,
            _ => return Some(((word & 1023) as i32, ((word >> 16) & 511) as i32)),
        }
        let side = [0, 1, 8, 16][((self.command >> 27) & 3) as usize];
        (side != 0).then_some((side, side))
    }

    pub(super) fn draw(self, gpu: &mut Gpu, (width, height): (i32, i32)) -> u32 {
        let regs = &gpu.regs;
        let mode = regs.draw_mode;
        let area = &regs.drawing;
        // Offset addition wraps at the signed 11-bit origin. Clip the extent
        // in logical coordinates before mirroring the physical VRAM row.
        let x = signed11(self.xy.wrapping_add(area.offset));
        let y = signed11((self.xy >> 16).wrapping_add(area.offset >> 11));
        let ((x0, y0), (x1, y1)) = area.bounds();
        let left = x.max(x0);
        let right = (x + width).min(x1 + 1);
        let top = y.max(y0);
        let bottom = (y + height).min(y1 + 1);
        let pixels = Pixels {
            reads: self.command & (1 << 25) != 0 || regs.mask_bits & 2 != 0,
            shaded: false,
        };
        // Rows above the drawing area are walked; rows below it are not.
        let walked = ((y + height).min(y1 + 1) - y).clamp(0, height) as u32;
        {
            let hw = &mut gpu.render;
            hw.batch.begin(super::raster::DRAW, mode, regs.mask_bits);
            hw.batch.window = regs.texture_window;
            hw.batch.clut = (self.uv_clut >> 16) & 0x7fff;
            hw.batch.flags = super::raster::SPRITE
                | (((left - x) as u32 & 1) << 5)
                | (u32::from(self.textured()) * super::raster::TEXTURED)
                | (u32::from(self.command & (1 << 24) != 0) * super::raster::RAW)
                | (u32::from(self.command & (1 << 25) != 0) * super::raster::SEMI);
        }
        if left >= right || top >= bottom {
            gpu.meter.add(cost::empty_rows(walked));
            self.finish(gpu, pixels);
            return 0;
        }
        let drawn_rows = (bottom - top) as u32;
        let width = (right - left) as u32;
        gpu.meter.add(cost::empty_rows(walked - drawn_rows));
        let color = core::array::from_fn::<_, 3, _>(|i| ((self.command >> (8 * i)) & 255) as i32);
        let flip_x = mode & (1 << 12) != 0;
        let flip_y = mode & (1 << 13) != 0;
        let u0 = self.uv_clut as u8;
        let v0 = (self.uv_clut >> 8) as u8;
        for row in top..bottom {
            if gpu.regs.drawing.skips(row) {
                gpu.meter.add(cost::empty_rows(1));
                continue;
            }
            let base = (row as usize & Y_MASK) * VRAM_WIDTH;
            {
                let hw = &mut gpu.render;
                let mut span = super::Span::new(base + left as usize, width as usize);
                let dx = left - x;
                let dy = row - y;
                span.base = [
                    color[0] << 12,
                    color[1] << 12,
                    color[2] << 12,
                    (if flip_x {
                        i32::from(u0 | 1) - dx
                    } else {
                        i32::from(u0) + dx
                    }) << 12,
                    (if flip_y {
                        i32::from(v0) - dy
                    } else {
                        i32::from(v0) + dy
                    }) << 12,
                ];
                span.step[3] = if flip_x { -4096 } else { 4096 };
                hw.batch.push(span);
            }
        }
        self.finish(gpu, pixels);
        width * drawn_rows
    }

    fn finish(self, gpu: &mut Gpu, pixels: Pixels) {
        let hw = &mut gpu.render;
        #[cfg(feature = "gpu-timing")]
        if self.textured() && hw.time_texture(&mut gpu.vram, false, pixels.reads, &mut gpu.meter) {
            return;
        }
        hw.submit(&mut gpu.vram);
        for row in &hw.batch.rows[..hw.batch.count as usize] {
            gpu.meter.add(cost::rect_row(
                pixels,
                row.length - row.transparent,
                row.transparent,
            ));
        }
        if self.textured() {
            gpu.meter.add(cost::texture(
                cost::TextureLoads {
                    lines: hw.batch.misses,
                    clut_entries: hw.batch.palette_entries,
                },
                hw.batch.mode & (1 << 8) == 0,
                false,
                pixels.reads,
            ));
        }
    }
}

emu_common::state_fields!(RectanglePacket, command, xy, uv_clut, received ; |s| s.received < 4);

impl Default for RectanglePacket {
    fn default() -> Self {
        Self::new(0)
    }
}

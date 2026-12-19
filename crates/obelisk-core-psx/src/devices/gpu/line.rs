use super::cost;
use super::{Gpu, VRAM_WIDTH, Y_MASK, signed11};

#[derive(Clone, Copy)]
enum Word {
    FirstPosition,
    Color,
    Position,
    // Only the first word of a vertex *after* a completed segment can terminate.
    Continuation,
}

#[derive(Clone, Copy)]
struct Endpoint {
    xy: u32,
    color: u32,
}

impl Endpoint {
    fn rgb(self) -> [i32; 3] {
        core::array::from_fn(|i| ((self.color >> (8 * i)) & 255) as i32)
    }
}

#[derive(Clone, Copy)]
pub(super) struct LinePacket {
    previous: Endpoint,
    color: u32,
    op: u8,
    next: Word,
    /// Whether a segment has been drawn: Gouraud setup happens once.
    drawn: bool,
}

impl LinePacket {
    pub(super) fn new(command: u32) -> Self {
        Self {
            previous: Endpoint { xy: 0, color: 0 },
            color: command,
            op: (command >> 24) as u8,
            next: Word::FirstPosition,
            drawn: false,
        }
    }

    /// Returns command completion and the pixels this word drew.
    pub(super) fn push(&mut self, word: u32, gpu: &mut Gpu) -> (bool, u32) {
        let shaded = self.op & 0x10 != 0;
        let vertex = Endpoint {
            xy: word,
            color: self.color,
        };
        match self.next {
            Word::FirstPosition => {
                self.previous = vertex;
                self.next = if shaded { Word::Color } else { Word::Position };
                return (false, 0);
            }
            Word::Continuation if word & 0xf000_f000 == 0x5000_5000 => return (true, 0),
            Word::Color | Word::Continuation if shaded => {
                self.color = word;
                self.next = Word::Position;
                return (false, 0);
            }
            _ => {}
        }
        let start = core::mem::replace(&mut self.previous, vertex);
        if shaded && !core::mem::replace(&mut self.drawn, true) {
            gpu.meter.add(cost::LINE_GOURAUD_SETUP);
        }
        let work = draw_segment(gpu, start, vertex, self.op & 2 != 0);
        self.next = Word::Continuation;
        (self.op & 8 == 0, work)
    }
}

fn draw_segment(gpu: &mut Gpu, mut a: Endpoint, mut b: Endpoint, semi: bool) -> u32 {
    // 03LIN gives the same coverage in either command direction. Traversing
    // left to right fixes the tie direction for both ascending and descending Y.
    if signed11(a.xy) > signed11(b.xy) {
        core::mem::swap(&mut a, &mut b);
    }
    let mut x = signed11(a.xy);
    let mut y = signed11(a.xy >> 16);
    let dx = signed11(b.xy) - x;
    let dy = signed11(b.xy >> 16) - y;
    if dx >= 1024 || dy.abs() >= 512 {
        return 0;
    }
    let x_major = dx >= dy.abs();
    let steps = dx.max(dy.abs());
    let minor = dx.min(dy.abs());
    // A half-step in Y advances toward the end; a half-step in X stays left.
    let mut error = if x_major { steps / 2 } else { (steps - 1) / 2 };
    let sy = dy.signum();
    let (major_x, major_y, minor_x, minor_y) = if x_major {
        (1, 0, 0, sy)
    } else {
        (0, sy, 1, 0)
    };

    const ONE: i32 = 1 << 12;
    let from = a.rgb();
    let to = b.rgb();
    let mut rgb = from.map(|c| c * ONE + ONE / 2);
    let step: [i32; 3] = core::array::from_fn(|i| (to[i] - from[i]) * ONE / steps.max(1));
    let area = gpu.regs.drawing;
    let ((left, top), (right, bottom)) = area.bounds();
    x += signed11(area.offset);
    y += signed11(area.offset >> 11);
    let dither = gpu.regs.draw_mode & (1 << 9) != 0;
    let reads = semi || gpu.regs.mask_bits & 2 != 0;
    let batch = &mut gpu.render.batch;
    batch.begin(super::raster::DRAW, gpu.regs.draw_mode, gpu.regs.mask_bits);
    batch.flags =
        (u32::from(semi) * super::raster::SEMI) | (u32::from(dither) * super::raster::DITHER);
    if dy == 0 && from == to {
        let py = signed11(y as u32);
        if (top..=bottom).contains(&py) {
            gpu.meter
                .add(cost::line_pixel(true, reads) + dx as u64 * cost::line_pixel(false, reads));
            // After signed 11-bit wrap the rest of this segment is
            // negative (dx < 1024), outside every valid drawing area.
            let first = signed11(x as u32);
            let start = first.max(left);
            let end = (first + dx).min(right);
            if start <= end && !area.skips(py) {
                let len = (end - start + 1) as usize;
                let mut span =
                    super::Span::new((py as usize & Y_MASK) * VRAM_WIDTH + start as usize, len);
                span.base[..3].copy_from_slice(&rgb);
                batch.push(span);
                gpu.render.submit(&mut gpu.vram);
                return len as u32;
            }
        }
        gpu.render.submit(&mut gpu.vram);
        return 0;
    }
    let mut work = 0;
    let mut time = 0;
    let mut row = None;
    for _ in 0..=steps {
        let px = signed11(x as u32);
        let py = signed11(y as u32);
        // Pixels left or right of the drawing area still take time; rows
        // above or below it do not.
        if (top..=bottom).contains(&py) {
            time += cost::line_pixel(row.replace(py) != Some(py), reads);
        }
        if (left..=right).contains(&px) && (top..=bottom).contains(&py) && !area.skips(py) {
            let index = (py as usize & Y_MASK) * VRAM_WIDTH + px as usize;
            let mut span = super::Span::new(index, 1);
            span.base[..3].copy_from_slice(&rgb);
            batch.push(span);
            work += 1;
        }
        for (c, delta) in rgb.iter_mut().zip(step) {
            *c += delta;
        }
        x += major_x;
        y += major_y;
        error += minor;
        if error >= steps {
            x += minor_x;
            y += minor_y;
            error -= steps;
        }
    }
    gpu.render.submit(&mut gpu.vram);
    gpu.meter.add(time);
    work
}

emu_common::state_enum!(Word, 0 => FirstPosition, 1 => Color, 2 => Position, 3 => Continuation);

emu_common::state_fields!(Endpoint, xy, color);

emu_common::state_fields!(LinePacket, previous, color, op, next, drawn);

impl Default for LinePacket {
    fn default() -> Self {
        Self::new(0)
    }
}

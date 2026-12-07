use cpu_r3000a::BusFault;

use crate::{PIXELS, WIDTH};

mod color;
mod polygon;
mod texture;
use polygon::{Drawing, Style, Vertex};
use texture::{TextureCache, TexturePage};

#[cfg(test)]
mod tests;

const VRAM_WIDTH: usize = 1024;
const VRAM_HEIGHT: usize = 512;
const X_MASK: usize = VRAM_WIDTH - 1;
const Y_MASK: usize = VRAM_HEIGHT - 1;
const FILL_UNIT: usize = 16;
const TPAGE_MASK: u32 = 0x1ff;

const NONINTERLACED_FIELD: u32 = 1 << 13;
const DISPLAY_DISABLED: u32 = 1 << 23;
const DMA_REQUEST: u32 = 1 << 25;
const COMMAND_READY: u32 = 1 << 26;
const READ_READY: u32 = 1 << 27;
const WRITE_READY: u32 = 1 << 28;

#[derive(Clone, Copy)]
struct ImageCursor {
    origin_x: u16,
    y: u16,
    column: u16,
    width: u16,
    rows_left: u16,
}

impl ImageCursor {
    fn new(origin: u32, size: u32) -> Self {
        fn extent(value: u16, mask: u16) -> u16 {
            (value.wrapping_sub(1) & mask) + 1
        }
        Self {
            origin_x: origin as u16 & X_MASK as u16,
            y: (origin >> 16) as u16 & Y_MASK as u16,
            column: 0,
            width: extent(size as u16, X_MASK as u16),
            rows_left: extent((size >> 16) as u16, Y_MASK as u16),
        }
    }

    fn next_pixel(&mut self) -> usize {
        let x = usize::from(self.origin_x + self.column) & X_MASK;
        let index = usize::from(self.y) * VRAM_WIDTH + x;
        self.column += 1;
        if self.column == self.width {
            self.column = 0;
            self.y = (self.y + 1) & Y_MASK as u16;
            self.rows_left -= 1;
        }
        index
    }

    fn next_pair(&mut self) -> (usize, Option<usize>) {
        let low = self.next_pixel();
        (low, (self.rows_left != 0).then(|| self.next_pixel()))
    }
}

#[derive(Clone, Copy)]
enum Rectangle {
    Fill(u16),
    Upload,
    Readback,
}

#[derive(Clone, Copy)]
enum PolygonWord {
    Color,
    Position,
    Uv(u32),
}

enum PolygonStep {
    Pending,
    Page(u32),
    Triangle([Vertex; 3]),
}

#[derive(Clone, Copy)]
struct PolygonOp(u8);

impl PolygonOp {
    fn gouraud(self) -> bool {
        self.0 & 0x10 != 0
    }

    fn textured(self) -> bool {
        self.0 & 4 != 0
    }

    fn vertex_count(self) -> u8 {
        3 + ((self.0 >> 3) & 1)
    }
}

#[derive(Clone, Copy)]
struct PolygonPacket {
    previous: [Vertex; 2],
    next: PolygonWord,
    color: u32,
    clut: u16,
    received: u8,
    op: PolygonOp,
}

impl PolygonPacket {
    fn new(command: u32) -> Self {
        Self {
            previous: [Vertex::default(); 2],
            next: PolygonWord::Position,
            color: command & 0x00ff_ffff,
            clut: 0,
            received: 0,
            op: PolygonOp((command >> 24) as u8),
        }
    }

    fn push(&mut self, word: u32) -> PolygonStep {
        let vertex = match self.next {
            PolygonWord::Color => {
                self.color = word & 0x00ff_ffff;
                self.next = PolygonWord::Position;
                return PolygonStep::Pending;
            }
            PolygonWord::Position if self.op.textured() => {
                self.next = PolygonWord::Uv(word);
                return PolygonStep::Pending;
            }
            PolygonWord::Position => Vertex::new(word, self.color),
            PolygonWord::Uv(xy) => {
                if self.received == 0 {
                    self.clut = (word >> 16) as u16;
                }
                Vertex::new(xy, self.color).with_uv(word)
            }
        };
        let [a, b] = self.previous;
        self.previous = [b, vertex];
        self.received += 1;
        self.next = if self.op.gouraud() {
            PolygonWord::Color
        } else {
            PolygonWord::Position
        };
        if self.received >= 3 {
            PolygonStep::Triangle([a, b, vertex])
        } else if self.op.textured() && self.received == 2 {
            PolygonStep::Page((word >> 16) & TPAGE_MASK)
        } else {
            PolygonStep::Pending
        }
    }
}

#[derive(Clone, Copy, Default)]
enum Packet {
    #[default]
    Command,
    Polygon(PolygonPacket),
    Origin(Rectangle),
    Size {
        rectangle: Rectangle,
        origin: u32,
    },
    Upload(ImageCursor),
    Readback(ImageCursor),
}

#[derive(Default)]
struct Registers {
    packet: Packet,
    drawing: Drawing,
    draw_mode: u32,
    texture_window: u32,
    dma_direction: u32,
    mask_bits: u32,
    display_enabled: bool,
    display_x: usize,
    display_y: usize,
}

pub(crate) struct Gpu {
    vram: Vec<u16>,
    cache: TextureCache,
    regs: Registers,
}

impl Gpu {
    pub(crate) fn new() -> Option<Self> {
        let mut vram = Vec::new();
        vram.try_reserve_exact(VRAM_WIDTH * VRAM_HEIGHT).ok()?;
        vram.resize(VRAM_WIDTH * VRAM_HEIGHT, 0);
        Some(Self {
            vram,
            cache: TextureCache::default(),
            regs: Registers::default(),
        })
    }

    pub(crate) fn reset(&mut self) {
        self.vram.fill(0);
        self.reset_control();
    }

    fn reset_control(&mut self) {
        self.regs = Registers::default();
        self.cache.clear();
    }

    fn set_draw_mode(&mut self, mode: u32) {
        let old = self.regs.draw_mode;
        let four_bit = |mode: u32| mode & (3 << 7) == 0;
        if (old ^ mode) & 0x1f != 0 || four_bit(old) != four_bit(mode) {
            self.cache.clear_texels();
        }
        self.regs.draw_mode = mode;
    }

    fn read_ready(&self) -> bool {
        matches!(self.regs.packet, Packet::Readback(_))
    }

    fn write_block_ready(&self) -> bool {
        !matches!(self.regs.packet, Packet::Polygon(_) | Packet::Readback(_))
    }

    pub(crate) fn dma_ready(&self, from_ram: bool) -> bool {
        match (from_ram, self.regs.dma_direction) {
            (true, 1) => !self.read_ready(),
            (true, 2) => self.write_block_ready(),
            (false, 3) => self.read_ready(),
            _ => false,
        }
    }

    pub(crate) fn status(&self) -> u32 {
        let mut status = NONINTERLACED_FIELD
            | self.regs.draw_mode
            | (self.regs.mask_bits << 11)
            | (self.regs.dma_direction << 29);
        if self.read_ready() {
            status |= READ_READY;
        } else if self.write_block_ready() {
            status |= WRITE_READY;
        }
        if matches!(self.regs.packet, Packet::Command) {
            status |= COMMAND_READY;
        }
        if self.dma_ready(true) || self.dma_ready(false) {
            status |= DMA_REQUEST;
        }
        if !self.regs.display_enabled {
            status |= DISPLAY_DISABLED;
        }
        status
    }

    pub(crate) fn status_at(&self, visible_odd: Option<bool>) -> u32 {
        let odd = visible_odd.is_some_and(|odd| odd ^ (self.regs.display_y & 1 != 0));
        self.status() | (u32::from(odd) << 31)
    }

    pub(crate) fn read_gp0(&mut self) -> Result<u32, BusFault> {
        let Packet::Readback(cursor) = &mut self.regs.packet else {
            return Err(BusFault::Unsupported);
        };
        let (low, high) = cursor.next_pair();
        if cursor.rows_left == 0 {
            self.regs.packet = Packet::Command;
        }
        let high = high.unwrap_or((low & !X_MASK) | ((low + 1) & X_MASK));
        Ok(u32::from(self.vram[low]) | (u32::from(self.vram[high]) << 16))
    }

    pub(crate) fn write_gp0(&mut self, word: u32) -> Result<u32, BusFault> {
        let mut work = 0;
        match self.regs.packet {
            Packet::Command => match word >> 24 {
                0x00 => {}
                0x01 => self.cache.clear(),
                0x02 => self.regs.packet = Packet::Origin(Rectangle::Fill(rgb555(word))),
                0x20..=0x3f => self.regs.packet = Packet::Polygon(PolygonPacket::new(word)),
                0xa0..=0xbf => self.regs.packet = Packet::Origin(Rectangle::Upload),
                0xc0..=0xdf => self.regs.packet = Packet::Origin(Rectangle::Readback),
                0xe1 => self.set_draw_mode(word & 0x7ff),
                0xe2 => self.regs.texture_window = word & 0x000f_ffff,
                0xe3 => self.regs.drawing.top_left = word & 0x000f_ffff,
                0xe4 => self.regs.drawing.bottom_right = word & 0x000f_ffff,
                0xe5 => self.regs.drawing.offset = word & 0x003f_ffff,
                0xe6 => self.regs.mask_bits = word & 3,
                _ => return Err(BusFault::Unsupported),
            },
            Packet::Polygon(ref mut polygon) => match polygon.push(word) {
                PolygonStep::Pending => {}
                PolygonStep::Page(page) => {
                    self.set_draw_mode((self.regs.draw_mode & !TPAGE_MASK) | page);
                }
                PolygonStep::Triangle(vertices) => {
                    let style = Style::new(polygon.op, self.regs.draw_mode, self.regs.mask_bits);
                    work = if polygon.op.textured() {
                        self.regs.drawing.textured_triangle(
                            &mut self.vram,
                            vertices,
                            TexturePage::new(
                                self.regs.draw_mode,
                                self.regs.texture_window,
                                polygon.clut,
                            ),
                            &mut self.cache,
                            style,
                        )
                    } else {
                        self.regs.drawing.triangle(&mut self.vram, vertices, style)
                    };
                    if polygon.received == polygon.op.vertex_count() {
                        self.regs.packet = Packet::Command;
                    }
                }
            },
            Packet::Origin(rectangle) => {
                self.regs.packet = Packet::Size {
                    rectangle,
                    origin: word,
                };
            }
            Packet::Size { rectangle, origin } => {
                if matches!(rectangle, Rectangle::Upload | Rectangle::Readback) {
                    self.cache.clear_texels();
                }
                self.regs.packet = match rectangle {
                    Rectangle::Fill(color) => {
                        work = self.fill(color, origin, word);
                        Packet::Command
                    }
                    Rectangle::Upload => Packet::Upload(ImageCursor::new(origin, word)),
                    Rectangle::Readback => Packet::Readback(ImageCursor::new(origin, word)),
                };
            }
            Packet::Upload(ref mut cursor) => {
                let (low, high) = cursor.next_pair();
                if cursor.rows_left == 0 {
                    self.regs.packet = Packet::Command;
                }
                self.upload_pixel(low, word as u16);
                if let Some(high) = high {
                    self.upload_pixel(high, (word >> 16) as u16);
                }
            }
            Packet::Readback(_) => return Err(BusFault::Unsupported),
        }
        Ok(work)
    }

    fn upload_pixel(&mut self, index: usize, pixel: u16) {
        let dst = &mut self.vram[index];
        if self.regs.mask_bits & 2 == 0 || *dst & 0x8000 == 0 {
            *dst = pixel | ((self.regs.mask_bits as u16 & 1) << 15);
        }
    }

    pub(crate) fn write_gp1(&mut self, word: u32) -> Result<(), BusFault> {
        match word >> 24 {
            0x00 => self.reset_control(),
            0x01 => self.regs.packet = Packet::Command,
            0x03 => self.regs.display_enabled = word & 1 == 0,
            0x04 => self.regs.dma_direction = word & 3,
            0x05 => {
                self.regs.display_x = word as usize & X_MASK;
                self.regs.display_y = (word >> 10) as usize & Y_MASK;
            }
            0x06 if word & 0x00ff_ffff == crate::raster::H_DISPLAY_RANGE => {}
            0x07 if word & 0x00ff_ffff == crate::raster::V_DISPLAY_RANGE => {}
            0x08 if word == 0x0800_0000 => {}
            _ => return Err(BusFault::Unsupported),
        }
        Ok(())
    }

    fn fill(&mut self, color: u16, origin: u32, size: u32) -> u32 {
        let x = origin as usize & X_MASK & !(FILL_UNIT - 1);
        let y = (origin >> 16) as usize & Y_MASK;
        let width = (size as usize & X_MASK).next_multiple_of(FILL_UNIT);
        let height = (size >> 16) as usize & Y_MASK;
        if width == 0 || height == 0 {
            return 0;
        }
        let first = width.min(VRAM_WIDTH - x);
        for dy in 0..height {
            let base = ((y + dy) & Y_MASK) * VRAM_WIDTH;
            let row = &mut self.vram[base..base + VRAM_WIDTH];
            row[x..x + first].fill(color);
            row[..width - first].fill(color);
        }
        (width * height) as u32
    }

    pub(crate) fn scanout(&self, out: &mut [u32; PIXELS]) {
        if !self.regs.display_enabled {
            out.fill(0);
            return;
        }
        for (dy, dst) in out.as_chunks_mut::<WIDTH>().0.iter_mut().enumerate() {
            let base = ((self.regs.display_y + dy) & Y_MASK) * VRAM_WIDTH;
            let row = &self.vram[base..base + VRAM_WIDTH];
            let (left, right) = row.split_at(self.regs.display_x);
            for (output, &pixel) in dst.iter_mut().zip(right.iter().chain(left)) {
                *output = xrgb8888(pixel);
            }
        }
    }
}

fn rgb555(word: u32) -> u16 {
    let r = (word >> 3) & 31;
    let g = (word >> 11) & 31;
    let b = (word >> 19) & 31;
    (r | (g << 5) | (b << 10)) as u16
}

fn xrgb8888(pixel: u16) -> u32 {
    fn expand(bits: u16) -> u32 {
        let c = u32::from(bits & 31);
        (c << 3) | (c >> 2)
    }
    (expand(pixel) << 16) | (expand(pixel >> 5) << 8) | expand(pixel >> 10)
}

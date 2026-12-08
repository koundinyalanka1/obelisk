//! Boots a firmware image the operator supplies and reports where the model
//! stops. Nothing here is shipped or checked in besides this program.
//!
//! cargo run --release --locked --offline -p obelisk-core-psx --features reference --example firmware_bringup -- \
//!     /path/to/bios.bin [fields] [frame.png] [FIELD:BUTTONS,...]
//!
//! It prints the image's SHA-1 and identity, the field and guest PC where the
//! machine halted, with the refused access, and optionally writes the last
//! picture as an uncompressed PNG. The optional script holds the pad in port
//! 1 at hexadecimal `BUTTONS` (PS1 switch layout, bit set when pressed) from
//! each `FIELD` on; `-` for the PNG writes none.

use obelisk_media::{MediaError, MediaResult, ReadAt};
use obelisk_psx_libretro::ps1::{Firmware, MAX_PIXELS, Machine};

struct Image(Vec<u8>);

impl ReadAt for Image {
    fn byte_len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> MediaResult<()> {
        let start = usize::try_from(offset).map_err(|_| MediaError::Limit)?;
        let src = self
            .0
            .get(start..start + dst.len())
            .ok_or(MediaError::Truncated)?;
        dst.copy_from_slice(src);
        Ok(())
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// An 8-bit RGB PNG with stored (uncompressed) deflate blocks.
fn png(width: usize, height: usize, pixels: &[u32]) -> Vec<u8> {
    let mut raw = Vec::new();
    for row in pixels[..width * height].chunks(width) {
        raw.push(0);
        for &p in row {
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: firmware_bringup BIOS.bin [fields] [frame.png]");
        std::process::exit(2);
    };
    let fields: u32 = args.get(2).map_or(600, |n| n.parse().expect("fields"));
    let mut image = Image(std::fs::read(path).expect("read firmware"));
    let firmware = Firmware::read(&mut image).expect("a 512 KiB image");
    let sha1: String = firmware.sha1().iter().map(|b| format!("{b:02x}")).collect();
    println!("SHA-1 {sha1}: {:?}", firmware.known().map(|k| k.name));
    let mut machine = Machine::boot(firmware).expect("allocate machine");
    let script: Vec<(u32, u16)> = args.get(4).map_or(Vec::new(), |text| {
        text.split(',')
            .map(|entry| {
                let (field, mask) = entry.split_once(':').expect("FIELD:BUTTONS");
                (
                    field.parse().expect("field"),
                    u16::from_str_radix(mask, 16).expect("hexadecimal buttons"),
                )
            })
            .collect()
    });
    let mut out: Box<[u32; MAX_PIXELS]> = vec![0; MAX_PIXELS].try_into().unwrap();
    let start = std::time::Instant::now();
    let mut ran = 0;
    for field in 0..fields {
        ran = field + 1;
        for &(at, mask) in &script {
            if at == field {
                machine.set_pad(0, Some(mask));
            }
        }
        if let Some(halt) = machine.run_frame() {
            println!("field {field}: halted: {halt:x?}");
            // The code around a halt in RAM, for disassembly.
            if let obelisk_psx_libretro::ps1::Halt::Unsupported { pc, .. }
            | obelisk_psx_libretro::ps1::Halt::Exception { pc, .. } = halt
                && (pc & 0x1fff_ffff) < 0x0080_0000
            {
                let at = (pc & 0x001f_fffc) as usize;
                for addr in (at.saturating_sub(0x40)..at + 0x10).step_by(4) {
                    let word =
                        u32::from_le_bytes(machine.ram()[addr..addr + 4].try_into().unwrap());
                    let mark = if addr == at { '>' } else { ' ' };
                    println!("{mark} {:08x}: {word:08x}", 0x8000_0000 | addr as u32);
                }
            }
            break;
        }
    }
    let picture = machine.scanout(&mut out);
    println!(
        "{ran} fields in {:.2?}, guest PC {:#010x}; picture {}x{} at {:.3} Hz",
        start.elapsed(),
        machine.pc(),
        picture.width,
        picture.height,
        picture.field_rate
    );
    if let Some(file) = args.get(3).filter(|file| *file != "-") {
        std::fs::write(file, png(picture.width, picture.height, &out[..])).expect("write png");
    }
}

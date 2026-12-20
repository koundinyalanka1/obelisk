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

#[path = "shared/pad.rs"]
mod pad;
#[path = "shared/png.rs"]
mod png;
use png::png;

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
    let script = pad::script(args.get(4)).expect("FIELD:BUTTONS");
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
            let (obelisk_psx_libretro::ps1::Halt::Unsupported { pc, .. }
            | obelisk_psx_libretro::ps1::Halt::Exception { pc, .. }) = halt;
            if (pc & 0x1fff_ffff) < 0x0080_0000 {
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

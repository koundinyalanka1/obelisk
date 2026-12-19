//! SIO1 configuration when the console's external serial link is disconnected.
use super::{CR_ACKNOWLEDGE, CR_RESET};
use cpu_r3000a::BusFault;

#[derive(Default)]
pub(in crate::devices) struct LinkPort {
    mode: u16,
    control: u16,
    baud: u16,
}

impl LinkPort {
    pub(in crate::devices) fn read(&self, offset: u32) -> Result<u16, BusFault> {
        match offset {
            8 => Ok(self.mode),
            10 => Ok(self.control),
            14 => Ok(self.baud),
            _ => Err(BusFault::Unsupported),
        }
    }

    pub(in crate::devices) fn write(&mut self, offset: u32, value: u16) -> Result<(), BusFault> {
        match offset {
            8 => {
                self.mode = value & 0xff;
                if self.mode & 3 == 0 {
                    self.control &= !0x80;
                }
            }
            10 if value & CR_RESET != 0 => {
                self.mode = 0;
                self.control = 0;
            }
            10 => {
                let documented = 0x1fff & !(CR_RESET | CR_ACKNOWLEDGE);
                self.control = value & documented;
                if self.mode & 3 == 0 {
                    self.control &= !0x80;
                }
            }
            14 => self.baud = value,
            _ => return Err(BusFault::Unsupported),
        }
        Ok(())
    }
}

emu_common::state_fields!(LinkPort, mode, control, baud);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializing_the_unconnected_link_clears_control_strobes() {
        let mut link = LinkPort::default();
        link.write(8, 0xff4e).unwrap();
        link.write(14, 0x88).unwrap();
        link.write(10, 0x0315).unwrap();
        assert_eq!(link.read(10), Ok(0x0305));
        assert_eq!(link.read(8), Ok(0x4e));
        assert_eq!(link.read(14), Ok(0x88));
        link.write(10, 0x50).unwrap();
        assert_eq!(link.read(8), Ok(0));
        assert_eq!(link.read(10), Ok(0));
    }
}

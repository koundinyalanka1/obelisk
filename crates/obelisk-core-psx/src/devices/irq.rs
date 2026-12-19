const IRQ_BITS: u16 = 0x07ff;

#[derive(Default)]
pub(crate) struct Interrupts {
    stat: u16,
    mask: u16,
}

impl Interrupts {
    pub(crate) fn latch(&mut self, bits: u16) {
        self.stat |= bits & IRQ_BITS;
    }

    pub(crate) fn ack(&mut self, value: u16) {
        self.stat &= value;
    }

    pub(crate) fn set_mask(&mut self, value: u16) {
        self.mask = value & IRQ_BITS;
    }

    pub(crate) fn status(&self) -> u16 {
        self.stat
    }

    pub(crate) fn mask(&self) -> u16 {
        self.mask
    }

    pub(crate) fn pending(&self) -> bool {
        self.stat & self.mask != 0
    }
}

emu_common::state_fields!(Interrupts, stat, mask);

#[cfg(test)]
mod tests {
    use super::Interrupts;

    const VBLANK: u16 = 1;
    const TIMER0: u16 = 1 << 4;
    const TIMER1: u16 = 1 << 5;

    #[test]
    fn simultaneous_and_later_events_accumulate_independently_of_the_mask() {
        let mut irq = Interrupts::default();
        assert_eq!(irq.status(), 0);
        assert_eq!(irq.mask(), 0);
        irq.latch(VBLANK | TIMER0);
        assert_eq!(irq.status(), VBLANK | TIMER0);
        assert!(!irq.pending());
        irq.set_mask(TIMER1);
        assert!(!irq.pending());
        irq.latch(TIMER1);
        assert_eq!(irq.status(), VBLANK | TIMER0 | TIMER1);
        assert!(irq.pending());

        irq.set_mask(VBLANK | TIMER0);
        irq.ack(!VBLANK);
        assert_eq!(irq.status(), TIMER0 | TIMER1);
        assert!(irq.pending());
        irq.ack(!TIMER0);
        assert_eq!(irq.status(), TIMER1);
        assert_eq!(irq.mask(), VBLANK | TIMER0);
        assert!(!irq.pending());
        irq.set_mask(TIMER1);
        assert!(irq.pending());
    }

    #[test]
    fn ack_while_masked_or_held_sticks_until_a_new_event() {
        for mask in [0, TIMER0] {
            let mut irq = Interrupts::default();
            irq.set_mask(mask);
            irq.latch(TIMER0);
            assert_eq!(irq.pending(), mask != 0);
            irq.ack(!TIMER0);
            irq.set_mask(TIMER0);
            assert_eq!(irq.status(), 0);
            assert!(!irq.pending());

            irq.latch(TIMER0);
            assert!(irq.pending());
            irq.ack(0);
            irq.latch(0);
            assert_eq!(irq.status(), 0);
            assert!(!irq.pending());
        }
    }

    #[test]
    fn reserved_bits_neither_read_back_nor_assert_the_irq() {
        let mut irq = Interrupts::default();
        irq.latch(0xf800);
        irq.set_mask(u16::MAX);
        assert_eq!(irq.status(), 0);
        assert_eq!(irq.mask(), 0x07ff);
        assert!(!irq.pending());
        irq.latch(u16::MAX);
        irq.set_mask(0xf800);
        assert_eq!(irq.status(), 0x07ff);
        assert_eq!(irq.mask(), 0);
        assert!(!irq.pending());
        irq.ack(0xf800);
        assert_eq!(irq.status(), 0);
    }
}

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;
use std::slice;

const RAM_ALIGNMENT: usize = 64 * 1024;

pub struct PageRam {
    base: NonNull<u8>,
    layout: Layout,
}

unsafe impl Send for PageRam {}

impl PageRam {
    pub fn new(len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        let layout = Layout::from_size_align(len, RAM_ALIGNMENT).ok()?;
        let base = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(Self { base, layout })
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.base.as_ptr()
    }

    pub fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.base.as_ptr(), self.layout.size()) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.base.as_ptr(), self.layout.size()) }
    }
}

impl Drop for PageRam {
    fn drop(&mut self) {
        unsafe {
            dealloc(self.base.as_ptr(), self.layout);
        }
    }
}

#[derive(Clone, Copy)]
pub struct FrameClock {
    numerator: u64,
    denominator: u64,
    remainder: u64,
}

impl FrameClock {
    pub fn new(source_hz: u32, fps_num: u32, fps_den: u32) -> Option<Self> {
        if source_hz == 0 || fps_num == 0 || fps_den == 0 {
            return None;
        }
        let numerator = u64::from(source_hz) * u64::from(fps_den);
        let denominator = u64::from(fps_num);
        (numerator.div_ceil(denominator) <= u64::from(u32::MAX)).then_some(Self {
            numerator,
            denominator,
            remainder: 0,
        })
    }

    pub fn next_budget(&mut self) -> u32 {
        let total = self.numerator + self.remainder;
        self.remainder = total % self.denominator;
        (total / self.denominator) as u32
    }

    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_is_contiguous_zeroed_and_stays_aligned_when_moved() {
        let ram = PageRam::new(2 << 20).unwrap();
        let ptr = ram.as_slice().as_ptr();
        assert_eq!(ptr.align_offset(RAM_ALIGNMENT), 0);
        assert!(ram.as_slice().iter().all(|&b| b == 0));
        let mut moved = Box::new(ram);
        moved.as_mut_slice()[(2 << 20) - 1] = 7;
        assert_eq!(moved.as_slice().as_ptr(), ptr);
        assert_eq!(moved.as_slice().len(), 2 << 20);
        assert_eq!(moved.as_slice().last(), Some(&7));
        assert!(PageRam::new(usize::MAX).is_none());
    }

    #[test]
    fn rational_frame_budgets_have_no_drift_and_reset_repeats_the_sequence() {
        let mut clock = FrameClock::new(44_100, 60_000, 1_001).unwrap();
        let first = clock.next_budget();
        let total = u64::from(first)
            + (1..60_000)
                .map(|_| u64::from(clock.next_budget()))
                .sum::<u64>();
        assert_eq!(total, 44_100 * 1_001);
        clock.reset();
        assert_eq!(clock.next_budget(), first);
        assert_eq!(
            FrameClock::new(33_868_800, 60, 1).unwrap().next_budget(),
            564_480
        );
        assert!(FrameClock::new(1, 0, 1).is_none());
        assert!(FrameClock::new(u32::MAX, 1, 2).is_none());
    }
}

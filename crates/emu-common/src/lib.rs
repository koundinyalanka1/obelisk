pub mod probe;
mod sha1;
pub mod state;

pub use sha1::sha1;

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;
use std::slice;

const RAM_ALIGNMENT: usize = 64 * 1024;

/// Page-aligned, fixed-size guest storage. The allocator may refuse the
/// request, but the size of a successful allocation cannot change.
pub struct PageRam<const SIZE: usize> {
    base: NonNull<u8>,
}

unsafe impl<const SIZE: usize> Send for PageRam<SIZE> {}

impl<const SIZE: usize> PageRam<SIZE> {
    pub fn new() -> Option<Self> {
        if SIZE == 0 {
            return None;
        }
        let layout = Layout::from_size_align(SIZE, RAM_ALIGNMENT).ok()?;
        let base = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(Self { base })
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.base.as_ptr()
    }

    pub fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.base.as_ptr(), SIZE) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.base.as_ptr(), SIZE) }
    }
}

impl<const SIZE: usize> Drop for PageRam<SIZE> {
    fn drop(&mut self) {
        // Construction checked this exact layout before allocating.
        let layout = Layout::from_size_align(SIZE, RAM_ALIGNMENT).expect("valid RAM layout");
        unsafe {
            dealloc(self.base.as_ptr(), layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_is_contiguous_zeroed_and_stays_aligned_when_moved() {
        let ram = PageRam::<{ 2 << 20 }>::new().unwrap();
        let ptr = ram.as_slice().as_ptr();
        assert_eq!(ptr.align_offset(RAM_ALIGNMENT), 0);
        assert!(ram.as_slice().iter().all(|&b| b == 0));
        let mut moved = Box::new(ram);
        moved.as_mut_slice()[(2 << 20) - 1] = 7;
        assert_eq!(moved.as_slice().as_ptr(), ptr);
        assert_eq!(moved.as_slice().len(), 2 << 20);
        assert_eq!(moved.as_slice().last(), Some(&7));
        assert!(PageRam::<0>::new().is_none());
        assert!(PageRam::<{ usize::MAX }>::new().is_none());
    }
}

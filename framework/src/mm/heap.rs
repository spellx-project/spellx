// SPDX-License-Identifier: GPL-2.0-only

use core::alloc::Layout;
use core::fmt::Write as _;
use core::ptr::NonNull;

#[cfg(target_os = "none")]
use core::alloc::GlobalAlloc;

#[cfg(target_os = "none")]
use crate::mm::frame;
use crate::mm::frame::{FrameAllocator, FRAME_SIZE};

/// Allocator backed by contiguous runs of frames from the global frame
/// allocator.
pub struct Heap<'a> {
    allocator: &'a FrameAllocator,
}

impl<'a> Heap<'a> {
    pub fn new(allocator: &'a FrameAllocator) -> Self {
        Self { allocator }
    }

    pub fn allocate(&self, layout: Layout) -> Option<NonNull<u8>> {
        let align = layout.align();
        if align == 0 || align > FRAME_SIZE {
            return None;
        }
        let size = layout.size().max(1);
        let pages = size.checked_add(FRAME_SIZE - 1)? / FRAME_SIZE;
        let range = self.allocator.allocate_contiguous(pages)?;
        let phys = range.leak();
        let virt = self.allocator.virtual_address(phys);
        match NonNull::new(virt as *mut u8) {
            Some(pointer) => Some(pointer),
            None => {
                let _ = self.allocator.free_range(phys, pages);
                None
            }
        }
    }

    pub fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        let Some(physical) = self.allocator.physical_address(ptr.as_ptr() as usize) else {
            return;
        };
        let size = layout.size().max(1);
        let Some(total) = size.checked_add(FRAME_SIZE - 1) else {
            return;
        };
        let pages = total / FRAME_SIZE;
        let _ = self.allocator.free_range(physical, pages);
    }
}

struct SliceWriter<'a> {
    out: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for SliceWriter<'_> {
    fn write_str(&mut self, value: &str) -> core::fmt::Result {
        let bytes = value.as_bytes();
        let available = self.out.len().saturating_sub(self.len);
        let take = bytes.len().min(available);
        if let Some(destination) = self.out.get_mut(self.len..self.len.saturating_add(take)) {
            if let Some(source) = bytes.get(..take) {
                destination.copy_from_slice(source);
            }
        }
        self.len += take;
        Ok(())
    }
}

/// Formats an out-of-memory message into `out` without allocating. Returns the
/// number of bytes written, truncated to the buffer length.
pub fn format_oom(layout: Layout, out: &mut [u8]) -> usize {
    let mut writer = SliceWriter { out, len: 0 };
    let _ = writeln!(
        &mut writer,
        "out of memory: size={} align={}",
        layout.size(),
        layout.align()
    );
    writer.len
}

#[cfg(target_os = "none")]
pub fn allocation_failed(layout: Layout) -> ! {
    let mut buffer = [0u8; 96];
    let len = format_oom(layout, &mut buffer);
    if let Some(message) = buffer.get(..len) {
        crate::console::write(message);
        let _ = crate::pstore::write_error_record(message);
    }
    panic!("out of memory");
}

#[cfg(target_os = "none")]
pub struct SpellxAllocator;

// SAFETY: `Heap` hands out whole frames of the direct map, which are aligned to
// more than any accepted layout, never overlap and stay valid until `dealloc`.
#[cfg(target_os = "none")]
unsafe impl GlobalAlloc for SpellxAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap = Heap::new(&frame::GLOBAL);
        match heap.allocate(layout) {
            Some(pointer) => pointer.as_ptr(),
            None => allocation_failed(layout),
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(pointer) = NonNull::new(ptr) {
            Heap::new(&frame::GLOBAL).deallocate(pointer, layout);
        }
    }
}

#[cfg(target_os = "none")]
#[global_allocator]
pub static ALLOCATOR: SpellxAllocator = SpellxAllocator;

#[cfg(test)]
mod tests {
    use core::ptr::NonNull;

    use super::*;

    struct Buffer {
        ptr: NonNull<u8>,
        layout: std::alloc::Layout,
    }

    impl Buffer {
        fn new(frames: usize) -> Self {
            let size = frames * FRAME_SIZE;
            let layout =
                std::alloc::Layout::from_size_align(size, FRAME_SIZE).expect("valid layout");
            // SAFETY: layout has non-zero size and valid alignment.
            let raw = unsafe { std::alloc::alloc_zeroed(layout) };
            let ptr = NonNull::new(raw).expect("allocation");
            Self { ptr, layout }
        }

        fn region(&self) -> crate::boot::MemoryRegion {
            crate::boot::MemoryRegion {
                base: self.ptr.as_ptr() as usize,
                len: self.layout.size(),
            }
        }
    }

    impl Drop for Buffer {
        fn drop(&mut self) {
            // SAFETY: allocated with the same layout in `Buffer::new`.
            unsafe { std::alloc::dealloc(self.ptr.as_ptr(), self.layout) };
        }
    }

    #[test]
    fn allocate_returns_zeroed_aligned_memory_and_deallocate_restores_stats() {
        let buffer = Buffer::new(4);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let start = allocator.stats();
        let heap = Heap::new(&allocator);

        let layout = Layout::from_size_align(64, 64).expect("layout");
        let pointer = heap.allocate(layout).expect("allocation");
        assert!((pointer.as_ptr() as usize).is_multiple_of(64));
        assert_eq!(allocator.stats().used, 1);
        // SAFETY: the heap returned a live allocation of at least 64 bytes.
        let bytes = unsafe { core::slice::from_raw_parts(pointer.as_ptr(), 64) };
        assert!(bytes.iter().all(|&byte| byte == 0));
        // SAFETY: allocation is live and writable.
        unsafe {
            core::ptr::write_bytes(pointer.as_ptr(), 0x5a, 64);
        }

        heap.deallocate(pointer, layout);
        assert_eq!(allocator.stats(), start);
    }

    #[test]
    fn large_allocation_uses_multiple_contiguous_frames_and_is_reused() {
        let buffer = Buffer::new(6);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);

        let layout = Layout::from_size_align(FRAME_SIZE + 100, FRAME_SIZE).expect("layout");
        let pointer = heap.allocate(layout).expect("allocation");
        assert!((pointer.as_ptr() as usize).is_multiple_of(FRAME_SIZE));
        assert_eq!(allocator.stats().used, 2);
        heap.deallocate(pointer, layout);
        assert_eq!(allocator.stats().used, 0);

        let reused = heap.allocate(layout).expect("reused allocation");
        assert_eq!(reused.as_ptr(), pointer.as_ptr());
        heap.deallocate(reused, layout);
    }

    #[test]
    fn exhausted_heap_returns_none_and_large_alignment_is_rejected() {
        let buffer = Buffer::new(1);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        let start = allocator.stats();

        let too_aligned = Layout::from_size_align(16, 2 * FRAME_SIZE).expect("layout");
        assert!(heap.allocate(too_aligned).is_none());
        assert_eq!(allocator.stats(), start);

        let layout = Layout::from_size_align(FRAME_SIZE, FRAME_SIZE).expect("layout");
        let pointer = heap.allocate(layout).expect("first allocation");
        assert!(heap.allocate(layout).is_none());
        assert_eq!(allocator.stats().free, 0);
        heap.deallocate(pointer, layout);
        assert_eq!(allocator.stats(), start);
    }

    #[test]
    fn zero_sized_allocation_still_gets_a_frame() {
        let buffer = Buffer::new(1);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        let layout = Layout::from_size_align(0, 8).expect("layout");
        let pointer = heap.allocate(layout).expect("allocation");
        assert_eq!(allocator.stats().used, 1);
        heap.deallocate(pointer, layout);
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn format_oom_reports_size_and_align_without_overflowing() {
        let layout = Layout::from_size_align(1234, 64).expect("layout");
        let mut out = [0u8; 64];
        let len = format_oom(layout, &mut out);
        let text = core::str::from_utf8(out.get(..len).expect("slice")).expect("utf8");
        assert_eq!(text, "out of memory: size=1234 align=64\n");

        let mut tiny = [0u8; 5];
        assert_eq!(format_oom(layout, &mut tiny), 5);
        assert_eq!(tiny, *b"out o");
    }
}

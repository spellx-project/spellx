// SPDX-License-Identifier: GPL-2.0-only

//! The kernel heap.
//!
//! Small allocations share pages: every page belongs to one size class and keeps its
//! free objects in a list inside the objects. Larger ones take whole frames. A page
//! goes back to the frame allocator with its last object, so memory that the kernel
//! no longer needs is available to programs.

use core::alloc::Layout;
use core::ptr::{null_mut, NonNull};

#[cfg(target_os = "none")]
use core::alloc::GlobalAlloc;

#[cfg(target_os = "none")]
use crate::mm::frame;
use crate::mm::frame::{FrameAllocator, FRAME_SIZE};
use crate::spin::SpinLock;

/// Object sizes. A page of the largest class still holds three objects.
const CLASSES: [usize; 7] = [16, 32, 64, 128, 256, 512, 1024];

/// Number of size classes. That many pages can be in use only in part.
pub const CLASS_COUNT: usize = CLASSES.len();

/// The start of a page of small objects.
#[repr(C)]
struct Page {
    /// Neighbours in the list of pages with free objects.
    next: *mut Page,
    previous: *mut Page,
    /// First free object. Each one starts with the address of the next.
    free: *mut u8,
    used: usize,
}

struct Classes {
    /// For each class, the pages that have a free object.
    pages: [*mut Page; CLASSES.len()],
    /// Objects in use.
    objects: usize,
}

// SAFETY: the pages belong to the heap, and the lock around the lists serialises
// every access to them.
unsafe impl Send for Classes {}

/// Allocator backed by the frames of a frame allocator.
pub struct Heap<'a> {
    allocator: &'a FrameAllocator,
    classes: SpinLock<Classes>,
}

fn class_of(layout: Layout) -> Option<usize> {
    let size = layout.size().max(layout.align());
    CLASSES.iter().position(|class| size <= *class)
}

impl<'a> Heap<'a> {
    pub const fn new(allocator: &'a FrameAllocator) -> Self {
        Self {
            allocator,
            classes: SpinLock::new(Classes {
                pages: [null_mut(); CLASSES.len()],
                objects: 0,
            }),
        }
    }

    /// Number of small objects in use.
    pub fn objects(&self) -> usize {
        self.classes.lock().objects
    }

    /// Allocates memory with undefined contents.
    pub fn allocate(&self, layout: Layout) -> Option<NonNull<u8>> {
        match class_of(layout) {
            Some(class) => self.allocate_object(class),
            None if layout.align() > FRAME_SIZE => None,
            None => self.allocate_frames(layout.size().div_ceil(FRAME_SIZE)),
        }
    }

    pub fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        match class_of(layout) {
            Some(class) => self.deallocate_object(ptr, class),
            None => self.free_frames(ptr, layout.size().div_ceil(FRAME_SIZE)),
        }
    }

    fn allocate_frames(&self, count: usize) -> Option<NonNull<u8>> {
        let physical = self.allocator.allocate_contiguous(count)?.leak();
        // Physical address 0 without a direct map would be a null pointer.
        let pointer = NonNull::new(self.allocator.virtual_address(physical) as *mut u8);
        if pointer.is_none() {
            let _ = self.allocator.free_range(physical, count);
        }
        pointer
    }

    fn free_frames(&self, ptr: NonNull<u8>, count: usize) {
        if let Some(physical) = self.allocator.physical_address(ptr.as_ptr() as usize) {
            let _ = self.allocator.free_range(physical, count);
        }
    }

    fn allocate_object(&self, class: usize) -> Option<NonNull<u8>> {
        let mut classes = self.classes.lock();
        let classes = &mut *classes;
        let head = classes.pages.get_mut(class)?;
        if head.is_null() {
            let page = self.allocate_frames(1)?.cast::<Page>().as_ptr();
            // SAFETY: the page is new, aligned and as large as a frame.
            unsafe { format_page(page, *CLASSES.get(class)?) };
            *head = page;
        }
        classes.objects += 1;
        let page = *head;
        // SAFETY: a page in the list is live and has a free object, whose first word
        // holds the address of the next one. The lock is held.
        unsafe {
            let object = (*page).free;
            (*page).free = *object.cast::<*mut u8>();
            (*page).used += 1;
            if (*page).free.is_null() {
                *head = (*page).next;
                if let Some(next) = head.as_mut() {
                    next.previous = null_mut();
                }
                (*page).next = null_mut();
            }
            NonNull::new(object)
        }
    }

    fn deallocate_object(&self, ptr: NonNull<u8>, class: usize) {
        let object = ptr.as_ptr();
        let page = object
            .map_addr(|address| address & !(FRAME_SIZE - 1))
            .cast::<Page>();
        let mut classes = self.classes.lock();
        let classes = &mut *classes;
        let Some(head) = classes.pages.get_mut(class) else {
            return;
        };
        classes.objects -= 1;
        // SAFETY: the caller returns an object of this class, so its page starts with
        // a `Page` that this heap wrote, and nothing else uses the object. The lock is
        // held.
        unsafe {
            let was_full = (*page).free.is_null();
            object.cast::<*mut u8>().write((*page).free);
            (*page).free = object;
            (*page).used -= 1;
            if (*page).used == 0 {
                if !was_full {
                    match (*page).previous.as_mut() {
                        Some(previous) => previous.next = (*page).next,
                        None => *head = (*page).next,
                    }
                    if let Some(next) = (*page).next.as_mut() {
                        next.previous = (*page).previous;
                    }
                }
                if let Some(page) = NonNull::new(page) {
                    self.free_frames(page.cast(), 1);
                }
            } else if was_full {
                (*page).previous = null_mut();
                (*page).next = *head;
                if let Some(next) = head.as_mut() {
                    next.previous = page;
                }
                *head = page;
            }
        }
    }
}

/// Puts every object of a new page on its free list.
///
/// # Safety
///
/// `page` has to be the start of a frame that belongs to the caller, and `size` one of
/// `CLASSES`.
unsafe fn format_page(page: *mut Page, size: usize) {
    let start = size_of::<Page>().next_multiple_of(size);
    let mut free = null_mut();
    let mut offset = start + (FRAME_SIZE - start) / size * size;
    while offset > start {
        offset -= size;
        // SAFETY: the object lies behind the header and inside the frame.
        unsafe {
            let object = page.cast::<u8>().add(offset);
            object.cast::<*mut u8>().write(free);
            free = object;
        }
    }
    // SAFETY: the header fits in front of the first object.
    unsafe {
        page.write(Page {
            next: null_mut(),
            previous: null_mut(),
            free,
            used: 0,
        });
    }
}

#[cfg(target_os = "none")]
pub struct SpellxAllocator(Heap<'static>);

// SAFETY: the heap hands out memory of the direct map that is large enough, aligned to
// the size class or to a frame, never overlaps and stays valid until `dealloc`.
#[cfg(target_os = "none")]
unsafe impl GlobalAlloc for SpellxAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // A null pointer lets the caller handle the failure. Without a handler, `alloc`
        // panics and names the size.
        self.0.allocate(layout).map_or(null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(pointer) = NonNull::new(ptr) {
            self.0.deallocate(pointer, layout);
        }
    }
}

/// Number of small objects that the kernel has allocated.
#[cfg(target_os = "none")]
pub fn objects() -> usize {
    ALLOCATOR.0.objects()
}

#[cfg(target_os = "none")]
#[global_allocator]
pub static ALLOCATOR: SpellxAllocator = SpellxAllocator(Heap::new(&frame::GLOBAL));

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

    fn small(size: usize) -> Layout {
        Layout::from_size_align(size, 8).expect("layout")
    }

    #[test]
    fn small_objects_share_a_page_and_the_last_one_returns_it() {
        let buffer = Buffer::new(4);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let start = allocator.stats();
        let heap = Heap::new(&allocator);
        let first = heap.allocate(small(100)).expect("first");
        let second = heap.allocate(small(65)).expect("second");
        assert_eq!(allocator.stats().used, 1);
        assert_ne!(first, second);
        let other_class = heap.allocate(small(600)).expect("other class");
        assert_eq!(allocator.stats().used, 2);
        heap.deallocate(first, small(100));
        heap.deallocate(other_class, small(600));
        assert_eq!(allocator.stats().used, 1);
        heap.deallocate(second, small(65));
        assert_eq!(allocator.stats(), start);
    }

    #[test]
    fn objects_never_overlap_in_any_order_of_release() {
        let buffer = Buffer::new(64);
        let allocator = FrameAllocator::new();
        allocator
            .init(&[buffer.region()], &[])
            .expect("init succeeds");
        let start = allocator.stats();
        let heap = Heap::new(&allocator);
        let mut live: Vec<(NonNull<u8>, Layout, u8)> = Vec::new();
        let mut random = 1u64;
        for step in 0..20_000u32 {
            random = random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let value = random >> 33;
            if live.len() < 120 && value % 5 < 3 {
                let size = 1 + (value / 7) as usize % 1500;
                let align = 1usize << ((value / 11) % 8);
                let layout = Layout::from_size_align(size, align).expect("layout");
                let Some(pointer) = heap.allocate(layout) else {
                    continue;
                };
                assert!((pointer.as_ptr() as usize).is_multiple_of(align));
                let mark = step as u8;
                // SAFETY: the allocation has at least `size` writable bytes.
                unsafe { core::ptr::write_bytes(pointer.as_ptr(), mark, size) };
                live.push((pointer, layout, mark));
            } else if !live.is_empty() {
                let index = (value / 13) as usize % live.len();
                let (pointer, layout, mark) = live.swap_remove(index);
                // SAFETY: the allocation is live and was filled above.
                let bytes = unsafe { core::slice::from_raw_parts(pointer.as_ptr(), layout.size()) };
                assert!(bytes.iter().all(|byte| *byte == mark));
                heap.deallocate(pointer, layout);
            }
        }
        for (pointer, layout, _) in live {
            heap.deallocate(pointer, layout);
        }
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
    fn zero_sized_allocation_still_gets_memory() {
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
}

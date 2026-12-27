// SPDX-License-Identifier: GPL-2.0-only

//! The kernel heap.
//!
//! Small allocations share pages: every page belongs to one size class and keeps its
//! free objects in a list inside the objects. Larger ones take whole frames. A page
//! goes back to the frame allocator with its last object, so memory that the kernel
//! no longer needs is available to programs.
//!
//! Each CPU keeps a few freed objects of every class and hands them out again without
//! touching anything that the other CPUs use. It takes and returns them in batches.
//! When the frame allocator has nothing left, the heap collects what the CPUs keep
//! before it reports a failure.
//!
//! The last memory is only for small allocations. A copy of a file or of a program can fail with
//! an error, but most of the kernel cannot go on without memory for its own lists.

use core::alloc::Layout;
use core::ptr::{null_mut, NonNull};

#[cfg(target_os = "none")]
use core::alloc::GlobalAlloc;

use crate::cpu::{self, MAX_CPUS};
use crate::faults;
use crate::mm::frame;
use crate::mm::frame::{FrameAllocator, FRAME_SIZE, KERNEL_RESERVE};
use crate::spin::SpinLock;

/// Object sizes. A page of the largest class still holds three objects.
const CLASSES: [usize; 7] = [16, 32, 64, 128, 256, 512, 1024];

/// Allocations of this many frames or more leave `KERNEL_RESERVE` to the others.
const LARGE: usize = 16;

/// Number of size classes. That many pages can be in use only in part.
pub const CLASS_COUNT: usize = CLASSES.len();

/// The most objects of each class that a CPU keeps: at most a page of memory.
const CACHED: [usize; CLASS_COUNT] = {
    let mut limits = [32; CLASS_COUNT];
    let mut class = 0;
    while class < CLASS_COUNT {
        if limits[class] * CLASSES[class] > FRAME_SIZE {
            limits[class] = FRAME_SIZE / CLASSES[class];
        }
        class += 1;
    }
    limits
};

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
    pages: [*mut Page; CLASS_COUNT],
}

// SAFETY: the pages belong to the heap, and the lock around the lists serialises
// every access to them.
unsafe impl Send for Classes {}

/// Free objects of one class. Each one starts with the address of the next.
#[derive(Clone, Copy)]
struct FreeList {
    first: *mut u8,
    count: usize,
}

impl FreeList {
    const EMPTY: Self = Self {
        first: null_mut(),
        count: 0,
    };

    fn pop(&mut self) -> Option<NonNull<u8>> {
        let object = NonNull::new(self.first)?;
        // SAFETY: `push` wrote the address of the next object there, and nothing else
        // uses an object in the list.
        self.first = unsafe { object.cast::<*mut u8>().read() };
        self.count -= 1;
        Some(object)
    }

    /// # Safety
    ///
    /// The caller gives up `object`, which has to be a live object of this heap and of
    /// the class of the list.
    unsafe fn push(&mut self, object: NonNull<u8>) {
        // SAFETY: every class has room for an address and is aligned for it.
        unsafe { object.cast::<*mut u8>().write(self.first) };
        self.first = object.as_ptr();
        self.count += 1;
    }
}

/// What one CPU keeps. It has cache lines of its own.
#[repr(align(64))]
struct CpuCache(SpinLock<Cached>);

struct Cached {
    free: [FreeList; CLASS_COUNT],
    /// Objects allocated on this CPU less those freed on it. Only the sum over all
    /// CPUs is a count.
    objects: usize,
}

// SAFETY: the objects in the lists belong to the heap, and the lock around the lists
// serialises every access to them.
unsafe impl Send for Cached {}

/// Allocator backed by the frames of a frame allocator.
pub struct Heap<'a> {
    allocator: &'a FrameAllocator,
    /// Taken after the lock of a CPU's cache.
    classes: SpinLock<Classes>,
    caches: [CpuCache; MAX_CPUS],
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
                pages: [null_mut(); CLASS_COUNT],
            }),
            caches: [const {
                CpuCache(SpinLock::new(Cached {
                    free: [FreeList::EMPTY; CLASS_COUNT],
                    objects: 0,
                }))
            }; MAX_CPUS],
        }
    }

    /// Number of small objects in use. Exact only while no CPU allocates or frees.
    pub fn objects(&self) -> usize {
        self.caches.iter().fold(0, |sum: usize, cache| {
            sum.wrapping_add(cache.0.lock().objects)
        })
    }

    /// Allocates memory with undefined contents.
    pub fn allocate(&self, layout: Layout) -> Option<NonNull<u8>> {
        let class = class_of(layout);
        if class.is_none() && layout.align() > FRAME_SIZE {
            return None;
        }
        let allocate = || match class {
            Some(class) => self.allocate_object(cpu::current_id(), class),
            None => self.allocate_frames(layout.size().div_ceil(FRAME_SIZE)),
        };
        allocate().or_else(|| {
            self.release_cached();
            allocate()
        })
    }

    pub fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        match class_of(layout) {
            Some(class) => self.deallocate_object(cpu::current_id(), ptr, class),
            None => self.free_frames(ptr, layout.size().div_ceil(FRAME_SIZE)),
        }
    }

    /// Takes back the objects that the CPUs keep, so that pages without an object in use
    /// return to the frame allocator.
    pub fn release_cached(&self) {
        for cache in &self.caches {
            let mut cached = cache.0.lock();
            for (class, list) in cached.free.iter_mut().enumerate() {
                self.return_objects(list, class, 0);
            }
        }
    }

    fn allocate_frames(&self, count: usize) -> Option<NonNull<u8>> {
        if count >= LARGE {
            let wanted = count.checked_add(KERNEL_RESERVE)?;
            let enough = if core::ptr::eq(self.allocator, &frame::GLOBAL) {
                frame::make_free(wanted)
            } else {
                self.allocator.stats().free >= wanted
            };
            if !enough || faults::strikes() {
                return None;
            }
        }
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

    /// `cpu` is only a hint: a lock guards the cache of every CPU.
    fn allocate_object(&self, cpu: usize, class: usize) -> Option<NonNull<u8>> {
        let mut cached = self.caches.get(cpu)?.0.lock();
        let list = cached.free.get_mut(class)?;
        if list.count == 0 {
            self.take_objects(list, class, CACHED.get(class)?.div_ceil(2));
        }
        let object = list.pop()?;
        cached.objects = cached.objects.wrapping_add(1);
        Some(object)
    }

    fn deallocate_object(&self, cpu: usize, object: NonNull<u8>, class: usize) {
        let (Some(cache), Some(&limit)) = (self.caches.get(cpu), CACHED.get(class)) else {
            return;
        };
        let mut cached = cache.0.lock();
        cached.objects = cached.objects.wrapping_sub(1);
        let Some(list) = cached.free.get_mut(class) else {
            return;
        };
        if list.count == limit {
            self.return_objects(list, class, limit / 2);
        }
        // SAFETY: the caller returns an object of this class.
        unsafe { list.push(object) };
    }

    /// Moves up to `count` objects from the pages to `list`. Uses a new page only for
    /// the first one.
    fn take_objects(&self, list: &mut FreeList, class: usize, count: usize) {
        let mut classes = self.classes.lock();
        let Some(head) = classes.pages.get_mut(class) else {
            return;
        };
        while list.count < count {
            if head.is_null() {
                if list.count != 0 {
                    return;
                }
                let (Some(page), Some(&size)) = (self.allocate_frames(1), CLASSES.get(class))
                else {
                    return;
                };
                *head = page.cast::<Page>().as_ptr();
                // SAFETY: the page is new, aligned and as large as a frame.
                unsafe { format_page(*head, size) };
            }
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
                if let Some(object) = NonNull::new(object) {
                    list.push(object);
                }
            }
        }
    }

    /// Moves objects from `list` back to their pages until `keep` are left.
    fn return_objects(&self, list: &mut FreeList, class: usize, keep: usize) {
        if list.count <= keep {
            return;
        }
        let mut classes = self.classes.lock();
        let Some(head) = classes.pages.get_mut(class) else {
            return;
        };
        while list.count > keep {
            let Some(object) = list.pop() else {
                return;
            };
            self.return_object(head, object);
        }
    }

    /// `head` is the locked list of pages for the class of the object, which nothing
    /// uses any more.
    fn return_object(&self, head: &mut *mut Page, object: NonNull<u8>) {
        let object = object.as_ptr();
        let page = object
            .map_addr(|address| address & !(FRAME_SIZE - 1))
            .cast::<Page>();
        // SAFETY: the object belongs to this class, so its page starts with a `Page` that
        // this heap wrote, and nothing else uses the object. The lock is held.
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

/// Returns the free objects that the CPUs keep to the pages they came from.
#[cfg(target_os = "none")]
pub fn release_cached() {
    ALLOCATOR.0.release_cached();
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
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let start = allocator.stats();
        let heap = Heap::new(&allocator);
        let first = heap.allocate(small(100)).expect("first");
        let second = heap.allocate(small(65)).expect("second");
        assert_eq!(allocator.stats().used, 1);
        assert_ne!(first, second);
        let other_class = heap.allocate(small(600)).expect("other class");
        assert_eq!(allocator.stats().used, 2);
        assert_eq!(heap.objects(), 3);
        heap.deallocate(first, small(100));
        heap.deallocate(other_class, small(600));
        heap.release_cached();
        assert_eq!(allocator.stats().used, 1);
        heap.deallocate(second, small(65));
        heap.release_cached();
        assert_eq!(heap.objects(), 0);
        assert_eq!(allocator.stats(), start);
    }

    #[test]
    fn objects_never_overlap_in_any_order_of_release() {
        let buffer = Buffer::new(64);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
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
        heap.release_cached();
        assert_eq!(allocator.stats(), start);
    }

    #[test]
    fn large_allocations_leave_the_last_memory_to_small_ones() {
        let buffer = Buffer::new(KERNEL_RESERVE + 2 * LARGE);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        let frames = |count| Layout::from_size_align(count * FRAME_SIZE, 8).expect("layout");
        assert!(heap.allocate(frames(2 * LARGE + 1)).is_none());
        let first = heap.allocate(frames(LARGE)).expect("above the reserve");
        heap.allocate(frames(LARGE)).expect("the reserve is left");
        assert!(heap.allocate(frames(LARGE)).is_none());
        assert!(heap.allocate(frames(usize::MAX / FRAME_SIZE / 4)).is_none());
        heap.allocate(frames(LARGE - 1)).expect("a smaller one");
        heap.allocate(small(100)).expect("a small one");
        heap.deallocate(first, frames(LARGE));
        assert!(heap.allocate(frames(LARGE)).is_none());
    }

    #[test]
    fn large_allocation_uses_multiple_contiguous_frames_and_is_reused() {
        let buffer = Buffer::new(6);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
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
            .init_with_heap(&[buffer.region()], &[])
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
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        let layout = Layout::from_size_align(0, 8).expect("layout");
        let pointer = heap.allocate(layout).expect("allocation");
        assert_eq!(allocator.stats().used, 1);
        heap.deallocate(pointer, layout);
        heap.release_cached();
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn a_cpu_keeps_a_limited_number_of_free_objects() {
        let buffer = Buffer::new(64);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        for (class, limit) in CACHED.iter().enumerate() {
            assert!((4..=32).contains(limit) && limit * CLASSES[class] <= FRAME_SIZE);
            let live: Vec<_> = (0..100)
                .map(|_| heap.allocate_object(1, class).expect("object"))
                .collect();
            for object in live {
                heap.deallocate_object(1, object, class);
                assert!(heap.caches[1].0.lock().free[class].count <= *limit);
            }
        }
        heap.release_cached();
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn objects_freed_on_another_cpu_return_to_their_page() {
        let buffer = Buffer::new(64);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        std::thread::scope(|scope| {
            for cpu in 0..4 {
                let heap = &heap;
                scope.spawn(move || {
                    for round in 0..200usize {
                        let class = round % CLASS_COUNT;
                        let live: Vec<_> = (0..20)
                            .map(|_| heap.allocate_object(cpu, class).expect("object"))
                            .collect();
                        for object in &live {
                            // SAFETY: the object is live and at least 16 bytes long.
                            unsafe { object.cast::<usize>().write(cpu) };
                        }
                        for object in live {
                            // SAFETY: as above.
                            assert_eq!(unsafe { object.cast::<usize>().read() }, cpu);
                            heap.deallocate_object((cpu + round) % 4, object, class);
                        }
                    }
                });
            }
        });
        assert_eq!(heap.objects(), 0);
        heap.release_cached();
        assert_eq!(allocator.stats().used, 0);
    }

    #[test]
    fn memory_that_other_cpus_keep_is_used_before_an_allocation_fails() {
        let buffer = Buffer::new(2);
        let allocator = FrameAllocator::new();
        allocator
            .init_with_heap(&[buffer.region()], &[])
            .expect("init succeeds");
        let heap = Heap::new(&allocator);
        for cpu in [1, 2] {
            let object = heap.allocate_object(cpu, cpu).expect("object");
            heap.deallocate_object(cpu, object, cpu);
        }
        assert_eq!(allocator.stats().free, 0);
        let layout = Layout::from_size_align(2 * FRAME_SIZE, 8).expect("layout");
        assert!(heap.allocate(layout).is_some());
        assert!(heap.allocate(small(8)).is_none());
    }
}

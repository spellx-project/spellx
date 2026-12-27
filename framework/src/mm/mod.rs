// SPDX-License-Identifier: GPL-2.0-only

pub mod frame;
pub mod heap;
#[cfg(target_os = "none")]
pub mod kernel;
pub mod paging;

pub use frame::{
    Frame, FrameAllocator, FrameError, FrameRange, FrameSpan, FrameStats, SharedBytes, FRAME_SIZE,
    GLOBAL,
};
pub use heap::Heap;
pub use paging::{
    AArch64, Mapping, PageTable, PageTableArch, PageTableError, RiscV, Section, SectionKind,
    TableStorage, PAGE_SIZE,
};

#[cfg(target_os = "none")]
pub(crate) use kernel::is_stack;
#[cfg(target_os = "none")]
pub use kernel::{
    flush_memory_range, protections, read_only_report, seal, selftest_write_read_only,
    virtual_page_mapped, MemoryInfo, MmError, Protections, ReadOnlyPlace, ReadOnlyReport,
};

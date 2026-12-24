// SPDX-License-Identifier: GPL-2.0-only

//! Per-process user page tables, validated user copies and user mode entry.

use alloc::vec::Vec;
use core::fmt;

use crate::mm::asid;
use crate::mm::frame::{self, FrameSpan, SharedBytes};
use crate::mm::paging::{
    Mapping, PageTable, PageTableArch, PageTableError, TableStorage, PAGE_SIZE,
};
use crate::trap::TrapFrame;

#[cfg(target_arch = "aarch64")]
use crate::mm::paging::AArch64 as Platform;
#[cfg(target_arch = "riscv64")]
use crate::mm::paging::RiscV;

#[cfg(target_arch = "riscv64")]
type Platform = RiscV<false>;

const MAX_USER_COPY: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserError {
    PageTable(PageTableError),
    OutOfMemory,
    KernelRootMissing,
    NotUserMapping,
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageTable(error) => write!(f, "page table error: {error}"),
            Self::OutOfMemory => f.write_str("out of memory"),
            Self::KernelRootMissing => f.write_str("kernel page tables are not active"),
            Self::NotUserMapping => f.write_str("mapping is not a user mapping"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserCopyError {
    Overflow,
    TooLarge,
    BadPointer,
    NotWritable,
}

impl fmt::Display for UserCopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Overflow => "user range overflows",
            Self::TooLarge => "user copy exceeds the limit",
            Self::BadPointer => "user pointer is not mapped",
            Self::NotWritable => "user page is not writable",
        })
    }
}

struct UserStorage {
    tables: Vec<usize>,
}

impl UserStorage {
    fn new() -> Self {
        Self { tables: Vec::new() }
    }
}

impl TableStorage for UserStorage {
    fn alloc_table(&mut self) -> Option<usize> {
        let frame = frame::GLOBAL.allocate()?;
        let address = frame.leak();
        self.tables.push(address);
        Some(address)
    }

    fn read_entry(&self, table: usize, index: usize) -> u64 {
        let address = frame::GLOBAL
            .virtual_address(table)
            .checked_add(index.saturating_mul(8));
        match address {
            Some(address) => {
                // SAFETY: page-table frames are owned by this storage and are
                // reachable through the kernel direct map.
                unsafe { core::ptr::read_volatile(address as *const u64) }
            }
            None => 0,
        }
    }

    fn write_entry(&mut self, table: usize, index: usize, value: u64) {
        let address = frame::GLOBAL
            .virtual_address(table)
            .checked_add(index.saturating_mul(8));
        if let Some(address) = address {
            // SAFETY: page-table frames are owned by this storage and are
            // reachable through the kernel direct map.
            unsafe { core::ptr::write_volatile(address as *mut u64, value) };
        }
    }
}

impl Drop for UserStorage {
    fn drop(&mut self) {
        for table in &self.tables {
            let _ = frame::GLOBAL.free_range(*table, 1);
        }
    }
}

/// The page-table root of a [`UserSpace`]. Only a live space hands one out, so
/// kernel code cannot make up an address to walk or to run from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserRoot {
    table: usize,
    tag: u16,
}

pub struct UserSpace {
    table: PageTable<Platform, UserStorage>,
    tag: asid::Tag,
}

impl UserSpace {
    pub fn new() -> Result<Self, UserError> {
        let storage = UserStorage::new();
        #[allow(unused_mut)]
        let mut table = PageTable::<Platform, _>::new(storage).map_err(UserError::PageTable)?;
        #[cfg(target_arch = "riscv64")]
        {
            let kernel_root =
                crate::mm::kernel::kernel_root_physical().ok_or(UserError::KernelRootMissing)?;
            let mut index = 256usize;
            while index < Platform::ENTRY_COUNT {
                let entry = read_physical_u64(
                    kernel_root
                        .checked_add(index.saturating_mul(8))
                        .ok_or(UserError::KernelRootMissing)?,
                )
                .ok_or(UserError::KernelRootMissing)?;
                if entry != 0 {
                    table
                        .set_root_entry(index, entry)
                        .map_err(UserError::PageTable)?;
                }
                index += 1;
            }
        }
        Ok(Self {
            table,
            tag: asid::Tag::new(),
        })
    }

    pub fn root(&self) -> UserRoot {
        UserRoot {
            table: self.table.root(),
            tag: self.tag.value(),
        }
    }

    /// Maps all of `span`. The caller keeps the span alive until the mapping is
    /// gone from every CPU.
    pub fn map_span(
        &mut self,
        va: usize,
        span: &FrameSpan,
        mapping: Mapping,
    ) -> Result<(), UserError> {
        if !mapping.is_user() || (mapping.writable() && mapping.executable()) {
            return Err(UserError::NotUserMapping);
        }
        if mapping.executable() {
            let address = frame::GLOBAL.virtual_address(span.base());
            crate::arch::sync_instruction_cache(address, span.len());
        }
        self.table
            .map_range(va, span.base(), span.len(), mapping)
            .map_err(UserError::PageTable)?;
        // The program may go on right after this without another entry.
        crate::arch::publish_mappings();
        // A RISC-V CPU can remember that a page was missing, and the program may have
        // run on others before.
        #[cfg(target_arch = "riscv64")]
        self.tag.expire();
        Ok(())
    }

    pub fn unmap_range(&mut self, va: usize, len: usize) -> Result<(), UserError> {
        self.table
            .unmap_range(va, len)
            .map_err(UserError::PageTable)
    }
}

/// Invalidates user translations on the current CPU without changing the
/// active address-space root. Safe to call from an interrupt handler.
pub fn flush_local_tlb() {
    #[cfg(all(
        target_os = "none",
        any(target_arch = "aarch64", target_arch = "riscv64")
    ))]
    {
        crate::arch::flush_user_tlb();
    }
}

fn read_physical_u64(address: usize) -> Option<u64> {
    let virt = frame::GLOBAL.virtual_address(address);
    // SAFETY: the coordinator only reads page-table entries at physical
    // addresses derived from validated page-table roots.
    Some(unsafe { core::ptr::read_volatile(virt as *const u64) })
}

fn walk_user(root: UserRoot, va: usize) -> Option<(usize, Mapping)> {
    let mut table = root.table;
    let mut level = Platform::ROOT_LEVEL;
    loop {
        let index = Platform::index(va, level)?;
        if index >= Platform::ENTRY_COUNT {
            return None;
        }
        let entry_address = table.checked_add(index.saturating_mul(8))?;
        let entry = read_physical_u64(entry_address)?;
        if level == Platform::LEAF_LEVEL {
            let mapping = Platform::decode_mapping(entry)?;
            let base = Platform::leaf_address(entry)?;
            let offset = va & (PAGE_SIZE - 1);
            return Some((base.checked_add(offset)?, mapping));
        }
        if entry == 0 {
            return None;
        }
        table = Platform::table_address(entry)?;
        level = Platform::child_level(level)?;
    }
}

pub fn copy_from_user(root: UserRoot, va: usize, len: usize) -> Result<Vec<u8>, UserCopyError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if len > MAX_USER_COPY {
        return Err(UserCopyError::TooLarge);
    }
    let end = va.checked_add(len).ok_or(UserCopyError::Overflow)?;
    let mut output = alloc::vec![0u8; len];
    let mut cursor = va;
    while cursor < end {
        let (physical, mapping) = walk_user(root, cursor).ok_or(UserCopyError::BadPointer)?;
        if !mapping.is_user() || !mapping.readable() {
            return Err(UserCopyError::BadPointer);
        }
        let page_offset = cursor & (PAGE_SIZE - 1);
        let available = PAGE_SIZE - page_offset;
        let take = (end - cursor).min(available);
        let virt = frame::GLOBAL.virtual_address(physical);
        let offset = cursor - va;
        let target = output
            .get_mut(offset..offset + take)
            .ok_or(UserCopyError::Overflow)?;
        // SAFETY: the physical range belongs to a validated user page and is
        // reachable through the kernel direct map.
        let source = unsafe { SharedBytes::from_raw(virt, take) };
        source.read(0, target);
        cursor = cursor.checked_add(take).ok_or(UserCopyError::Overflow)?;
    }
    Ok(output)
}

pub fn copy_to_user(root: UserRoot, va: usize, data: &[u8]) -> Result<(), UserCopyError> {
    if data.is_empty() {
        return Ok(());
    }
    if data.len() > MAX_USER_COPY {
        return Err(UserCopyError::TooLarge);
    }
    let end = va.checked_add(data.len()).ok_or(UserCopyError::Overflow)?;
    let mut cursor = va;
    while cursor < end {
        let (_, mapping) = walk_user(root, cursor).ok_or(UserCopyError::BadPointer)?;
        if !mapping.is_user() || !mapping.writable() {
            return Err(UserCopyError::NotWritable);
        }
        let page_offset = cursor & (PAGE_SIZE - 1);
        let available = PAGE_SIZE - page_offset;
        let take = (end - cursor).min(available);
        cursor = cursor.checked_add(take).ok_or(UserCopyError::Overflow)?;
    }

    let mut offset = 0usize;
    let mut cursor = va;
    while offset < data.len() {
        let (physical, _) = walk_user(root, cursor).ok_or(UserCopyError::BadPointer)?;
        let page_offset = cursor & (PAGE_SIZE - 1);
        let available = PAGE_SIZE - page_offset;
        let remaining = data.len() - offset;
        let take = remaining.min(available);
        let source = data
            .get(offset..offset.saturating_add(take))
            .ok_or(UserCopyError::BadPointer)?;
        let virt = frame::GLOBAL.virtual_address(physical);
        for (index, byte) in source.iter().enumerate() {
            // SAFETY: the destination was validated as writable user memory and is
            // reachable through the kernel direct map. A volatile write tolerates
            // a program that uses the same memory on another CPU.
            unsafe { core::ptr::write_volatile((virt + index) as *mut u8, *byte) };
        }
        offset = offset.saturating_add(take);
        cursor = cursor.checked_add(take).ok_or(UserCopyError::Overflow)?;
    }
    Ok(())
}

pub fn validate_user_range(
    root: UserRoot,
    va: usize,
    len: usize,
    writable: bool,
) -> Result<(), UserCopyError> {
    if len == 0 {
        return Ok(());
    }
    if len > MAX_USER_COPY {
        return Err(UserCopyError::TooLarge);
    }
    let end = va.checked_add(len).ok_or(UserCopyError::Overflow)?;
    let mut cursor = va;
    while cursor < end {
        let (_, mapping) = walk_user(root, cursor).ok_or(UserCopyError::BadPointer)?;
        if !mapping.is_user() || !mapping.readable() || (writable && !mapping.writable()) {
            return Err(if writable {
                UserCopyError::NotWritable
            } else {
                UserCopyError::BadPointer
            });
        }
        let page_offset = cursor & (PAGE_SIZE - 1);
        let available = PAGE_SIZE - page_offset;
        let take = (end - cursor).min(available);
        cursor = cursor.checked_add(take).ok_or(UserCopyError::Overflow)?;
    }
    Ok(())
}

extern "C" {
    fn spellx_enter_user(root: usize, frame: *const TrapFrame) -> usize;
    fn spellx_return_to_kernel() -> !;
}

pub fn enter_user(root: UserRoot, frame: &TrapFrame) -> usize {
    let _ = crate::arch::disable_interrupts();
    if asid::needs_flush(root.tag, crate::cpu::current_id()) {
        // The tag is not active yet, so nothing can come back before the switch.
        crate::arch::flush_tag(root.tag);
    }
    let table = crate::arch::tagged_root(root.table, root.tag);
    // SAFETY: the caller supplies a live user page-table root and a valid trap
    // frame; the assembly routine restores only kernel context on return.
    let result = unsafe { spellx_enter_user(table, frame as *const TrapFrame) };
    crate::arch::enable_interrupts();
    result
}

pub fn switch_to_kernel_page_tables() {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch::aarch64::clear_user_page_tables();
    }
    #[cfg(target_arch = "riscv64")]
    {
        if let Some(root) = crate::mm::kernel::kernel_root_physical() {
            // Tag 0 holds no translation that the kernel would use by mistake: pages of
            // programs are closed to it.
            crate::arch::riscv64::write_satp(crate::arch::tagged_root(root, 0) as u64);
            crate::arch::riscv64::clear_sum_mxr();
        }
    }
}

pub fn leave_user() -> ! {
    switch_to_kernel_page_tables();
    // SAFETY: called only from a trap taken after enter_user saved the kernel
    // context; the assembly return path restores that context.
    unsafe { spellx_return_to_kernel() }
}

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(include_str!("user/aarch64.S"));
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(include_str!("user/riscv64.S"));

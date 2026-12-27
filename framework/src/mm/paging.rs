// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;
use core::marker::PhantomData;

pub const PAGE_SIZE: usize = 4096;

/// The only memory access permissions the kernel can express.
///
/// The enum has no public fields or constructors for raw bit patterns, so a
/// writable and executable mapping cannot be represented at the type level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapping {
    ReadOnly,
    ReadWrite,
    ReadExecute,
    Device,
    /// Memory shared with a device that does not see the data cache.
    Uncached,
    UserReadOnly,
    UserReadWrite,
    UserReadExecute,
}

impl Mapping {
    pub fn readable(self) -> bool {
        true
    }

    pub fn writable(self) -> bool {
        matches!(
            self,
            Self::ReadWrite | Self::Device | Self::Uncached | Self::UserReadWrite
        )
    }

    pub fn executable(self) -> bool {
        matches!(self, Self::ReadExecute | Self::UserReadExecute)
    }

    pub fn is_device(self) -> bool {
        matches!(self, Self::Device)
    }

    pub fn is_user(self) -> bool {
        matches!(
            self,
            Self::UserReadOnly | Self::UserReadWrite | Self::UserReadExecute
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Text,
    Rodata,
    Data,
    Stack,
    Device,
}

impl SectionKind {
    pub fn mapping(kind: Self) -> Mapping {
        match kind {
            Self::Text => Mapping::ReadExecute,
            Self::Rodata => Mapping::ReadOnly,
            Self::Data | Self::Stack => Mapping::ReadWrite,
            Self::Device => Mapping::Device,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub start: usize,
    pub end: usize,
    pub kind: SectionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTableError {
    InvalidAlignment,
    InvalidLength,
    AddressOverflow,
    AddressOutOfRange,
    AlreadyMapped,
    NotMapped,
    OutOfMemory,
    InvalidDescriptor,
    InvalidTableAddress,
}

impl fmt::Display for PageTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidAlignment => "address is not page aligned",
            Self::InvalidLength => "length is not a multiple of the page size",
            Self::AddressOverflow => "address range overflows",
            Self::AddressOutOfRange => "address is outside the architecture range",
            Self::AlreadyMapped => "page is already mapped",
            Self::NotMapped => "page is not mapped",
            Self::OutOfMemory => "no memory for a page table",
            Self::InvalidDescriptor => "invalid page table descriptor",
            Self::InvalidTableAddress => "page table address is not a valid page",
        })
    }
}

/// Safe abstraction over the memory backing page tables.
///
/// Implementations return zeroed tables from `alloc_table`; the builder never
/// touches table memory directly.
pub trait TableStorage {
    fn alloc_table(&mut self) -> Option<usize>;
    fn read_entry(&self, table: usize, index: usize) -> u64;
    fn write_entry(&mut self, table: usize, index: usize, value: u64);
}

/// Architecture-specific descriptor encoding and page table geometry.
pub trait PageTableArch {
    const ROOT_LEVEL: usize;
    const LEAF_LEVEL: usize;
    const ENTRY_COUNT: usize;

    fn index(va: usize, level: usize) -> Option<usize>;
    fn table_descriptor(table_addr: usize) -> u64;
    fn leaf_descriptor(pa: usize, mapping: Mapping) -> u64;
    /// A leaf for all addresses below one entry of a higher level, where the hardware
    /// allows that.
    fn block_descriptor(pa: usize, mapping: Mapping, level: usize) -> Option<u64>;
    /// The address and the permissions of a block, if the entry is one.
    fn block_parts(entry: u64) -> Option<(usize, Mapping)>;
    fn table_address(entry: u64) -> Option<usize>;
    fn leaf_address(entry: u64) -> Option<usize>;
    fn decode_mapping(entry: u64) -> Option<Mapping>;
    fn child_level(level: usize) -> Option<usize>;
    fn valid_va(va: usize) -> bool;
    fn valid_pa(pa: usize) -> bool;

    fn leaf_writable(entry: u64) -> bool {
        Self::decode_mapping(entry).is_some_and(|mapping| mapping.writable())
    }

    fn leaf_executable(entry: u64) -> bool {
        Self::decode_mapping(entry).is_some_and(|mapping| mapping.executable())
    }
}

/// AArch64 4 KiB granules with four levels (48-bit virtual addresses).
pub struct AArch64;

impl AArch64 {
    /// Attr0 is normal write-back memory, Attr1 is Device-nGnRE and Attr2 is normal
    /// memory that is not cached. The boot code sets the same value.
    pub const MAIR_EL1: u64 = 0x0000_0000_0044_04ff;
    /// 48-bit VA, 4 KiB granule, inner/outer write-back write-allocate.
    pub const TCR_EL1_4KB_48BIT: u64 = 0x0000_0000_0000_3510;

    const VALID: u64 = 0b11;
    const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;
    const AF: u64 = 1 << 10;
    const UXN: u64 = 1 << 54;
    const PXN: u64 = 1 << 53;

    fn level_shift(level: usize) -> Option<usize> {
        match level {
            0 => Some(39),
            1 => Some(30),
            2 => Some(21),
            3 => Some(12),
            _ => None,
        }
    }
}

impl PageTableArch for AArch64 {
    const ROOT_LEVEL: usize = 0;
    const LEAF_LEVEL: usize = 3;
    const ENTRY_COUNT: usize = 512;

    fn index(va: usize, level: usize) -> Option<usize> {
        let shift = Self::level_shift(level)?;
        Some((va >> shift) & (Self::ENTRY_COUNT - 1))
    }

    fn table_descriptor(table_addr: usize) -> u64 {
        ((table_addr as u64) & Self::ADDR_MASK) | Self::VALID
    }

    fn leaf_descriptor(pa: usize, mapping: Mapping) -> u64 {
        let output = (pa as u64) & Self::ADDR_MASK;
        let (attr, shareability, ap, pxn, uxn) = match mapping {
            Mapping::ReadOnly => (0u64, 3u64, 2u64, 1u64, true),
            Mapping::ReadWrite => (0u64, 3u64, 0u64, 1u64, true),
            Mapping::ReadExecute => (0u64, 3u64, 2u64, 0u64, true),
            Mapping::Device => (1u64, 0u64, 0u64, 1u64, true),
            Mapping::Uncached => (2u64, 3u64, 0u64, 1u64, true),
            Mapping::UserReadOnly => (0u64, 3u64, 3u64, 1u64, true),
            Mapping::UserReadWrite => (0u64, 3u64, 1u64, 1u64, true),
            Mapping::UserReadExecute => (0u64, 3u64, 3u64, 1u64, false),
        };
        let mut entry = output
            | Self::VALID
            | Self::AF
            | (attr << 2)
            | (ap << 6)
            | (shareability << 8)
            | (pxn << 53);
        if uxn {
            entry |= Self::UXN;
        }
        entry
    }

    fn block_descriptor(pa: usize, mapping: Mapping, level: usize) -> Option<u64> {
        // Bit 1 tells a table or page from a block.
        matches!(level, 1 | 2).then(|| Self::leaf_descriptor(pa, mapping) & !0b10)
    }

    fn block_parts(entry: u64) -> Option<(usize, Mapping)> {
        let leaf = (entry & 0b11 == 0b01).then_some(entry | 0b10)?;
        Some((Self::leaf_address(leaf)?, Self::decode_mapping(leaf)?))
    }

    fn table_address(entry: u64) -> Option<usize> {
        if entry & Self::VALID != Self::VALID {
            return None;
        }
        let address = entry & Self::ADDR_MASK;
        if address == 0 {
            None
        } else {
            Some(address as usize)
        }
    }

    fn leaf_address(entry: u64) -> Option<usize> {
        if entry & Self::VALID != Self::VALID {
            return None;
        }
        Some((entry & Self::ADDR_MASK) as usize)
    }

    fn decode_mapping(entry: u64) -> Option<Mapping> {
        if entry & Self::VALID != Self::VALID || entry & Self::AF == 0 {
            return None;
        }
        let attr = (entry >> 2) & 0b111;
        let ap = (entry >> 6) & 0b11;
        let sh = (entry >> 8) & 0b11;
        let uxn = entry & Self::UXN != 0;
        let executable = entry & Self::PXN == 0;
        match attr {
            0 if sh == 3 => match (ap, executable) {
                (0, false) if uxn => Some(Mapping::ReadWrite),
                (2, false) if uxn => Some(Mapping::ReadOnly),
                (2, true) if uxn => Some(Mapping::ReadExecute),
                (1, false) if uxn => Some(Mapping::UserReadWrite),
                (3, false) if uxn => Some(Mapping::UserReadOnly),
                // The kernel itself never executes it.
                (3, false) if !uxn => Some(Mapping::UserReadExecute),
                _ => None,
            },
            1 if sh == 0 && ap == 0 && !executable && uxn => Some(Mapping::Device),
            2 if sh == 3 && ap == 0 && !executable && uxn => Some(Mapping::Uncached),
            _ => None,
        }
    }

    fn child_level(level: usize) -> Option<usize> {
        if level >= Self::LEAF_LEVEL {
            None
        } else {
            Some(level + 1)
        }
    }

    fn valid_va(va: usize) -> bool {
        !((1usize << 48)..0xffff_0000_0000_0000).contains(&va)
    }

    fn valid_pa(pa: usize) -> bool {
        (pa as u64) < (1u64 << 48)
    }
}

/// RISC-V Sv39 with 4 KiB pages and optional Svpbmt.
pub struct RiscV<const SVPBMT: bool>;

impl<const SVPBMT: bool> RiscV<SVPBMT> {
    const VALID: u64 = 1 << 0;
    const READ: u64 = 1 << 1;
    const WRITE: u64 = 1 << 2;
    const EXECUTE: u64 = 1 << 3;
    const USER: u64 = 1 << 4;
    const ACCESSED: u64 = 1 << 6;
    const DIRTY: u64 = 1 << 7;
    const PPN_MASK: u64 = (1u64 << 44) - 1;
    const PBMT_NC: u64 = 1u64 << 61;
    const PBMT_IO: u64 = 2u64 << 61;
}

impl<const SVPBMT: bool> PageTableArch for RiscV<SVPBMT> {
    const ROOT_LEVEL: usize = 2;
    const LEAF_LEVEL: usize = 0;
    const ENTRY_COUNT: usize = 512;

    fn index(va: usize, level: usize) -> Option<usize> {
        if level > Self::ROOT_LEVEL {
            return None;
        }
        let shift = 12 + 9 * level;
        Some((va >> shift) & (Self::ENTRY_COUNT - 1))
    }

    fn table_descriptor(table_addr: usize) -> u64 {
        let ppn = ((table_addr as u64) >> 12) & Self::PPN_MASK;
        (ppn << 10) | Self::VALID
    }

    fn leaf_descriptor(pa: usize, mapping: Mapping) -> u64 {
        let ppn = ((pa as u64) >> 12) & Self::PPN_MASK;
        let (flags, pbmt) = match mapping {
            Mapping::ReadOnly => (Self::READ | Self::ACCESSED, 0),
            Mapping::ReadWrite => (Self::READ | Self::WRITE | Self::ACCESSED | Self::DIRTY, 0),
            Mapping::ReadExecute => (Self::READ | Self::EXECUTE | Self::ACCESSED, 0),
            Mapping::Device => (
                Self::READ | Self::WRITE | Self::ACCESSED | Self::DIRTY,
                if SVPBMT { Self::PBMT_IO } else { 0 },
            ),
            Mapping::Uncached => (
                Self::READ | Self::WRITE | Self::ACCESSED | Self::DIRTY,
                if SVPBMT { Self::PBMT_NC } else { 0 },
            ),
            Mapping::UserReadOnly => (Self::READ | Self::USER | Self::ACCESSED, 0),
            Mapping::UserReadWrite => (
                Self::READ | Self::WRITE | Self::USER | Self::ACCESSED | Self::DIRTY,
                0,
            ),
            Mapping::UserReadExecute => {
                (Self::READ | Self::EXECUTE | Self::USER | Self::ACCESSED, 0)
            }
        };
        (ppn << 10) | flags | Self::VALID | pbmt
    }

    fn block_descriptor(pa: usize, mapping: Mapping, level: usize) -> Option<u64> {
        (level <= Self::ROOT_LEVEL).then(|| Self::leaf_descriptor(pa, mapping))
    }

    fn block_parts(entry: u64) -> Option<(usize, Mapping)> {
        Some((Self::leaf_address(entry)?, Self::decode_mapping(entry)?))
    }

    fn table_address(entry: u64) -> Option<usize> {
        if entry & Self::VALID == 0 {
            return None;
        }
        if entry & (Self::READ | Self::WRITE | Self::EXECUTE) != 0 {
            return None;
        }
        let ppn = (entry >> 10) & Self::PPN_MASK;
        Some((ppn << 12) as usize)
    }

    fn leaf_address(entry: u64) -> Option<usize> {
        if entry & Self::VALID == 0 {
            return None;
        }
        if entry & (Self::READ | Self::WRITE | Self::EXECUTE) == 0 {
            return None;
        }
        let ppn = (entry >> 10) & Self::PPN_MASK;
        Some((ppn << 12) as usize)
    }

    fn decode_mapping(entry: u64) -> Option<Mapping> {
        if entry & Self::VALID == 0 {
            return None;
        }
        let read = entry & Self::READ != 0;
        let write = entry & Self::WRITE != 0;
        let execute = entry & Self::EXECUTE != 0;
        let accessed = entry & Self::ACCESSED != 0;
        let dirty = entry & Self::DIRTY != 0;
        let user = entry & Self::USER != 0;
        let pbmt = (entry >> 61) & 0b11;
        if write && execute {
            return None;
        }
        if user {
            if pbmt != 0 {
                return None;
            }
            if read && write && !execute && accessed && dirty {
                return Some(Mapping::UserReadWrite);
            }
            if read && !write && execute && accessed && !dirty {
                return Some(Mapping::UserReadExecute);
            }
            if read && !write && !execute && accessed && !dirty {
                return Some(Mapping::UserReadOnly);
            }
            return None;
        }
        match pbmt {
            0 => {
                if read && write && !execute && accessed && dirty {
                    Some(Mapping::ReadWrite)
                } else if read && !write && execute && accessed && !dirty {
                    Some(Mapping::ReadExecute)
                } else if read && !write && !execute && accessed && !dirty {
                    Some(Mapping::ReadOnly)
                } else {
                    None
                }
            }
            1 if SVPBMT => {
                if read && write && !execute && accessed && dirty {
                    Some(Mapping::Uncached)
                } else {
                    None
                }
            }
            2 if SVPBMT => {
                // Without Svpbmt a device mapping is semantically identical to
                // a normal read/write mapping and decodes as such.
                if read && write && !execute && accessed && dirty {
                    Some(Mapping::Device)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn child_level(level: usize) -> Option<usize> {
        level.checked_sub(1)
    }

    fn valid_va(va: usize) -> bool {
        !((1usize << 38)..!((1usize << 38) - 1)).contains(&va)
    }

    fn valid_pa(pa: usize) -> bool {
        (pa as u64) < (1u64 << 56)
    }
}

pub struct PageTable<A: PageTableArch, S: TableStorage> {
    storage: S,
    root: usize,
    marker: PhantomData<A>,
}

impl<A: PageTableArch, S: TableStorage> PageTable<A, S> {
    pub fn new(mut storage: S) -> Result<Self, PageTableError> {
        let root = storage.alloc_table().ok_or(PageTableError::OutOfMemory)?;
        if !valid_table_address::<A>(root) {
            return Err(PageTableError::InvalidTableAddress);
        }
        Ok(Self {
            storage,
            root,
            marker: PhantomData,
        })
    }

    /// The page table with an existing root, for adding to it.
    pub fn from_root(storage: S, root: usize) -> Self {
        Self {
            storage,
            root,
            marker: PhantomData,
        }
    }

    pub fn root(&self) -> usize {
        self.root
    }

    pub fn root_entry(&self, index: usize) -> Option<u64> {
        if index >= A::ENTRY_COUNT {
            return None;
        }
        Some(self.storage.read_entry(self.root, index))
    }

    pub fn set_root_entry(&mut self, index: usize, value: u64) -> Result<(), PageTableError> {
        if index >= A::ENTRY_COUNT {
            return Err(PageTableError::AddressOutOfRange);
        }
        self.storage.write_entry(self.root, index, value);
        Ok(())
    }

    pub fn storage(&self) -> &S {
        &self.storage
    }

    pub fn into_storage(self) -> S {
        self.storage
    }

    pub fn map_page(
        &mut self,
        va: usize,
        pa: usize,
        mapping: Mapping,
    ) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) || !pa.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !A::valid_va(va) || !A::valid_pa(pa) {
            return Err(PageTableError::AddressOutOfRange);
        }
        self.write_leaf(va, A::LEAF_LEVEL, A::leaf_descriptor(pa, mapping))
    }

    /// Creates the tables on the way to `leaf_level` and writes the entry there.
    fn write_leaf(
        &mut self,
        va: usize,
        leaf_level: usize,
        leaf: u64,
    ) -> Result<(), PageTableError> {
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let index = A::index(va, level).ok_or(PageTableError::InvalidDescriptor)?;
            if index >= A::ENTRY_COUNT {
                return Err(PageTableError::AddressOutOfRange);
            }
            if level == leaf_level {
                let existing = self.storage.read_entry(table, index);
                if existing != 0 {
                    return Err(PageTableError::AlreadyMapped);
                }
                self.storage.write_entry(table, index, leaf);
                return Ok(());
            }

            let entry = self.storage.read_entry(table, index);
            let next = if entry == 0 {
                let allocated = self
                    .storage
                    .alloc_table()
                    .ok_or(PageTableError::OutOfMemory)?;
                if !valid_table_address::<A>(allocated) {
                    return Err(PageTableError::InvalidTableAddress);
                }
                self.storage
                    .write_entry(table, index, A::table_descriptor(allocated));
                allocated
            } else {
                A::table_address(entry).ok_or(PageTableError::InvalidDescriptor)?
            };

            table = next;
            level = A::child_level(level).ok_or(PageTableError::InvalidDescriptor)?;
        }
    }

    pub fn map_range(
        &mut self,
        va: usize,
        pa: usize,
        len: usize,
        mapping: Mapping,
    ) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) || !pa.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !len.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidLength);
        }
        va.checked_add(len).ok_or(PageTableError::AddressOverflow)?;
        pa.checked_add(len).ok_or(PageTableError::AddressOverflow)?;
        let pages = len / PAGE_SIZE;
        for page in 0..pages {
            let offset = page * PAGE_SIZE;
            let page_va = va
                .checked_add(offset)
                .ok_or(PageTableError::AddressOverflow)?;
            let page_pa = pa
                .checked_add(offset)
                .ok_or(PageTableError::AddressOverflow)?;
            if let Err(error) = self.map_page(page_va, page_pa, mapping) {
                // Leave nothing behind: the caller drops the frames on error.
                self.unmap_range(va, offset)?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// Maps a range with the largest blocks that fit. Such a mapping is meant to stay: only
    /// `protect_page` splits a block, and the other functions fail when they meet one.
    pub fn map_range_in_blocks(
        &mut self,
        va: usize,
        pa: usize,
        len: usize,
        mapping: Mapping,
    ) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) || !pa.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !len.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidLength);
        }
        va.checked_add(len).ok_or(PageTableError::AddressOverflow)?;
        let pa_end = pa.checked_add(len).ok_or(PageTableError::AddressOverflow)?;
        if len != 0 && (!A::valid_va(va) || !A::valid_va(va + len - 1) || !A::valid_pa(pa_end - 1))
        {
            return Err(PageTableError::AddressOutOfRange);
        }
        let mut done = 0;
        while done < len {
            let (va, pa, left) = (va + done, pa + done, len - done);
            // From the root down to the first size that fits.
            let mut level = A::ROOT_LEVEL;
            let mut size = PAGE_SIZE;
            for _ in 0..A::ROOT_LEVEL.abs_diff(A::LEAF_LEVEL) {
                size *= A::ENTRY_COUNT;
            }
            let leaf = loop {
                if level == A::LEAF_LEVEL {
                    break A::leaf_descriptor(pa, mapping);
                }
                let fits = size <= left && va.is_multiple_of(size) && pa.is_multiple_of(size);
                let block = A::block_descriptor(pa, mapping, level);
                if let (true, Some(block)) = (fits, block) {
                    break block;
                }
                level = A::child_level(level).ok_or(PageTableError::InvalidDescriptor)?;
                size /= A::ENTRY_COUNT;
            };
            self.write_leaf(va, level, leaf)?;
            done += size;
        }
        Ok(())
    }

    /// Changes what a mapped page allows. If the page is part of a block, tables with
    /// smaller entries take its place, so this must not happen to a block that is in use.
    pub fn protect_page(&mut self, va: usize, mapping: Mapping) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !A::valid_va(va) {
            return Err(PageTableError::AddressOutOfRange);
        }
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let index = A::index(va, level).ok_or(PageTableError::InvalidDescriptor)?;
            let entry = self.storage.read_entry(table, index);
            if entry == 0 {
                return Err(PageTableError::NotMapped);
            }
            if level == A::LEAF_LEVEL {
                let address = A::leaf_address(entry).ok_or(PageTableError::InvalidDescriptor)?;
                let leaf = A::leaf_descriptor(address, mapping);
                self.storage.write_entry(table, index, leaf);
                return Ok(());
            }
            let child = A::child_level(level).ok_or(PageTableError::InvalidDescriptor)?;
            table = match A::block_parts(entry) {
                Some((address, all)) => {
                    let smaller = self.split_block(address, all, child)?;
                    self.storage
                        .write_entry(table, index, A::table_descriptor(smaller));
                    smaller
                }
                None => A::table_address(entry).ok_or(PageTableError::InvalidDescriptor)?,
            };
            level = child;
        }
    }

    /// A table with entries of `level` that together map the same as one block above it.
    fn split_block(
        &mut self,
        address: usize,
        mapping: Mapping,
        level: usize,
    ) -> Result<usize, PageTableError> {
        let table = self
            .storage
            .alloc_table()
            .ok_or(PageTableError::OutOfMemory)?;
        let mut size = PAGE_SIZE;
        for _ in 0..level.abs_diff(A::LEAF_LEVEL) {
            size *= A::ENTRY_COUNT;
        }
        for index in 0..A::ENTRY_COUNT {
            let address = address + index * size;
            let entry = if level == A::LEAF_LEVEL {
                A::leaf_descriptor(address, mapping)
            } else {
                A::block_descriptor(address, mapping, level)
                    .ok_or(PageTableError::InvalidDescriptor)?
            };
            self.storage.write_entry(table, index, entry);
        }
        Ok(table)
    }

    /// Creates the first table on the way to an address, so that later mappings near it
    /// leave the root alone.
    pub fn reserve(&mut self, va: usize) -> Result<(), PageTableError> {
        let index = A::index(va, A::ROOT_LEVEL).ok_or(PageTableError::AddressOutOfRange)?;
        if self.storage.read_entry(self.root, index) == 0 {
            let table = self
                .storage
                .alloc_table()
                .ok_or(PageTableError::OutOfMemory)?;
            self.storage
                .write_entry(self.root, index, A::table_descriptor(table));
        }
        Ok(())
    }

    /// What the page or block at an address allows.
    pub fn mapping_at(&self, va: usize) -> Option<Mapping> {
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let entry = self.storage.read_entry(table, A::index(va, level)?);
            if level == A::LEAF_LEVEL {
                return A::decode_mapping(entry);
            }
            if let Some((_, mapping)) = A::block_parts(entry) {
                return Some(mapping);
            }
            table = A::table_address(entry)?;
            level = A::child_level(level)?;
        }
    }

    /// Calls `visit` with the address of every table except those below the root entry for
    /// `skip`. The function may split blocks, and may not see the tables that this adds.
    pub fn visit_tables(
        &mut self,
        skip: usize,
        visit: &mut impl FnMut(&mut Self, usize) -> Result<(), PageTableError>,
    ) -> Result<(), PageTableError> {
        let skip = A::index(skip, A::ROOT_LEVEL);
        self.visit_below(self.root, A::ROOT_LEVEL, skip, visit)
    }

    fn visit_below(
        &mut self,
        table: usize,
        level: usize,
        skip: Option<usize>,
        visit: &mut impl FnMut(&mut Self, usize) -> Result<(), PageTableError>,
    ) -> Result<(), PageTableError> {
        visit(self, table)?;
        let Some(child) = A::child_level(level) else {
            return Ok(());
        };
        for index in (0..A::ENTRY_COUNT).filter(|index| Some(*index) != skip) {
            let entry = self.storage.read_entry(table, index);
            if let Some(next) = A::table_address(entry) {
                self.visit_below(next, child, None, visit)?;
            }
        }
        Ok(())
    }

    pub fn unmap_page(&mut self, va: usize) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !A::valid_va(va) {
            return Err(PageTableError::AddressOutOfRange);
        }
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let index = A::index(va, level).ok_or(PageTableError::InvalidDescriptor)?;
            if index >= A::ENTRY_COUNT {
                return Err(PageTableError::AddressOutOfRange);
            }
            let entry = self.storage.read_entry(table, index);
            if level == A::LEAF_LEVEL {
                if entry == 0 {
                    return Err(PageTableError::NotMapped);
                }
                self.storage.write_entry(table, index, 0);
                return Ok(());
            }
            if entry == 0 {
                return Err(PageTableError::NotMapped);
            }
            table = A::table_address(entry).ok_or(PageTableError::InvalidDescriptor)?;
            level = A::child_level(level).ok_or(PageTableError::InvalidDescriptor)?;
        }
    }

    pub fn unmap_range(&mut self, va: usize, len: usize) -> Result<(), PageTableError> {
        if !va.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidAlignment);
        }
        if !len.is_multiple_of(PAGE_SIZE) {
            return Err(PageTableError::InvalidLength);
        }
        va.checked_add(len).ok_or(PageTableError::AddressOverflow)?;
        let pages = len / PAGE_SIZE;
        for page in 0..pages {
            let offset = page * PAGE_SIZE;
            let page_va = va
                .checked_add(offset)
                .ok_or(PageTableError::AddressOverflow)?;
            self.unmap_page(page_va)?;
        }
        Ok(())
    }

    pub fn map_sections(&mut self, sections: &[Section]) -> Result<(), PageTableError> {
        for section in sections {
            let len = section
                .end
                .checked_sub(section.start)
                .ok_or(PageTableError::InvalidLength)?;
            if len == 0 {
                continue;
            }
            self.map_range(
                section.start,
                section.start,
                len,
                SectionKind::mapping(section.kind),
            )?;
        }
        Ok(())
    }

    pub fn translate(&self, va: usize) -> Option<usize> {
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let index = A::index(va, level)?;
            if index >= A::ENTRY_COUNT {
                return None;
            }
            let entry = self.storage.read_entry(table, index);
            if level == A::LEAF_LEVEL {
                if entry == 0 {
                    return None;
                }
                let base = A::leaf_address(entry)?;
                return base.checked_add(va & (PAGE_SIZE - 1));
            }
            if entry == 0 {
                return None;
            }
            table = A::table_address(entry)?;
            level = A::child_level(level)?;
        }
    }

    pub fn leaf_entry(&self, va: usize) -> Option<u64> {
        let mut table = self.root;
        let mut level = A::ROOT_LEVEL;
        loop {
            let index = A::index(va, level)?;
            if index >= A::ENTRY_COUNT {
                return None;
            }
            let entry = self.storage.read_entry(table, index);
            if level == A::LEAF_LEVEL {
                return if entry == 0 { None } else { Some(entry) };
            }
            if entry == 0 {
                return None;
            }
            table = A::table_address(entry)?;
            level = A::child_level(level)?;
        }
    }
}

fn valid_table_address<A: PageTableArch>(address: usize) -> bool {
    address != 0 && address.is_multiple_of(PAGE_SIZE) && A::valid_pa(address)
}

#[cfg(test)]
mod tests {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use super::*;

    const TABLE_BASE: usize = 0x1000_0000;

    #[test]
    fn every_mapping_can_be_read_back() {
        fn check<A: PageTableArch>() {
            for mapping in [
                Mapping::ReadOnly,
                Mapping::ReadWrite,
                Mapping::ReadExecute,
                Mapping::Device,
                Mapping::Uncached,
                Mapping::UserReadOnly,
                Mapping::UserReadWrite,
                Mapping::UserReadExecute,
            ] {
                let entry = A::leaf_descriptor(0x4_2000, mapping);
                assert_eq!(A::decode_mapping(entry), Some(mapping));
            }
        }
        check::<AArch64>();
        check::<RiscV<true>>();
    }

    const TABLE_ENTRIES: usize = 512;

    struct MemoryStorage {
        tables: Vec<Box<[u64; TABLE_ENTRIES]>>,
        limit: usize,
    }

    impl MemoryStorage {
        fn new(limit: usize) -> Self {
            Self {
                tables: Vec::new(),
                limit,
            }
        }

        fn table_index(&self, address: usize) -> Option<usize> {
            let offset = address.checked_sub(TABLE_BASE)?;
            if !offset.is_multiple_of(PAGE_SIZE) {
                return None;
            }
            Some(offset / PAGE_SIZE)
        }
    }

    impl TableStorage for MemoryStorage {
        fn alloc_table(&mut self) -> Option<usize> {
            if self.tables.len() >= self.limit {
                return None;
            }
            let index = self.tables.len();
            self.tables.push(Box::new([0u64; TABLE_ENTRIES]));
            Some(TABLE_BASE + index * PAGE_SIZE)
        }

        fn read_entry(&self, table: usize, index: usize) -> u64 {
            let Some(table_index) = self.table_index(table) else {
                return 0;
            };
            let Some(entries) = self.tables.get(table_index) else {
                return 0;
            };
            entries.get(index).copied().unwrap_or(0)
        }

        fn write_entry(&mut self, table: usize, index: usize, value: u64) {
            let Some(table_index) = self.table_index(table) else {
                return;
            };
            let Some(entries) = self.tables.get_mut(table_index) else {
                return;
            };
            if let Some(slot) = entries.get_mut(index) {
                *slot = value;
            }
        }
    }

    const TEXT_START: usize = 0x4000_0000;
    const TEXT_LEN: usize = 3 * PAGE_SIZE;
    const RODATA_START: usize = TEXT_START + TEXT_LEN + PAGE_SIZE;
    const RODATA_LEN: usize = 2 * PAGE_SIZE;
    const DATA_START: usize = RODATA_START + RODATA_LEN;
    const DATA_LEN: usize = 2 * PAGE_SIZE;
    const STACK_START: usize = DATA_START + DATA_LEN + PAGE_SIZE;
    const STACK_LEN: usize = 2 * PAGE_SIZE;
    const DEVICE_START: usize = 0x5000_0000;
    const DEVICE_LEN: usize = 2 * PAGE_SIZE;
    const GUARD_ONE: usize = TEXT_START + TEXT_LEN;
    const GUARD_TWO: usize = DATA_START + DATA_LEN;

    fn synthetic_sections() -> [Section; 5] {
        [
            Section {
                start: TEXT_START,
                end: TEXT_START + TEXT_LEN,
                kind: SectionKind::Text,
            },
            Section {
                start: RODATA_START,
                end: RODATA_START + RODATA_LEN,
                kind: SectionKind::Rodata,
            },
            Section {
                start: DATA_START,
                end: DATA_START + DATA_LEN,
                kind: SectionKind::Data,
            },
            Section {
                start: STACK_START,
                end: STACK_START + STACK_LEN,
                kind: SectionKind::Stack,
            },
            Section {
                start: DEVICE_START,
                end: DEVICE_START + DEVICE_LEN,
                kind: SectionKind::Device,
            },
        ]
    }

    fn assert_page_range<A: PageTableArch, S: TableStorage>(
        table: &PageTable<A, S>,
        start: usize,
        len: usize,
        expected: Mapping,
    ) {
        let pages = len / PAGE_SIZE;
        for page in 0..pages {
            let va = start + page * PAGE_SIZE;
            assert_eq!(table.translate(va), Some(va));
            assert_eq!(table.translate(va + 0x123), Some(va + 0x123));
            let entry = table.leaf_entry(va).expect("leaf entry");
            let mapping = A::decode_mapping(entry).expect("decodable mapping");
            assert_eq!(mapping, expected);
            assert!(!(A::leaf_writable(entry) && A::leaf_executable(entry)));
        }
    }

    /// The level of the leaf for an address, the leaf, and the address that it gives.
    fn walk<A: PageTableArch>(
        table: &PageTable<A, MemoryStorage>,
        va: usize,
    ) -> Option<(usize, u64)> {
        let (mut base, mut level) = (table.root(), A::ROOT_LEVEL);
        loop {
            let entry = table.storage.read_entry(base, A::index(va, level)?);
            let Some(next) = A::table_address(entry).filter(|_| level != A::LEAF_LEVEL) else {
                return (entry != 0).then_some((level, entry));
            };
            base = next;
            level = A::child_level(level)?;
        }
    }

    fn blocks_cover_a_range<A: PageTableArch>(levels: [usize; 3]) {
        const MIB: usize = 1 << 20;
        const GIB: usize = 1 << 30;
        // One page, a 2 MiB block, one of 1 GiB, a 2 MiB block and two pages.
        let start = GIB - 2 * MIB - PAGE_SIZE;
        let len = GIB + 4 * MIB + 3 * PAGE_SIZE;
        let va = !((8 << 30) - 1) + start;
        let mut table = PageTable::<A, _>::new(MemoryStorage::new(16)).expect("table");
        table
            .map_range_in_blocks(va, start, len, Mapping::ReadWrite)
            .expect("map");
        let [page, small, large] = levels;
        for (offset, level) in [
            (0, page),
            (PAGE_SIZE, small),
            (2 * MIB, small),
            (2 * MIB + PAGE_SIZE, large),
            (GIB + PAGE_SIZE, large),
            (GIB + 2 * MIB + PAGE_SIZE, small),
            (GIB + 4 * MIB + PAGE_SIZE, page),
            (GIB + 4 * MIB + 2 * PAGE_SIZE, page),
        ] {
            let (found, entry) = walk(&table, va + offset).expect("mapped");
            assert_eq!(found, level, "at {offset:#x}");
            let expected = if level == page {
                A::leaf_descriptor(start + offset, Mapping::ReadWrite)
            } else {
                let size = if level == small { 2 * MIB } else { GIB };
                A::block_descriptor((start + offset) & !(size - 1), Mapping::ReadWrite, level)
                    .expect("block")
            };
            assert_eq!(entry, expected);
        }
        assert!(walk(&table, va - PAGE_SIZE).is_none());
        assert!(walk(&table, va + len).is_none());
        // Nothing replaces or splits a block.
        let inside = va + 2 * MIB + PAGE_SIZE;
        assert!(table.map_page(inside, 0, Mapping::ReadWrite).is_err());
        assert!(table.unmap_page(inside).is_err());
        assert_eq!(
            table.map_range_in_blocks(va, 0, PAGE_SIZE, Mapping::ReadWrite),
            Err(PageTableError::AlreadyMapped)
        );
    }

    #[test]
    fn blocks_are_used_where_they_fit() {
        blocks_cover_a_range::<AArch64>([3, 2, 1]);
        blocks_cover_a_range::<RiscV<true>>([0, 1, 2]);
        // Bits 0 and 1 of an AArch64 block are 0b01, those of a page 0b11.
        let block = AArch64::block_descriptor(0x4000_0000, Mapping::ReadWrite, 1);
        assert_eq!(block.map(|entry| entry & 0b11), Some(0b01));
        assert_eq!(AArch64::block_descriptor(0, Mapping::ReadWrite, 0), None);
    }

    /// One page in the middle of a block changes, and every other one stays as it was.
    fn a_page_of_a_block_is_protected<A: PageTableArch>(page: usize) {
        const MIB: usize = 1 << 20;
        const GIB: usize = 1 << 30;
        let va = !((8 << 30) - 1);
        let mut table = PageTable::<A, _>::new(MemoryStorage::new(8)).expect("table");
        table
            .map_range_in_blocks(va, GIB, GIB, Mapping::ReadWrite)
            .expect("map");
        let chosen = 6 * MIB + 5 * PAGE_SIZE;
        table
            .protect_page(va + chosen, Mapping::ReadOnly)
            .expect("protect");
        let tables = table.storage().tables.len();
        for offset in (0..GIB).step_by(MIB).chain([
            chosen - PAGE_SIZE,
            chosen,
            chosen + PAGE_SIZE,
            GIB - PAGE_SIZE,
        ]) {
            let expected = if offset == chosen {
                Mapping::ReadOnly
            } else {
                Mapping::ReadWrite
            };
            assert_eq!(table.mapping_at(va + offset), Some(expected));
            let (level, entry) = walk(&table, va + offset).expect("mapped");
            if level == page {
                assert_eq!(A::leaf_address(entry), Some(GIB + offset));
            } else {
                let (address, _) = A::block_parts(entry).expect("block");
                assert_eq!(address, GIB + offset / (2 * MIB) * (2 * MIB));
            }
        }
        // The second change of the same page needs no table.
        table
            .protect_page(va + chosen, Mapping::ReadWrite)
            .expect("protect");
        assert_eq!(table.storage().tables.len(), tables);
        assert_eq!(table.mapping_at(va + chosen), Some(Mapping::ReadWrite));
        assert_eq!(
            table.protect_page(va + GIB, Mapping::ReadOnly),
            Err(PageTableError::NotMapped)
        );
        assert_eq!(table.mapping_at(va + GIB), None);
    }

    #[test]
    fn blocks_are_split_to_protect_a_page() {
        a_page_of_a_block_is_protected::<AArch64>(3);
        a_page_of_a_block_is_protected::<RiscV<true>>(0);
        a_page_of_a_block_is_protected::<RiscV<false>>(0);
    }

    #[test]
    fn a_visit_reaches_all_tables_but_the_reserved_part() {
        const GIB: usize = 1 << 30;
        let base = !((8 << 30) - 1);
        let mut table = PageTable::<RiscV<false>, _>::new(MemoryStorage::new(16)).expect("table");
        table
            .map_page(base, 0, Mapping::ReadWrite)
            .and_then(|()| table.map_range_in_blocks(base + GIB, GIB, GIB, Mapping::ReadWrite))
            .and_then(|()| table.reserve(base + 2 * GIB))
            .expect("map");
        let root = table.storage.read_entry(table.root(), 511 - 5);
        // A reserved part gets its mappings without a change of the root.
        table
            .map_page(base + 2 * GIB, 0, Mapping::ReadWrite)
            .expect("map");
        assert_eq!(table.storage.read_entry(table.root(), 511 - 5), root);
        let mut seen = Vec::new();
        table
            .visit_tables(base + 2 * GIB, &mut |_, address| {
                seen.push(address);
                Ok(())
            })
            .expect("visit");
        // The root and two tables for the first page, but none for a block.
        assert_eq!(seen.len(), 3);
        assert_eq!(table.storage().tables.len(), 5);
    }

    #[test]
    fn mapping_variants_never_combine_write_and_execute() {
        let mappings = [
            Mapping::ReadOnly,
            Mapping::ReadWrite,
            Mapping::ReadExecute,
            Mapping::Device,
        ];
        for mapping in mappings {
            assert!(mapping.readable());
            assert!(!(mapping.writable() && mapping.executable()));
        }
        assert!(!Mapping::ReadOnly.writable());
        assert!(!Mapping::ReadOnly.executable());
        assert!(Mapping::ReadWrite.writable());
        assert!(!Mapping::ReadWrite.executable());
        assert!(!Mapping::ReadExecute.writable());
        assert!(Mapping::ReadExecute.executable());
        assert!(!Mapping::Device.executable());
        assert!(Mapping::Device.is_device());
    }

    #[test]
    fn section_kinds_map_to_expected_permissions() {
        assert_eq!(
            SectionKind::mapping(SectionKind::Text),
            Mapping::ReadExecute
        );
        assert_eq!(SectionKind::mapping(SectionKind::Rodata), Mapping::ReadOnly);
        assert_eq!(SectionKind::mapping(SectionKind::Data), Mapping::ReadWrite);
        assert_eq!(SectionKind::mapping(SectionKind::Stack), Mapping::ReadWrite);
        assert_eq!(SectionKind::mapping(SectionKind::Device), Mapping::Device);
        for kind in [
            SectionKind::Text,
            SectionKind::Rodata,
            SectionKind::Data,
            SectionKind::Stack,
            SectionKind::Device,
        ] {
            let mapping = SectionKind::mapping(kind);
            assert!(!(mapping.writable() && mapping.executable()));
        }
    }

    #[test]
    fn aarch64_maps_sections_and_encodes_attributes() {
        let mut table = PageTable::<AArch64, _>::new(MemoryStorage::new(64)).expect("root table");
        assert_ne!(table.root(), 0);
        table
            .map_sections(&synthetic_sections())
            .expect("maps sections");

        assert_page_range(&table, TEXT_START, TEXT_LEN, Mapping::ReadExecute);
        assert_page_range(&table, RODATA_START, RODATA_LEN, Mapping::ReadOnly);
        assert_page_range(&table, DATA_START, DATA_LEN, Mapping::ReadWrite);
        assert_page_range(&table, STACK_START, STACK_LEN, Mapping::ReadWrite);
        assert_page_range(&table, DEVICE_START, DEVICE_LEN, Mapping::Device);

        assert_eq!(table.translate(GUARD_ONE), None);
        assert_eq!(table.leaf_entry(GUARD_ONE), None);
        assert_eq!(table.translate(GUARD_TWO), None);
        assert_eq!(table.leaf_entry(GUARD_TWO), None);

        let device = table.leaf_entry(DEVICE_START).expect("device entry");
        assert_eq!((device >> 2) & 0b111, 1);
        assert_eq!((device >> 8) & 0b11, 0);
        assert_eq!((device >> 10) & 1, 1);
        assert_eq!((device >> 6) & 0b11, 0);
        assert_eq!((device >> 54) & 1, 1);
        assert_eq!((device >> 53) & 1, 1);

        let text = table.leaf_entry(TEXT_START).expect("text entry");
        assert_eq!((text >> 53) & 1, 0);
        assert_eq!((text >> 7) & 1, 1);
        let data = table.leaf_entry(DATA_START).expect("data entry");
        assert_eq!((data >> 53) & 1, 1);
        assert_eq!((data >> 7) & 1, 0);
        assert_eq!(AArch64::MAIR_EL1, 0x0000_0000_0044_04ff);

        assert_eq!(
            table.map_page(TEXT_START, TEXT_START, Mapping::ReadExecute),
            Err(PageTableError::AlreadyMapped)
        );
        assert_eq!(
            table.map_range(TEXT_START, TEXT_START, PAGE_SIZE, Mapping::ReadExecute),
            Err(PageTableError::AlreadyMapped)
        );
        assert_eq!(
            table.map_page(TEXT_START + 1, 0x2000_0000, Mapping::ReadOnly),
            Err(PageTableError::InvalidAlignment)
        );
        assert_eq!(
            table.map_page(0x2000_0000, 0x2000_0001, Mapping::ReadOnly),
            Err(PageTableError::InvalidAlignment)
        );
        assert_eq!(
            table.map_range(0x2000_0000, 0x2000_0000, PAGE_SIZE + 1, Mapping::ReadOnly),
            Err(PageTableError::InvalidLength)
        );
        assert_eq!(
            table.map_page(1usize << 48, 0x2000_0000, Mapping::ReadOnly),
            Err(PageTableError::AddressOutOfRange)
        );

        let storage = table.into_storage();
        assert_eq!(storage.tables.len(), 5);
    }

    #[test]
    fn uncached_memory_is_never_executable_and_keeps_its_type() {
        let entry = AArch64::leaf_descriptor(0x4000_0000, Mapping::Uncached);
        assert_eq!((entry >> 2) & 0b111, 2);
        assert_eq!(AArch64::decode_mapping(entry), Some(Mapping::Uncached));
        let entry = RiscV::<true>::leaf_descriptor(0x8000_0000, Mapping::Uncached);
        assert_eq!(entry >> 61, 1);
        assert_eq!(
            RiscV::<true>::decode_mapping(entry),
            Some(Mapping::Uncached)
        );
        assert!(Mapping::Uncached.writable() && !Mapping::Uncached.executable());
    }

    #[test]
    fn aarch64_reports_out_of_memory_for_table_allocation() {
        let mut table = PageTable::<AArch64, _>::new(MemoryStorage::new(2)).expect("root table");
        assert_eq!(
            table.map_page(0x2000_0000, 0x2000_0000, Mapping::ReadWrite),
            Err(PageTableError::OutOfMemory)
        );
        assert_eq!(
            table.map_page(0x2000_1000, 0x2000_1000, Mapping::ReadWrite),
            Err(PageTableError::OutOfMemory)
        );
    }

    #[test]
    fn failed_range_leaves_no_page_mapped() {
        // Root, two inner tables and one leaf table: the second leaf table that
        // this range needs cannot be allocated.
        let mut table = PageTable::<AArch64, _>::new(MemoryStorage::new(4)).expect("root table");
        let start = 0x4020_0000 - 2 * PAGE_SIZE;
        assert_eq!(
            table.map_range(start, 0x8000_0000, 4 * PAGE_SIZE, Mapping::ReadWrite),
            Err(PageTableError::OutOfMemory)
        );
        assert_eq!(table.translate(start), None);
        assert_eq!(table.translate(start + PAGE_SIZE), None);
        table
            .map_range(start, 0x8000_0000, 2 * PAGE_SIZE, Mapping::ReadWrite)
            .expect("the freed range maps again");
    }

    fn assert_riscv_case<const SVPBMT: bool>() {
        let mut table =
            PageTable::<RiscV<SVPBMT>, _>::new(MemoryStorage::new(64)).expect("root table");
        table
            .map_sections(&synthetic_sections())
            .expect("maps sections");

        assert_page_range(&table, TEXT_START, TEXT_LEN, Mapping::ReadExecute);
        assert_page_range(&table, RODATA_START, RODATA_LEN, Mapping::ReadOnly);
        assert_page_range(&table, DATA_START, DATA_LEN, Mapping::ReadWrite);
        assert_page_range(&table, STACK_START, STACK_LEN, Mapping::ReadWrite);
        let expected_device = if SVPBMT {
            Mapping::Device
        } else {
            Mapping::ReadWrite
        };
        for page in 0..(DEVICE_LEN / PAGE_SIZE) {
            let va = DEVICE_START + page * PAGE_SIZE;
            assert_eq!(table.translate(va), Some(va));
            let entry = table.leaf_entry(va).expect("device leaf");
            assert_eq!(
                RiscV::<SVPBMT>::decode_mapping(entry),
                Some(expected_device)
            );
            assert!(
                !(RiscV::<SVPBMT>::leaf_writable(entry) && RiscV::<SVPBMT>::leaf_executable(entry))
            );
        }

        assert_eq!(table.translate(GUARD_ONE), None);
        assert_eq!(table.leaf_entry(GUARD_ONE), None);
        assert_eq!(table.translate(GUARD_TWO), None);
        assert_eq!(table.leaf_entry(GUARD_TWO), None);

        let device = table.leaf_entry(DEVICE_START).expect("device entry");
        assert_eq!(device & 1, 1);
        assert_eq!((device >> 1) & 1, 1);
        assert_eq!((device >> 2) & 1, 1);
        assert_eq!((device >> 3) & 1, 0);
        assert_eq!((device >> 4) & 1, 0);
        assert_eq!((device >> 6) & 1, 1);
        assert_eq!((device >> 7) & 1, 1);
        let pbmt = (device >> 61) & 0b11;
        if SVPBMT {
            assert_eq!(pbmt, 2);
        } else {
            assert_eq!(pbmt, 0);
        }

        let text = table.leaf_entry(TEXT_START).expect("text entry");
        assert_eq!((text >> 1) & 1, 1);
        assert_eq!((text >> 2) & 1, 0);
        assert_eq!((text >> 3) & 1, 1);
        let data = table.leaf_entry(DATA_START).expect("data entry");
        assert_eq!((data >> 1) & 1, 1);
        assert_eq!((data >> 2) & 1, 1);
        assert_eq!((data >> 3) & 1, 0);

        assert_eq!(
            table.map_page(TEXT_START, TEXT_START, Mapping::ReadExecute),
            Err(PageTableError::AlreadyMapped)
        );
        assert_eq!(
            table.map_range(TEXT_START, TEXT_START, PAGE_SIZE, Mapping::ReadExecute),
            Err(PageTableError::AlreadyMapped)
        );
        assert_eq!(
            table.map_page(TEXT_START + 1, 0x2000_0000, Mapping::ReadOnly),
            Err(PageTableError::InvalidAlignment)
        );
        assert_eq!(
            table.map_range(0x2000_0000, 0x2000_0000, PAGE_SIZE + 1, Mapping::ReadOnly),
            Err(PageTableError::InvalidLength)
        );
    }

    #[test]
    fn riscv_encodes_sections_without_svpbmt() {
        assert_riscv_case::<false>();
    }

    #[test]
    fn riscv_encodes_sections_with_svpbmt() {
        assert_riscv_case::<true>();
    }

    #[test]
    fn riscv_svpbmt_device_leaf_uses_io_pbmt() {
        let pa = 0x2000_0000;
        let entry = RiscV::<true>::leaf_descriptor(pa, Mapping::Device);
        assert_eq!((entry >> 61) & 0b11, 2);
        assert_eq!((entry >> 10) & RiscV::<true>::PPN_MASK, (pa >> 12) as u64);
        assert_eq!(entry & 0xff, 0xc7);
        assert_eq!(RiscV::<true>::decode_mapping(entry), Some(Mapping::Device));
        assert!(RiscV::<true>::leaf_writable(entry));
        assert!(!RiscV::<true>::leaf_executable(entry));
    }

    #[test]
    fn riscv_without_svpbmt_device_leaf_falls_back_to_normal_memory() {
        let pa = 0x2000_0000;
        let entry = RiscV::<false>::leaf_descriptor(pa, Mapping::Device);
        assert_eq!((entry >> 61) & 0b11, 0);
        assert_eq!((entry >> 10) & RiscV::<false>::PPN_MASK, (pa >> 12) as u64);
        assert_eq!(entry & 0xff, 0xc7);
        assert_eq!(
            RiscV::<false>::decode_mapping(entry),
            Some(Mapping::ReadWrite)
        );
        assert!(RiscV::<false>::leaf_writable(entry));
        assert!(!RiscV::<false>::leaf_executable(entry));
    }

    #[test]
    fn riscv_maps_whole_device_range_with_io_pbmt_or_fallback() {
        const PAGES: usize = 16;
        const LEN: usize = PAGES * PAGE_SIZE;

        let mut svpbmt =
            PageTable::<RiscV<true>, _>::new(MemoryStorage::new(64)).expect("root table");
        svpbmt
            .map_range(DEVICE_START, DEVICE_START, LEN, Mapping::Device)
            .expect("maps svpbmt device window");
        for page in 0..PAGES {
            let va = DEVICE_START + page * PAGE_SIZE;
            let entry = svpbmt.leaf_entry(va).expect("device leaf");
            assert_eq!((entry >> 61) & 0b11, 2);
            assert_eq!(RiscV::<true>::decode_mapping(entry), Some(Mapping::Device));
        }

        let mut fallback =
            PageTable::<RiscV<false>, _>::new(MemoryStorage::new(64)).expect("root table");
        fallback
            .map_range(DEVICE_START, DEVICE_START, LEN, Mapping::Device)
            .expect("maps fallback device window");
        for page in 0..PAGES {
            let va = DEVICE_START + page * PAGE_SIZE;
            let entry = fallback.leaf_entry(va).expect("device leaf");
            assert_eq!((entry >> 61) & 0b11, 0);
            assert_eq!(
                RiscV::<false>::decode_mapping(entry),
                Some(Mapping::ReadWrite)
            );
        }
    }

    #[test]
    fn aarch64_shares_intermediate_tables() {
        let mut table = PageTable::<AArch64, _>::new(MemoryStorage::new(64)).expect("root");
        table
            .map_range(0x2000_0000, 0x4000_0000, 4 * PAGE_SIZE, Mapping::ReadWrite)
            .expect("first range");
        table
            .map_range(0x2000_4000, 0x4000_4000, PAGE_SIZE, Mapping::ReadWrite)
            .expect("same tables");
        for page in 0..4 {
            let va = 0x2000_0000 + page * PAGE_SIZE;
            assert_eq!(table.translate(va), Some(0x4000_0000 + page * PAGE_SIZE));
        }
        assert_eq!(table.translate(0x2000_4000), Some(0x4000_4000));
    }
}

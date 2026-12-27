// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::fmt;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::fdt::{Fdt, Node};
use crate::pstore;

pub const MAX_MEMORY_REGIONS: usize = 32;

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_HEADER_LEN: usize = 40;
const MAX_DTB_SIZE: usize = 4 * 1024 * 1024;

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static CURRENT_DTB_POINTER: AtomicUsize = AtomicUsize::new(0);
#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static CURRENT_DTB_LEN: AtomicUsize = AtomicUsize::new(0);

struct FirmwareDtbCopy(UnsafeCell<[u8; MAX_DTB_SIZE]>);

// SAFETY: the firmware blob is copied once during single-threaded boot before
// the copy is read by the kernel.
unsafe impl Sync for FirmwareDtbCopy {}

static FIRMWARE_DTB_COPY: FirmwareDtbCopy = FirmwareDtbCopy(UnsafeCell::new([0; MAX_DTB_SIZE]));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirmwareDtbError {
    InvalidMagic,
    TooSmall(usize),
    TooLarge(usize),
    Truncated(usize),
    AddressOverflow,
}

impl fmt::Display for FirmwareDtbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid devicetree magic"),
            Self::TooSmall(size) => write!(
                f,
                "devicetree totalsize {} is smaller than the header",
                size
            ),
            Self::TooLarge(size) => write!(
                f,
                "devicetree totalsize {} exceeds the {} byte limit",
                size, MAX_DTB_SIZE
            ),
            Self::Truncated(size) => {
                write!(f, "devicetree blob is shorter than its totalsize {}", size)
            }
            Self::AddressOverflow => f.write_str("devicetree blob address overflows"),
        }
    }
}

/// Lets the kernel provide its entry point without writing an unsafe symbol
/// attribute itself.
///
/// Naming a linker symbol is an unsafe attribute, and the kernel crate forbids
/// unsafe code.
#[macro_export]
macro_rules! entry {
    ($handler:path, $embedded_dtb:path, $board:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn spellx_entry(
            dtb_pointer: usize,
            kernel_physical_base: usize,
            entry_el: usize,
        ) -> ! {
            $crate::__entry_start(
                dtb_pointer,
                kernel_physical_base,
                entry_el,
                $embedded_dtb,
                $board,
                $handler,
            )
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base: usize,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardDescription {
    pub reserved_memory: &'static [MemoryRegion],
    pub ramoops: Option<pstore::RamoopsRegion>,
    pub prefer_firmware_dtb: bool,
    pub probe_pmsg: Option<pstore::RamoopsRegion>,
}

impl BoardDescription {
    pub const EMPTY: Self = Self {
        reserved_memory: &[],
        ramoops: None,
        prefer_firmware_dtb: true,
        probe_pmsg: None,
    };

    pub const fn new(
        reserved_memory: &'static [MemoryRegion],
        ramoops: Option<pstore::RamoopsRegion>,
    ) -> Self {
        Self {
            reserved_memory,
            ramoops,
            prefer_firmware_dtb: true,
            probe_pmsg: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryMap {
    regions: [MemoryRegion; MAX_MEMORY_REGIONS],
    len: usize,
}

impl MemoryMap {
    pub const fn new() -> Self {
        Self {
            regions: [MemoryRegion { base: 0, len: 0 }; MAX_MEMORY_REGIONS],
            len: 0,
        }
    }

    #[allow(clippy::result_unit_err)]
    pub fn push(&mut self, region: MemoryRegion) -> Result<(), ()> {
        if self.len >= MAX_MEMORY_REGIONS {
            return Err(());
        }
        match self.regions.get_mut(self.len) {
            Some(slot) => {
                *slot = region;
                self.len += 1;
                Ok(())
            }
            None => Err(()),
        }
    }

    pub fn regions(&self) -> &[MemoryRegion] {
        self.regions.get(..self.len).unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Default for MemoryMap {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootSource {
    Qemu,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DtbSource {
    Firmware(usize),
    Embedded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootContext {
    pub dtb: DtbSource,
    pub memory_map: MemoryMap,
    pub command_line: Option<&'static str>,
    pub boot_source: BootSource,
    pub board: BoardDescription,
    pub reserved_memory: MemoryMap,
    pub initramfs: Option<MemoryRegion>,
    pub ramoops: Option<pstore::RamoopsRegion>,
    pub kernel_physical_base: usize,
    pub entry_el: usize,
    pub boot_dtb_pointer: usize,
    dtb_bytes: &'static [u8],
}

/// Formats the early boot identity values recorded by the A30s probe path.
pub fn format_probe_line(
    dest: &mut [u8],
    kernel_physical_base: usize,
    entry_el: usize,
    boot_dtb_pointer: usize,
) -> Option<usize> {
    struct Buffer<'a> {
        bytes: &'a mut [u8],
        len: usize,
    }

    impl fmt::Write for Buffer<'_> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let remaining = self.bytes.len().saturating_sub(self.len);
            if text.len() > remaining {
                return Err(fmt::Error);
            }
            let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
            let target = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
            target.copy_from_slice(text.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    let mut buffer = Buffer {
        bytes: dest,
        len: 0,
    };
    writeln!(
        buffer,
        "probe: runtime_base=0x{kernel_physical_base:x} entry_el={entry_el} dtb_pointer=0x{boot_dtb_pointer:x}"
    )
    .ok()?;
    Some(buffer.len)
}

/// Returns the initramfs bytes through the kernel direct map once memory
/// initialisation has enabled it.
#[cfg(target_os = "none")]
pub fn initramfs_bytes(context: &BootContext) -> Option<&'static [u8]> {
    let region = context.initramfs?;
    if region.len == 0 {
        return None;
    }
    crate::mm::kernel::direct_map_bytes(region.base, region.len)
}

impl BootContext {
    pub fn devicetree(&self) -> &'static [u8] {
        self.dtb_bytes
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn from_dtb_slice(dtb: DtbSource, dtb_bytes: &'static [u8]) -> Self {
        Self::from_dtb_slice_with_board(dtb, dtb_bytes, BoardDescription::EMPTY)
    }

    pub(crate) fn from_dtb_slice_with_board(
        dtb: DtbSource,
        dtb_bytes: &'static [u8],
        board: BoardDescription,
    ) -> Self {
        let mut context = Self {
            dtb,
            memory_map: MemoryMap::new(),
            command_line: None,
            boot_source: BootSource::Unknown,
            board,
            reserved_memory: MemoryMap::new(),
            initramfs: None,
            ramoops: board.ramoops,
            kernel_physical_base: 0,
            entry_el: 0,
            boot_dtb_pointer: 0,
            dtb_bytes,
        };

        let mut fdt = Fdt::empty();
        if fdt.parse_into(dtb_bytes).is_err() {
            return context;
        }
        if let Some(region) = pstore::RamoopsRegion::from_fdt(&fdt) {
            context.ramoops = Some(region);
        }

        for node in fdt.nodes() {
            if !is_memory_node(node) {
                continue;
            }
            for region in node.regions() {
                let memory = MemoryRegion {
                    base: region.base,
                    len: region.len,
                };
                if memory.len == 0 {
                    continue;
                }
                if checked_end(memory).is_none() {
                    crate::log::global().error(format_args!(
                        "memory {}: address range overflows",
                        node.name()
                    ));
                    continue;
                }
                if context
                    .memory_map
                    .regions()
                    .iter()
                    .any(|existing| overlaps(*existing, memory))
                {
                    crate::log::global().error(format_args!(
                        "memory {}: region 0x{:x}+0x{:x} overlaps another memory node",
                        node.name(),
                        memory.base,
                        memory.len
                    ));
                }
                if context.memory_map.push(memory).is_err() {
                    crate::log::global().error(format_args!(
                        "memory {}: too many memory regions",
                        node.name()
                    ));
                }
            }
        }

        for node in fdt.nodes() {
            if !node
                .parent_name()
                .is_some_and(|name| name.starts_with("reserved-memory"))
            {
                continue;
            }
            for region in node.regions() {
                let reserved = MemoryRegion {
                    base: region.base,
                    len: region.len,
                };
                if reserved.len == 0 {
                    continue;
                }
                if checked_end(reserved).is_none() {
                    crate::log::global().error(format_args!(
                        "reserved-memory {}: address range overflows",
                        node.name()
                    ));
                    continue;
                }
                if context
                    .reserved_memory
                    .regions()
                    .iter()
                    .any(|existing| overlaps(*existing, reserved))
                {
                    crate::log::global().error(format_args!(
                        "reserved-memory {}: region 0x{:x}+0x{:x} overlaps another reservation",
                        node.name(),
                        reserved.base,
                        reserved.len
                    ));
                }
                if context.reserved_memory.push(reserved).is_err() {
                    crate::log::global().error(format_args!(
                        "reserved-memory {}: too many reserved memory regions",
                        node.name()
                    ));
                }
            }
        }

        if let Some(chosen) = fdt.find_by_path("/chosen") {
            context.command_line = chosen.property("bootargs").and_then(property_str);
            if let Some(source) = chosen.property("spellx,boot-source").and_then(property_str) {
                if source == "qemu" {
                    context.boot_source = BootSource::Qemu;
                }
            }
            let start = chosen
                .property("linux,initrd-start")
                .and_then(property_address);
            let end = chosen
                .property("linux,initrd-end")
                .and_then(property_address);
            if let (Some(start), Some(end)) = (start, end) {
                let inside_ram = end > start
                    && context.memory_map.regions().iter().any(|region| {
                        start >= region.base
                            && region
                                .base
                                .checked_add(region.len)
                                .is_some_and(|limit| end <= limit)
                    });
                if inside_ram {
                    context.initramfs = Some(MemoryRegion {
                        base: start,
                        len: end - start,
                    });
                } else {
                    crate::log::global().error(format_args!(
                        "initramfs: range 0x{start:x}..0x{end:x} is not inside memory, ignored"
                    ));
                }
            }
        }

        context
    }

    /// Physical range of a firmware devicetree that the frame allocator must
    /// reserve. Embedded devicetrees live inside the kernel image.
    pub fn dtb_physical_region(&self) -> Option<MemoryRegion> {
        match self.dtb {
            DtbSource::Firmware(pointer) => Some(MemoryRegion {
                base: pointer,
                len: self.dtb_bytes.len(),
            }),
            DtbSource::Embedded => None,
        }
    }
}

/// Kernel entry called by the architecture boot code.
///
/// This is safe to call from the macro because the only unsafe work, turning
/// the firmware-provided pointer into a slice, stays in the framework.
pub fn start(
    dtb_pointer: usize,
    kernel_physical_base: usize,
    entry_el: usize,
    embedded_dtb: &'static [u8],
    board: BoardDescription,
    handler: fn(BootContext) -> !,
) -> ! {
    crate::stack::paint();
    let mut probe_line = [0u8; 128];
    let probe_len = format_probe_line(&mut probe_line, kernel_physical_base, entry_el, dtb_pointer)
        .unwrap_or(0);
    let probe_bytes = probe_line.get(..probe_len).unwrap_or(&[]);
    let probe_region = board.probe_pmsg;
    let checkpoint = |label: &[u8]| {
        if let Some(region) = probe_region {
            let _ = region.write_panic_record(probe_bytes, label);
        }
    };
    checkpoint(b"\ncheckpoint: entry\n");
    crate::cpu::bind_boot_cpu();
    crate::trap::init();
    checkpoint(b"\ncheckpoint: trap\n");
    let (mut dtb, mut dtb_bytes) =
        select_dtb_with_policy(dtb_pointer, embedded_dtb, board.prefer_firmware_dtb);
    match dtb {
        DtbSource::Firmware(_) => checkpoint(b"\ncheckpoint: dtb_firmware\n"),
        DtbSource::Embedded => checkpoint(b"\ncheckpoint: dtb_embedded\n"),
    }
    if matches!(dtb, DtbSource::Firmware(_)) {
        match copy_firmware_dtb(dtb_bytes) {
            Ok(copied) => dtb_bytes = copied,
            Err(error) => {
                crate::log::global()
                    .error(format_args!("firmware devicetree copy failed: {error}"));
                dtb = DtbSource::Embedded;
                dtb_bytes = embedded_dtb;
            }
        }
    }
    if matches!(dtb, DtbSource::Firmware(_)) && !valid_fdt(dtb_bytes) {
        crate::log::global().error(format_args!(
            "firmware devicetree rejected: invalid structure"
        ));
        dtb = DtbSource::Embedded;
        dtb_bytes = embedded_dtb;
    }
    checkpoint(b"\ncheckpoint: dtb_copied\n");
    store_current_dtb(dtb_bytes);
    store_current_board(board);
    let ramoops = pstore::select_ramoops(Some(dtb_bytes), board.ramoops);
    pstore::install_current_ramoops(ramoops);
    let mut context = BootContext::from_dtb_slice_with_board(dtb, dtb_bytes, board);
    context.kernel_physical_base = kernel_physical_base;
    context.entry_el = entry_el;
    context.boot_dtb_pointer = dtb_pointer;
    pstore::install_current_ramoops(context.ramoops);
    checkpoint(b"\ncheckpoint: context\n");
    handler(context)
}

fn valid_fdt(dtb: &[u8]) -> bool {
    let mut fdt = Fdt::empty();
    fdt.parse_into(dtb).is_ok()
}

#[cfg_attr(not(test), allow(dead_code))]
fn select_dtb(pointer: usize, embedded: &'static [u8]) -> (DtbSource, &'static [u8]) {
    select_dtb_with_policy(pointer, embedded, true)
}

fn select_dtb_with_policy(
    pointer: usize,
    embedded: &'static [u8],
    prefer_firmware: bool,
) -> (DtbSource, &'static [u8]) {
    if !prefer_firmware {
        return (DtbSource::Embedded, embedded);
    }
    match try_select_dtb(pointer, embedded) {
        Ok(selection) => selection,
        Err(error) => {
            crate::log::global().error(format_args!("firmware devicetree rejected: {error}"));
            (DtbSource::Embedded, embedded)
        }
    }
}

fn try_select_dtb(
    pointer: usize,
    embedded: &'static [u8],
) -> Result<(DtbSource, &'static [u8]), FirmwareDtbError> {
    if pointer == 0 {
        return Ok((DtbSource::Embedded, embedded));
    }
    let firmware = firmware_dtb(pointer)?;
    Ok((DtbSource::Firmware(pointer), firmware))
}

fn firmware_dtb(pointer: usize) -> Result<&'static [u8], FirmwareDtbError> {
    // SAFETY: the bootloader passes a devicetree blob at this address on bare
    // metal. Only the fixed, validated-size header is read before we decide
    // whether the pointer describes a plausible blob.
    unsafe {
        let magic = u32::from_be(core::ptr::read_unaligned(pointer as *const u32));
        if magic != FDT_MAGIC {
            return Err(FirmwareDtbError::InvalidMagic);
        }
        let totalsize_pointer = pointer
            .checked_add(4)
            .ok_or(FirmwareDtbError::AddressOverflow)?
            as *const u32;
        let totalsize = u32::from_be(core::ptr::read_unaligned(totalsize_pointer)) as usize;
        validate_totalsize(totalsize)?;
        pointer
            .checked_add(totalsize)
            .ok_or(FirmwareDtbError::AddressOverflow)?;
        Ok(core::slice::from_raw_parts(pointer as *const u8, totalsize))
    }
}

fn validate_totalsize(totalsize: usize) -> Result<(), FirmwareDtbError> {
    if totalsize < FDT_HEADER_LEN {
        Err(FirmwareDtbError::TooSmall(totalsize))
    } else if totalsize > MAX_DTB_SIZE {
        Err(FirmwareDtbError::TooLarge(totalsize))
    } else {
        Ok(())
    }
}

fn fdt_totalsize(bytes: &[u8]) -> Result<usize, FirmwareDtbError> {
    let header = bytes
        .get(..FDT_HEADER_LEN)
        .ok_or(FirmwareDtbError::TooSmall(bytes.len()))?;
    let magic: [u8; 4] = header
        .get(..4)
        .and_then(|value| value.try_into().ok())
        .ok_or(FirmwareDtbError::TooSmall(bytes.len()))?;
    if u32::from_be_bytes(magic) != FDT_MAGIC {
        return Err(FirmwareDtbError::InvalidMagic);
    }
    let size: [u8; 4] = header
        .get(4..8)
        .and_then(|value| value.try_into().ok())
        .ok_or(FirmwareDtbError::TooSmall(bytes.len()))?;
    let totalsize = u32::from_be_bytes(size) as usize;
    validate_totalsize(totalsize)?;
    if bytes.len() < totalsize {
        return Err(FirmwareDtbError::Truncated(totalsize));
    }
    Ok(totalsize)
}

struct CurrentBoard(UnsafeCell<BoardDescription>);

// SAFETY: the board description is written once during boot before the entry
// handler runs, and is only copied out afterwards.
unsafe impl Sync for CurrentBoard {}

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static CURRENT_BOARD: CurrentBoard = CurrentBoard(UnsafeCell::new(BoardDescription::EMPTY));

fn store_current_board(board: BoardDescription) {
    // SAFETY: boot is single-threaded and no reader runs concurrently with the
    // initial store.
    unsafe {
        *CURRENT_BOARD.0.get() = board;
    }
}

#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) fn current_board() -> BoardDescription {
    // SAFETY: the value is initialized statically and only written once during
    // single-threaded boot.
    unsafe { *CURRENT_BOARD.0.get() }
}

pub fn current_board_description() -> BoardDescription {
    current_board()
}

fn copy_firmware_dtb(bytes: &'static [u8]) -> Result<&'static [u8], FirmwareDtbError> {
    let totalsize = fdt_totalsize(bytes)?;
    let source = bytes
        .get(..totalsize)
        .ok_or(FirmwareDtbError::Truncated(totalsize))?;
    // SAFETY: boot is single-threaded, the destination is statically allocated,
    // and the copy is published only after it is complete.
    unsafe {
        let destination = &mut *FIRMWARE_DTB_COPY.0.get();
        let slot = destination
            .get_mut(..totalsize)
            .ok_or(FirmwareDtbError::TooLarge(totalsize))?;
        slot.copy_from_slice(source);
        let pointer = destination.as_ptr();
        Ok(core::slice::from_raw_parts(pointer, totalsize))
    }
}

fn property_address(value: &[u8]) -> Option<usize> {
    if value.len() >= 8 {
        let bytes: [u8; 8] = value.get(..8)?.try_into().ok()?;
        return usize::try_from(u64::from_be_bytes(bytes)).ok();
    }
    if value.len() >= 4 {
        let bytes: [u8; 4] = value.get(..4)?.try_into().ok()?;
        return Some(u32::from_be_bytes(bytes) as usize);
    }
    None
}

fn store_current_dtb(dtb: &'static [u8]) {
    if dtb.is_empty() {
        CURRENT_DTB_LEN.store(0, Ordering::Release);
        CURRENT_DTB_POINTER.store(0, Ordering::Release);
        return;
    }
    CURRENT_DTB_LEN.store(dtb.len(), Ordering::Release);
    CURRENT_DTB_POINTER.store(dtb.as_ptr() as usize, Ordering::Release);
}

#[cfg_attr(not(target_os = "none"), allow(dead_code))]
pub(crate) fn current_dtb() -> Option<&'static [u8]> {
    let pointer = CURRENT_DTB_POINTER.load(Ordering::Acquire);
    if pointer == 0 {
        return None;
    }
    let len = CURRENT_DTB_LEN.load(Ordering::Acquire);
    if len == 0 {
        return None;
    }
    // SAFETY: the pointer and length were stored together from a live
    // `'static` devicetree slice during boot and are never invalidated.
    Some(unsafe { core::slice::from_raw_parts(pointer as *const u8, len) })
}

fn is_memory_node(node: Node<'_>) -> bool {
    if node.name().starts_with("memory") {
        return true;
    }
    match node.property("device_type") {
        Some(value) => property_bytes(value) == b"memory",
        None => false,
    }
}

fn property_bytes(value: &[u8]) -> &[u8] {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    value.get(..end).unwrap_or(&[])
}

fn checked_end(region: MemoryRegion) -> Option<usize> {
    region.base.checked_add(region.len)
}

fn overlaps(left: MemoryRegion, right: MemoryRegion) -> bool {
    let (Some(left_end), Some(right_end)) = (checked_end(left), checked_end(right)) else {
        return false;
    };
    left.base < right_end && right.base < left_end
}

fn property_str(value: &'static [u8]) -> Option<&'static str> {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    core::str::from_utf8(value.get(..end)?).ok()
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
core::arch::global_asm!(include_str!("boot/aarch64.S"));

#[cfg(all(target_os = "none", target_arch = "riscv64"))]
core::arch::global_asm!(include_str!("boot/riscv64.S"));

#[cfg(test)]
mod tests {
    struct DtbBuilder {
        strings: Vec<u8>,
        struct_block: Vec<u8>,
    }

    impl DtbBuilder {
        fn new() -> Self {
            Self {
                strings: Vec::new(),
                struct_block: Vec::new(),
            }
        }

        fn push_u32(&mut self, value: u32) {
            self.struct_block.extend_from_slice(&value.to_be_bytes());
        }

        fn align(&mut self) {
            while !self.struct_block.len().is_multiple_of(4) {
                self.struct_block.push(0);
            }
        }

        fn add_string(&mut self, name: &str) -> u32 {
            let offset = self.strings.len() as u32;
            self.strings.extend_from_slice(name.as_bytes());
            self.strings.push(0);
            offset
        }

        fn begin_node(&mut self, name: &str) {
            self.push_u32(1);
            self.struct_block.extend_from_slice(name.as_bytes());
            self.struct_block.push(0);
            self.align();
        }

        fn end_node(&mut self) {
            self.push_u32(2);
        }

        fn prop(&mut self, name: &str, value: &[u8]) {
            self.push_u32(3);
            self.push_u32(value.len() as u32);
            let nameoff = self.add_string(name);
            self.push_u32(nameoff);
            self.struct_block.extend_from_slice(value);
            self.align();
        }

        fn end(&mut self) {
            self.push_u32(9);
        }

        fn finish(self) -> Vec<u8> {
            let off_struct = 40u32;
            let size_struct = self.struct_block.len() as u32;
            let off_strings = off_struct + size_struct;
            let size_strings = self.strings.len() as u32;
            let totalsize = off_strings + size_strings;

            let mut dtb = Vec::new();
            for word in [
                0xd00d_feedu32,
                totalsize,
                off_struct,
                off_strings,
                40,
                17,
                16,
                0,
                size_strings,
                size_struct,
            ] {
                dtb.extend_from_slice(&word.to_be_bytes());
            }
            dtb.extend_from_slice(&self.struct_block);
            dtb.extend_from_slice(&self.strings);
            dtb
        }
    }

    fn cells(values: &[u32]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in values {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes
    }

    fn cstr(value: &str) -> Vec<u8> {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    fn test_dtb() -> Vec<u8> {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));

        builder.begin_node("chosen");
        builder.prop("bootargs", &cstr("console=ttyS0 root=/dev/ram"));
        builder.prop("spellx,boot-source", &cstr("qemu"));
        builder.end_node();

        builder.begin_node("memory@80000000");
        builder.prop("device_type", &cstr("memory"));
        builder.prop("reg", &cells(&[0, 0x8000_0000, 0, 0x1000_0000]));
        builder.end_node();

        builder.begin_node("memory@90000000");
        builder.prop("reg", &cells(&[0, 0x9000_0000, 0, 0x2000_0000]));
        builder.end_node();

        builder.end_node();
        builder.end();
        builder.finish()
    }

    fn leaked(bytes: Vec<u8>) -> &'static [u8] {
        Box::leak(bytes.into_boxed_slice())
    }

    fn dtb_header(totalsize: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        if let Some(slot) = bytes.get_mut(..4) {
            slot.copy_from_slice(&super::FDT_MAGIC.to_be_bytes());
        }
        if let Some(slot) = bytes.get_mut(4..8) {
            slot.copy_from_slice(&totalsize.to_be_bytes());
        }
        bytes
    }

    /// Has a part for every reader of the devicetree.
    fn full_dtb() -> Vec<u8> {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.prop("interrupt-parent", &cells(&[1]));

        builder.begin_node("chosen");
        builder.prop("bootargs", &cstr("console=ttyS0"));
        builder.prop("stdout-path", &cstr("screen:115200"));
        builder.prop("linux,initrd-start", &cells(&[0x8400_0000]));
        builder.prop("linux,initrd-end", &cells(&[0x8500_0000]));
        builder.end_node();
        builder.begin_node("aliases");
        builder.prop("screen", &cstr("/framebuffer@90000000"));
        builder.end_node();
        builder.begin_node("framebuffer@90000000");
        builder.prop("compatible", &cstr("simple-framebuffer"));
        builder.prop("reg", &cells(&[0, 0x9000_0000, 0, 0x10_0000]));
        builder.prop("width", &cells(&[64]));
        builder.prop("height", &cells(&[64]));
        builder.prop("stride", &cells(&[256]));
        builder.prop("format", &cstr("a8r8g8b8"));
        builder.end_node();

        builder.begin_node("memory@80000000");
        builder.prop("device_type", &cstr("memory"));
        builder.prop("reg", &cells(&[0, 0x8000_0000, 0, 0x1000_0000]));
        builder.end_node();
        builder.begin_node("reserved-memory");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("ramoops@8f000000");
        builder.prop("compatible", &cstr("ramoops"));
        builder.prop("reg", &cells(&[0, 0x8f00_0000, 0, 0x10_0000]));
        builder.prop("record-size", &cells(&[0x4_0000]));
        builder.prop("console-size", &cells(&[0x4_0000]));
        builder.end_node();
        builder.end_node();

        builder.begin_node("psci");
        builder.prop("compatible", &cstr("arm,psci-1.0"));
        builder.prop("method", &cstr("hvc"));
        builder.end_node();
        builder.begin_node("interrupt-controller@8000000");
        builder.prop("phandle", &cells(&[1]));
        builder.prop("#interrupt-cells", &cells(&[3]));
        builder.end_node();
        builder.begin_node("soc");
        builder.prop("#address-cells", &cells(&[1]));
        builder.prop("#size-cells", &cells(&[1]));
        builder.begin_node("serial@9000000");
        builder.prop("compatible", &cstr("arm,pl011"));
        builder.prop("reg", &cells(&[0x900_0000, 0x1000]));
        builder.prop("interrupts", &cells(&[0, 1, 4]));
        builder.end_node();
        builder.end_node();

        builder.end_node();
        builder.end();
        builder.finish()
    }

    /// Calls everything that reads the tree on this computer too.
    fn read_everything(dtb: &'static [u8]) -> usize {
        let Ok(fdt) = crate::fdt::Fdt::parse(dtb) else {
            return 0;
        };
        // The tree was checked, so a walk must reach its end.
        let count = fdt.nodes().count();
        assert!((1..=dtb.len() / 4).contains(&count));
        for node in fdt.nodes() {
            assert!(node.depth() < crate::fdt::MAX_DEPTH);
            assert!(node.parent_index().is_none_or(|index| index < node.index()));
            assert!(node.regions().count() <= dtb.len());
            assert!(node.compatibles().count() <= dtb.len());
            let _ = (node.irq(), node.phandle());
            assert!(fdt.subtree(node).count() <= count);
        }

        let context = crate::boot::BootContext::from_dtb_slice(crate::DtbSource::Embedded, dtb);
        for region in context.memory_map.regions() {
            assert!(region.len > 0 && region.base.checked_add(region.len).is_some());
        }
        if let Some(initramfs) = context.initramfs {
            assert!(context.memory_map.regions().iter().any(|region| {
                initramfs.base >= region.base
                    && initramfs.base + initramfs.len <= region.base + region.len
            }));
        }
        let screen = crate::framebuffer::FramebufferInfo::from_dtb(dtb);
        if let Ok(screen) = screen {
            assert!(screen.stride as usize * screen.height as usize <= screen.len);
        }
        let conduit = crate::psci::parse_conduit(dtb);
        1 + usize::from(context.initramfs.is_some())
            + usize::from(context.ramoops.is_some())
            + usize::from(screen.is_ok())
            + usize::from(conduit.is_ok())
    }

    #[test]
    fn a_damaged_devicetree_is_refused_or_read_safely() {
        let dtb = full_dtb();
        assert_eq!(read_everything(leaked(dtb.clone())), 5);
        let mut random = crate::testing::Random::new(2);
        let mut accepted = 0;
        for _ in 0..20_000 {
            let mut damaged = dtb.clone();
            random.damage(&mut damaged);
            accepted += usize::from(read_everything(leaked(damaged)) > 0);
        }
        assert!(accepted > 1000);
    }

    #[test]
    fn boot_context_parses_memory_command_line_and_source() {
        let dtb = leaked(test_dtb());
        let pointer = dtb.as_ptr() as usize;
        let context = crate::boot::BootContext::from_dtb_slice(
            crate::boot::DtbSource::Firmware(pointer),
            dtb,
        );

        assert_eq!(context.dtb, crate::boot::DtbSource::Firmware(pointer));
        assert_eq!(context.devicetree().len(), dtb.len());
        assert_eq!(context.command_line, Some("console=ttyS0 root=/dev/ram"));
        assert_eq!(context.boot_source, crate::boot::BootSource::Qemu);
        assert_eq!(context.memory_map.len(), 2);
        assert!(!context.memory_map.is_empty());
        let regions = context.memory_map.regions();
        assert_eq!(
            regions[0],
            crate::boot::MemoryRegion {
                base: 0x8000_0000,
                len: 0x1000_0000,
            }
        );
        assert_eq!(
            regions[1],
            crate::boot::MemoryRegion {
                base: 0x9000_0000,
                len: 0x2000_0000,
            }
        );
    }

    #[test]
    fn boot_context_handles_missing_chosen_and_unknown_source() {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[1]));
        builder.prop("#size-cells", &cells(&[1]));
        builder.begin_node("chosen");
        builder.prop("spellx,boot-source", &cstr("other"));
        builder.end_node();
        builder.begin_node("memory");
        builder.prop("device_type", &cstr("memory"));
        builder.prop("reg", &cells(&[0x4000_0000, 0x1000]));
        builder.end_node();
        builder.end_node();
        builder.end();
        let dtb = leaked(builder.finish());

        let context =
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, dtb);
        assert_eq!(context.dtb, crate::boot::DtbSource::Embedded);
        assert_eq!(context.command_line, None);
        assert_eq!(context.boot_source, crate::boot::BootSource::Unknown);
        assert_eq!(context.memory_map.len(), 1);
        let regions = context.memory_map.regions();
        assert_eq!(
            regions[0],
            crate::boot::MemoryRegion {
                base: 0x4000_0000,
                len: 0x1000,
            }
        );
    }

    fn initrd_context(start: u32, end: u32) -> crate::boot::BootContext {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[1]));
        builder.prop("#size-cells", &cells(&[1]));
        builder.begin_node("chosen");
        builder.prop("linux,initrd-start", &cells(&[start]));
        builder.prop("linux,initrd-end", &cells(&[end]));
        builder.end_node();
        builder.begin_node("memory");
        builder.prop("device_type", &cstr("memory"));
        builder.prop("reg", &cells(&[0x4000_0000, 0x10_0000]));
        builder.end_node();
        builder.end_node();
        builder.end();
        crate::boot::BootContext::from_dtb_slice(
            crate::boot::DtbSource::Embedded,
            leaked(builder.finish()),
        )
    }

    #[test]
    fn boot_context_accepts_an_initramfs_inside_memory() {
        assert_eq!(
            initrd_context(0x4001_0000, 0x4001_2345).initramfs,
            Some(crate::boot::MemoryRegion {
                base: 0x4001_0000,
                len: 0x2345,
            })
        );
    }

    #[test]
    fn boot_context_ignores_an_initramfs_outside_memory() {
        for (start, end) in [
            (0x1100_0000, 0x1100_1000),
            (0x400f_f000, 0x4010_0001),
            (0x4001_1000, 0x4001_0000),
            (0x4001_0000, 0x4001_0000),
        ] {
            assert_eq!(initrd_context(start, end).initramfs, None);
        }
    }

    #[test]
    fn boot_context_falls_back_on_empty_or_invalid_dtb() {
        let context =
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, &[]);
        assert_eq!(context.dtb, crate::boot::DtbSource::Embedded);
        assert!(context.devicetree().is_empty());
        assert!(context.memory_map.is_empty());
        assert_eq!(context.command_line, None);
        assert_eq!(context.boot_source, crate::boot::BootSource::Unknown);

        let embedded = leaked(test_dtb());
        assert_eq!(
            crate::boot::select_dtb(0, embedded),
            (crate::boot::DtbSource::Embedded, embedded)
        );
        let invalid = leaked(b"not a devicetree".to_vec());
        let invalid_pointer = invalid.as_ptr() as usize;
        let (source, bytes) = crate::boot::select_dtb(invalid_pointer, embedded);
        assert_eq!(source, crate::boot::DtbSource::Embedded);
        assert_eq!(bytes, embedded);
        let context = crate::boot::BootContext::from_dtb_slice(source, bytes);
        assert_eq!(context.dtb, crate::boot::DtbSource::Embedded);
        assert_eq!(
            context.memory_map,
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, embedded,)
                .memory_map
        );
    }

    #[test]
    fn boot_context_is_the_same_from_firmware_and_embedded_dtb() {
        let firmware = leaked(test_dtb());
        let embedded = leaked(test_dtb());
        let firmware_pointer = firmware.as_ptr() as usize;

        let (firmware_source, firmware_bytes) = crate::boot::select_dtb(firmware_pointer, embedded);
        assert_eq!(
            firmware_source,
            crate::boot::DtbSource::Firmware(firmware_pointer)
        );
        let firmware_context =
            crate::boot::BootContext::from_dtb_slice(firmware_source, firmware_bytes);
        let embedded_context =
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, embedded);

        assert_eq!(
            firmware_context.dtb,
            crate::boot::DtbSource::Firmware(firmware_pointer)
        );
        assert_eq!(embedded_context.dtb, crate::boot::DtbSource::Embedded);
        assert_eq!(firmware_context.devicetree(), embedded_context.devicetree());
        assert_eq!(firmware_context.memory_map, embedded_context.memory_map);
        assert_eq!(firmware_context.command_line, embedded_context.command_line);
        assert_eq!(firmware_context.boot_source, embedded_context.boot_source);
    }

    #[test]
    fn boot_context_carries_board_description() {
        let dtb = leaked(test_dtb());
        let board = crate::boot::BoardDescription {
            reserved_memory: &[crate::boot::MemoryRegion {
                base: 0x8400_0000,
                len: 0x1_0000,
            }],
            ramoops: Some(crate::pstore::RamoopsRegion {
                base: 0x8400_0000,
                len: 0x1_0000,
                record_size: 0x4000,
                console_size: 0x4000,
            }),
            prefer_firmware_dtb: true,
            probe_pmsg: None,
        };
        let context = crate::boot::BootContext::from_dtb_slice_with_board(
            crate::boot::DtbSource::Embedded,
            dtb,
            board,
        );
        assert_eq!(context.board, board);
        assert_eq!(
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, dtb).board,
            crate::boot::BoardDescription::EMPTY
        );
    }

    #[test]
    fn boot_context_carries_runtime_boot_fields() {
        let dtb = leaked(test_dtb());
        let context =
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, dtb);
        assert_eq!(context.kernel_physical_base, 0);
        assert_eq!(context.entry_el, 0);
        assert_eq!(context.boot_dtb_pointer, 0);

        let mut context = context;
        context.kernel_physical_base = 0x1000_8000;
        context.entry_el = 2;
        context.boot_dtb_pointer = 0x4800_0000;
        assert_eq!(context.kernel_physical_base, 0x1000_8000);
        assert_eq!(context.entry_el, 2);
        assert_eq!(context.boot_dtb_pointer, 0x4800_0000);
    }

    #[test]
    fn probe_line_formats_runtime_boot_fields() {
        let mut buffer = [0u8; 128];
        let len = crate::boot::format_probe_line(&mut buffer, 0x1000_8000, 2, 0x4800_0000)
            .expect("probe line fits");
        assert_eq!(
            buffer.get(..len).expect("formatted bytes"),
            b"probe: runtime_base=0x10008000 entry_el=2 dtb_pointer=0x48000000\n"
        );

        let mut tiny = [0u8; 8];
        assert_eq!(
            crate::boot::format_probe_line(&mut tiny, 0x1000_8000, 2, 0x4800_0000),
            None
        );
    }

    #[test]
    fn memory_map_rejects_more_than_capacity() {
        let mut map = crate::boot::MemoryMap::new();
        assert!(map.is_empty());
        for index in 0..crate::boot::MAX_MEMORY_REGIONS {
            assert_eq!(
                map.push(crate::boot::MemoryRegion {
                    base: index,
                    len: 1
                }),
                Ok(())
            );
        }
        assert_eq!(
            map.push(crate::boot::MemoryRegion { base: 0, len: 1 }),
            Err(())
        );
        assert_eq!(map.len(), crate::boot::MAX_MEMORY_REGIONS);
    }

    #[test]
    fn firmware_dtb_copy_uses_header_totalsize_for_valid_and_boundary_blobs() {
        let valid = test_dtb();
        let valid_len = valid.len();
        let mut padded = valid.clone();
        padded.extend_from_slice(&[0xa5; 32]);
        let padded = leaked(padded);

        let copied = crate::boot::copy_firmware_dtb(padded).expect("valid dtb copies");
        assert_eq!(copied.len(), valid_len);
        assert_eq!(copied, valid.as_slice());

        let boundary_bytes = leaked(dtb_header(
            crate::boot::MAX_DTB_SIZE as u32,
            crate::boot::MAX_DTB_SIZE,
        ));
        let boundary_pointer = boundary_bytes.as_ptr() as usize;
        let embedded = leaked(test_dtb());
        let (source, selected) =
            crate::boot::try_select_dtb(boundary_pointer, embedded).expect("boundary dtb");
        assert_eq!(source, crate::boot::DtbSource::Firmware(boundary_pointer));
        assert_eq!(selected.len(), crate::boot::MAX_DTB_SIZE);

        let copied = crate::boot::copy_firmware_dtb(boundary_bytes).expect("boundary dtb copies");
        assert_eq!(copied.len(), crate::boot::MAX_DTB_SIZE);
        let magic = super::FDT_MAGIC.to_be_bytes();
        assert_eq!(copied.get(..4), Some(magic.as_slice()));
    }

    #[test]
    fn firmware_dtb_rejects_oversized_and_invalid_blobs_with_fallback() {
        let embedded = leaked(test_dtb());
        let oversized_size = crate::boot::MAX_DTB_SIZE + 1;
        let oversized = leaked(dtb_header(
            u32::try_from(oversized_size).expect("fits"),
            super::FDT_HEADER_LEN,
        ));
        let oversized_pointer = oversized.as_ptr() as usize;
        assert_eq!(
            crate::boot::try_select_dtb(oversized_pointer, embedded),
            Err(crate::boot::FirmwareDtbError::TooLarge(oversized_size))
        );
        assert!(matches!(
            crate::boot::copy_firmware_dtb(oversized),
            Err(crate::boot::FirmwareDtbError::TooLarge(size)) if size == oversized_size
        ));
        assert_eq!(
            crate::boot::select_dtb(oversized_pointer, embedded),
            (crate::boot::DtbSource::Embedded, embedded)
        );

        let invalid = leaked(b"not a devicetree".to_vec());
        let invalid_pointer = invalid.as_ptr() as usize;
        assert_eq!(
            crate::boot::try_select_dtb(invalid_pointer, embedded),
            Err(crate::boot::FirmwareDtbError::InvalidMagic)
        );
        assert_eq!(
            crate::boot::select_dtb(invalid_pointer, embedded),
            (crate::boot::DtbSource::Embedded, embedded)
        );

        let truncated = leaked(dtb_header(128, super::FDT_HEADER_LEN));
        assert_eq!(
            crate::boot::copy_firmware_dtb(truncated),
            Err(crate::boot::FirmwareDtbError::Truncated(128))
        );
        let too_small = leaked(dtb_header(
            (super::FDT_HEADER_LEN - 1) as u32,
            super::FDT_HEADER_LEN,
        ));
        assert_eq!(
            crate::boot::copy_firmware_dtb(too_small),
            Err(crate::boot::FirmwareDtbError::TooSmall(
                super::FDT_HEADER_LEN - 1
            ))
        );
    }

    #[test]
    fn dtb_policy_can_select_embedded_even_with_valid_firmware_blob() {
        let firmware = leaked(test_dtb());
        let embedded = leaked(test_dtb());
        let pointer = firmware.as_ptr() as usize;
        assert_eq!(
            crate::boot::select_dtb_with_policy(pointer, embedded, true),
            (crate::boot::DtbSource::Firmware(pointer), firmware)
        );
        assert_eq!(
            crate::boot::select_dtb_with_policy(pointer, embedded, false),
            (crate::boot::DtbSource::Embedded, embedded)
        );
    }

    #[test]
    fn boot_context_validates_and_excludes_reserved_memory() {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("memory@80000000");
        builder.prop("device_type", &cstr("memory"));
        builder.prop("reg", &cells(&[0, 0x8000_0000, 0, 0x1000_0000]));
        builder.end_node();
        builder.begin_node("reserved-memory");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("first");
        builder.prop("reg", &cells(&[0, 0x9000_0000, 0, 0x20000]));
        builder.end_node();
        builder.begin_node("overlap");
        builder.prop("reg", &cells(&[0, 0x9001_0000, 0, 0x20000]));
        builder.end_node();
        builder.begin_node("overflow");
        builder.prop("reg", &cells(&[0xffff_ffff, 0xffff_f000, 0, 0x2000]));
        builder.end_node();
        builder.end_node();
        builder.end_node();
        builder.end();
        let dtb = leaked(builder.finish());
        let context =
            crate::boot::BootContext::from_dtb_slice(crate::boot::DtbSource::Embedded, dtb);
        assert_eq!(context.memory_map.len(), 1);
        assert_eq!(context.reserved_memory.len(), 2);
        assert_eq!(
            context.reserved_memory.regions()[0],
            crate::boot::MemoryRegion {
                base: 0x9000_0000,
                len: 0x20000,
            }
        );
        assert_eq!(
            context.reserved_memory.regions()[1],
            crate::boot::MemoryRegion {
                base: 0x9001_0000,
                len: 0x20000,
            }
        );
    }

    #[test]
    fn fdt_parses_large_firmware_tree() {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        for index in 0..1500u32 {
            builder.begin_node(&format!("node{index}"));
            builder.end_node();
        }
        builder.end_node();
        builder.end();
        let dtb = builder.finish();
        let fdt = crate::fdt::Fdt::parse(&dtb).expect("large firmware tree parses");
        assert_eq!(fdt.nodes().count(), 1501);
    }
}

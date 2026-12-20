// SPDX-License-Identifier: GPL-2.0-only

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::fdt::{Fdt, Node};
use crate::pstore;

pub const MAX_MEMORY_REGIONS: usize = 8;

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_HEADER_LEN: usize = 40;
const MAX_DTB_SIZE: usize = 4 * 1024 * 1024;
const MAX_DTB_COPY: usize = 64 * 1024;

static CURRENT_DTB_POINTER: AtomicUsize = AtomicUsize::new(0);
static CURRENT_DTB_LEN: AtomicUsize = AtomicUsize::new(0);

struct FirmwareDtbCopy(UnsafeCell<[u8; MAX_DTB_COPY]>);

// SAFETY: the firmware blob is copied once during single-threaded boot before
// the copy is read by the kernel.
unsafe impl Sync for FirmwareDtbCopy {}

static FIRMWARE_DTB_COPY: FirmwareDtbCopy = FirmwareDtbCopy(UnsafeCell::new([0; MAX_DTB_COPY]));

/// Lets the kernel provide its entry point without writing an unsafe symbol
/// attribute itself.
///
/// Naming a linker symbol is an unsafe attribute, and the kernel crate forbids
/// unsafe code.
#[macro_export]
macro_rules! entry {
    ($handler:path, $embedded_dtb:path, $board:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn spellx_entry(dtb_pointer: usize) -> ! {
            $crate::__entry_start(dtb_pointer, $embedded_dtb, $board, $handler)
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
}

impl BoardDescription {
    pub const EMPTY: Self = Self {
        reserved_memory: &[],
        ramoops: None,
    };

    pub const fn new(
        reserved_memory: &'static [MemoryRegion],
        ramoops: Option<pstore::RamoopsRegion>,
    ) -> Self {
        Self {
            reserved_memory,
            ramoops,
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
    dtb_bytes: &'static [u8],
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
            dtb_bytes,
        };

        let fdt = match Fdt::parse(dtb_bytes) {
            Ok(fdt) => fdt,
            Err(_) => return context,
        };
        if let Some(region) = pstore::RamoopsRegion::from_fdt(&fdt) {
            context.ramoops = Some(region);
        }

        for node in fdt.nodes() {
            if !is_memory_node(node) {
                continue;
            }
            for region in node.regions() {
                let _ = context.memory_map.push(MemoryRegion {
                    base: region.base,
                    len: region.len,
                });
            }
        }

        for node in fdt.nodes() {
            let parent = match node.parent_index().and_then(|index| fdt.node(index)) {
                Some(parent) => parent,
                None => continue,
            };
            if !parent.name().starts_with("reserved-memory") {
                continue;
            }
            for region in node.regions() {
                let _ = context.reserved_memory.push(MemoryRegion {
                    base: region.base,
                    len: region.len,
                });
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
                if end > start {
                    context.initramfs = Some(MemoryRegion {
                        base: start,
                        len: end.saturating_sub(start),
                    });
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
    embedded_dtb: &'static [u8],
    board: BoardDescription,
    handler: fn(BootContext) -> !,
) -> ! {
    crate::trap::init();
    let (dtb, mut dtb_bytes) = select_dtb(dtb_pointer, embedded_dtb);
    if matches!(dtb, DtbSource::Firmware(_)) {
        dtb_bytes = copy_firmware_dtb(dtb_bytes);
    }
    store_current_dtb(dtb_bytes);
    store_current_board(board);
    let context = BootContext::from_dtb_slice_with_board(dtb, dtb_bytes, board);
    pstore::install_current_ramoops(context.ramoops);
    handler(context)
}

fn select_dtb(pointer: usize, embedded: &'static [u8]) -> (DtbSource, &'static [u8]) {
    if pointer != 0 {
        if let Some(firmware) = firmware_dtb(pointer) {
            return (DtbSource::Firmware(pointer), firmware);
        }
    }
    (DtbSource::Embedded, embedded)
}

fn firmware_dtb(pointer: usize) -> Option<&'static [u8]> {
    // SAFETY: the bootloader passes a devicetree blob at this address on bare
    // metal. Only the fixed, validated-size header is read before we decide
    // whether the pointer describes a plausible blob.
    unsafe {
        let magic = u32::from_be(core::ptr::read_unaligned(pointer as *const u32));
        if magic != FDT_MAGIC {
            return None;
        }
        let totalsize_pointer = pointer.checked_add(4)? as *const u32;
        let totalsize = u32::from_be(core::ptr::read_unaligned(totalsize_pointer)) as usize;
        if !(FDT_HEADER_LEN..=MAX_DTB_SIZE).contains(&totalsize) {
            return None;
        }
        pointer.checked_add(totalsize)?;
        Some(core::slice::from_raw_parts(pointer as *const u8, totalsize))
    }
}

struct CurrentBoard(UnsafeCell<BoardDescription>);

// SAFETY: the board description is written once during boot before the entry
// handler runs, and is only copied out afterwards.
unsafe impl Sync for CurrentBoard {}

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

fn copy_firmware_dtb(bytes: &'static [u8]) -> &'static [u8] {
    if bytes.is_empty() || bytes.len() > MAX_DTB_COPY {
        return bytes;
    }
    // SAFETY: boot is single-threaded, the destination is statically allocated,
    // and the copy is published only after it is complete.
    unsafe {
        let destination = &mut *FIRMWARE_DTB_COPY.0.get();
        if let Some(slot) = destination.get_mut(..bytes.len()) {
            slot.copy_from_slice(bytes);
        }
        let pointer = destination.as_ptr();
        core::slice::from_raw_parts(pointer, bytes.len())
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

fn is_memory_node(node: &Node<'_>) -> bool {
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
            while self.struct_block.len() % 4 != 0 {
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
            }),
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
}

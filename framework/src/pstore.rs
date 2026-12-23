// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::spin::SpinLock;

use crate::fdt::{Fdt, Node};
use crate::mmio::{MmioError, MmioRegion};

pub const PERSISTENT_RAM_SIG: u32 = 0x4347_4244;
pub const BUFFER_HEADER_LEN: usize = 12;
pub const RECORD_HEADER: &[u8] = b"====0.000000-D\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PstoreError {
    InvalidRegion,
    BufferTooSmall,
    Mmio(MmioError),
}

impl fmt::Display for PstoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRegion => "invalid persistent RAM region",
            Self::BufferTooSmall => "persistent RAM buffer too small",
            Self::Mmio(_) => "persistent RAM MMIO error",
        })
    }
}

impl From<MmioError> for PstoreError {
    fn from(error: MmioError) -> Self {
        Self::Mmio(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamoopsRegion {
    pub base: usize,
    pub len: usize,
    pub record_size: usize,
    pub console_size: usize,
}

impl RamoopsRegion {
    pub const fn new(base: usize, len: usize, record_size: usize, console_size: usize) -> Self {
        Self {
            base,
            len,
            record_size,
            console_size,
        }
    }

    pub fn from_fdt(fdt: &Fdt<'_>) -> Option<Self> {
        let node = fdt.nodes().iter().copied().find(|node| {
            node.compatibles().any(|compatible| compatible == "ramoops")
                && is_reserved_memory_child(fdt, *node)
        })?;

        let record_size = usize::try_from(node.u32_property("record-size")?).ok()?;
        let console_size = usize::try_from(node.u32_property("console-size").unwrap_or(0)).ok()?;
        if node.u32_property("pmsg-size").unwrap_or(0) != 0
            || node.u32_property("ftrace-size").unwrap_or(0) != 0
        {
            return None;
        }
        let region = node.regions().next()?;
        if record_size <= BUFFER_HEADER_LEN || record_size > region.len {
            return None;
        }
        if console_size != 0 {
            if console_size <= BUFFER_HEADER_LEN || console_size > region.len {
                return None;
            }
            let dump = region.len.checked_sub(console_size)?;
            if dump < record_size {
                return None;
            }
        }

        Some(Self {
            base: region.base,
            len: region.len,
            record_size,
            console_size,
        })
    }

    pub fn write_panic_record(
        &self,
        panic_text: &[u8],
        log_bytes: &[u8],
    ) -> Result<(), PstoreError> {
        if self.record_size <= BUFFER_HEADER_LEN || self.record_size > self.len {
            return Err(PstoreError::InvalidRegion);
        }

        let buffer_size = self
            .record_size
            .checked_sub(BUFFER_HEADER_LEN)
            .ok_or(PstoreError::InvalidRegion)?;
        let payload_len = payload_length(buffer_size, panic_text.len(), log_bytes.len())?;
        let start = payload_len % buffer_size;
        let size = payload_len;

        let region = MmioRegion::memory(self.base, self.len);
        write_u32_mmio(&region, 0, PERSISTENT_RAM_SIG)?;
        write_u32_mmio(
            &region,
            4,
            u32::try_from(start).map_err(|_| PstoreError::InvalidRegion)?,
        )?;
        write_u32_mmio(
            &region,
            8,
            u32::try_from(size).map_err(|_| PstoreError::InvalidRegion)?,
        )?;

        let mut offset = BUFFER_HEADER_LEN;
        let mut remaining = payload_len;
        for segment in [RECORD_HEADER, panic_text, log_bytes] {
            if remaining == 0 {
                break;
            }
            let take = segment.len().min(remaining);
            let source = segment.get(..take).ok_or(PstoreError::InvalidRegion)?;
            for &byte in source {
                region.write8(offset, byte)?;
                offset = offset.checked_add(1).ok_or(PstoreError::InvalidRegion)?;
            }
            remaining -= take;
        }

        while offset < self.record_size {
            region.write8(offset, 0)?;
            offset = offset.checked_add(1).ok_or(PstoreError::InvalidRegion)?;
        }

        #[cfg(target_os = "none")]
        crate::mm::kernel::flush_memory_range(self.base, self.record_size);
        Ok(())
    }

    pub fn write_console(&self, bytes: &[u8]) -> Result<(), PstoreError> {
        let Some((offset, size)) = self.console_zone() else {
            return Ok(());
        };
        let base = self
            .base
            .checked_add(offset)
            .ok_or(PstoreError::InvalidRegion)?;
        let region = MmioRegion::memory(base, size);
        let mut io = MmioIo { region: &region };
        append_console(&mut io, size, bytes)
    }

    fn console_zone(&self) -> Option<(usize, usize)> {
        if self.console_size <= BUFFER_HEADER_LEN || self.console_size > self.len {
            return None;
        }
        let offset = self.len.checked_sub(self.console_size)?;
        if offset < self.record_size {
            return None;
        }
        Some((offset, self.console_size))
    }
}

pub fn select_ramoops(
    firmware_dtb: Option<&[u8]>,
    board: Option<RamoopsRegion>,
) -> Option<RamoopsRegion> {
    if let Some(dtb) = firmware_dtb {
        let mut fdt = Fdt::empty();
        if fdt.parse_into(dtb).is_ok() {
            if let Some(region) = RamoopsRegion::from_fdt(&fdt) {
                return Some(region);
            }
        }
    }
    board
}

static CACHED_RAMOOPS: SpinLock<Option<RamoopsRegion>> = SpinLock::new(None);
static CACHED_RAMOOPS_SET: AtomicBool = AtomicBool::new(false);

pub fn install_current_ramoops(region: Option<RamoopsRegion>) {
    *CACHED_RAMOOPS.lock() = region;
    CACHED_RAMOOPS_SET.store(true, Ordering::Release);
}

pub fn current_ramoops() -> Option<RamoopsRegion> {
    if CACHED_RAMOOPS_SET.load(Ordering::Acquire) {
        return *CACHED_RAMOOPS.lock();
    }
    select_ramoops(
        crate::boot::current_dtb(),
        crate::boot::current_board().ramoops,
    )
}

pub fn write_error_record(message: &[u8]) -> Result<(), PstoreError> {
    let region = current_ramoops().ok_or(PstoreError::InvalidRegion)?;
    region.write_panic_record(message, crate::console::early_log())
}

pub fn write_record(message: &[u8], log_bytes: &[u8]) -> Result<(), PstoreError> {
    let region = current_ramoops().ok_or(PstoreError::InvalidRegion)?;
    region.write_panic_record(message, log_bytes)
}

pub fn write_console(bytes: &[u8]) -> Result<(), PstoreError> {
    let Some(region) = current_ramoops() else {
        return Ok(());
    };
    region.write_console(bytes)
}

pub fn encode_record(
    dest: &mut [u8],
    record_size: usize,
    panic_text: &[u8],
    log_bytes: &[u8],
) -> Result<usize, PstoreError> {
    if record_size <= BUFFER_HEADER_LEN {
        return Err(PstoreError::BufferTooSmall);
    }
    if dest.len() < record_size {
        return Err(PstoreError::BufferTooSmall);
    }
    let buffer_size = record_size
        .checked_sub(BUFFER_HEADER_LEN)
        .ok_or(PstoreError::BufferTooSmall)?;
    let payload_len = payload_length(buffer_size, panic_text.len(), log_bytes.len())?;
    let start = payload_len % buffer_size;
    let size = payload_len;

    write_u32_le(dest, 0, PERSISTENT_RAM_SIG)?;
    write_u32_le(
        dest,
        4,
        u32::try_from(start).map_err(|_| PstoreError::InvalidRegion)?,
    )?;
    write_u32_le(
        dest,
        8,
        u32::try_from(size).map_err(|_| PstoreError::InvalidRegion)?,
    )?;

    let mut written = 0usize;
    for segment in [RECORD_HEADER, panic_text, log_bytes] {
        if written >= payload_len {
            break;
        }
        let remaining = payload_len - written;
        let take = segment.len().min(remaining);
        let source = segment.get(..take).ok_or(PstoreError::InvalidRegion)?;
        let start_offset = BUFFER_HEADER_LEN
            .checked_add(written)
            .ok_or(PstoreError::InvalidRegion)?;
        let end_offset = start_offset
            .checked_add(take)
            .ok_or(PstoreError::InvalidRegion)?;
        let target = dest
            .get_mut(start_offset..end_offset)
            .ok_or(PstoreError::InvalidRegion)?;
        target.copy_from_slice(source);
        written = written
            .checked_add(take)
            .ok_or(PstoreError::InvalidRegion)?;
    }

    let clear_start = BUFFER_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(PstoreError::InvalidRegion)?;
    if let Some(remainder) = dest.get_mut(clear_start..record_size) {
        remainder.fill(0);
    }

    Ok(payload_len)
}

fn payload_length(
    buffer_size: usize,
    panic_len: usize,
    log_len: usize,
) -> Result<usize, PstoreError> {
    let total = RECORD_HEADER
        .len()
        .checked_add(panic_len)
        .ok_or(PstoreError::BufferTooSmall)?
        .checked_add(log_len)
        .ok_or(PstoreError::BufferTooSmall)?;
    Ok(total.min(buffer_size))
}

trait ByteIo {
    fn read_byte(&self, offset: usize) -> Result<u8, PstoreError>;
    fn write_byte(&mut self, offset: usize, value: u8) -> Result<(), PstoreError>;
}

impl ByteIo for &mut [u8] {
    fn read_byte(&self, offset: usize) -> Result<u8, PstoreError> {
        self.get(offset).copied().ok_or(PstoreError::InvalidRegion)
    }

    fn write_byte(&mut self, offset: usize, value: u8) -> Result<(), PstoreError> {
        let slot = self.get_mut(offset).ok_or(PstoreError::InvalidRegion)?;
        *slot = value;
        Ok(())
    }
}

struct MmioIo<'a> {
    region: &'a MmioRegion,
}

impl ByteIo for MmioIo<'_> {
    fn read_byte(&self, offset: usize) -> Result<u8, PstoreError> {
        Ok(self.region.read8(offset)?)
    }

    fn write_byte(&mut self, offset: usize, value: u8) -> Result<(), PstoreError> {
        self.region.write8(offset, value)?;
        Ok(())
    }
}

fn append_console(io: &mut impl ByteIo, zone_size: usize, bytes: &[u8]) -> Result<(), PstoreError> {
    if zone_size <= BUFFER_HEADER_LEN {
        return Err(PstoreError::InvalidRegion);
    }
    let buffer_size = zone_size - BUFFER_HEADER_LEN;
    let signature = read_u32_le(io, 0)?;
    let (old_start, old_size) = if signature == PERSISTENT_RAM_SIG {
        (read_u32_le(io, 4)? as usize, read_u32_le(io, 8)? as usize)
    } else {
        (0, 0)
    };
    let start = if old_start < buffer_size {
        old_start
    } else {
        0
    };
    let size = old_size.min(buffer_size);
    let count = bytes.len().min(buffer_size);
    if count == 0 {
        return Ok(());
    }
    let source = bytes
        .get(bytes.len() - count..)
        .ok_or(PstoreError::InvalidRegion)?;
    let new_size = size.saturating_add(count).min(buffer_size);
    let new_start = (start + count) % buffer_size;

    let mut position = start;
    let mut written = 0usize;
    while written < count {
        let available = buffer_size - position;
        let take = (count - written).min(available);
        for index in 0..take {
            let value = source
                .get(written + index)
                .copied()
                .ok_or(PstoreError::InvalidRegion)?;
            io.write_byte(BUFFER_HEADER_LEN + position + index, value)?;
        }
        written += take;
        position = (position + take) % buffer_size;
    }

    write_u32_le_io(io, 0, PERSISTENT_RAM_SIG)?;
    write_u32_le_io(
        io,
        4,
        u32::try_from(new_start).map_err(|_| PstoreError::InvalidRegion)?,
    )?;
    write_u32_le_io(
        io,
        8,
        u32::try_from(new_size).map_err(|_| PstoreError::InvalidRegion)?,
    )?;
    Ok(())
}

fn read_u32_le(io: &impl ByteIo, offset: usize) -> Result<u32, PstoreError> {
    let mut bytes = [0u8; 4];
    for (index, slot) in bytes.iter_mut().enumerate() {
        let target = offset
            .checked_add(index)
            .ok_or(PstoreError::InvalidRegion)?;
        *slot = io.read_byte(target)?;
    }
    Ok(u32::from_le_bytes(bytes))
}

fn write_u32_le_io(io: &mut impl ByteIo, offset: usize, value: u32) -> Result<(), PstoreError> {
    for (index, byte) in value.to_le_bytes().into_iter().enumerate() {
        let target = offset
            .checked_add(index)
            .ok_or(PstoreError::InvalidRegion)?;
        io.write_byte(target, byte)?;
    }
    Ok(())
}

fn write_u32_le(dest: &mut [u8], offset: usize, value: u32) -> Result<(), PstoreError> {
    let end = offset.checked_add(4).ok_or(PstoreError::InvalidRegion)?;
    let slot = dest
        .get_mut(offset..end)
        .ok_or(PstoreError::InvalidRegion)?;
    slot.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn write_u32_mmio(region: &MmioRegion, offset: usize, value: u32) -> Result<(), PstoreError> {
    for (index, byte) in value.to_le_bytes().into_iter().enumerate() {
        let target = offset
            .checked_add(index)
            .ok_or(PstoreError::InvalidRegion)?;
        region.write8(target, byte)?;
    }
    Ok(())
}

fn is_reserved_memory_child(fdt: &Fdt<'_>, node: Node<'_>) -> bool {
    let parent_index = match node.parent_index() {
        Some(index) => index,
        None => return false,
    };
    match fdt.node(parent_index) {
        Some(parent) => parent.name().starts_with("reserved-memory"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn ramoops_dtb(record_size: u32, region_len: usize) -> Vec<u8> {
        ramoops_dtb_with_console(record_size, 0, region_len)
    }

    fn ramoops_dtb_with_console(record_size: u32, console_size: u32, region_len: usize) -> Vec<u8> {
        ramoops_dtb_with_extra(record_size, console_size, 0, 0, region_len)
    }

    fn ramoops_dtb_with_extra(
        record_size: u32,
        console_size: u32,
        pmsg_size: u32,
        ftrace_size: u32,
        region_len: usize,
    ) -> Vec<u8> {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));

        builder.begin_node("reserved-memory");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("ramoops@a0000");
        builder.prop("compatible", &cstr("ramoops"));
        builder.prop("record-size", &cells(&[record_size]));
        if console_size != 0 {
            builder.prop("console-size", &cells(&[console_size]));
        }
        if pmsg_size != 0 {
            builder.prop("pmsg-size", &cells(&[pmsg_size]));
        }
        if ftrace_size != 0 {
            builder.prop("ftrace-size", &cells(&[ftrace_size]));
        }
        builder.prop(
            "reg",
            &cells(&[0, 0x000a_0000, 0, u32::try_from(region_len).unwrap()]),
        );
        builder.end_node();
        builder.end_node();

        builder.end_node();
        builder.end();
        builder.finish()
    }

    fn u32_at(dest: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(dest[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn encode_record_writes_header_and_payload() {
        let mut dest = [0xaa; 64];
        let payload_len = encode_record(&mut dest, 64, b"panic", b"log").unwrap();
        let expected_payload = RECORD_HEADER.len() + 5 + 3;

        assert_eq!(payload_len, expected_payload);
        assert_eq!(u32_at(&dest, 0), PERSISTENT_RAM_SIG);
        assert_eq!(u32_at(&dest, 4), expected_payload as u32);
        assert_eq!(u32_at(&dest, 8), expected_payload as u32);
        assert_eq!(&dest[12..12 + RECORD_HEADER.len()], RECORD_HEADER);
        let panic_start = 12 + RECORD_HEADER.len();
        assert_eq!(&dest[panic_start..panic_start + 5], b"panic");
        assert_eq!(&dest[panic_start + 5..panic_start + 8], b"log");
        assert!(dest[panic_start + 8..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn encode_record_truncates_and_wraps_start_to_zero() {
        let record_size = BUFFER_HEADER_LEN + 20;
        let mut dest = [0xaa; 32];
        let payload_len =
            encode_record(&mut dest, record_size, b"0123456789", b"abcdefghij").unwrap();

        assert_eq!(payload_len, 20);
        assert_eq!(u32_at(&dest, 0), PERSISTENT_RAM_SIG);
        assert_eq!(u32_at(&dest, 4), 0);
        assert_eq!(u32_at(&dest, 8), 20);
        assert_eq!(&dest[12..12 + RECORD_HEADER.len()], RECORD_HEADER);
        assert_eq!(&dest[12 + RECORD_HEADER.len()..32], b"01234");
    }

    #[test]
    fn encode_record_rejects_small_buffers() {
        let mut dest = [0u8; 16];
        assert_eq!(
            encode_record(&mut dest, BUFFER_HEADER_LEN, b"panic", b"log"),
            Err(PstoreError::BufferTooSmall)
        );
        assert_eq!(
            encode_record(&mut dest, 32, b"panic", b"log"),
            Err(PstoreError::BufferTooSmall)
        );
    }

    fn ramoops_dtb_without_ramoops() -> Vec<u8> {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("reserved-memory");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[2]));
        builder.begin_node("region@b0000");
        builder.prop("reg", &cells(&[0, 0x000b_0000, 0, 0x1000]));
        builder.end_node();
        builder.end_node();
        builder.end_node();
        builder.end();
        builder.finish()
    }

    #[test]
    fn select_ramoops_prefers_firmware_dtb_over_board() {
        let firmware = ramoops_dtb(0x1000, 0x10000);
        let board = RamoopsRegion::new(0x8400_0000, 0x1_0000, 0x4000, 0x4000);
        let selected = select_ramoops(Some(&firmware), Some(board)).unwrap();
        assert_eq!(
            selected,
            RamoopsRegion {
                base: 0x000a_0000,
                len: 0x10000,
                record_size: 0x1000,
                console_size: 0,
            }
        );
    }

    #[test]
    fn select_ramoops_uses_board_when_firmware_has_no_ramoops() {
        let firmware = ramoops_dtb_without_ramoops();
        let board = RamoopsRegion::new(0x8400_0000, 0x1_0000, 0x4000, 0x4000);
        assert_eq!(select_ramoops(Some(&firmware), Some(board)), Some(board));
        assert_eq!(select_ramoops(Some(&firmware), None), None);
        assert_eq!(select_ramoops(None, Some(board)), Some(board));
    }

    #[test]
    fn selected_ramoops_regions_encode_probe_error_record() {
        let error = b"probe error: required device missing";
        let firmware = ramoops_dtb(0x1000, 0x10000);
        let board = RamoopsRegion::new(0x8400_0000, 0x1_0000, 0x4000, 0x4000);

        let firmware_region = select_ramoops(Some(&firmware), Some(board)).unwrap();
        let fallback_region =
            select_ramoops(Some(&ramoops_dtb_without_ramoops()), Some(board)).unwrap();

        for region in [firmware_region, fallback_region] {
            assert!(region.record_size > BUFFER_HEADER_LEN);
            let mut dest = vec![0u8; region.record_size];
            let payload_len = encode_record(&mut dest, region.record_size, error, &[]).unwrap();
            assert_eq!(u32_at(&dest, 0), PERSISTENT_RAM_SIG);
            assert_eq!(u32_at(&dest, 8), payload_len as u32);
            let text_start = BUFFER_HEADER_LEN + RECORD_HEADER.len();
            let text_end = text_start + error.len();
            assert_eq!(&dest[text_start..text_end], error);
        }
    }

    #[test]
    fn from_fdt_parses_reserved_memory_ramoops() {
        let dtb = ramoops_dtb(0x1000, 0x10000);
        let fdt = Fdt::parse(&dtb).unwrap();
        let region = RamoopsRegion::from_fdt(&fdt).unwrap();
        assert_eq!(
            region,
            RamoopsRegion {
                base: 0x000a_0000,
                len: 0x10000,
                record_size: 0x1000,
                console_size: 0,
            }
        );
    }

    #[test]
    fn from_fdt_parses_console_zone() {
        let dtb = ramoops_dtb_with_console(0x4000, 0x4000, 0x10000);
        let fdt = Fdt::parse(&dtb).unwrap();
        let region = RamoopsRegion::from_fdt(&fdt).unwrap();
        assert_eq!(region.console_size, 0x4000);
        assert_eq!(region.console_zone(), Some((0xc000, 0x4000)));
        let too_small = ramoops_dtb_with_console(0x4000, 0xd000, 0x10000);
        let fdt = Fdt::parse(&too_small).unwrap();
        assert_eq!(RamoopsRegion::from_fdt(&fdt), None);
    }

    #[test]
    fn from_fdt_rejects_pmsg_and_ftrace_zones() {
        let pmsg = ramoops_dtb_with_extra(0x4000, 0x4000, 0x4000, 0, 0x20000);
        let fdt = Fdt::parse(&pmsg).unwrap();
        assert_eq!(RamoopsRegion::from_fdt(&fdt), None);
        let ftrace = ramoops_dtb_with_extra(0x4000, 0x4000, 0, 0x4000, 0x20000);
        let fdt = Fdt::parse(&ftrace).unwrap();
        assert_eq!(RamoopsRegion::from_fdt(&fdt), None);
    }

    #[test]
    fn console_append_matches_persistent_ram_circular_format() {
        let mut zone = vec![0u8; 32];
        append_console(&mut &mut zone[..], 32, b"abc").unwrap();
        assert_eq!(u32_at(&zone, 0), PERSISTENT_RAM_SIG);
        assert_eq!(u32_at(&zone, 4), 3);
        assert_eq!(u32_at(&zone, 8), 3);
        assert_eq!(&zone[12..15], b"abc");

        append_console(&mut &mut zone[..], 32, b"defghijklmnopqrstuvw").unwrap();
        assert_eq!(u32_at(&zone, 4), (3 + 20) % 20);
        assert_eq!(u32_at(&zone, 8), 20);
        assert_eq!(&zone[12..32], b"uvwdefghijklmnopqrst");
    }

    #[test]
    fn from_fdt_rejects_invalid_record_size() {
        let small = ramoops_dtb(BUFFER_HEADER_LEN as u32, 0x10000);
        let fdt = Fdt::parse(&small).unwrap();
        assert_eq!(RamoopsRegion::from_fdt(&fdt), None);

        let too_large = ramoops_dtb(0x10000, 0x1000);
        let fdt = Fdt::parse(&too_large).unwrap();
        assert_eq!(RamoopsRegion::from_fdt(&fdt), None);
    }

    #[test]
    fn full_aarch64_fault_report_fits_ramoops_record() {
        let mut report = String::new();
        assert!(crate::trap::write_aarch64_data_abort_line(
            &mut report,
            "permission",
            0xffff_8000_4000_5000,
            0xffff_8000_4001_6b08,
            "EL1"
        )
        .is_ok());
        let mut regs = [0usize; 31];
        for (index, slot) in regs.iter_mut().enumerate() {
            *slot = 0xffff_8000_4000_0000usize.wrapping_add(index * 0x111);
        }
        let sp = 0xffff_8000_4000_8000usize;
        let pc = 0xffff_8000_4001_6b08usize;
        let pstate = 0x3c5usize;
        assert!(crate::trap::write_aarch64_registers(&mut report, &regs, sp, pc, pstate).is_ok());

        assert!(report.contains(
            "fault: data abort (permission) at 0xffff800040005000 pc=0xffff800040016b08 mode=EL1\n"
        ));
        for index in 0..31 {
            let marker = format!("x{index}=0x");
            assert!(report.contains(&marker), "missing {marker}");
        }
        assert!(report.contains(&format!(
            "sp=0x{sp:016x} pc=0x{pc:016x} pstate=0x{pstate:016x}"
        )));

        let record_size = 0x4000;
        assert!(report.len() + BUFFER_HEADER_LEN < record_size);
        let mut dest = vec![0u8; record_size];
        let payload_len =
            encode_record(&mut dest, record_size, report.as_bytes(), &[]).expect("encodes report");
        assert_eq!(payload_len, RECORD_HEADER.len() + report.len());
        assert_eq!(u32_at(&dest, 0), PERSISTENT_RAM_SIG);
        assert_eq!(u32_at(&dest, 8), payload_len as u32);
        let start = BUFFER_HEADER_LEN + RECORD_HEADER.len();
        let stored = dest
            .get(start..start + report.len())
            .expect("full fault report stored");
        assert_eq!(stored, report.as_bytes());
    }
}

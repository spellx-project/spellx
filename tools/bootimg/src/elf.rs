// SPDX-License-Identifier: GPL-2.0-only

use std::borrow::Cow;

use crate::arm64::parse_arm64_header;
use crate::bytes::{read_bytes, read_u16_le, read_u32_le, read_u64_le};
use crate::{Error, Result};

pub const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const ELF64_HEADER_SIZE: usize = 64;
const ELF64_PHDR_SIZE: usize = 56;

pub fn is_elf(data: &[u8]) -> bool {
    data.starts_with(&ELF_MAGIC)
}

/// Converts an input kernel into raw arm64 Linux Image bytes.
///
/// Raw Image input is returned unchanged. ELF64 little-endian AArch64 input is
/// flattened the way `objcopy -O binary` does: PT_LOAD segments with file data
/// are placed at their physical load addresses starting from the lowest one,
/// with zero-filled gaps between them.
pub fn normalize_kernel_image(data: &[u8]) -> Result<Cow<'_, [u8]>> {
    if is_elf(data) {
        Ok(Cow::Owned(extract_elf_image(data)?))
    } else {
        Ok(Cow::Borrowed(data))
    }
}

fn extract_elf_image(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < ELF64_HEADER_SIZE {
        return Err(Error::new(format!(
            "truncated ELF kernel: need at least {ELF64_HEADER_SIZE} bytes, have {}",
            data.len()
        )));
    }
    let class = *read_bytes(data, 4, 1)?
        .first()
        .ok_or_else(|| Error::new("truncated ELF kernel class byte"))?;
    let endian = *read_bytes(data, 5, 1)?
        .first()
        .ok_or_else(|| Error::new("truncated ELF kernel data byte"))?;
    let ident_version = *read_bytes(data, 6, 1)?
        .first()
        .ok_or_else(|| Error::new("truncated ELF kernel version byte"))?;
    if class != ELFCLASS64 {
        return Err(Error::new(format!(
            "unsupported ELF kernel class {class}: only ELF64 is supported"
        )));
    }
    if endian != ELFDATA2LSB {
        return Err(Error::new(format!(
            "unsupported ELF kernel data encoding {endian}: only little-endian ELF is supported"
        )));
    }
    if ident_version != EV_CURRENT {
        return Err(Error::new(format!(
            "unsupported ELF kernel ident version {ident_version}: expected {EV_CURRENT}"
        )));
    }

    let e_type = read_u16_le(data, 16)?;
    let e_machine = read_u16_le(data, 18)?;
    let e_version = read_u32_le(data, 20)?;
    let e_entry = read_u64_le(data, 24)?;
    let e_phoff = read_u64_le(data, 32)?;
    let e_phentsize = read_u16_le(data, 54)?;
    let e_phnum = read_u16_le(data, 56)?;

    if e_type != ET_EXEC {
        return Err(Error::new(format!(
            "unsupported ELF kernel type {e_type}: expected ET_EXEC ({ET_EXEC})"
        )));
    }
    if e_machine != EM_AARCH64 {
        return Err(Error::new(format!(
            "unsupported ELF kernel machine {e_machine}: expected EM_AARCH64 ({EM_AARCH64})"
        )));
    }
    if e_version != u32::from(EV_CURRENT) {
        return Err(Error::new(format!(
            "unsupported ELF kernel version {e_version}: expected {EV_CURRENT}"
        )));
    }
    if usize::from(e_phentsize) != ELF64_PHDR_SIZE {
        return Err(Error::new(format!(
            "unsupported ELF kernel program header size {e_phentsize}: expected {ELF64_PHDR_SIZE}"
        )));
    }
    if e_phnum == 0 {
        return Err(Error::new("ELF kernel has no program headers"));
    }

    let phoff = usize::try_from(e_phoff)
        .map_err(|_| Error::new("ELF program header offset does not fit in host usize"))?;
    let ph_table_len = usize::from(e_phnum)
        .checked_mul(ELF64_PHDR_SIZE)
        .ok_or_else(|| Error::new("ELF program header table size overflow"))?;
    read_bytes(data, phoff, ph_table_len)?;

    let mut segments: Vec<ElfSegment> = Vec::new();
    for index in 0..usize::from(e_phnum) {
        let offset = phoff
            .checked_add(index * ELF64_PHDR_SIZE)
            .ok_or_else(|| Error::new("ELF program header offset overflow"))?;
        let p_type = read_u32_le(data, offset)?;
        if p_type != PT_LOAD {
            continue;
        }
        let p_offset = read_u64_le(data, offset + 8)?;
        let p_paddr = read_u64_le(data, offset + 24)?;
        let p_filesz = read_u64_le(data, offset + 32)?;
        let p_memsz = read_u64_le(data, offset + 40)?;
        if p_filesz == 0 {
            continue;
        }
        if p_memsz < p_filesz {
            return Err(Error::new(format!(
                "ELF PT_LOAD segment {index} has p_memsz 0x{p_memsz:x} smaller than p_filesz 0x{p_filesz:x}"
            )));
        }
        let file_offset = usize::try_from(p_offset)
            .map_err(|_| Error::new(format!("ELF segment {index} file offset is too large")))?;
        let file_size = usize::try_from(p_filesz)
            .map_err(|_| Error::new(format!("ELF segment {index} file size is too large")))?;
        let segment_bytes = read_bytes(data, file_offset, file_size)?;
        // GNU ld emits a synthetic PT_LOAD mapping the ELF and program headers
        // at a virtual address (not the image entry). It is not part of the
        // loaded kernel image; objcopy -O binary omits it as well.
        if p_offset == 0
            && p_paddr != e_entry
            && segment_bytes.starts_with(&ELF_MAGIC)
            && parse_arm64_header(segment_bytes).is_err()
        {
            continue;
        }
        let bytes = segment_bytes.to_vec();
        segments.push(ElfSegment {
            index,
            paddr: p_paddr,
            bytes,
        });
    }

    if segments.is_empty() {
        return Err(Error::new(
            "ELF kernel has no PT_LOAD segments with file data",
        ));
    }

    segments.sort_by_key(|segment| segment.paddr);
    let base = segments
        .first()
        .map(|segment| segment.paddr)
        .ok_or_else(|| Error::new("ELF kernel has no loadable segments"))?;

    let mut image: Vec<u8> = Vec::new();
    let mut loaded_end = base;
    for segment in &segments {
        if segment.paddr < loaded_end {
            return Err(Error::new(format!(
                "ELF PT_LOAD segment {} at 0x{:x} overlaps or precedes the previous loaded range ending at 0x{loaded_end:x}",
                segment.index, segment.paddr
            )));
        }
        let gap = usize::try_from(segment.paddr - loaded_end)
            .map_err(|_| Error::new("ELF load gap is too large"))?;
        let start = image
            .len()
            .checked_add(gap)
            .ok_or_else(|| Error::new("ELF load layout size overflow"))?;
        let end = start
            .checked_add(segment.bytes.len())
            .ok_or_else(|| Error::new("ELF load layout size overflow"))?;
        if image.try_reserve(end - image.len()).is_err() {
            return Err(Error::new("failed to allocate ELF load layout"));
        }
        image.resize(start, 0);
        image.extend_from_slice(&segment.bytes);
        loaded_end = segment
            .paddr
            .checked_add(segment.bytes.len() as u64)
            .ok_or_else(|| Error::new("ELF segment physical address overflow"))?;
    }

    let header_result = parse_arm64_header(&image);
    if e_entry != base && header_result.is_err() {
        return Err(Error::new(format!(
            "ELF entry point 0x{e_entry:x} does not match the lowest loaded address 0x{base:x} and the layout has no arm64 Linux Image header at offset 0"
        )));
    }
    // An ELF whose entry point is not the lowest loaded address is accepted
    // when the image starts with a valid arm64 Image header at offset 0.
    parse_arm64_header(&image).map_err(|error| {
        Error::new(format!(
            "ELF kernel layout does not start with a valid arm64 Linux Image header: {error}"
        ))
    })?;
    Ok(image)
}

struct ElfSegment {
    index: usize,
    paddr: u64,
    bytes: Vec<u8>,
}

// SPDX-License-Identifier: GPL-2.0-only

use alloc::vec::Vec;
use core::fmt;

use framework::mm::paging::{Mapping, PAGE_SIZE};
use framework::mm::FrameSpan;
use framework::user::{UserError, UserSpace};
use framework::user_abi::{USER_STACK_PAGES, USER_STACK_TOP};

const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
/// Linkers write about ten. Every one is compared with the ones before it, so a file
/// that claims 65535 would keep a CPU busy for long.
const MAX_PROGRAM_HEADERS: usize = 64;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const ET_EXEC: u16 = 2;

#[cfg(target_arch = "aarch64")]
const EXPECTED_MACHINE: u16 = 183;
#[cfg(target_arch = "riscv64")]
const EXPECTED_MACHINE: u16 = 243;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    InvalidHeader,
    InvalidMachine,
    InvalidProgramHeader,
    InvalidSegment,
    WriteExecuteSegment,
    OverlappingSegments,
    EntryNotExecutable,
    OutOfMemory,
    User(UserError),
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader => f.write_str("invalid ELF header"),
            Self::InvalidMachine => f.write_str("ELF machine does not match the target"),
            Self::InvalidProgramHeader => f.write_str("invalid ELF program header"),
            Self::InvalidSegment => f.write_str("invalid ELF load segment"),
            Self::WriteExecuteSegment => f.write_str("ELF load segment is writable and executable"),
            Self::OverlappingSegments => f.write_str("ELF load segments overlap"),
            Self::EntryNotExecutable => f.write_str("ELF entry point is not executable"),
            Self::OutOfMemory => f.write_str("out of memory"),
            Self::User(error) => write!(f, "user address space error: {error}"),
        }
    }
}

pub struct LoadedImage {
    pub space: UserSpace,
    pub frames: Vec<FrameSpan>,
    pub entry: usize,
    pub stack: usize,
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn usize_from_u64(value: u64) -> Option<usize> {
    usize::try_from(value).ok()
}

/// Asks `reserve` before it takes this many bytes for the program.
pub fn load_image(
    image: &[u8],
    mut reserve: impl FnMut(usize) -> bool,
) -> Result<LoadedImage, ElfError> {
    let mut allocate = |pages: usize| {
        let bytes = pages.checked_mul(PAGE_SIZE)?;
        reserve(bytes).then(|| FrameSpan::allocate(pages))?
    };
    let ident = image.get(..16).ok_or(ElfError::InvalidHeader)?;
    if ident.get(..4) != Some(b"\x7fELF".as_slice())
        || ident.get(4) != Some(&2)
        || ident.get(5) != Some(&1)
        || ident.get(6) != Some(&1)
    {
        return Err(ElfError::InvalidHeader);
    }
    if read_u16(image, 16).ok_or(ElfError::InvalidHeader)? != ET_EXEC {
        return Err(ElfError::InvalidHeader);
    }
    if read_u16(image, 18).ok_or(ElfError::InvalidHeader)? != EXPECTED_MACHINE {
        return Err(ElfError::InvalidMachine);
    }
    let entry = usize_from_u64(read_u64(image, 24).ok_or(ElfError::InvalidHeader)?)
        .ok_or(ElfError::InvalidHeader)?;
    let phoff = usize_from_u64(read_u64(image, 32).ok_or(ElfError::InvalidHeader)?)
        .ok_or(ElfError::InvalidProgramHeader)?;
    let phentsize = usize::from(read_u16(image, 54).ok_or(ElfError::InvalidHeader)?);
    let phnum = usize::from(read_u16(image, 56).ok_or(ElfError::InvalidHeader)?);
    if phentsize < PROGRAM_HEADER_SIZE
        || !(1..=MAX_PROGRAM_HEADERS).contains(&phnum)
        || image.len() < ELF_HEADER_SIZE
    {
        return Err(ElfError::InvalidProgramHeader);
    }

    let mut space = UserSpace::new().map_err(ElfError::User)?;
    let mut frames = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let stack_len = USER_STACK_PAGES.saturating_mul(PAGE_SIZE);
    let stack_bottom = USER_STACK_TOP
        .checked_sub(stack_len)
        .ok_or(ElfError::InvalidSegment)?;
    let mut entry_executable = false;
    let mut loaded_segments = 0usize;

    let mut index = 0usize;
    while index < phnum {
        let header_offset = phoff
            .checked_add(index.saturating_mul(phentsize))
            .ok_or(ElfError::InvalidProgramHeader)?;
        let header_end = header_offset
            .checked_add(PROGRAM_HEADER_SIZE)
            .ok_or(ElfError::InvalidProgramHeader)?;
        if image.get(header_offset..header_end).is_none() {
            return Err(ElfError::InvalidProgramHeader);
        }
        let kind = read_u32(image, header_offset).ok_or(ElfError::InvalidProgramHeader)?;
        if kind == PT_LOAD {
            let flags = read_u32(image, header_offset.saturating_add(4))
                .ok_or(ElfError::InvalidProgramHeader)?;
            let offset = usize_from_u64(
                read_u64(image, header_offset.saturating_add(8))
                    .ok_or(ElfError::InvalidProgramHeader)?,
            )
            .ok_or(ElfError::InvalidSegment)?;
            let vaddr = usize_from_u64(
                read_u64(image, header_offset.saturating_add(16))
                    .ok_or(ElfError::InvalidProgramHeader)?,
            )
            .ok_or(ElfError::InvalidSegment)?;
            let filesz = usize_from_u64(
                read_u64(image, header_offset.saturating_add(32))
                    .ok_or(ElfError::InvalidProgramHeader)?,
            )
            .ok_or(ElfError::InvalidSegment)?;
            let memsz = usize_from_u64(
                read_u64(image, header_offset.saturating_add(40))
                    .ok_or(ElfError::InvalidProgramHeader)?,
            )
            .ok_or(ElfError::InvalidSegment)?;

            if memsz == 0 || filesz > memsz || !vaddr.is_multiple_of(PAGE_SIZE) {
                return Err(ElfError::InvalidSegment);
            }
            let file_end = offset.checked_add(filesz).ok_or(ElfError::InvalidSegment)?;
            if image.get(offset..file_end).is_none() {
                return Err(ElfError::InvalidSegment);
            }
            if flags & PF_R == 0 || flags & PF_X != 0 && flags & PF_W != 0 {
                return Err(if flags & PF_X != 0 && flags & PF_W != 0 {
                    ElfError::WriteExecuteSegment
                } else {
                    ElfError::InvalidSegment
                });
            }
            let mapping = if flags & PF_X != 0 {
                Mapping::UserReadExecute
            } else if flags & PF_W != 0 {
                Mapping::UserReadWrite
            } else {
                Mapping::UserReadOnly
            };
            let pages = memsz.div_ceil(PAGE_SIZE);
            let len = pages
                .checked_mul(PAGE_SIZE)
                .ok_or(ElfError::InvalidSegment)?;
            let end = vaddr.checked_add(len).ok_or(ElfError::InvalidSegment)?;
            if vaddr < PAGE_SIZE || end > stack_bottom {
                return Err(ElfError::InvalidSegment);
            }
            for (other_start, other_end) in &ranges {
                if vaddr < *other_end && end > *other_start {
                    return Err(ElfError::OverlappingSegments);
                }
            }

            let mut span = allocate(pages).ok_or(ElfError::OutOfMemory)?;
            if filesz > 0 {
                let source = image
                    .get(offset..file_end)
                    .ok_or(ElfError::InvalidSegment)?;
                let destination = span
                    .as_mut_slice()
                    .get_mut(..filesz)
                    .ok_or(ElfError::InvalidSegment)?;
                destination.copy_from_slice(source);
            }
            space
                .map_span(vaddr, &span, mapping)
                .map_err(ElfError::User)?;
            frames.push(span);
            ranges.push((vaddr, end));
            loaded_segments = loaded_segments.saturating_add(1);
            if mapping.executable() && entry >= vaddr && entry < end {
                entry_executable = true;
            }
        }
        index = index.saturating_add(1);
    }

    if loaded_segments == 0 || !entry_executable {
        return Err(ElfError::EntryNotExecutable);
    }

    let stack_span = allocate(USER_STACK_PAGES).ok_or(ElfError::OutOfMemory)?;
    space
        .map_span(stack_bottom, &stack_span, Mapping::UserReadWrite)
        .map_err(ElfError::User)?;
    frames.push(stack_span);

    Ok(LoadedImage {
        space,
        frames,
        entry,
        stack: USER_STACK_TOP,
    })
}

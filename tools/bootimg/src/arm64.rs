// SPDX-License-Identifier: GPL-2.0-only

use crate::bytes::{read_u32_le, read_u64_le, write_u32_le, write_u64_le};
use crate::{Error, Result};

pub const ARM64_IMAGE_MAGIC: u32 = 0x644d_5241;
pub const ARM64_IMAGE_HEADER_SIZE: usize = 64;
pub const ARM64_IMAGE_CODE0_NOP: u32 = 0xd503_201f;
pub const ARM64_IMAGE_DEFAULT_FLAGS: u64 = 0x0a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arm64ImageHeader {
    pub code0: u32,
    pub code1: u32,
    pub magic: u32,
    pub text_offset: u64,
    pub image_size: u64,
    pub flags: u64,
}

impl Arm64ImageHeader {
    /// Linux arm64 uses bit 0 as the endianness flag: 0 is little-endian.
    pub fn is_little_endian(&self) -> bool {
        (self.flags & 1) == 0
    }

    /// Bits 1-2 encode the kernel page size.
    pub fn page_size_bits(&self) -> u64 {
        (self.flags >> 1) & 0x3
    }

    /// Decodes bits 1-2 of the flags field: 0 is unspecified, 1 is 4K,
    /// 2 is 16K and 3 is 64K.
    pub fn page_size(&self) -> Option<u64> {
        match self.page_size_bits() {
            0 => None,
            1 => Some(4096),
            2 => Some(16384),
            3 => Some(65536),
            _ => None,
        }
    }

    /// Bit 3 selects the kernel physical placement rule. Zero means the 2 MiB
    /// aligned base should be as close as possible to the base of DRAM. One
    /// means the base is chosen so all `image_size` bytes fit in the 48-bit
    /// addressable physical range.
    pub fn phys_base_48bit(&self) -> bool {
        (self.flags & 8) != 0
    }

    pub fn flags_description(&self) -> String {
        let endian = if self.is_little_endian() {
            "little-endian"
        } else {
            "big-endian"
        };
        let page = match self.page_size() {
            Some(size) => format!("{size}-byte pages"),
            None => String::from("page size unspecified"),
        };
        let placement = if self.phys_base_48bit() {
            "2 MiB aligned base within 48-bit physical memory"
        } else {
            "2 MiB aligned base as close as possible to DRAM base"
        };
        format!("{endian}, {page}, {placement}")
    }

    pub fn validate(&self) -> Result<()> {
        if self.magic != ARM64_IMAGE_MAGIC {
            return Err(Error::new(format!(
                "invalid arm64 Linux Image magic: got 0x{:08x}, expected 0x{ARM64_IMAGE_MAGIC:08x}",
                self.magic
            )));
        }
        if (self.flags & !0x0f) != 0 {
            return Err(Error::new(format!(
                "arm64 Linux Image flags 0x{:x} set reserved bits outside 0x0f",
                self.flags
            )));
        }
        if !self.is_little_endian() {
            return Err(Error::new(
                "arm64 Linux Image flags mark a big-endian kernel; bit 0 must be zero for little-endian",
            ));
        }
        if self.image_size != 0 && self.image_size < ARM64_IMAGE_HEADER_SIZE as u64 {
            return Err(Error::new(format!(
                "arm64 Linux Image image_size {} is smaller than the {ARM64_IMAGE_HEADER_SIZE}-byte header",
                self.image_size
            )));
        }
        Ok(())
    }

    /// Checks the declared loaded image size against an actual file.
    ///
    /// A Linux arm64 Image normally has image_size >= file size because the
    /// loaded image includes BSS and alignment padding not present in the file.
    pub fn check_file_size(&self, file_len: usize) -> Result<()> {
        self.validate()?;
        if self.image_size == 0 {
            return Ok(());
        }
        let file_len = u64::try_from(file_len)
            .map_err(|_| Error::new("arm64 Linux Image file size does not fit in u64"))?;
        if self.image_size < file_len {
            return Err(Error::new(format!(
                "arm64 Linux Image image_size 0x{:x} ({}) is smaller than the actual file size 0x{:x} ({file_len})",
                self.image_size, self.image_size, file_len
            )));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<[u8; ARM64_IMAGE_HEADER_SIZE]> {
        self.validate()?;
        let mut buffer = [0u8; ARM64_IMAGE_HEADER_SIZE];
        write_u32_le(&mut buffer, 0, self.code0)?;
        write_u32_le(&mut buffer, 4, self.code1)?;
        write_u64_le(&mut buffer, 8, self.text_offset)?;
        write_u64_le(&mut buffer, 16, self.image_size)?;
        write_u64_le(&mut buffer, 24, self.flags)?;
        write_u32_le(&mut buffer, 56, self.magic)?;
        Ok(buffer)
    }
}

pub fn parse_arm64_header(data: &[u8]) -> Result<Arm64ImageHeader> {
    if data.len() < ARM64_IMAGE_HEADER_SIZE {
        return Err(Error::new(format!(
            "arm64 Linux Image header too short: need {ARM64_IMAGE_HEADER_SIZE} bytes, have {}",
            data.len()
        )));
    }
    let header = Arm64ImageHeader {
        code0: read_u32_le(data, 0)?,
        code1: read_u32_le(data, 4)?,
        text_offset: read_u64_le(data, 8)?,
        image_size: read_u64_le(data, 16)?,
        flags: read_u64_le(data, 24)?,
        magic: read_u32_le(data, 56)?,
    };
    header.validate()?;
    Ok(header)
}

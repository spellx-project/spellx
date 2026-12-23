// SPDX-License-Identifier: GPL-2.0-only

use crate::bytes::read_u32_be;
use crate::{Error, Result};

pub const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_HEADER_MIN_SIZE: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendedDtb {
    pub offset: usize,
    pub size: usize,
}

pub fn validate_dtb(data: &[u8]) -> Result<usize> {
    if data.len() < FDT_HEADER_MIN_SIZE {
        return Err(Error::new(format!(
            "DTB too short: need at least {FDT_HEADER_MIN_SIZE} bytes, have {}",
            data.len()
        )));
    }
    let magic = read_u32_be(data, 0)?;
    if magic != FDT_MAGIC {
        return Err(Error::new(format!(
            "invalid DTB magic: got 0x{magic:08x}, expected 0x{FDT_MAGIC:08x}"
        )));
    }
    let totalsize = read_u32_be(data, 4)? as usize;
    if totalsize < FDT_HEADER_MIN_SIZE {
        return Err(Error::new(format!(
            "DTB totalsize {totalsize} is smaller than the FDT header"
        )));
    }
    if totalsize > data.len() {
        return Err(Error::new(format!(
            "DTB totalsize {totalsize} exceeds file size {}",
            data.len()
        )));
    }
    Ok(totalsize)
}

pub fn scan_appended_dtb(kernel: &[u8]) -> Option<AppendedDtb> {
    let mut found = None;
    let mut offset = 0usize;
    while let Some(remaining) = kernel.get(offset..) {
        if remaining.len() < 8 {
            break;
        }
        let Ok(magic) = read_u32_be(remaining, 0) else {
            break;
        };
        if magic == FDT_MAGIC {
            if let Ok(totalsize) = read_u32_be(remaining, 4) {
                let size = totalsize as usize;
                // An appended DTB occupies the tail of the kernel section:
                // build_image resizes the payload to offset + dtb size. Anything
                // that ends before the section end is embedded kernel data.
                if size >= FDT_HEADER_MIN_SIZE && offset.checked_add(size) == Some(kernel.len()) {
                    found = Some(AppendedDtb { offset, size });
                }
            }
        }
        let Some(next) = offset.checked_add(8) else {
            break;
        };
        offset = next;
    }
    found
}

// SPDX-License-Identifier: GPL-2.0-only

//! Bounds-checked cpio newc initramfs parser.

use alloc::vec::Vec;
use core::fmt;

const HEADER_LEN: usize = 110;
const MAGIC_NEWC: &[u8; 6] = b"070701";
const TRAILER: &str = "TRAILER!!!";
const MAX_ENTRIES: usize = 128;
const MAX_NAME_LEN: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitramfsError {
    TruncatedHeader,
    InvalidMagic,
    InvalidHex,
    InvalidName,
    DuplicateEntry,
    OversizedEntry,
    MissingTrailer,
    TooManyEntries,
    TrailingData,
}

impl fmt::Display for InitramfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TruncatedHeader => "cpio header is truncated",
            Self::InvalidMagic => "invalid cpio newc magic",
            Self::InvalidHex => "invalid hexadecimal cpio field",
            Self::InvalidName => "invalid cpio entry name",
            Self::DuplicateEntry => "duplicate cpio entry",
            Self::OversizedEntry => "cpio entry data extends past the archive",
            Self::MissingTrailer => "cpio archive has no trailer",
            Self::TooManyEntries => "cpio archive has too many entries",
            Self::TrailingData => "cpio archive has non-zero trailing data",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub mode: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Archive<'a> {
    entries: Vec<Entry<'a>>,
    archive_len: usize,
}

impl<'a> Archive<'a> {
    pub fn entries(&self) -> &[Entry<'a>] {
        &self.entries
    }

    pub fn archive_len(&self) -> usize {
        self.archive_len
    }

    pub fn lookup(&self, path: &str) -> Option<Entry<'a>> {
        let path = normalize_lookup(path)?;
        self.entries
            .iter()
            .find(|entry| entry.name == path)
            .copied()
    }
}

fn normalize_lookup(path: &str) -> Option<&str> {
    let mut path = path;
    loop {
        if let Some(rest) = path.strip_prefix('/') {
            path = rest;
        } else if let Some(rest) = path.strip_prefix("./") {
            path = rest;
        } else {
            break;
        }
    }
    if path.is_empty() || path.split('/').any(|part| part == "..") {
        None
    } else {
        Some(path)
    }
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|value| value & !3)
}

fn header_field(bytes: &[u8], header_start: usize, index: usize) -> Result<u32, InitramfsError> {
    let field_offset = index.checked_mul(8).ok_or(InitramfsError::InvalidHex)?;
    let start = header_start
        .checked_add(6)
        .and_then(|value| value.checked_add(field_offset))
        .ok_or(InitramfsError::InvalidHex)?;
    let end = start.checked_add(8).ok_or(InitramfsError::InvalidHex)?;
    let field = bytes
        .get(start..end)
        .ok_or(InitramfsError::TruncatedHeader)?;
    let mut value = 0u32;
    for &byte in field {
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'a'..=b'f' => u32::from(byte - b'a') + 10,
            b'A'..=b'F' => u32::from(byte - b'A') + 10,
            _ => return Err(InitramfsError::InvalidHex),
        };
        value = value
            .checked_mul(16)
            .and_then(|value| value.checked_add(digit))
            .ok_or(InitramfsError::InvalidHex)?;
    }
    Ok(value)
}

fn validate_name(name: &str) -> Result<(), InitramfsError> {
    if name.is_empty()
        || name.len() > MAX_NAME_LEN
        || name.starts_with('/')
        || name.contains('\0')
        || name.split('/').any(|part| part == ".." || part.is_empty())
    {
        return Err(InitramfsError::InvalidName);
    }
    Ok(())
}

pub fn parse(bytes: &[u8]) -> Result<Archive<'_>, InitramfsError> {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    loop {
        let header_end = offset
            .checked_add(HEADER_LEN)
            .ok_or(InitramfsError::TruncatedHeader)?;
        let header = bytes
            .get(offset..header_end)
            .ok_or(InitramfsError::TruncatedHeader)?;
        if header.get(..6) != Some(MAGIC_NEWC.as_slice()) {
            return Err(InitramfsError::InvalidMagic);
        }
        for index in 0..13 {
            header_field(bytes, offset, index)?;
        }
        let mode = header_field(bytes, offset, 1)?;
        let file_size = usize::try_from(header_field(bytes, offset, 6)?)
            .map_err(|_| InitramfsError::OversizedEntry)?;
        let name_size = usize::try_from(header_field(bytes, offset, 11)?)
            .map_err(|_| InitramfsError::InvalidName)?;
        if name_size == 0 || name_size > MAX_NAME_LEN.saturating_add(1) {
            return Err(InitramfsError::InvalidName);
        }
        let name_start = header_end;
        let name_end = name_start
            .checked_add(name_size)
            .ok_or(InitramfsError::InvalidName)?;
        let name_with_nul = bytes
            .get(name_start..name_end)
            .ok_or(InitramfsError::InvalidName)?;
        let (nul, name_bytes) = name_with_nul
            .split_last()
            .ok_or(InitramfsError::InvalidName)?;
        if *nul != 0 {
            return Err(InitramfsError::InvalidName);
        }
        let name = core::str::from_utf8(name_bytes).map_err(|_| InitramfsError::InvalidName)?;
        let data_start = align4(name_end).ok_or(InitramfsError::OversizedEntry)?;
        let data_end = data_start
            .checked_add(file_size)
            .ok_or(InitramfsError::OversizedEntry)?;
        let data = bytes
            .get(data_start..data_end)
            .ok_or(InitramfsError::OversizedEntry)?;
        let next = align4(data_end).ok_or(InitramfsError::OversizedEntry)?;
        if next > bytes.len() {
            return Err(InitramfsError::OversizedEntry);
        }
        if name == TRAILER {
            if file_size != 0 {
                return Err(InitramfsError::OversizedEntry);
            }
            if let Some(tail) = bytes.get(next..) {
                if tail.iter().any(|&byte| byte != 0) {
                    return Err(InitramfsError::TrailingData);
                }
            }
            return Ok(Archive {
                entries,
                archive_len: next,
            });
        }
        validate_name(name)?;
        if entries.iter().any(|entry: &Entry<'_>| entry.name == name) {
            return Err(InitramfsError::DuplicateEntry);
        }
        if entries.len() >= MAX_ENTRIES {
            return Err(InitramfsError::TooManyEntries);
        }
        entries.push(Entry { name, data, mode });
        offset = next;
    }
}

/// Returns the archive length without allocating, for early boot reservation.
pub fn archive_size(bytes: &[u8]) -> Result<usize, InitramfsError> {
    let mut offset = 0usize;
    let mut count = 0usize;
    loop {
        let header_end = offset
            .checked_add(HEADER_LEN)
            .ok_or(InitramfsError::TruncatedHeader)?;
        let header = bytes
            .get(offset..header_end)
            .ok_or(InitramfsError::TruncatedHeader)?;
        if header.get(..6) != Some(MAGIC_NEWC.as_slice()) {
            return Err(InitramfsError::InvalidMagic);
        }
        for index in 0..13 {
            header_field(bytes, offset, index)?;
        }
        let file_size = usize::try_from(header_field(bytes, offset, 6)?)
            .map_err(|_| InitramfsError::OversizedEntry)?;
        let name_size = usize::try_from(header_field(bytes, offset, 11)?)
            .map_err(|_| InitramfsError::InvalidName)?;
        if name_size == 0 || name_size > MAX_NAME_LEN.saturating_add(1) {
            return Err(InitramfsError::InvalidName);
        }
        let name_start = header_end;
        let name_end = name_start
            .checked_add(name_size)
            .ok_or(InitramfsError::InvalidName)?;
        let name_with_nul = bytes
            .get(name_start..name_end)
            .ok_or(InitramfsError::InvalidName)?;
        let (nul, name_bytes) = name_with_nul
            .split_last()
            .ok_or(InitramfsError::InvalidName)?;
        if *nul != 0 {
            return Err(InitramfsError::InvalidName);
        }
        let name = core::str::from_utf8(name_bytes).map_err(|_| InitramfsError::InvalidName)?;
        let data_start = align4(name_end).ok_or(InitramfsError::OversizedEntry)?;
        let data_end = data_start
            .checked_add(file_size)
            .ok_or(InitramfsError::OversizedEntry)?;
        if data_end > bytes.len() {
            return Err(InitramfsError::OversizedEntry);
        }
        let next = align4(data_end).ok_or(InitramfsError::OversizedEntry)?;
        if next > bytes.len() {
            return Err(InitramfsError::OversizedEntry);
        }
        if name == TRAILER {
            if file_size != 0 {
                return Err(InitramfsError::OversizedEntry);
            }
            if let Some(tail) = bytes.get(next..) {
                if tail.iter().any(|&byte| byte != 0) {
                    return Err(InitramfsError::TrailingData);
                }
            }
            return Ok(next);
        }
        validate_name(name)?;
        if count >= MAX_ENTRIES {
            return Err(InitramfsError::TooManyEntries);
        }
        count += 1;
        offset = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_hex(out: &mut Vec<u8>, value: u32) {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        for shift in (0..8).rev() {
            let nibble = ((value >> (shift * 4)) & 0xf) as usize;
            if let Some(&digit) = DIGITS.get(nibble) {
                out.push(digit);
            }
        }
    }

    fn build_entry(out: &mut Vec<u8>, name: &str, data: &[u8], inode: u32) {
        out.extend_from_slice(MAGIC_NEWC);
        for field in [
            inode,
            0o100755,
            0,
            0,
            1,
            0,
            u32::try_from(data.len()).unwrap_or(u32::MAX),
            0,
            0,
            0,
            0,
            u32::try_from(name.len().saturating_add(1)).unwrap_or(0),
            0,
        ] {
            push_hex(out, field);
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    fn archive() -> Vec<u8> {
        let mut out = Vec::new();
        build_entry(&mut out, "init", b"hello", 1);
        build_entry(&mut out, "dir/file", b"world", 2);
        build_entry(&mut out, TRAILER, b"", 3);
        out
    }

    #[test]
    fn parses_entries_and_lookup() {
        let bytes = archive();
        let parsed = parse(&bytes);
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.entries().len(), 2);
            assert!(parsed
                .lookup("init")
                .is_some_and(|entry| entry.data == b"hello"));
            assert!(parsed
                .lookup("/init")
                .is_some_and(|entry| entry.data == b"hello"));
            assert!(parsed.lookup("./dir/file").is_some());
            assert!(parsed.lookup("missing").is_none());
            assert_eq!(parsed.archive_len(), bytes.len());
        }
    }

    #[test]
    fn truncated_inputs_never_panic() {
        let bytes = archive();
        for length in 0..bytes.len() {
            if let Some(slice) = bytes.get(..length) {
                let _ = parse(slice);
            }
        }
        if let Some(slice) = bytes.get(..bytes.len().saturating_sub(1)) {
            assert!(parse(slice).is_err());
        }
    }

    #[test]
    fn oversized_entry_is_rejected() {
        let mut bytes = archive();
        // Rewrite the first filesize field (header offset 6 + 6*8).
        let start = 6 + 6 * 8;
        if let Some(field) = bytes.get_mut(start..start + 8) {
            field.copy_from_slice(b"0000ffff");
        }
        assert_eq!(parse(&bytes), Err(InitramfsError::OversizedEntry));
    }

    #[test]
    fn duplicate_entry_is_rejected() {
        let mut bytes = Vec::new();
        build_entry(&mut bytes, "init", b"a", 1);
        build_entry(&mut bytes, "init", b"b", 2);
        build_entry(&mut bytes, TRAILER, b"", 3);
        assert_eq!(parse(&bytes), Err(InitramfsError::DuplicateEntry));
    }

    #[test]
    fn malformed_entries_are_rejected() {
        let mut bad_magic = archive();
        if let Some(byte) = bad_magic.get_mut(0) {
            *byte = b'9';
        }
        assert_eq!(parse(&bad_magic), Err(InitramfsError::InvalidMagic));

        let mut bad_hex = archive();
        if let Some(byte) = bad_hex.get_mut(7) {
            *byte = b'z';
        }
        assert_eq!(parse(&bad_hex), Err(InitramfsError::InvalidHex));

        let mut no_nul = Vec::new();
        build_entry(&mut no_nul, "init", b"a", 1);
        // Find and clear the NUL after "init" in the first header.
        let name_start = HEADER_LEN;
        if let Some(byte) = no_nul.get_mut(name_start + 4) {
            *byte = b'x';
        }
        assert_eq!(parse(&no_nul), Err(InitramfsError::InvalidName));

        let mut traversal = Vec::new();
        build_entry(&mut traversal, "../init", b"", 1);
        build_entry(&mut traversal, TRAILER, b"", 2);
        assert_eq!(parse(&traversal), Err(InitramfsError::InvalidName));

        let mut missing_trailer = Vec::new();
        build_entry(&mut missing_trailer, "init", b"a", 1);
        assert_eq!(
            parse(&missing_trailer),
            Err(InitramfsError::TruncatedHeader)
        );

        let mut trailing = archive();
        trailing.push(1);
        assert_eq!(parse(&trailing), Err(InitramfsError::TrailingData));
    }

    #[test]
    fn zero_padding_after_trailer_is_accepted() {
        let mut bytes = archive();
        bytes.extend_from_slice(&[0u8; 16]);
        let parsed = parse(&bytes);
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.archive_len(), bytes.len() - 16);
        }
    }
}

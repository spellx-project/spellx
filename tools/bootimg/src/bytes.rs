// SPDX-License-Identifier: GPL-2.0-only

use crate::{Error, Result};

pub(crate) fn read_bytes(data: &[u8], offset: usize, len: usize) -> Result<&[u8]> {
    let end = offset
        .checked_add(len)
        .ok_or_else(|| Error::new("byte range overflow"))?;
    data.get(offset..end).ok_or_else(|| {
        Error::new(format!(
            "truncated data: need bytes {offset}..{end}, have {}",
            data.len()
        ))
    })
}

pub(crate) fn read_u32_le(data: &[u8], offset: usize) -> Result<u32> {
    let slice = read_bytes(data, offset, 4)?;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(slice);
    Ok(u32::from_le_bytes(bytes))
}

pub(crate) fn read_u64_le(data: &[u8], offset: usize) -> Result<u64> {
    let slice = read_bytes(data, offset, 8)?;
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(slice);
    Ok(u64::from_le_bytes(bytes))
}

pub(crate) fn read_u32_be(data: &[u8], offset: usize) -> Result<u32> {
    let slice = read_bytes(data, offset, 4)?;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(slice);
    Ok(u32::from_be_bytes(bytes))
}

pub(crate) fn read_u16_le(data: &[u8], offset: usize) -> Result<u16> {
    let slice = read_bytes(data, offset, 2)?;
    let mut bytes = [0u8; 2];
    bytes.copy_from_slice(slice);
    Ok(u16::from_le_bytes(bytes))
}

pub(crate) fn write_bytes(buffer: &mut [u8], offset: usize, source: &[u8]) -> Result<()> {
    let end = offset
        .checked_add(source.len())
        .ok_or_else(|| Error::new("byte range overflow"))?;
    let buffer_len = buffer.len();
    let slot = buffer.get_mut(offset..end).ok_or_else(|| {
        Error::new(format!(
            "cannot write bytes {offset}..{end}: buffer is {buffer_len} bytes"
        ))
    })?;
    slot.copy_from_slice(source);
    Ok(())
}

pub(crate) fn write_u32_le(buffer: &mut [u8], offset: usize, value: u32) -> Result<()> {
    write_bytes(buffer, offset, &value.to_le_bytes())
}

pub(crate) fn write_u64_le(buffer: &mut [u8], offset: usize, value: u64) -> Result<()> {
    write_bytes(buffer, offset, &value.to_le_bytes())
}

pub fn align_up(value: usize, alignment: usize) -> Result<usize> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(Error::new(format!(
            "alignment must be a power of two, got {alignment}"
        )));
    }
    let mask = alignment - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or_else(|| Error::new("alignment overflow"))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let raw = text.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(Error::new(
            "hex string must have an even number of characters",
        ));
    }
    let mut decoded = Vec::with_capacity(raw.len() / 2);
    for pair in raw.as_chunks::<2>().0 {
        let [high, low] = *pair;
        decoded.push((hex_nibble(high)? << 4) | hex_nibble(low)?);
    }
    Ok(decoded)
}

fn hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(Error::new(format!(
            "invalid hex character `{}`",
            char::from(byte)
        ))),
    }
}

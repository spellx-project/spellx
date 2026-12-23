// SPDX-License-Identifier: GPL-2.0-only

use crate::image::DtbMode;
use crate::{Error, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootImageParams {
    pub header_version: Option<u32>,
    pub page_size: Option<u32>,
    pub base: Option<u32>,
    pub kernel_addr: Option<u32>,
    pub ramdisk_addr: Option<u32>,
    pub second_addr: Option<u32>,
    pub tags_addr: Option<u32>,
    pub dtb_addr: Option<u64>,
    pub kernel_offset: Option<u32>,
    pub ramdisk_offset: Option<u32>,
    pub second_offset: Option<u32>,
    pub tags_offset: Option<u32>,
    pub dtb_offset: Option<u64>,
    pub os_version: Option<u32>,
    pub name: Option<String>,
    pub cmdline: Option<String>,
    pub dtb_mode: Option<DtbMode>,
    pub appended_dtb_offset: Option<usize>,
}

pub fn parse_boot_image_params(source: &str) -> Result<BootImageParams> {
    let mut params = BootImageParams::default();
    let mut in_boot_image = false;

    for (index, raw_line) in source.lines().enumerate() {
        let line_number = index + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some(section) = rest.strip_suffix(']') else {
                return Err(Error::new(format!(
                    "line {line_number}: unterminated table header `{line}`"
                )));
            };
            in_boot_image = matches!(section.trim(), "boot_image" | "boot-image");
            continue;
        }
        if !in_boot_image {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| {
            Error::new(format!(
                "line {line_number}: expected `key = value` in [boot_image]"
            ))
        })?;
        let key = key.trim();
        let value = value.trim();
        match key {
            "header_version" => set_once(
                &mut params.header_version,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "page_size" => set_once(
                &mut params.page_size,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "base" => set_once(&mut params.base, key, parse_u32(value, line_number, key)?)?,
            "kernel_addr" => set_once(
                &mut params.kernel_addr,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "ramdisk_addr" => set_once(
                &mut params.ramdisk_addr,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "second_addr" => set_once(
                &mut params.second_addr,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "tags_addr" => set_once(
                &mut params.tags_addr,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "dtb_addr" => set_once(
                &mut params.dtb_addr,
                key,
                parse_u64(value, line_number, key)?,
            )?,
            "kernel_offset" => set_once(
                &mut params.kernel_offset,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "ramdisk_offset" => set_once(
                &mut params.ramdisk_offset,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "second_offset" => set_once(
                &mut params.second_offset,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "tags_offset" => set_once(
                &mut params.tags_offset,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "dtb_offset" => set_once(
                &mut params.dtb_offset,
                key,
                parse_u64(value, line_number, key)?,
            )?,
            "os_version" => set_once(
                &mut params.os_version,
                key,
                parse_u32(value, line_number, key)?,
            )?,
            "name" => set_once(
                &mut params.name,
                key,
                parse_string(value, line_number, key)?,
            )?,
            "cmdline" => set_once(
                &mut params.cmdline,
                key,
                parse_string(value, line_number, key)?,
            )?,
            "dtb_mode" => {
                let mode = parse_string(value, line_number, key)?;
                let parsed = match mode.as_str() {
                    "separate" => DtbMode::Separate,
                    "appended" => DtbMode::Appended,
                    "none" => DtbMode::None,
                    _ => {
                        return Err(Error::new(format!(
                            "line {line_number}: dtb_mode must be `separate`, `appended` or `none`, got `{mode}`"
                        )));
                    }
                };
                set_once(&mut params.dtb_mode, key, parsed)?;
            }
            "appended_dtb_offset" => set_once(
                &mut params.appended_dtb_offset,
                key,
                parse_usize(value, line_number, key)?,
            )?,
            "format" | "board" => {}
            _ => {
                return Err(Error::new(format!(
                    "line {line_number}: unknown [boot_image] key `{key}`"
                )));
            }
        }
    }

    resolve_derived_addresses(&mut params)?;
    Ok(params)
}

fn resolve_derived_addresses(params: &mut BootImageParams) -> Result<()> {
    let Some(base) = params.base else {
        return Ok(());
    };
    if let (None, Some(offset)) = (params.kernel_addr, params.kernel_offset) {
        params.kernel_addr = Some(checked_addr(base, offset, "kernel_offset")?);
    }
    if let (None, Some(offset)) = (params.ramdisk_addr, params.ramdisk_offset) {
        params.ramdisk_addr = Some(checked_addr(base, offset, "ramdisk_offset")?);
    }
    if let (None, Some(offset)) = (params.second_addr, params.second_offset) {
        params.second_addr = Some(checked_addr(base, offset, "second_offset")?);
    }
    if let (None, Some(offset)) = (params.tags_addr, params.tags_offset) {
        params.tags_addr = Some(checked_addr(base, offset, "tags_offset")?);
    }
    if let (None, Some(offset)) = (params.dtb_addr, params.dtb_offset) {
        params.dtb_addr = Some(u64::from(base).wrapping_add(offset));
    }
    Ok(())
}

fn checked_addr(base: u32, offset: u32, key: &str) -> Result<u32> {
    base.checked_add(offset)
        .ok_or_else(|| Error::new(format!("base + {key} overflows a 32-bit address")))
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return line.get(..index).unwrap_or(""),
            _ => {}
        }
    }
    line
}

fn set_once<T>(slot: &mut Option<T>, key: &str, value: T) -> Result<()> {
    if slot.is_some() {
        return Err(Error::new(format!("duplicate [boot_image] key `{key}`")));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_string(value: &str, line_number: usize, key: &str) -> Result<String> {
    if let Some(rest) = value.strip_prefix('"') {
        let inner = rest.strip_suffix('"').ok_or_else(|| {
            Error::new(format!(
                "line {line_number}: unterminated quoted string for `{key}`"
            ))
        })?;
        let mut output = String::new();
        let mut chars = inner.chars();
        while let Some(character) = chars.next() {
            if character == '\\' {
                match chars.next() {
                    Some('n') => output.push('\n'),
                    Some('t') => output.push('\t'),
                    Some('"') => output.push('"'),
                    Some('\\') => output.push('\\'),
                    Some(other) => {
                        output.push('\\');
                        output.push(other);
                    }
                    None => {
                        return Err(Error::new(format!(
                            "line {line_number}: trailing escape in `{key}`"
                        )));
                    }
                }
            } else {
                output.push(character);
            }
        }
        Ok(output)
    } else {
        if value.contains('"') {
            return Err(Error::new(format!(
                "line {line_number}: malformed quoting in `{key}`"
            )));
        }
        Ok(value.to_string())
    }
}

fn parse_u32(value: &str, line_number: usize, key: &str) -> Result<u32> {
    let cleaned: String = value
        .chars()
        .filter(|character| *character != '_')
        .collect();
    let parsed = if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
    } else {
        cleaned.parse::<u32>()
    };
    parsed.map_err(|_| {
        Error::new(format!(
            "line {line_number}: `{key}` must be an unsigned 32-bit integer, got `{value}`"
        ))
    })
}

fn parse_u64(value: &str, line_number: usize, key: &str) -> Result<u64> {
    let cleaned: String = value
        .chars()
        .filter(|character| *character != '_')
        .collect();
    let parsed = if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
    } else {
        cleaned.parse::<u64>()
    };
    parsed.map_err(|_| {
        Error::new(format!(
            "line {line_number}: `{key}` must be an unsigned 64-bit integer, got `{value}`"
        ))
    })
}

fn parse_usize(value: &str, line_number: usize, key: &str) -> Result<usize> {
    let parsed = parse_u64(value, line_number, key)?;
    usize::try_from(parsed).map_err(|_| {
        Error::new(format!(
            "line {line_number}: `{key}` value {parsed} does not fit in a host usize"
        ))
    })
}

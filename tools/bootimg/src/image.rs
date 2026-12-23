// SPDX-License-Identifier: GPL-2.0-only

use crate::arm64::{parse_arm64_header, Arm64ImageHeader};
use crate::bytes::{
    align_up, read_bytes, read_u32_le, read_u64_le, write_bytes, write_u32_le, write_u64_le,
};
use crate::elf::normalize_kernel_image;
use crate::fdt::{scan_appended_dtb, validate_dtb, AppendedDtb};
use crate::sha::sha1;
use crate::{Error, Result};

pub const BOOT_MAGIC: [u8; 8] = *b"ANDROID!";
pub const BOOT_NAME_SIZE: usize = 16;
pub const BOOT_CMDLINE_SIZE: usize = 512;
pub const BOOT_EXTRA_CMDLINE_SIZE: usize = 1024;
pub const BOOT_IMG_HDR_V0_SIZE: usize = 1632;
pub const BOOT_IMG_HDR_V1_SIZE: usize = 1648;
pub const BOOT_IMG_HDR_V2_SIZE: usize = 1660;

pub fn header_size_for_version(version: u32) -> Result<usize> {
    match version {
        0 => Ok(BOOT_IMG_HDR_V0_SIZE),
        1 => Ok(BOOT_IMG_HDR_V1_SIZE),
        2 => Ok(BOOT_IMG_HDR_V2_SIZE),
        other => Err(Error::new(format!(
            "unsupported boot image header version {other}; supported versions are 0, 1 and 2"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtbMode {
    None,
    Separate,
    Appended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootHeader {
    pub header_version: u32,
    pub header_size: u32,
    pub page_size: u32,
    pub kernel_size: u32,
    pub kernel_addr: u32,
    pub ramdisk_size: u32,
    pub ramdisk_addr: u32,
    pub second_size: u32,
    pub second_addr: u32,
    pub tags_addr: u32,
    pub os_version: u32,
    pub name: String,
    pub cmdline: String,
    pub id: [u8; 32],
    pub recovery_dtbo_size: u32,
    pub recovery_dtbo_offset: u64,
    pub dtb_size: u32,
    pub dtb_addr: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLayout {
    pub page_size: usize,
    pub header: Section,
    pub kernel: Section,
    pub ramdisk: Section,
    pub second: Section,
    pub recovery_dtbo: Section,
    pub dtb: Section,
    pub trailer_offset: usize,
}

#[derive(Debug)]
pub struct ParsedBootImage<'a> {
    pub header: BootHeader,
    pub layout: ImageLayout,
    pub kernel: &'a [u8],
    pub ramdisk: &'a [u8],
    pub second: &'a [u8],
    pub recovery_dtbo: &'a [u8],
    pub dtb: &'a [u8],
    pub appended_dtb: Option<AppendedDtb>,
    pub trailer: &'a [u8],
    pub kernel_header: std::result::Result<Arm64ImageHeader, String>,
}

impl ParsedBootImage<'_> {
    pub fn dtb_mode(&self) -> DtbMode {
        if self.header.dtb_size > 0 {
            DtbMode::Separate
        } else if self.appended_dtb.is_some() {
            DtbMode::Appended
        } else {
            DtbMode::None
        }
    }

    /// Recomputes the boot image SHA-1 id from the parsed payload sections.
    pub fn computed_id(&self) -> [u8; 32] {
        compute_id(
            self.header.header_version,
            self.kernel,
            self.header.kernel_size,
            self.ramdisk,
            self.header.ramdisk_size,
            self.second,
            self.header.second_size,
            self.recovery_dtbo,
            self.header.recovery_dtbo_size,
            self.dtb,
            self.header.dtb_size,
        )
    }

    pub fn id_matches(&self) -> bool {
        self.computed_id() == self.header.id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub header_version: u32,
    pub page_size: u32,
    pub kernel_addr: u32,
    pub ramdisk_addr: u32,
    pub second_addr: u32,
    pub tags_addr: u32,
    pub dtb_addr: u64,
    pub os_version: u32,
    pub name: String,
    pub cmdline: String,
    pub dtb_mode: DtbMode,
    pub appended_dtb_offset: Option<usize>,
    pub trailer: Vec<u8>,
}

pub struct Payloads<'a> {
    pub kernel: &'a [u8],
    pub ramdisk: &'a [u8],
    pub second: &'a [u8],
    pub recovery_dtbo: &'a [u8],
    pub dtb: Option<&'a [u8]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFacts {
    pub header: BootHeader,
    pub dtb_mode: DtbMode,
    pub appended_dtb_offset: Option<usize>,
    pub trailer: Vec<u8>,
    pub kernel_header: Option<Arm64ImageHeader>,
}

impl TemplateFacts {
    pub fn from_image(image: &ParsedBootImage<'_>) -> Self {
        let dtb_mode = image.dtb_mode();
        let appended_dtb_offset = match dtb_mode {
            DtbMode::Appended => image.appended_dtb.map(|appended| appended.offset),
            DtbMode::Separate | DtbMode::None => None,
        };
        Self {
            header: image.header.clone(),
            dtb_mode,
            appended_dtb_offset,
            trailer: image.trailer.to_vec(),
            kernel_header: image.kernel_header.as_ref().ok().copied(),
        }
    }
}

pub fn config_from_template(facts: &TemplateFacts) -> BuildConfig {
    BuildConfig {
        header_version: facts.header.header_version,
        page_size: facts.header.page_size,
        kernel_addr: facts.header.kernel_addr,
        ramdisk_addr: facts.header.ramdisk_addr,
        second_addr: facts.header.second_addr,
        tags_addr: facts.header.tags_addr,
        dtb_addr: facts.header.dtb_addr,
        os_version: facts.header.os_version,
        name: facts.header.name.clone(),
        cmdline: facts.header.cmdline.clone(),
        dtb_mode: facts.dtb_mode,
        appended_dtb_offset: facts.appended_dtb_offset,
        trailer: facts.trailer.clone(),
    }
}

pub fn parse_image(data: &[u8]) -> Result<ParsedBootImage<'_>> {
    let header = parse_header(data)?;
    let page = header.page_size as usize;

    let kernel_offset = page;
    let kernel_end = add(kernel_offset, header.kernel_size as usize, "kernel end")?;
    let ramdisk_offset = align_up(kernel_end, page)?;
    let ramdisk_end = add(ramdisk_offset, header.ramdisk_size as usize, "ramdisk end")?;
    let second_offset = align_up(ramdisk_end, page)?;
    let second_end = add(second_offset, header.second_size as usize, "second end")?;
    let after_second = align_up(second_end, page)?;

    let (recovery_offset, after_recovery) = if header.header_version >= 1 {
        let offset = after_second;
        let end = add(
            offset,
            header.recovery_dtbo_size as usize,
            "recovery dtbo end",
        )?;
        let next = align_up(end, page)?;
        if header.recovery_dtbo_size > 0
            && header.recovery_dtbo_offset != u64::try_from(offset).unwrap_or(u64::MAX)
        {
            return Err(Error::new(format!(
                "recovery_dtbo_offset mismatch: header stores {}, page layout expects {offset}",
                header.recovery_dtbo_offset
            )));
        }
        (offset, next)
    } else {
        (after_second, after_second)
    };

    let dtb_offset = after_recovery;
    let dtb_size = if header.header_version >= 2 {
        header.dtb_size as usize
    } else {
        0
    };
    let dtb_end = add(dtb_offset, dtb_size, "dtb end")?;
    let end = if header.header_version >= 2 {
        align_up(dtb_end, page)?
    } else {
        after_recovery
    };
    if data.len() < end {
        return Err(Error::new(format!(
            "truncated boot image: expected at least {end} bytes, have {}",
            data.len()
        )));
    }

    let kernel = read_bytes(data, kernel_offset, header.kernel_size as usize)?;
    let ramdisk = read_bytes(data, ramdisk_offset, header.ramdisk_size as usize)?;
    let second = read_bytes(data, second_offset, header.second_size as usize)?;
    let recovery_dtbo = if header.header_version >= 1 {
        read_bytes(data, recovery_offset, header.recovery_dtbo_size as usize)?
    } else {
        &[]
    };
    let dtb = if header.header_version >= 2 {
        read_bytes(data, dtb_offset, dtb_size)?
    } else {
        &[]
    };
    let trailer = data.get(end..).unwrap_or(&[]);
    let appended_dtb = scan_appended_dtb(kernel);
    let kernel_header = parse_arm64_header(kernel).map_err(|error| error.to_string());
    let header_size = header_size_for_version(header.header_version)?;

    Ok(ParsedBootImage {
        header,
        layout: ImageLayout {
            page_size: page,
            header: Section {
                offset: 0,
                size: header_size,
            },
            kernel: Section {
                offset: kernel_offset,
                size: kernel.len(),
            },
            ramdisk: Section {
                offset: ramdisk_offset,
                size: ramdisk.len(),
            },
            second: Section {
                offset: second_offset,
                size: second.len(),
            },
            recovery_dtbo: Section {
                offset: recovery_offset,
                size: recovery_dtbo.len(),
            },
            dtb: Section {
                offset: dtb_offset,
                size: dtb.len(),
            },
            trailer_offset: end,
        },
        kernel,
        ramdisk,
        second,
        recovery_dtbo,
        dtb,
        appended_dtb,
        trailer,
        kernel_header,
    })
}

fn parse_header(data: &[u8]) -> Result<BootHeader> {
    let magic = read_bytes(data, 0, 8)?;
    if magic != BOOT_MAGIC.as_slice() {
        return Err(Error::new(format!(
            "invalid boot image magic: expected ANDROID!, got {magic:?}"
        )));
    }
    let page_size = read_u32_le(data, 36)?;
    let header_version = read_u32_le(data, 40)?;
    let minimum = header_size_for_version(header_version)?;
    if data.len() < minimum {
        return Err(Error::new(format!(
            "truncated boot image header: version {header_version} needs {minimum} bytes, have {}",
            data.len()
        )));
    }
    if page_size == 0 || !page_size.is_power_of_two() {
        return Err(Error::new(format!(
            "invalid page_size {page_size}: must be a nonzero power of two"
        )));
    }
    if (page_size as usize) < minimum {
        return Err(Error::new(format!(
            "page_size {page_size} is smaller than the {minimum}-byte header"
        )));
    }
    if page_size > 16 * 1024 * 1024 {
        return Err(Error::new(format!(
            "page_size {page_size} is larger than the supported maximum"
        )));
    }

    let kernel_size = read_u32_le(data, 8)?;
    let kernel_addr = read_u32_le(data, 12)?;
    let ramdisk_size = read_u32_le(data, 16)?;
    let ramdisk_addr = read_u32_le(data, 20)?;
    let second_size = read_u32_le(data, 24)?;
    let second_addr = read_u32_le(data, 28)?;
    let tags_addr = read_u32_le(data, 32)?;
    let os_version = read_u32_le(data, 44)?;
    let name = field_string(read_bytes(data, 48, BOOT_NAME_SIZE)?);
    let cmdline = parse_cmdline(data)?;
    let id_slice = read_bytes(data, 576, 32)?;
    let mut id = [0u8; 32];
    id.copy_from_slice(id_slice);

    let (recovery_dtbo_size, recovery_dtbo_offset, header_size, dtb_size, dtb_addr) =
        if header_version >= 1 {
            let recovery_size = read_u32_le(data, 1632)?;
            let recovery_offset = read_u64_le(data, 1636)?;
            let stored_header_size = read_u32_le(data, 1644)?;
            if stored_header_size != 0 {
                if (stored_header_size as usize) < minimum {
                    return Err(Error::new(format!(
                        "header_size {stored_header_size} is smaller than the version {header_version} header"
                    )));
                }
                if stored_header_size > page_size {
                    return Err(Error::new(format!(
                        "header_size {stored_header_size} exceeds page_size {page_size}"
                    )));
                }
            }
            let (dtb_size, dtb_addr) = if header_version >= 2 {
                (read_u32_le(data, 1648)?, read_u64_le(data, 1652)?)
            } else {
                (0, 0)
            };
            (
                recovery_size,
                recovery_offset,
                stored_header_size,
                dtb_size,
                dtb_addr,
            )
        } else {
            (0, 0, 0, 0, 0)
        };

    Ok(BootHeader {
        header_version,
        header_size,
        page_size,
        kernel_size,
        kernel_addr,
        ramdisk_size,
        ramdisk_addr,
        second_size,
        second_addr,
        tags_addr,
        os_version,
        name,
        cmdline,
        id,
        recovery_dtbo_size,
        recovery_dtbo_offset,
        dtb_size,
        dtb_addr,
    })
}

fn parse_cmdline(data: &[u8]) -> Result<String> {
    let first = read_bytes(data, 64, BOOT_CMDLINE_SIZE)?;
    let extra = read_bytes(data, 608, BOOT_EXTRA_CMDLINE_SIZE)?;
    let mut raw = Vec::with_capacity(BOOT_CMDLINE_SIZE + BOOT_EXTRA_CMDLINE_SIZE);
    raw.extend_from_slice(first);
    raw.extend_from_slice(extra);
    let end = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
    let bytes = raw.get(..end).unwrap_or(&raw);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn field_string(field: &[u8]) -> String {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    let bytes = field.get(..end).unwrap_or(field);
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn build_image(config: &BuildConfig, payloads: &Payloads<'_>) -> Result<Vec<u8>> {
    let header_size = header_size_for_version(config.header_version)?;
    if config.page_size == 0 || !config.page_size.is_power_of_two() {
        return Err(Error::new(format!(
            "invalid page_size {}: must be a nonzero power of two",
            config.page_size
        )));
    }
    let page_size = config.page_size as usize;
    if page_size < header_size {
        return Err(Error::new(format!(
            "page_size {} is smaller than the {header_size}-byte header",
            config.page_size
        )));
    }
    if page_size > 16 * 1024 * 1024 {
        return Err(Error::new(format!(
            "page_size {} is larger than the supported maximum",
            config.page_size
        )));
    }
    if config.name.as_bytes().contains(&0) {
        return Err(Error::new("boot image name must not contain NUL bytes"));
    }
    if config.name.len() > BOOT_NAME_SIZE {
        return Err(Error::new(format!(
            "boot image name is {} bytes, maximum is {BOOT_NAME_SIZE}",
            config.name.len()
        )));
    }
    if config.cmdline.as_bytes().contains(&0) {
        return Err(Error::new("cmdline must not contain NUL bytes"));
    }
    if config.cmdline.len() > BOOT_CMDLINE_SIZE + BOOT_EXTRA_CMDLINE_SIZE {
        return Err(Error::new(format!(
            "cmdline is {} bytes, maximum is {}",
            config.cmdline.len(),
            BOOT_CMDLINE_SIZE + BOOT_EXTRA_CMDLINE_SIZE
        )));
    }

    let kernel_image = normalize_kernel_image(payloads.kernel)?;
    let kernel = kernel_image.as_ref();
    let kernel_header = parse_arm64_header(kernel)?;
    kernel_header.check_file_size(kernel.len())?;

    let dtb = match (payloads.dtb, config.dtb_mode) {
        (Some(data), DtbMode::Separate) => {
            if config.header_version < 2 {
                return Err(Error::new(format!(
                    "header version {} has no separate DTB field; use header version 2 or append the DTB",
                    config.header_version
                )));
            }
            validate_dtb(data)?;
            Some(data)
        }
        (Some(data), DtbMode::Appended) => {
            validate_dtb(data)?;
            Some(data)
        }
        (Some(_), DtbMode::None) => {
            return Err(Error::new(
                "a DTB was provided but the DTB mode is none; pass --dtb-mode separate or appended",
            ));
        }
        (None, DtbMode::None) => None,
        (None, _) => {
            return Err(Error::new(
                "the configured DTB mode requires a DTB input file",
            ));
        }
    };

    let (kernel_payload, kernel_size) = if config.dtb_mode == DtbMode::Appended {
        let offset = config.appended_dtb_offset.ok_or_else(|| {
            Error::new(
                "appended DTB requires an explicit dtb offset (--dtb-offset or a template image with an appended DTB)",
            )
        })?;
        let dtb_bytes = dtb.unwrap_or(&[]);
        if offset < kernel.len() {
            return Err(Error::new(format!(
                "appended DTB offset 0x{offset:x} is inside the {}-byte kernel image",
                kernel.len()
            )));
        }
        let end = offset
            .checked_add(dtb_bytes.len())
            .ok_or_else(|| Error::new("appended DTB offset overflow"))?;
        let size = to_u32(end, "kernel section size")?;
        let mut payload = vec![0u8; end];
        write_bytes(&mut payload, 0, kernel)?;
        write_bytes(&mut payload, offset, dtb_bytes)?;
        (payload, size)
    } else {
        (kernel.to_vec(), to_u32(kernel.len(), "kernel size")?)
    };

    if config.header_version == 0 && !payloads.recovery_dtbo.is_empty() {
        return Err(Error::new("header version 0 cannot carry a recovery DTBO"));
    }
    let ramdisk_size = to_u32(payloads.ramdisk.len(), "ramdisk size")?;
    let second_size = to_u32(payloads.second.len(), "second size")?;
    let recovery_size = to_u32(payloads.recovery_dtbo.len(), "recovery DTBO size")?;
    let separate_dtb = if config.dtb_mode == DtbMode::Separate {
        dtb.unwrap_or(&[])
    } else {
        &[]
    };
    let dtb_size = to_u32(separate_dtb.len(), "DTB size")?;
    let dtb_addr = if config.header_version >= 2 {
        config.dtb_addr
    } else {
        0
    };

    let kernel_offset = page_size;
    let kernel_end = add(kernel_offset, kernel_payload.len(), "kernel end")?;
    let ramdisk_offset = align_up(kernel_end, page_size)?;
    let ramdisk_end = add(ramdisk_offset, payloads.ramdisk.len(), "ramdisk end")?;
    let second_offset = align_up(ramdisk_end, page_size)?;
    let second_end = add(second_offset, payloads.second.len(), "second end")?;
    let after_second = align_up(second_end, page_size)?;
    let recovery_offset = after_second;
    let recovery_end = add(
        recovery_offset,
        payloads.recovery_dtbo.len(),
        "recovery dtbo end",
    )?;
    if config.header_version >= 1 {
        align_up(recovery_end, page_size)?;
    }
    let stored_recovery_offset = if recovery_size > 0 {
        u64::try_from(recovery_offset).unwrap_or(u64::MAX)
    } else {
        0
    };

    let id = compute_id(
        config.header_version,
        &kernel_payload,
        kernel_size,
        payloads.ramdisk,
        ramdisk_size,
        payloads.second,
        second_size,
        payloads.recovery_dtbo,
        recovery_size,
        separate_dtb,
        dtb_size,
    );

    let mut output = vec![0u8; page_size];
    write_bytes(&mut output, 0, &BOOT_MAGIC)?;
    write_u32_le(&mut output, 8, kernel_size)?;
    write_u32_le(&mut output, 12, config.kernel_addr)?;
    write_u32_le(&mut output, 16, ramdisk_size)?;
    write_u32_le(&mut output, 20, config.ramdisk_addr)?;
    write_u32_le(&mut output, 24, second_size)?;
    write_u32_le(&mut output, 28, config.second_addr)?;
    write_u32_le(&mut output, 32, config.tags_addr)?;
    write_u32_le(&mut output, 36, config.page_size)?;
    write_u32_le(&mut output, 40, config.header_version)?;
    write_u32_le(&mut output, 44, config.os_version)?;
    write_bytes(&mut output, 48, config.name.as_bytes())?;

    let cmdline = config.cmdline.as_bytes();
    let empty: &[u8] = &[];
    let (first_cmdline, extra_cmdline) = match cmdline.get(..BOOT_CMDLINE_SIZE) {
        Some(first) => (first, cmdline.get(BOOT_CMDLINE_SIZE..).unwrap_or(empty)),
        None => (cmdline, empty),
    };
    write_bytes(&mut output, 64, first_cmdline)?;
    write_bytes(&mut output, 608, extra_cmdline)?;
    write_bytes(&mut output, 576, &id)?;

    if config.header_version >= 1 {
        write_u32_le(&mut output, 1632, recovery_size)?;
        write_u64_le(&mut output, 1636, stored_recovery_offset)?;
        write_u32_le(&mut output, 1644, to_u32(header_size, "header size")?)?;
    }
    if config.header_version >= 2 {
        write_u32_le(&mut output, 1648, dtb_size)?;
        write_u64_le(&mut output, 1652, dtb_addr)?;
    }

    append_padded(&mut output, &kernel_payload, page_size)?;
    append_padded(&mut output, payloads.ramdisk, page_size)?;
    append_padded(&mut output, payloads.second, page_size)?;
    if config.header_version >= 1 {
        append_padded(&mut output, payloads.recovery_dtbo, page_size)?;
    }
    if config.header_version >= 2 && config.dtb_mode == DtbMode::Separate {
        append_padded(&mut output, separate_dtb, page_size)?;
    }
    output.extend_from_slice(&config.trailer);
    Ok(output)
}

fn append_padded(output: &mut Vec<u8>, data: &[u8], page_size: usize) -> Result<()> {
    output.extend_from_slice(data);
    let target = align_up(data.len(), page_size)?;
    let padding = target.saturating_sub(data.len());
    for _ in 0..padding {
        output.push(0);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compute_id(
    header_version: u32,
    kernel: &[u8],
    kernel_size: u32,
    ramdisk: &[u8],
    ramdisk_size: u32,
    second: &[u8],
    second_size: u32,
    recovery_dtbo: &[u8],
    recovery_size: u32,
    separate_dtb: &[u8],
    dtb_size: u32,
) -> [u8; 32] {
    let mut input = Vec::new();
    input.extend_from_slice(kernel);
    input.extend_from_slice(&kernel_size.to_le_bytes());
    input.extend_from_slice(ramdisk);
    input.extend_from_slice(&ramdisk_size.to_le_bytes());
    input.extend_from_slice(second);
    input.extend_from_slice(&second_size.to_le_bytes());
    if header_version >= 1 {
        input.extend_from_slice(recovery_dtbo);
        input.extend_from_slice(&recovery_size.to_le_bytes());
    }
    if header_version >= 2 {
        input.extend_from_slice(separate_dtb);
        input.extend_from_slice(&dtb_size.to_le_bytes());
    }
    let digest = sha1(&input);
    let mut id = [0u8; 32];
    if let Some(slot) = id.get_mut(..digest.len()) {
        slot.copy_from_slice(&digest);
    }
    id
}

pub fn compare_repack(
    facts: &TemplateFacts,
    built: &ParsedBootImage<'_>,
    new_kernel: &[u8],
) -> Vec<String> {
    let mut differences = Vec::new();
    let old = &facts.header;
    let new = &built.header;

    compare_u32(
        &mut differences,
        "header_version",
        old.header_version,
        new.header_version,
    );
    compare_u32(&mut differences, "page_size", old.page_size, new.page_size);
    compare_u32(
        &mut differences,
        "kernel_addr",
        old.kernel_addr,
        new.kernel_addr,
    );
    compare_u32(
        &mut differences,
        "ramdisk_addr",
        old.ramdisk_addr,
        new.ramdisk_addr,
    );
    compare_u32(
        &mut differences,
        "second_addr",
        old.second_addr,
        new.second_addr,
    );
    compare_u32(&mut differences, "tags_addr", old.tags_addr, new.tags_addr);
    compare_u32(
        &mut differences,
        "os_version",
        old.os_version,
        new.os_version,
    );
    compare_string(&mut differences, "name", &old.name, &new.name);
    compare_string(&mut differences, "cmdline", &old.cmdline, &new.cmdline);
    if old.header_version == 2 && new.header_version == 2 && old.dtb_addr != new.dtb_addr {
        differences.push(format!(
            "dtb_addr: template 0x{:x}, built 0x{:x}",
            old.dtb_addr, new.dtb_addr
        ));
    }

    let built_mode = built.dtb_mode();
    if facts.dtb_mode != built_mode {
        differences.push(format!(
            "dtb_mode: template {:?}, built {:?}",
            facts.dtb_mode, built_mode
        ));
    } else if facts.dtb_mode == DtbMode::Appended {
        let old_offset = facts.appended_dtb_offset;
        let new_offset = built.appended_dtb.map(|appended| appended.offset);
        if old_offset != new_offset {
            differences.push(format!(
                "appended_dtb_offset: template {:?}, built {:?}",
                old_offset, new_offset
            ));
        }
    }

    if facts.trailer.as_slice() != built.trailer {
        differences.push(format!(
            "trailer: template {} bytes, built {} bytes",
            facts.trailer.len(),
            built.trailer.len()
        ));
    }

    if let Some(old_kernel) = facts.kernel_header {
        match parse_arm64_header(new_kernel) {
            Ok(new_kernel_header) => {
                if old_kernel.text_offset != new_kernel_header.text_offset {
                    differences.push(format!(
                        "kernel text_offset: template 0x{:x}, built 0x{:x}",
                        old_kernel.text_offset, new_kernel_header.text_offset
                    ));
                }
                if old_kernel.flags != new_kernel_header.flags {
                    differences.push(format!(
                        "kernel flags: template 0x{:x}, built 0x{:x}",
                        old_kernel.flags, new_kernel_header.flags
                    ));
                }
                if old_kernel.magic != new_kernel_header.magic {
                    differences.push(format!(
                        "kernel magic: template 0x{:08x}, built 0x{:08x}",
                        old_kernel.magic, new_kernel_header.magic
                    ));
                }
            }
            Err(error) => {
                differences.push(format!("new kernel arm64 header is invalid: {error}"));
            }
        }
    }

    differences
}

fn compare_u32(differences: &mut Vec<String>, name: &str, old: u32, new: u32) {
    if old != new {
        differences.push(format!(
            "{name}: template {old} (0x{old:x}), built {new} (0x{new:x})"
        ));
    }
}

fn compare_string(differences: &mut Vec<String>, name: &str, old: &str, new: &str) {
    if old != new {
        differences.push(format!("{name}: template {old:?}, built {new:?}"));
    }
}

fn add(left: usize, right: usize, what: &str) -> Result<usize> {
    left.checked_add(right)
        .ok_or_else(|| Error::new(format!("{what} overflow")))
}

fn to_u32(value: usize, what: &str) -> Result<u32> {
    u32::try_from(value)
        .map_err(|_| Error::new(format!("{what} {value} does not fit in a 32-bit field")))
}

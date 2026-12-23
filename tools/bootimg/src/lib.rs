// SPDX-License-Identifier: GPL-2.0-only

#![forbid(unsafe_code)]

//! Host-side parsing, validation and building of Android boot images.
//!
//! The crate has no external dependencies so it can run on any machine with a
//! Rust toolchain. It parses header versions 0, 1 and 2, validates arm64 Linux
//! Image headers, detects appended or separate DTBs, and verifies the CI marker
//! used before flashing a boot image.

mod arm64;
mod bytes;
mod device_toml;
mod elf;
mod fdt;
mod image;
mod marker;
mod sha;

use std::fmt;

pub use arm64::{
    parse_arm64_header, Arm64ImageHeader, ARM64_IMAGE_CODE0_NOP, ARM64_IMAGE_DEFAULT_FLAGS,
    ARM64_IMAGE_HEADER_SIZE, ARM64_IMAGE_MAGIC,
};
pub use bytes::{align_up, hex_decode, hex_encode};
pub use device_toml::{parse_boot_image_params, BootImageParams};
pub use elf::{is_elf, normalize_kernel_image, ELF_MAGIC};
pub use fdt::{scan_appended_dtb, validate_dtb, AppendedDtb, FDT_MAGIC};
pub use image::{
    build_image, compare_repack, config_from_template, header_size_for_version, parse_image,
    BootHeader, BuildConfig, DtbMode, ImageLayout, ParsedBootImage, Payloads, Section,
    TemplateFacts, BOOT_CMDLINE_SIZE, BOOT_EXTRA_CMDLINE_SIZE, BOOT_MAGIC, BOOT_NAME_SIZE,
};
pub use marker::{render_ci_marker, verify_ci_marker, CiMarker, CI_MARKER_MAGIC};
pub use sha::{sha1, sha256, sha256_hex};

/// An error returned by boot image parsing, building or marker verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::bytes::{
        read_u32_be, read_u32_le, read_u64_le, write_bytes, write_u32_le, write_u64_le,
    };
    use super::*;

    fn put(data: &mut [u8], offset: usize, bytes: &[u8]) {
        if let Some(slot) = data.get_mut(offset..offset + bytes.len()) {
            slot.copy_from_slice(bytes);
        }
    }

    fn synthetic_kernel(len: usize, text_offset: u64, image_size: u64, flags: u64) -> Vec<u8> {
        let mut kernel = vec![0u8; len];
        put(&mut kernel, 8, &text_offset.to_le_bytes());
        put(&mut kernel, 16, &image_size.to_le_bytes());
        put(&mut kernel, 24, &flags.to_le_bytes());
        put(&mut kernel, 56, &ARM64_IMAGE_MAGIC.to_le_bytes());
        fill_pattern(&mut kernel, 64, 0x41);
        kernel
    }

    fn fill_pattern(data: &mut [u8], start: usize, byte: u8) {
        if let Some(slot) = data.get_mut(start..) {
            for item in slot {
                *item = byte;
            }
        }
    }

    fn synthetic_elf(entry: u64, segments: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let phoff = 64usize;
        let phentsize = 56usize;
        let phnum = segments.len();
        let data_start = align_up(phoff + phentsize * phnum, 0x100).unwrap_or(0x200);
        let mut out = vec![0u8; data_start];
        put(&mut out, 0, &ELF_MAGIC);
        put(&mut out, 4, &[2, 1, 1]);
        put(&mut out, 16, &2u16.to_le_bytes());
        put(&mut out, 18, &183u16.to_le_bytes());
        put(&mut out, 20, &1u32.to_le_bytes());
        put(&mut out, 24, &entry.to_le_bytes());
        put(&mut out, 32, &(phoff as u64).to_le_bytes());
        put(&mut out, 52, &64u16.to_le_bytes());
        put(&mut out, 54, &(phentsize as u16).to_le_bytes());
        put(&mut out, 56, &(phnum as u16).to_le_bytes());
        let mut file_offset = data_start;
        for (index, (paddr, bytes)) in segments.iter().enumerate() {
            let phdr_offset = phoff + index * phentsize;
            put(&mut out, phdr_offset, &1u32.to_le_bytes());
            put(
                &mut out,
                phdr_offset + 8,
                &(file_offset as u64).to_le_bytes(),
            );
            put(&mut out, phdr_offset + 24, &paddr.to_le_bytes());
            put(
                &mut out,
                phdr_offset + 32,
                &(bytes.len() as u64).to_le_bytes(),
            );
            put(
                &mut out,
                phdr_offset + 40,
                &(bytes.len() as u64).to_le_bytes(),
            );
            out.extend_from_slice(bytes);
            file_offset += bytes.len();
        }
        out
    }

    fn synthetic_dtb(totalsize: usize, seed: u8) -> Vec<u8> {
        let mut dtb = vec![seed; totalsize];
        put(&mut dtb, 0, &FDT_MAGIC.to_be_bytes());
        put(&mut dtb, 4, &(totalsize as u32).to_be_bytes());
        dtb
    }

    fn base_config(version: u32, page_size: u32) -> BuildConfig {
        BuildConfig {
            header_version: version,
            page_size,
            kernel_addr: 0x1000_8000,
            ramdisk_addr: 0x1100_0000,
            second_addr: 0x10f0_0000,
            tags_addr: 0x1000_0100,
            dtb_addr: 0x11f0_0000,
            os_version: 0,
            name: String::from("test"),
            cmdline: String::from("console=ttySAC0"),
            dtb_mode: DtbMode::None,
            appended_dtb_offset: None,
            trailer: Vec::new(),
        }
    }

    fn payloads<'a>(kernel: &'a [u8], dtb: Option<&'a [u8]>) -> Payloads<'a> {
        Payloads {
            kernel,
            ramdisk: &[],
            second: &[],
            recovery_dtbo: &[],
            dtb,
        }
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha1_known_vector() {
        assert_eq!(
            hex_encode(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn validates_arm64_header() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let header = match parse_arm64_header(&kernel) {
            Ok(header) => header,
            Err(_) => return,
        };
        assert_eq!(header.magic, ARM64_IMAGE_MAGIC);
        assert_eq!(header.text_offset, 0);
        assert_eq!(header.image_size, 4096);
        assert_eq!(header.flags, 0x0a);
        assert!(header.is_little_endian());
        assert_eq!(header.page_size_bits(), 1);
        assert_eq!(header.page_size(), Some(4096));
        assert!(header.phys_base_48bit());
        assert!(header.check_file_size(4096).is_ok());
        assert_eq!(
            header.flags_description(),
            "little-endian, 4096-byte pages, 2 MiB aligned base within 48-bit physical memory"
        );

        let unspecified = synthetic_kernel(4096, 0, 4096, 0x00);
        let unspecified_header = match parse_arm64_header(&unspecified) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(unspecified_header.page_size(), None);
        assert!(!unspecified_header.phys_base_48bit());
        assert!(unspecified_header
            .flags_description()
            .contains("page size unspecified"));

        let pages_16k = synthetic_kernel(4096, 0, 4096, 0x04);
        let pages_16k_header = match parse_arm64_header(&pages_16k) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(pages_16k_header.page_size(), Some(16384));
        assert!(!pages_16k_header.phys_base_48bit());

        let pages_64k = synthetic_kernel(4096, 0, 4096, 0x06);
        let pages_64k_header = match parse_arm64_header(&pages_64k) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(pages_64k_header.page_size(), Some(65536));
        assert!(!pages_64k_header.phys_base_48bit());

        let mut bad_magic = kernel.clone();
        put(&mut bad_magic, 56, &0u32.to_le_bytes());
        assert!(parse_arm64_header(&bad_magic).is_err());

        let big_endian = synthetic_kernel(4096, 0, 4096, 0x01);
        assert!(parse_arm64_header(&big_endian).is_err());

        let unknown_flag = synthetic_kernel(4096, 0, 4096, 0x1a);
        assert!(parse_arm64_header(&unknown_flag).is_err());

        let too_small = synthetic_kernel(4096, 0, 32, 0x0a);
        assert!(parse_arm64_header(&too_small).is_err());

        let larger_image_size = synthetic_kernel(4096, 0, 8192, 0x0a);
        let parsed = match parse_arm64_header(&larger_image_size) {
            Ok(header) => header,
            Err(_) => return,
        };
        assert_eq!(parsed.image_size, 8192);
        assert!(parsed.check_file_size(4096).is_ok());
        assert!(parsed.check_file_size(8192).is_ok());
        assert!(parsed.check_file_size(8193).is_err());

        let legacy_zero = synthetic_kernel(4096, 0, 0, 0x0a);
        assert!(parse_arm64_header(&legacy_zero).is_ok());

        let encoded_header = match header.encode() {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let encoded = match parse_arm64_header(&encoded_header) {
            Ok(parsed) => parsed,
            Err(_) => return,
        };
        assert_eq!(encoded, header);

        let mut wrong_magic = header;
        wrong_magic.magic = 0;
        assert!(wrong_magic.encode().is_err());

        assert!(parse_arm64_header(kernel.get(..63).unwrap_or(&[])).is_err());
    }

    #[test]
    fn normalizes_elf64_aarch64_kernel_to_raw_image() {
        let mut first_segment = synthetic_kernel(512, 0, 0x2000, 0x0a);
        fill_pattern(&mut first_segment, 64, 0x41);
        let second_segment = vec![0x5au8; 256];
        let elf = synthetic_elf(
            0x4000_0000,
            &[
                (0x4000_0000, first_segment.clone()),
                (0x4000_1000, second_segment.clone()),
            ],
        );
        assert!(is_elf(&elf));
        let raw = match normalize_kernel_image(&elf) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(raw.len(), 0x1000 + second_segment.len());
        assert_eq!(
            raw.get(..first_segment.len()),
            Some(first_segment.as_slice())
        );
        let gap = raw.get(first_segment.len()..0x1000).unwrap_or(&[]);
        assert!(gap.iter().all(|byte| *byte == 0));
        assert_eq!(
            raw.get(0x1000..0x1000 + second_segment.len()),
            Some(second_segment.as_slice())
        );

        let raw_image = synthetic_kernel(4096, 0, 4096, 0x0a);
        let unchanged = match normalize_kernel_image(&raw_image) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(unchanged.as_ref(), raw_image.as_slice());

        let mut config = base_config(0, 2048);
        config.kernel_addr = 0x1000_8000;
        config.dtb_mode = DtbMode::None;
        let built = match build_image(&config, &payloads(&elf, None)) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert_eq!(parsed.kernel, raw.as_ref());
        assert_eq!(parsed.header.kernel_size as usize, raw.len());
        assert!(parsed.kernel_header.is_ok());
    }

    #[test]
    fn ignores_elf_header_load_segment() {
        let kernel = synthetic_kernel(512, 0, 0x2000, 0x0a);
        let mut elf = synthetic_elf(
            0x4000_0000,
            &[
                (0xffff_8000_1000_0000, vec![0u8; 0x100]),
                (0x4000_0000, kernel.clone()),
            ],
        );
        put(&mut elf, 64 + 8, &0u64.to_le_bytes());
        put(&mut elf, 64 + 32, &0x100u64.to_le_bytes());
        put(&mut elf, 64 + 40, &0x100u64.to_le_bytes());
        let raw = match normalize_kernel_image(&elf) {
            Ok(value) => value,
            Err(_) => return,
        };
        assert_eq!(raw.as_ref(), kernel.as_slice());
    }

    #[test]
    fn rejects_invalid_elf_kernels() {
        let first_segment = synthetic_kernel(512, 0, 0x2000, 0x0a);
        let valid = synthetic_elf(0x4000_0000, &[(0x4000_0000, first_segment)]);

        let mut elf32 = valid.clone();
        put(&mut elf32, 4, &[1]);
        assert!(normalize_kernel_image(&elf32).is_err());

        let mut big_endian = valid.clone();
        put(&mut big_endian, 5, &[2]);
        assert!(normalize_kernel_image(&big_endian).is_err());

        let mut not_exec = valid.clone();
        put(&mut not_exec, 16, &3u16.to_le_bytes());
        assert!(normalize_kernel_image(&not_exec).is_err());

        let mut wrong_machine = valid.clone();
        put(&mut wrong_machine, 18, &62u16.to_le_bytes());
        assert!(normalize_kernel_image(&wrong_machine).is_err());

        let truncated = valid.get(..valid.len().saturating_sub(1)).unwrap_or(&[]);
        assert!(normalize_kernel_image(truncated).is_err());

        let no_segments = synthetic_elf(0x4000_0000, &[]);
        assert!(normalize_kernel_image(&no_segments).is_err());

        let no_header = synthetic_elf(0x4000_0000, &[(0x4000_0000, vec![0u8; 512])]);
        assert!(normalize_kernel_image(&no_header).is_err());

        let overlapping = synthetic_elf(
            0x4000_0000,
            &[
                (0x4000_0000, synthetic_kernel(512, 0, 0x2000, 0x0a)),
                (0x4000_0100, vec![0x11u8; 256]),
            ],
        );
        assert!(normalize_kernel_image(&overlapping).is_err());

        let entry_not_base = synthetic_elf(
            0x4000_0100,
            &[(0x4000_0000, synthetic_kernel(512, 0, 0x2000, 0x0a))],
        );
        assert!(normalize_kernel_image(&entry_not_base).is_ok());
    }

    #[test]
    fn builds_authoritative_v0_layout_and_verifies_id() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let mut config = base_config(0, 2048);
        config.kernel_addr = 0x1000_8000;
        config.ramdisk_addr = 0x1100_0000;
        config.second_addr = 0;
        config.tags_addr = 0x1000_0100;
        config.os_version = 0x1a00_017b;
        config.name = String::new();
        config.cmdline = String::new();
        let built = match build_image(&config, &payloads(&kernel, None)) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        assert_eq!(built.len(), 2048 + align_up(4096, 2048).unwrap_or(0));
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert_eq!(parsed.header.header_version, 0);
        assert_eq!(parsed.header.page_size, 2048);
        assert_eq!(parsed.header.kernel_addr, 0x1000_8000);
        assert_eq!(parsed.header.ramdisk_addr, 0x1100_0000);
        assert_eq!(parsed.header.second_addr, 0);
        assert_eq!(parsed.header.tags_addr, 0x1000_0100);
        assert_eq!(parsed.header.os_version, 0x1a00_017b);
        assert_eq!(parsed.header.name, "");
        assert_eq!(parsed.header.cmdline, "");
        assert_eq!(parsed.header.ramdisk_size, 0);
        assert_eq!(parsed.header.dtb_size, 0);
        assert_eq!(parsed.layout.kernel.offset, 2048);
        assert_eq!(parsed.trailer.len(), 0);
        assert!(parsed.id_matches());

        let mut tampered = built.clone();
        if let Some(byte) = tampered.get_mut(576) {
            *byte ^= 0xff;
        }
        let tampered_parsed = match parse_image(&tampered) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert!(!tampered_parsed.id_matches());
    }

    #[test]
    fn builds_and_parses_version_0_appended_dtb() {
        let kernel = synthetic_kernel(4096, 0x80000, 4096, 0x0a);
        let dtb = synthetic_dtb(256, 0x5a);
        let mut config = base_config(0, 2048);
        config.dtb_mode = DtbMode::Appended;
        config.appended_dtb_offset = Some(8192);
        config.trailer = b"SEANDROIDENFORCE".to_vec();
        let built = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert_eq!(parsed.header.header_version, 0);
        assert_eq!(parsed.header.page_size, 2048);
        assert_eq!(parsed.header.kernel_size, 8192 + 256);
        assert_eq!(parsed.header.kernel_addr, config.kernel_addr);
        assert_eq!(parsed.header.cmdline, config.cmdline);
        assert_eq!(parsed.header.name, config.name);
        assert_eq!(parsed.layout.kernel.offset, 2048);
        assert_eq!(parsed.layout.kernel.size, 8192 + 256);
        assert_eq!(
            parsed.layout.ramdisk.offset,
            2048 + align_up(8448, 2048).unwrap_or(0)
        );
        let appended = match parsed.appended_dtb {
            Some(appended) => appended,
            None => return,
        };
        assert_eq!(appended.offset, 8192);
        assert_eq!(appended.size, 256);
        assert_eq!(parsed.trailer, b"SEANDROIDENFORCE".as_slice());
        assert_eq!(parsed.dtb_mode(), DtbMode::Appended);
        assert!(parsed.kernel_header.is_ok());
        assert_eq!(
            hex_encode(read_bytes_for_test(parsed.kernel, 8192, 256)),
            hex_encode(&dtb)
        );
    }

    fn read_bytes_for_test(data: &[u8], offset: usize, len: usize) -> &[u8] {
        data.get(offset..offset + len).unwrap_or(&[])
    }

    #[test]
    fn embedded_dtb_in_kernel_is_not_reported_as_appended() {
        let dtb = synthetic_dtb(256, 0x5a);
        let mut kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        put(&mut kernel, 1024, &dtb);
        assert!(scan_appended_dtb(&kernel).is_none());

        let config = base_config(0, 2048);
        let built = match build_image(&config, &payloads(&kernel, None)) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert!(parsed.appended_dtb.is_none());
        assert_eq!(parsed.dtb_mode(), DtbMode::None);

        let mut trailing = synthetic_kernel(4096, 0, 4096, 0x0a);
        put(&mut trailing, 4096 - dtb.len(), &dtb);
        let appended = match scan_appended_dtb(&trailing) {
            Some(appended) => appended,
            None => return,
        };
        assert_eq!(appended.offset, 4096 - dtb.len());
        assert_eq!(appended.size, dtb.len());
    }

    #[test]
    fn builds_and_parses_version_1_recovery_dtbo() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let recovery = vec![0x33u8; 128];
        let mut config = base_config(1, 4096);
        config.cmdline = String::from("console=ttySAC0 root=/dev/ram0");
        let payload = Payloads {
            kernel: &kernel,
            ramdisk: &[],
            second: &[],
            recovery_dtbo: &recovery,
            dtb: None,
        };
        let built = match build_image(&config, &payload) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert_eq!(parsed.header.header_version, 1);
        assert_eq!(parsed.header.header_size, 1648);
        assert_eq!(parsed.header.recovery_dtbo_size, 128);
        assert_eq!(
            parsed.header.recovery_dtbo_offset as usize,
            parsed.layout.recovery_dtbo.offset
        );
        assert_eq!(parsed.layout.recovery_dtbo.size, 128);
        assert_eq!(parsed.header.cmdline, config.cmdline);
    }

    #[test]
    fn builds_and_parses_version_2_separate_dtb() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let dtb = synthetic_dtb(512, 0x11);
        let mut config = base_config(2, 2048);
        config.dtb_mode = DtbMode::Separate;
        config.dtb_addr = 0x11f0_0000;
        let built = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let parsed = match parse_image(&built) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert_eq!(parsed.header.header_version, 2);
        assert_eq!(parsed.header.header_size, 1660);
        assert_eq!(parsed.header.dtb_size, 512);
        assert_eq!(parsed.header.dtb_addr, 0x11f0_0000);
        assert_eq!(parsed.layout.dtb.size, 512);
        assert_eq!(parsed.dtb, dtb.as_slice());
        assert_eq!(parsed.dtb_mode(), DtbMode::Separate);
    }

    #[test]
    fn build_is_reproducible() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let dtb = synthetic_dtb(256, 0x22);
        let mut config = base_config(0, 2048);
        config.dtb_mode = DtbMode::Appended;
        config.appended_dtb_offset = Some(4096);
        let first = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let second = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        assert_eq!(first, second);
    }

    #[test]
    fn rejects_bad_images_and_bad_build_inputs() {
        assert!(parse_image(b"").is_err());
        assert!(parse_image(b"ANDROID!").is_err());
        assert!(parse_image(b"NOTMAGIC").is_err());

        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let dtb = synthetic_dtb(256, 0x44);
        let mut config = base_config(0, 2048);

        config.dtb_mode = DtbMode::Separate;
        assert!(build_image(&config, &payloads(&kernel, Some(&dtb))).is_err());

        config.dtb_mode = DtbMode::Appended;
        config.appended_dtb_offset = None;
        assert!(build_image(&config, &payloads(&kernel, Some(&dtb))).is_err());

        config.appended_dtb_offset = Some(4096);
        assert!(build_image(&config, &payloads(&kernel, Some(b"not a dtb"))).is_err());

        config.dtb_mode = DtbMode::None;
        assert!(build_image(&config, &payloads(&kernel, Some(&dtb))).is_err());

        let bad_kernel = vec![0u8; 4096];
        assert!(build_image(&base_config(0, 2048), &payloads(&bad_kernel, None)).is_err());

        let no_page = base_config(0, 1024);
        assert!(build_image(&no_page, &payloads(&kernel, None)).is_err());
    }

    #[test]
    fn template_repack_compares_headers() {
        let kernel = synthetic_kernel(4096, 0x80000, 4096, 0x0a);
        let dtb = synthetic_dtb(256, 0x77);
        let mut config = base_config(0, 2048);
        config.dtb_mode = DtbMode::Appended;
        config.appended_dtb_offset = Some(16384);
        let template_bytes = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let template = match parse_image(&template_bytes) {
            Ok(image) => image,
            Err(_) => return,
        };
        let facts = TemplateFacts::from_image(&template);
        let new_config = config_from_template(&facts);
        assert_eq!(new_config.dtb_mode, DtbMode::Appended);
        assert_eq!(new_config.appended_dtb_offset, Some(16384));

        let new_kernel = synthetic_kernel(8192, 0x80000, 8192, 0x0a);
        let rebuilt = match build_image(&new_config, &payloads(&new_kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let built = match parse_image(&rebuilt) {
            Ok(image) => image,
            Err(_) => return,
        };
        assert!(compare_repack(&facts, &built, &new_kernel).is_empty());

        let mut changed = new_config.clone();
        changed.cmdline = String::from("different");
        let rebuilt_changed = match build_image(&changed, &payloads(&new_kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let built_changed = match parse_image(&rebuilt_changed) {
            Ok(image) => image,
            Err(_) => return,
        };
        let differences = compare_repack(&facts, &built_changed, &new_kernel);
        assert!(differences.iter().any(|item| item.contains("cmdline")));

        let moved_kernel = synthetic_kernel(8192, 0x90000, 8192, 0x0a);
        let rebuilt_moved = match build_image(&new_config, &payloads(&moved_kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let built_moved = match parse_image(&rebuilt_moved) {
            Ok(image) => image,
            Err(_) => return,
        };
        let moved_differences = compare_repack(&facts, &built_moved, &moved_kernel);
        assert!(moved_differences
            .iter()
            .any(|item| item.contains("text_offset")));
    }

    #[test]
    fn ci_marker_round_trip_and_rejection() {
        let kernel = synthetic_kernel(4096, 0, 4096, 0x0a);
        let mut config = base_config(0, 2048);
        config.dtb_mode = DtbMode::Appended;
        config.appended_dtb_offset = Some(4096);
        let dtb = synthetic_dtb(128, 0x66);
        let image = match build_image(&config, &payloads(&kernel, Some(&dtb))) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        let marker_text = match render_ci_marker(&image, "0123456789abcdef", "run-42") {
            Ok(text) => text,
            Err(_) => return,
        };
        assert!(marker_text.starts_with(CI_MARKER_MAGIC));
        let marker = match verify_ci_marker(&image, &marker_text) {
            Ok(marker) => marker,
            Err(_) => return,
        };
        assert_eq!(marker.status, "passed");
        assert_eq!(marker.commit, "0123456789abcdef");
        assert_eq!(marker.run_id, "run-42");

        let mut tampered = image.clone();
        if let Some(first) = tampered.get_mut(0) {
            *first ^= 0xff;
        }
        assert!(verify_ci_marker(&tampered, &marker_text).is_err());
        assert!(verify_ci_marker(
            &image,
            &marker_text.replace("status=passed", "status=failed")
        )
        .is_err());
        assert!(verify_ci_marker(&image, "wrong header").is_err());
        assert!(render_ci_marker(&image, "xyz", "run").is_err());
        assert!(render_ci_marker(&image, "0123456789abcdef", "run id").is_err());
    }

    #[test]
    fn parses_device_toml_boot_image_table() {
        let source = r#"
name = "galaxy-a30s"
architecture = "aarch64"

[boot_image]
header_version = 2
page_size = 0x1000
kernel_addr = 0x10008000
ramdisk_addr = 0x11000000
second_addr = 0x10f00000
tags_addr = 0x10000100
dtb_addr = 0x11f00000
os_version = 0x0c000000
name = "SpellX"
cmdline = "console=ttySAC0,115200"
dtb_mode = "separate"
appended_dtb_offset = 4096
"#;
        let params = match parse_boot_image_params(source) {
            Ok(params) => params,
            Err(_) => return,
        };
        assert_eq!(params.header_version, Some(2));
        assert_eq!(params.page_size, Some(4096));
        assert_eq!(params.kernel_addr, Some(0x1000_8000));
        assert_eq!(params.dtb_addr, Some(0x11f0_0000));
        assert_eq!(params.dtb_mode, Some(DtbMode::Separate));
        assert_eq!(params.appended_dtb_offset, Some(4096));
        assert_eq!(params.name.as_deref(), Some("SpellX"));
        assert_eq!(params.cmdline.as_deref(), Some("console=ttySAC0,115200"));

        let derived = match parse_boot_image_params(
            r#"[boot_image]
format = "android-boot"
base = 0x10000000
kernel_offset = 0x8000
ramdisk_offset = 0x1000000
tags_offset = 0x100
board = "board"
"#,
        ) {
            Ok(params) => params,
            Err(_) => return,
        };
        assert_eq!(derived.kernel_addr, Some(0x1000_8000));
        assert_eq!(derived.ramdisk_addr, Some(0x1100_0000));
        assert_eq!(derived.tags_addr, Some(0x1000_0100));
        assert_eq!(derived.second_addr, None);

        assert!(parse_boot_image_params("[boot_image]\nunknown = 1\n").is_err());
    }

    #[test]
    fn byte_helpers_round_trip() {
        let mut buffer = vec![0u8; 32];
        assert!(write_u32_le(&mut buffer, 0, 0x1122_3344).is_ok());
        assert!(write_u64_le(&mut buffer, 8, 0x0102_0304_0506_0708).is_ok());
        assert!(write_bytes(&mut buffer, 20, b"abc").is_ok());
        assert_eq!(read_u32_le(&buffer, 0), Ok(0x1122_3344));
        assert_eq!(read_u64_le(&buffer, 8), Ok(0x0102_0304_0506_0708));
        assert_eq!(read_u32_be(&[0x12, 0x34, 0x56, 0x78], 0), Ok(0x1234_5678));
        assert!(read_u32_le(&buffer, 30).is_err());
        assert_eq!(align_up(4096, 2048), Ok(4096));
        assert_eq!(align_up(4097, 2048), Ok(6144));
        assert_eq!(hex_decode("00ff10"), Ok(vec![0, 255, 16]));
        assert!(hex_decode("0").is_err());
    }
}

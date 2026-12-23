// SPDX-License-Identifier: GPL-2.0-only

#![forbid(unsafe_code)]

use bootimg::{
    build_image, compare_repack, config_from_template, header_size_for_version, hex_encode, is_elf,
    normalize_kernel_image, parse_arm64_header, parse_boot_image_params, parse_image,
    render_ci_marker, sha256_hex, verify_ci_marker, Arm64ImageHeader, BootImageParams, BuildConfig,
    DtbMode, Error, ParsedBootImage, Payloads, Result, TemplateFacts, ARM64_IMAGE_CODE0_NOP,
    ARM64_IMAGE_DEFAULT_FLAGS, ARM64_IMAGE_HEADER_SIZE, ARM64_IMAGE_MAGIC,
};
use std::env;
use std::fs;
use std::process::ExitCode;

const MKBOOTIMG_KERNEL_OFFSET: u32 = 0x0000_8000;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(Error::new(
            "missing command; run `bootimg --help` for usage",
        ));
    };
    match command.as_str() {
        "inspect" => cmd_inspect(args),
        "validate-kernel" => cmd_validate_kernel(args),
        "check" => cmd_check(args),
        "arm64-header" => cmd_arm64_header(args),
        "build" => cmd_build(args),
        "hash" => cmd_hash(args),
        "ci-mark" => cmd_ci_mark(args),
        "ci-verify" => cmd_ci_verify(args),
        "help" | "-h" | "--help" => {
            print_usage();
            Ok(())
        }
        other => Err(Error::new(format!(
            "unknown command `{other}`; run `bootimg --help` for usage"
        ))),
    }
}

fn print_usage() {
    println!(
        "usage: bootimg <command> [options]\n\
\n\
commands:\n\
  inspect <boot.img>                 report header fields, sections and DTB placement\n\
  validate-kernel <Image|ELF>        validate an arm64 Linux Image header (accepts ELF64 AArch64)\n\
  check <boot.img> [--require-kernel-header] [--no-id]\n\
                                     validate boot image layout, SHA-1 id and kernel header\n\
  arm64-header <Image>               validate an arm64 Linux Image header\n\
  arm64-header --payload <file> --output <Image> [--code0 N] [--code1 N]\n\
               [--text-offset N] [--image-size N] [--flags N]\n\
                                     generate an arm64 Linux Image header around a payload\n\
  build --kernel <Image|ELF> --output <boot.img> [options]\n\
                                     build a boot image from a kernel and DTB\n\
  hash <file>                        print the SHA-256 digest of a file\n\
  ci-mark --image <boot.img> --marker <file> --commit <sha> --run-id <id>\n\
                                     write a CI verification marker for a valid image\n\
  ci-verify --image <boot.img> --marker <file>\n\
                                     verify that a CI marker matches the image\n\
\n\
build options:\n\
  --dtb <file>                       device tree blob (required unless dtb mode is none)\n\
  --template <boot.img>              inherit header fields, DTB placement and trailer\n\
  --device-toml <file>               read [boot_image] defaults from device.toml\n\
  --header-version <0|1|2>           boot image header version\n\
  --page-size <bytes>                page size (power of two)\n\
  --kernel-addr <addr>               kernel load address\n\
  --ramdisk-addr <addr>              ramdisk load address\n\
  --second-addr <addr>               second stage load address\n\
  --tags-addr <addr>                 kernel tags address\n\
  --dtb-addr <addr>                  DTB load address (header version 2, separate DTB)\n\
  --os-version <value>               os_version header field\n\
  --name <string>                    boot image name (at most 16 bytes)\n\
  --cmdline <string>                 kernel command line\n\
  --dtb-mode <separate|appended|none>\n\
                                     where the DTB lives in the image\n\
  --dtb-offset <bytes>               offset of an appended DTB inside the kernel section\n\
  --ramdisk <file>                   optional ramdisk payload\n\
  --second <file>                    optional second stage payload\n\
  --recovery-dtbo <file>             optional recovery DTBO payload (header version 1+)\n\
  --trailer <file>                   optional trailing bytes after the image pages\n\
  --no-trailer                       drop any trailer inherited from the template\n\
  --allow-header-change              allow repack differences from the template header\n\
\n\
The CI marker is a sidecar file bound to the image SHA-256. Only a marker with\n\
status=passed written by CI is accepted by ci-verify and scripts/a30s-flash.sh."
    );
}

fn cmd_inspect<I: Iterator<Item = String>>(args: I) -> Result<()> {
    let mut image_path = None;
    for arg in args {
        let (key, inline) = split_option(&arg);
        match key {
            "-h" | "--help" => {
                println!("usage: bootimg inspect <boot.img>");
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!("unknown inspect option `{key}`")));
            }
            _ => {
                if inline.is_some() {
                    return Err(Error::new(format!("unexpected argument `{arg}`")));
                }
                if image_path.is_some() {
                    return Err(Error::new("inspect accepts exactly one boot image path"));
                }
                image_path = Some(arg);
            }
        }
    }
    let path = image_path.ok_or_else(|| Error::new("usage: bootimg inspect <boot.img>"))?;
    let data = read_file(&path, "boot image")?;
    let image = parse_image(&data)?;
    print_image_summary(&path, &image)?;
    Ok(())
}

fn print_image_summary(path: &str, image: &ParsedBootImage<'_>) -> Result<()> {
    let header = &image.header;
    let minimum_header = header_size_for_version(header.header_version)?;
    println!("image: {path}");
    println!("magic: ANDROID!");
    println!("header_version: {}", header.header_version);
    println!(
        "header_size: {minimum_header} (stored field: {})",
        header.header_size
    );
    println!("page_size: {}", header.page_size);
    let base = header.kernel_addr.wrapping_sub(MKBOOTIMG_KERNEL_OFFSET);
    println!("base: 0x{base:08x} (derived kernel_addr - 0x{MKBOOTIMG_KERNEL_OFFSET:08x})");
    println!(
        "addresses: kernel=0x{:08x} ramdisk=0x{:08x} second=0x{:08x} tags=0x{:08x} dtb=0x{:x}",
        header.kernel_addr,
        header.ramdisk_addr,
        header.second_addr,
        header.tags_addr,
        header.dtb_addr
    );
    println!(
        "sizes: kernel={} ramdisk={} second={} recovery_dtbo={} dtb={}",
        header.kernel_size,
        header.ramdisk_size,
        header.second_size,
        header.recovery_dtbo_size,
        header.dtb_size
    );
    println!(
        "offsets: kernel=0x{:x} ramdisk=0x{:x} second=0x{:x} recovery_dtbo=0x{:x} dtb=0x{:x}",
        image.layout.kernel.offset,
        image.layout.ramdisk.offset,
        image.layout.second.offset,
        image.layout.recovery_dtbo.offset,
        image.layout.dtb.offset
    );
    let cmdline = if header.cmdline.is_empty() {
        String::from("(empty)")
    } else {
        header.cmdline.clone()
    };
    println!("cmdline: {cmdline}");
    println!(
        "name: {}",
        if header.name.is_empty() {
            "(empty)"
        } else {
            header.name.as_str()
        }
    );
    println!("os_version: 0x{:08x}", header.os_version);
    println!("id: {}", hex_encode(&header.id));
    println!("id_valid: {}", image.id_matches());
    println!("dtb: {}", describe_dtb(image));
    match &image.kernel_header {
        Ok(kernel) => println!(
            "arm64_image: valid code0=0x{:08x} code1=0x{:08x} text_offset=0x{:x} image_size=0x{:x} ({}) flags=0x{:x} ({})",
            kernel.code0,
            kernel.code1,
            kernel.text_offset,
            kernel.image_size,
            kernel.image_size,
            kernel.flags,
            kernel.flags_description()
        ),
        Err(error) => println!("arm64_image: invalid ({error})"),
    }
    if header.dtb_size > 0 {
        if let Some(appended) = image.appended_dtb {
            println!(
                "appended_dtb_also_detected: kernel_offset=0x{:x} absolute_offset=0x{:x} size={}",
                appended.offset,
                image.layout.kernel.offset.saturating_add(appended.offset),
                appended.size
            );
        }
    }
    if image.trailer.is_empty() {
        println!("trailer: none");
    } else {
        let prefix = hex_prefix(image.trailer, 32);
        println!(
            "trailer: {} bytes at 0x{:x} prefix={prefix}",
            image.trailer.len(),
            image.layout.trailer_offset
        );
    }
    Ok(())
}

fn describe_dtb(image: &ParsedBootImage<'_>) -> String {
    if image.header.dtb_size > 0 {
        return format!(
            "separate (offset=0x{:x}, size={})",
            image.layout.dtb.offset, image.layout.dtb.size
        );
    }
    if let Some(appended) = image.appended_dtb {
        return format!(
            "appended (kernel_offset=0x{:x}, absolute_offset=0x{:x}, size={})",
            appended.offset,
            image.layout.kernel.offset.saturating_add(appended.offset),
            appended.size
        );
    }
    String::from("none")
}

fn hex_prefix(bytes: &[u8], limit: usize) -> String {
    let end = limit.min(bytes.len());
    hex_encode(bytes.get(..end).unwrap_or(&[]))
}

fn cmd_validate_kernel<I: Iterator<Item = String>>(args: I) -> Result<()> {
    let mut image_path = None;
    for arg in args {
        let (key, inline) = split_option(&arg);
        match key {
            "-h" | "--help" => {
                println!("usage: bootimg validate-kernel <Image>");
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!(
                    "unknown validate-kernel option `{key}`"
                )));
            }
            _ => {
                if inline.is_some() {
                    return Err(Error::new(format!("unexpected argument `{arg}`")));
                }
                if image_path.is_some() {
                    return Err(Error::new("validate-kernel accepts exactly one path"));
                }
                image_path = Some(arg);
            }
        }
    }
    let path = image_path.ok_or_else(|| Error::new("usage: bootimg validate-kernel <Image>"))?;
    let raw = read_file(&path, "kernel image")?;
    let source = kernel_source_description(&raw);
    let data = normalize_kernel_image(&raw)?;
    let header = parse_arm64_header(&data)?;
    header.check_file_size(data.len())?;
    println!("source: {source}");
    print_arm64_summary("kernel", &path, &header, data.len())?;
    Ok(())
}

fn kernel_source_description(data: &[u8]) -> &'static str {
    if is_elf(data) {
        "ELF64 little-endian AArch64 executable (layout converted to raw Image bytes)"
    } else {
        "raw arm64 Linux Image"
    }
}

fn print_arm64_summary(
    label: &str,
    path: &str,
    header: &Arm64ImageHeader,
    file_len: usize,
) -> Result<()> {
    println!("{label}: {path}");
    println!("code0: 0x{:08x}", header.code0);
    println!("code1: 0x{:08x}", header.code1);
    println!("arm64 magic: 0x{:08x} (valid)", header.magic);
    println!("text_offset: 0x{:x}", header.text_offset);
    println!(
        "flags: 0x{:x} ({})",
        header.flags,
        header.flags_description()
    );
    println!("file_size: 0x{:x} ({file_len} bytes)", file_len);
    if header.image_size == 0 {
        println!("image_size: 0 (legacy, not checked against file size)");
    } else {
        let file_len_u64 = u64::try_from(file_len).unwrap_or(u64::MAX);
        println!(
            "image_size: 0x{:x} ({} bytes, {} bytes larger than file)",
            header.image_size,
            header.image_size,
            header.image_size.saturating_sub(file_len_u64)
        );
    }
    Ok(())
}

fn cmd_check<I: Iterator<Item = String>>(args: I) -> Result<()> {
    let mut image_path = None;
    let mut require_kernel_header = false;
    let mut verify_id = true;
    for arg in args {
        let (key, inline) = split_option(&arg);
        match key {
            "--require-kernel-header" => {
                if inline.is_some() {
                    return Err(Error::new("--require-kernel-header does not take a value"));
                }
                require_kernel_header = true;
            }
            "--no-id" => {
                if inline.is_some() {
                    return Err(Error::new("--no-id does not take a value"));
                }
                verify_id = false;
            }
            "-h" | "--help" => {
                println!("usage: bootimg check <boot.img> [--require-kernel-header] [--no-id]");
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!("unknown check option `{key}`")));
            }
            _ => {
                if inline.is_some() {
                    return Err(Error::new(format!("unexpected argument `{arg}`")));
                }
                if image_path.is_some() {
                    return Err(Error::new("check accepts exactly one boot image path"));
                }
                image_path = Some(arg);
            }
        }
    }
    let path = image_path.ok_or_else(|| Error::new("usage: bootimg check <boot.img>"))?;
    let data = read_file(&path, "boot image")?;
    let image = parse_image(&data)?;
    let header = &image.header;
    println!("image: {path}");
    println!("sha256: {}", sha256_hex(&data));
    println!(
        "header_version: {} page_size: {} header_size: {}",
        header.header_version, header.page_size, header.header_size
    );
    println!(
        "sizes: kernel={} ramdisk={} second={} recovery_dtbo={} dtb={}",
        header.kernel_size,
        header.ramdisk_size,
        header.second_size,
        header.recovery_dtbo_size,
        header.dtb_size
    );
    if verify_id {
        if image.id_matches() {
            println!("sha1_id: matches");
        } else {
            return Err(Error::new(format!(
                "boot image SHA-1 id mismatch: header {}, computed {}",
                hex_encode(&header.id),
                hex_encode(&image.computed_id())
            )));
        }
    }
    match &image.kernel_header {
        Ok(kernel) => println!(
            "arm64_kernel: valid code0=0x{:08x} code1=0x{:08x} text_offset=0x{:x} image_size=0x{:x} flags=0x{:x}",
            kernel.code0,
            kernel.code1,
            kernel.text_offset,
            kernel.image_size,
            kernel.flags
        ),
        Err(error) => {
            if require_kernel_header {
                return Err(Error::new(format!(
                    "invalid arm64 kernel header: {error}"
                )));
            }
            println!("arm64_kernel: not an arm64 Linux Image header ({error})");
        }
    }
    println!("check passed: {path} ({} bytes)", data.len());
    Ok(())
}

fn cmd_arm64_header<I: Iterator<Item = String>>(mut args: I) -> Result<()> {
    let mut path = None;
    let mut payload_path = None;
    let mut output_path = None;
    let mut arg_code0 = None;
    let mut arg_code1 = None;
    let mut arg_text_offset = None;
    let mut arg_image_size = None;
    let mut arg_flags = None;
    let mut arg_magic = None;
    while let Some(arg) = args.next() {
        let (key, inline) = split_option(&arg);
        match key {
            "--payload" => payload_path = Some(take_value(inline, &mut args, key)?),
            "--output" => output_path = Some(take_value(inline, &mut args, key)?),
            "--code0" => {
                arg_code0 = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--code1" => {
                arg_code1 = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--text-offset" => {
                arg_text_offset = Some(parse_u64_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--image-size" => {
                arg_image_size = Some(parse_u64_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--flags" => {
                arg_flags = Some(parse_u64_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--magic" => {
                arg_magic = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "-h" | "--help" => {
                println!(
                    "usage: bootimg arm64-header <Image>\n\
       bootimg arm64-header --payload <file> --output <Image> [--code0 N] [--code1 N]\n\
                            [--text-offset N] [--image-size N] [--flags N] [--magic N]"
                );
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!("unknown arm64-header option `{key}`")));
            }
            _ => {
                if inline.is_some() {
                    return Err(Error::new(format!("unexpected argument `{arg}`")));
                }
                if path.is_some() {
                    return Err(Error::new("arm64-header accepts exactly one image path"));
                }
                path = Some(arg);
            }
        }
    }

    if payload_path.is_none() && output_path.is_none() {
        let path = path.ok_or_else(|| Error::new("usage: bootimg arm64-header <Image>"))?;
        let raw = read_file(&path, "kernel image")?;
        let source = kernel_source_description(&raw);
        let data = normalize_kernel_image(&raw)?;
        let header = parse_arm64_header(&data)?;
        header.check_file_size(data.len())?;
        println!("source: {source}");
        print_arm64_summary("image", &path, &header, data.len())?;
        println!("arm64 header: valid");
        return Ok(());
    }

    if path.is_some() {
        return Err(Error::new(
            "arm64-header cannot combine a positional path with --payload/--output",
        ));
    }
    let payload_path =
        payload_path.ok_or_else(|| Error::new("arm64-header generation requires --payload"))?;
    let output_path =
        output_path.ok_or_else(|| Error::new("arm64-header generation requires --output"))?;
    let payload = read_file(&payload_path, "kernel payload")?;
    let file_len = ARM64_IMAGE_HEADER_SIZE
        .checked_add(payload.len())
        .ok_or_else(|| Error::new("generated image size overflow"))?;
    let default_image_size = u64::try_from(file_len)
        .map_err(|_| Error::new("generated image size does not fit in u64"))?;
    let header = Arm64ImageHeader {
        code0: arg_code0.unwrap_or(ARM64_IMAGE_CODE0_NOP),
        code1: arg_code1.unwrap_or(0),
        magic: arg_magic.unwrap_or(ARM64_IMAGE_MAGIC),
        text_offset: arg_text_offset.unwrap_or(0),
        image_size: arg_image_size.unwrap_or(default_image_size),
        flags: arg_flags.unwrap_or(ARM64_IMAGE_DEFAULT_FLAGS),
    };
    let header_bytes = header.encode()?;
    header.check_file_size(file_len)?;
    let mut output = Vec::with_capacity(file_len);
    output.extend_from_slice(&header_bytes);
    output.extend_from_slice(&payload);
    fs::write(&output_path, &output).map_err(|error| {
        Error::new(format!(
            "failed to write arm64 image `{output_path}`: {error}"
        ))
    })?;
    println!("generated: {output_path}");
    println!("size: {} bytes", output.len());
    println!("sha256: {}", sha256_hex(&output));
    println!("code0: 0x{:08x}", header.code0);
    println!("code1: 0x{:08x}", header.code1);
    println!("text_offset: 0x{:x}", header.text_offset);
    println!(
        "image_size: 0x{:x} ({})",
        header.image_size, header.image_size
    );
    println!(
        "flags: 0x{:x} ({})",
        header.flags,
        header.flags_description()
    );
    println!("magic: 0x{:08x}", header.magic);
    Ok(())
}

fn cmd_hash<I: Iterator<Item = String>>(args: I) -> Result<()> {
    let mut path = None;
    for arg in args {
        let (key, inline) = split_option(&arg);
        match key {
            "-h" | "--help" => {
                println!("usage: bootimg hash <file>");
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!("unknown hash option `{key}`")));
            }
            _ => {
                if inline.is_some() {
                    return Err(Error::new(format!("unexpected argument `{arg}`")));
                }
                if path.is_some() {
                    return Err(Error::new("hash accepts exactly one file"));
                }
                path = Some(arg);
            }
        }
    }
    let path = path.ok_or_else(|| Error::new("usage: bootimg hash <file>"))?;
    let data = read_file(&path, "file")?;
    println!("{}", sha256_hex(&data));
    Ok(())
}

fn cmd_ci_mark<I: Iterator<Item = String>>(mut args: I) -> Result<()> {
    let mut image_path = None;
    let mut marker_path = None;
    let mut commit = None;
    let mut run_id = None;
    while let Some(arg) = args.next() {
        let (key, inline) = split_option(&arg);
        match key {
            "--image" => image_path = Some(take_value(inline, &mut args, key)?),
            "--marker" => marker_path = Some(take_value(inline, &mut args, key)?),
            "--commit" => commit = Some(take_value(inline, &mut args, key)?),
            "--run-id" => run_id = Some(take_value(inline, &mut args, key)?),
            "-h" | "--help" => {
                println!(
                    "usage: bootimg ci-mark --image <boot.img> --marker <file> --commit <sha> --run-id <id>"
                );
                return Ok(());
            }
            _ => return Err(Error::new(format!("unknown ci-mark option `{key}`"))),
        }
    }
    let image_path = image_path.ok_or_else(|| Error::new("ci-mark requires --image"))?;
    let marker_path = marker_path.ok_or_else(|| Error::new("ci-mark requires --marker"))?;
    let commit = commit.ok_or_else(|| Error::new("ci-mark requires --commit"))?;
    let run_id = run_id.ok_or_else(|| Error::new("ci-mark requires --run-id"))?;
    let data = read_file(&image_path, "boot image")?;
    let parsed = parse_image(&data)
        .map_err(|error| Error::new(format!("refusing to mark invalid boot image: {error}")))?;
    if let Err(error) = &parsed.kernel_header {
        return Err(Error::new(format!(
            "refusing to mark invalid arm64 kernel header: {error}"
        )));
    }
    let marker_text = render_ci_marker(&data, &commit, &run_id)?;
    fs::write(&marker_path, marker_text).map_err(|error| {
        Error::new(format!(
            "failed to write CI marker `{marker_path}`: {error}"
        ))
    })?;
    println!("CI marker written: {marker_path}");
    println!("image_sha256: {}", sha256_hex(&data));
    println!("commit: {commit}");
    println!("run_id: {run_id}");
    Ok(())
}

fn cmd_ci_verify<I: Iterator<Item = String>>(mut args: I) -> Result<()> {
    let mut image_path = None;
    let mut marker_path = None;
    while let Some(arg) = args.next() {
        let (key, inline) = split_option(&arg);
        match key {
            "--image" => image_path = Some(take_value(inline, &mut args, key)?),
            "--marker" => marker_path = Some(take_value(inline, &mut args, key)?),
            "-h" | "--help" => {
                println!("usage: bootimg ci-verify --image <boot.img> --marker <file>");
                return Ok(());
            }
            _ => return Err(Error::new(format!("unknown ci-verify option `{key}`"))),
        }
    }
    let image_path = image_path.ok_or_else(|| Error::new("ci-verify requires --image"))?;
    let marker_path = marker_path.ok_or_else(|| Error::new("ci-verify requires --marker"))?;
    let data = read_file(&image_path, "boot image")?;
    let marker_text = fs::read_to_string(&marker_path).map_err(|error| {
        Error::new(format!(
            "refusing image: CI marker not found or unreadable at `{marker_path}`: {error}"
        ))
    })?;
    let marker = verify_ci_marker(&data, &marker_text)?;
    let parsed = parse_image(&data)
        .map_err(|error| Error::new(format!("refusing image: invalid boot image: {error}")))?;
    if let Err(error) = &parsed.kernel_header {
        return Err(Error::new(format!(
            "refusing image: invalid arm64 kernel header: {error}"
        )));
    }
    println!(
        "CI marker verified: status={} sha256={} commit={} run_id={}",
        marker.status, marker.image_sha256, marker.commit, marker.run_id
    );
    Ok(())
}

fn cmd_build<I: Iterator<Item = String>>(mut args: I) -> Result<()> {
    let mut kernel_path = None;
    let mut dtb_path = None;
    let mut ramdisk_path = None;
    let mut second_path = None;
    let mut recovery_dtbo_path = None;
    let mut output_path = None;
    let mut template_path = None;
    let mut device_toml_path = None;
    let mut trailer_path = None;
    let mut no_trailer = false;
    let mut allow_header_change = false;

    let mut arg_header_version = None;
    let mut arg_page_size = None;
    let mut arg_kernel_addr = None;
    let mut arg_ramdisk_addr = None;
    let mut arg_second_addr = None;
    let mut arg_tags_addr = None;
    let mut arg_dtb_addr = None;
    let mut arg_os_version = None;
    let mut arg_name = None;
    let mut arg_cmdline = None;
    let mut arg_dtb_mode = None;
    let mut arg_dtb_offset = None;

    while let Some(arg) = args.next() {
        let (key, inline) = split_option(&arg);
        match key {
            "--kernel" => kernel_path = Some(take_value(inline, &mut args, key)?),
            "--dtb" => dtb_path = Some(take_value(inline, &mut args, key)?),
            "--ramdisk" => ramdisk_path = Some(take_value(inline, &mut args, key)?),
            "--second" => second_path = Some(take_value(inline, &mut args, key)?),
            "--recovery-dtbo" => recovery_dtbo_path = Some(take_value(inline, &mut args, key)?),
            "--output" => output_path = Some(take_value(inline, &mut args, key)?),
            "--template" => template_path = Some(take_value(inline, &mut args, key)?),
            "--device-toml" => device_toml_path = Some(take_value(inline, &mut args, key)?),
            "--trailer" => trailer_path = Some(take_value(inline, &mut args, key)?),
            "--header-version" => {
                arg_header_version = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--page-size" => {
                arg_page_size = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--kernel-addr" => {
                arg_kernel_addr = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--ramdisk-addr" => {
                arg_ramdisk_addr = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--second-addr" => {
                arg_second_addr = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--tags-addr" => {
                arg_tags_addr = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--dtb-addr" => {
                arg_dtb_addr = Some(parse_u64_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--os-version" => {
                arg_os_version = Some(parse_u32_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--name" => arg_name = Some(take_value(inline, &mut args, key)?),
            "--cmdline" => arg_cmdline = Some(take_value(inline, &mut args, key)?),
            "--dtb-mode" => {
                let value = take_value(inline, &mut args, key)?;
                arg_dtb_mode = Some(match value.as_str() {
                    "separate" => DtbMode::Separate,
                    "appended" => DtbMode::Appended,
                    "none" => DtbMode::None,
                    _ => {
                        return Err(Error::new(format!(
                            "--dtb-mode must be separate, appended or none, got `{value}`"
                        )));
                    }
                });
            }
            "--dtb-offset" | "--appended-dtb-offset" => {
                arg_dtb_offset = Some(parse_usize_arg(&take_value(inline, &mut args, key)?, key)?)
            }
            "--no-trailer" => {
                if inline.is_some() {
                    return Err(Error::new("--no-trailer does not take a value"));
                }
                no_trailer = true;
            }
            "--allow-header-change" => {
                if inline.is_some() {
                    return Err(Error::new("--allow-header-change does not take a value"));
                }
                allow_header_change = true;
            }
            "-h" | "--help" => {
                println!(
                    "usage: bootimg build --kernel <Image> --dtb <file> --output <boot.img> [options]\nrun `bootimg --help` for all options"
                );
                return Ok(());
            }
            _ if key.starts_with('-') => {
                return Err(Error::new(format!("unknown build option `{key}`")));
            }
            _ => {
                return Err(Error::new(format!(
                    "unexpected positional argument `{arg}`"
                )));
            }
        }
    }

    let kernel_path = kernel_path.ok_or_else(|| Error::new("build requires --kernel"))?;
    let output_path = output_path.ok_or_else(|| Error::new("build requires --output"))?;

    let template_facts = match &template_path {
        Some(path) => {
            let data = read_file(path, "template boot image")?;
            let image = parse_image(&data).map_err(|error| {
                Error::new(format!("failed to parse template `{path}`: {error}"))
            })?;
            Some(TemplateFacts::from_image(&image))
        }
        None => None,
    };

    let device_params: BootImageParams = match &device_toml_path {
        Some(path) => {
            let text = fs::read_to_string(path).map_err(|error| {
                Error::new(format!("failed to read device metadata `{path}`: {error}"))
            })?;
            parse_boot_image_params(&text)
                .map_err(|error| Error::new(format!("{path}: {error}")))?
        }
        None => BootImageParams::default(),
    };

    let mut header_version = None;
    let mut page_size = None;
    let mut kernel_addr = None;
    let mut ramdisk_addr = None;
    let mut second_addr = None;
    let mut tags_addr = None;
    let mut dtb_addr = None;
    let mut os_version = None;
    let mut name = None;
    let mut cmdline = None;
    let mut dtb_mode = None;
    let mut dtb_offset = None;
    let mut trailer: Vec<u8> = Vec::new();

    overlay(&mut header_version, device_params.header_version);
    overlay(&mut page_size, device_params.page_size);
    overlay(&mut kernel_addr, device_params.kernel_addr);
    overlay(&mut ramdisk_addr, device_params.ramdisk_addr);
    overlay(&mut second_addr, device_params.second_addr);
    overlay(&mut tags_addr, device_params.tags_addr);
    overlay(&mut dtb_addr, device_params.dtb_addr);
    overlay(&mut os_version, device_params.os_version);
    overlay(&mut name, device_params.name);
    overlay(&mut cmdline, device_params.cmdline);
    overlay(&mut dtb_mode, device_params.dtb_mode);
    overlay(&mut dtb_offset, device_params.appended_dtb_offset);

    if let Some(facts) = &template_facts {
        let template_config = config_from_template(facts);
        header_version = Some(template_config.header_version);
        page_size = Some(template_config.page_size);
        kernel_addr = Some(template_config.kernel_addr);
        ramdisk_addr = Some(template_config.ramdisk_addr);
        second_addr = Some(template_config.second_addr);
        tags_addr = Some(template_config.tags_addr);
        dtb_addr = Some(template_config.dtb_addr);
        os_version = Some(template_config.os_version);
        name = Some(template_config.name);
        cmdline = Some(template_config.cmdline);
        dtb_mode = Some(template_config.dtb_mode);
        dtb_offset = template_config.appended_dtb_offset;
        trailer = template_config.trailer;
    }

    overlay(&mut header_version, arg_header_version);
    overlay(&mut page_size, arg_page_size);
    overlay(&mut kernel_addr, arg_kernel_addr);
    overlay(&mut ramdisk_addr, arg_ramdisk_addr);
    overlay(&mut second_addr, arg_second_addr);
    overlay(&mut tags_addr, arg_tags_addr);
    overlay(&mut dtb_addr, arg_dtb_addr);
    overlay(&mut os_version, arg_os_version);
    overlay(&mut name, arg_name);
    overlay(&mut cmdline, arg_cmdline);
    overlay(&mut dtb_mode, arg_dtb_mode);
    overlay(&mut dtb_offset, arg_dtb_offset);

    if trailer_path.is_some() && no_trailer {
        return Err(Error::new("--trailer and --no-trailer cannot be combined"));
    }
    if let Some(path) = &trailer_path {
        trailer = read_file(path, "trailer")?;
    }
    if no_trailer {
        trailer.clear();
    }

    let mut missing = Vec::new();
    if header_version.is_none() {
        missing.push(String::from("header_version (--header-version)"));
    }
    if page_size.is_none() {
        missing.push(String::from("page_size (--page-size)"));
    }
    if kernel_addr.is_none() {
        missing.push(String::from("kernel_addr (--kernel-addr)"));
    }
    if ramdisk_addr.is_none() {
        missing.push(String::from("ramdisk_addr (--ramdisk-addr)"));
    }
    if second_addr.is_none() {
        missing.push(String::from("second_addr (--second-addr)"));
    }
    if tags_addr.is_none() {
        missing.push(String::from("tags_addr (--tags-addr)"));
    }

    let resolved_dtb_mode = match dtb_mode {
        Some(mode) => Some(mode),
        None if dtb_path.is_none() => Some(DtbMode::None),
        None => {
            missing.push(String::from("dtb_mode (--dtb-mode separate|appended)"));
            None
        }
    };
    if let Some(mode) = resolved_dtb_mode {
        match mode {
            DtbMode::Separate => {
                if dtb_addr.is_none() {
                    missing.push(String::from("dtb_addr (--dtb-addr)"));
                }
            }
            DtbMode::Appended => {
                if dtb_offset.is_none() {
                    missing.push(String::from("appended_dtb_offset (--dtb-offset)"));
                }
            }
            DtbMode::None => {}
        }
    }

    if !missing.is_empty() {
        return Err(Error::new(format!(
            "missing required boot image format field(s): {}. Use --template <original boot.img>, add a [boot_image] table to device.toml, or pass these options.",
            missing.join(", ")
        )));
    }

    let header_version = header_version.ok_or_else(|| Error::new("missing header_version"))?;
    let page_size = page_size.ok_or_else(|| Error::new("missing page_size"))?;
    let kernel_addr = kernel_addr.ok_or_else(|| Error::new("missing kernel_addr"))?;
    let ramdisk_addr = ramdisk_addr.ok_or_else(|| Error::new("missing ramdisk_addr"))?;
    let second_addr = second_addr.ok_or_else(|| Error::new("missing second_addr"))?;
    let tags_addr = tags_addr.ok_or_else(|| Error::new("missing tags_addr"))?;
    let mode = resolved_dtb_mode.ok_or_else(|| Error::new("missing dtb_mode"))?;

    let config = BuildConfig {
        header_version,
        page_size,
        kernel_addr,
        ramdisk_addr,
        second_addr,
        tags_addr,
        dtb_addr: dtb_addr.unwrap_or(0),
        os_version: os_version.unwrap_or(0),
        name: name.unwrap_or_default(),
        cmdline: cmdline.unwrap_or_default(),
        dtb_mode: mode,
        appended_dtb_offset: dtb_offset,
        trailer,
    };

    let raw_kernel_data = read_file(&kernel_path, "kernel image")?;
    let kernel_data = normalize_kernel_image(&raw_kernel_data)?;
    let dtb_data = match &dtb_path {
        Some(path) => Some(read_file(path, "DTB")?),
        None => None,
    };
    let ramdisk_data = match &ramdisk_path {
        Some(path) => read_file(path, "ramdisk")?,
        None => Vec::new(),
    };
    let second_data = match &second_path {
        Some(path) => read_file(path, "second stage image")?,
        None => Vec::new(),
    };
    let recovery_data = match &recovery_dtbo_path {
        Some(path) => read_file(path, "recovery DTBO")?,
        None => Vec::new(),
    };

    let payloads = Payloads {
        kernel: kernel_data.as_ref(),
        ramdisk: &ramdisk_data,
        second: &second_data,
        recovery_dtbo: &recovery_data,
        dtb: dtb_data.as_deref(),
    };
    let built_data = build_image(&config, &payloads)?;
    let built = parse_image(&built_data)?;

    if let Some(facts) = &template_facts {
        let differences = compare_repack(facts, &built, kernel_data.as_ref());
        if differences.is_empty() {
            println!("repack header comparison: OK (matches template)");
        } else if allow_header_change {
            println!(
                "repack header comparison: {} difference(s) allowed by --allow-header-change:",
                differences.len()
            );
            for difference in &differences {
                println!("  {difference}");
            }
        } else {
            let mut message = String::from(
                "repack header comparison failed; pass --allow-header-change to override:\n",
            );
            for difference in &differences {
                message.push_str("  ");
                message.push_str(difference);
                message.push('\n');
            }
            return Err(Error::new(message));
        }
    }

    fs::write(&output_path, &built_data).map_err(|error| {
        Error::new(format!(
            "failed to write boot image `{output_path}`: {error}"
        ))
    })?;

    println!("built: {output_path}");
    println!("size: {} bytes", built_data.len());
    println!("sha256: {}", sha256_hex(&built_data));
    println!("header_version: {}", built.header.header_version);
    println!("page_size: {}", built.header.page_size);
    println!("dtb: {}", describe_dtb(&built));
    match &built.kernel_header {
        Ok(kernel) => println!(
            "arm64_kernel: text_offset=0x{:x} image_size=0x{:x} flags=0x{:x}",
            kernel.text_offset, kernel.image_size, kernel.flags
        ),
        Err(error) => println!("arm64_kernel: invalid ({error})"),
    }
    Ok(())
}

fn read_file(path: &str, what: &str) -> Result<Vec<u8>> {
    fs::read(path).map_err(|error| Error::new(format!("failed to read {what} `{path}`: {error}")))
}

fn overlay<T>(slot: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *slot = value;
    }
}

fn split_option(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--") {
        if let Some((key, value)) = arg.split_once('=') {
            return (key, Some(value));
        }
    }
    (arg, None)
}

fn take_value<I: Iterator<Item = String>>(
    inline: Option<&str>,
    args: &mut I,
    flag: &str,
) -> Result<String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    args.next()
        .ok_or_else(|| Error::new(format!("missing value for {flag}")))
}

fn parse_u32_arg(value: &str, flag: &str) -> Result<u32> {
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
    parsed.map_err(|_| Error::new(format!("{flag} expects an integer, got `{value}`")))
}

fn parse_u64_arg(value: &str, flag: &str) -> Result<u64> {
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
    parsed.map_err(|_| Error::new(format!("{flag} expects an integer, got `{value}`")))
}

fn parse_usize_arg(value: &str, flag: &str) -> Result<usize> {
    let parsed = parse_u64_arg(value, flag)?;
    usize::try_from(parsed).map_err(|_| {
        Error::new(format!(
            "{flag} value {parsed} does not fit in a host usize"
        ))
    })
}

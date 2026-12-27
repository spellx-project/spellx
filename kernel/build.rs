// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use framework::boot::MemoryRegion;
use framework::fdt::{Fdt, Node};
use framework::pstore::RamoopsRegion;

/// The devicetree describes a virtio slot with this string, whatever is in it.
const VIRTIO_COMPATIBLE: &str = "virtio,mmio";
/// Stands for the bus where the name of a driver is expected.
const VIRTIO_BUS: &str = "virtio-bus";

fn main() -> Result<(), io::Error> {
    let manifest_dir = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let repo_root = manifest_dir.join("..");
    let out_dir = PathBuf::from(env_var("OUT_DIR")?);
    let target_arch = env_var("CARGO_CFG_TARGET_ARCH")?;

    let (board_name, arch) = select_board(&target_arch)?;

    let board_dir = repo_root.join("devices").join(board_name);
    let device_toml = board_dir.join("device.toml");
    println!("cargo:rerun-if-changed={}", device_toml.display());
    let device_content = fs::read_to_string(&device_toml)?;
    let device_meta = metadata::parse_device(&device_content)
        .map_err(|error| schema_error(&device_toml, error))?;

    let kernel_phys_base =
        select_kernel_phys_base(&target_arch, board_name, device_meta.kernel_load_address)?;
    let linker_template = repo_root
        .join("framework")
        .join("linker")
        .join(format!("{arch}.ld"));
    println!("cargo:rerun-if-changed={}", linker_template.display());
    let linker_script = generate_linker_script(&linker_template, &out_dir, arch, kernel_phys_base)?;
    println!("cargo:rustc-link-arg=-T{}", linker_script.display());
    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("scripts").join("kernel-linker.sh").display()
    );

    let dts_path = board_dir.join(&device_meta.devicetree);
    println!("cargo:rerun-if-changed={}", dts_path.display());

    let dtb_path = out_dir.join("board.dtb");
    let output = Command::new("dtc")
        .arg("-I")
        .arg("dts")
        .arg("-O")
        .arg("dtb")
        .arg("-o")
        .arg(&dtb_path)
        .arg(&dts_path)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "dtc failed for {}: {}",
            dts_path.display(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    let dtb = fs::read(&dtb_path)?;
    let mut fdt = Fdt::empty();
    fdt.parse_into(&dtb).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid devicetree: {error}"),
        )
    })?;

    let drivers = load_drivers(&repo_root)?;

    for name in &device_meta.disabled_drivers {
        if !drivers.iter().any(|driver| &driver.name == name) {
            return Err(invalid_data(format!(
                "device.toml disabled_drivers names unknown driver '{name}'"
            )));
        }
    }

    for (compatible, target) in &device_meta.overrides {
        if !drivers.iter().any(|driver| &driver.name == target) {
            return Err(invalid_data(format!(
                "override for compatible '{compatible}' names unknown driver '{target}'"
            )));
        }
    }

    for driver in &drivers {
        if !matches!(
            driver.class.as_str(),
            "serial" | "irq" | "watchdog" | "block"
        ) {
            return Err(invalid_data(format!(
                "driver '{}' has unsupported class '{}'",
                driver.name, driver.class
            )));
        }
    }

    let active: Vec<&Driver> = drivers
        .iter()
        .filter(|driver| {
            !device_meta
                .disabled_drivers
                .iter()
                .any(|name| name == &driver.name)
        })
        .collect();

    let has_virtio = tree_matches(&fdt, &[VIRTIO_COMPATIBLE.to_owned()]);
    let mut feature_enabled: Vec<&Driver> = Vec::new();
    for driver in &active {
        let enabled = driver_feature_env(&driver.name)
            .map(|feature_env| env::var_os(feature_env).is_some())
            .unwrap_or(false);
        if enabled {
            feature_enabled.push(*driver);
        } else if tree_matches(&fdt, &driver.compatibles)
            || (has_virtio && !driver.virtio_devices.is_empty())
        {
            return Err(invalid_data(format!(
                "driver '{}' matches the {board_name} devicetree but its feature is not enabled; build with --features {board_name}",
                driver.name
            )));
        }
    }

    let mut bindings = BTreeMap::new();
    for driver in &feature_enabled {
        for compatible in &driver.compatibles {
            if let Some(existing) = bindings.get(compatible) {
                return Err(invalid_data(format!(
                    "compatible '{compatible}' is claimed by both '{existing}' and '{}'",
                    driver.name
                )));
            }
            bindings.insert(compatible.clone(), driver.name.clone());
        }
    }

    for (compatible, target) in &device_meta.overrides {
        let target_active = active.iter().find(|driver| &driver.name == target);
        let target_enabled = feature_enabled.iter().any(|driver| &driver.name == target);
        if target_enabled {
            bindings.insert(compatible.clone(), target.clone());
        } else if target_active.is_some() {
            return Err(invalid_data(format!(
                "override for compatible '{compatible}' selects driver '{target}' whose feature is not enabled; build with --features {board_name}"
            )));
        } else {
            bindings.remove(compatible);
        }
    }

    // The devicetree only names the slots. What sits in one shows when the kernel looks.
    let mut virtio = BTreeMap::new();
    for driver in &feature_enabled {
        for device in &driver.virtio_devices {
            if let Some(existing) = virtio.insert(*device, driver.name.clone()) {
                return Err(invalid_data(format!(
                    "virtio device {device} is claimed by both '{existing}' and '{}'",
                    driver.name
                )));
            }
        }
    }
    if has_virtio && !virtio.is_empty() {
        bindings.insert(VIRTIO_COMPATIBLE.to_owned(), VIRTIO_BUS.to_owned());
    } else {
        virtio.clear();
    }

    let resolved_drivers: BTreeSet<String> =
        bindings.values().chain(virtio.values()).cloned().collect();

    let has_match = fdt.nodes().any(|node| {
        node.compatibles()
            .any(|compatible| bindings.contains_key(compatible))
    });
    if !has_match {
        return Err(invalid_data(format!(
            "no enabled driver matches the {board_name} devicetree"
        )));
    }

    for (role, path) in &device_meta.required {
        let node = fdt.find_by_path(path).ok_or_else(|| {
            invalid_data(format!(
                "required device role '{role}' path '{path}' is not in the devicetree"
            ))
        })?;
        if !is_bound(&node, &bindings) {
            return Err(invalid_data(format!(
                "required device role '{role}' path '{path}' is not bound to an enabled driver"
            )));
        }
    }

    let required_paths: BTreeSet<String> = device_meta.required.values().cloned().collect();
    let probe_order = probe_order(&fdt, &bindings)?;

    let mut unused_drivers = BTreeSet::new();
    for driver in &drivers {
        if let Some(feature_env) = driver_feature_env(&driver.name) {
            if env::var_os(feature_env).is_some() && !resolved_drivers.contains(&driver.name) {
                unused_drivers.insert(driver.name.clone());
            }
        }
    }

    let reserved_memory = collect_reserved_memory(&fdt);
    let ramoops = ramoops_from_metadata(device_meta.ramoops.as_ref())?
        .or_else(|| RamoopsRegion::from_fdt(&fdt));
    let prefer_firmware_dtb = prefer_firmware_dtb(&fdt);
    let auto_reboot_seconds = resolve_auto_reboot_seconds(device_meta.auto_reboot_seconds)?;
    let probe_pmsg = if board_name == "galaxy-a30s"
        && (env::var_os("CARGO_FEATURE_A30S_PROBE").is_some()
            || env::var_os("CARGO_FEATURE_SELFTEST").is_some()
            || env::var_os("CARGO_FEATURE_CONSOLE_SHELL").is_some())
    {
        String::from(
            "Some(framework::pstore::RamoopsRegion { base: 0x92404000, len: 0x4000, record_size: 0x4000, console_size: 0 })",
        )
    } else {
        String::from("None")
    };

    let classes: BTreeMap<String, String> = drivers
        .iter()
        .map(|driver| (driver.name.clone(), driver.class.clone()))
        .collect();
    let path = out_dir.join("board.rs");
    let generated = generate_board(
        &bindings,
        &virtio,
        &classes,
        &probe_order,
        &required_paths,
        &unused_drivers,
        &reserved_memory,
        ramoops,
        prefer_firmware_dtb,
        &probe_pmsg,
        auto_reboot_seconds,
    );
    fs::write(path, generated)?;

    let programs = build_userspace(&repo_root, &out_dir, &target_arch)?;
    let initramfs = build_initramfs(&programs, &out_dir)?;
    let mut images_source = format!(
        "#[allow(dead_code)]\npub static INITRAMFS_IMAGE: &[u8] = include_bytes!({initramfs:?});\n"
    );
    // The selftest starts these without the archive.
    for (constant, name) in [("INIT_IMAGE", "init"), ("CHILD_IMAGE", "child")] {
        let image = programs
            .get(name)
            .ok_or_else(|| invalid_data(format!("no program '{name}' in framework/userspace")))?;
        images_source.push_str(&format!(
            "pub static {constant}: &[u8] = include_bytes!({image:?});\n"
        ));
    }
    fs::write(out_dir.join("user_images.rs"), images_source)?;

    Ok(())
}

/// Builds the programs, which are the folders in `framework/userspace/` with a
/// `src/main.rs`. Returns the file of each by its name.
fn build_userspace(
    repo_root: &Path,
    out_dir: &Path,
    target_arch: &str,
) -> Result<BTreeMap<String, PathBuf>, io::Error> {
    let user_dir = repo_root.join("framework").join("userspace");
    let runtime_source = user_dir.join("runtime").join("src").join("lib.rs");
    let linker_script = user_dir.join("linker.ld");
    let framework_source = repo_root.join("framework").join("src");
    let idl = repo_root.join("idl").join("generated");
    // The runtime contains these files as modules.
    for path in [
        &user_dir,
        &framework_source.join("user_abi.rs"),
        &framework_source.join("font.rs"),
        &idl.join("spellx_ipc.rs"),
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let target = match target_arch {
        "aarch64" => "aarch64-unknown-none",
        "riscv64" => "riscv64gc-unknown-none-elf",
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported userspace target architecture: {other}"),
            ));
        }
    };
    let built = out_dir.join("userspace");
    fs::create_dir_all(&built)?;
    let runtime_rlib = built.join("libspx_runtime.rlib");
    let runtime_output = Command::new(&rustc)
        .arg("--crate-name")
        .arg("runtime")
        .arg("--crate-type")
        .arg("rlib")
        .arg("--edition=2021")
        .arg("--target")
        .arg(target)
        .arg("-C")
        .arg("opt-level=2")
        .arg("-C")
        .arg("debuginfo=0")
        .arg("-C")
        .arg("panic=abort")
        .arg("-o")
        .arg(&runtime_rlib)
        .arg(&runtime_source)
        .output()?;
    if !runtime_output.status.success() {
        return Err(io::Error::other(format!(
            "userspace runtime build failed: {}",
            String::from_utf8_lossy(&runtime_output.stderr)
        )));
    }
    let mut programs = BTreeMap::new();
    for entry in fs::read_dir(&user_dir)? {
        let entry = entry?;
        let source = entry.path().join("src").join("main.rs");
        if !source.is_file() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| invalid_data(format!("program name {name:?} is not UTF-8")))?;
        let elf = built.join(format!("{name}.elf"));
        build_user_binary(
            &rustc,
            target,
            &runtime_rlib,
            &built,
            &linker_script,
            &name,
            &source,
            &elf,
        )?;
        programs.insert(name, elf);
    }
    Ok(programs)
}

fn build_initramfs(
    programs: &BTreeMap<String, PathBuf>,
    out_dir: &Path,
) -> Result<PathBuf, io::Error> {
    let archive_path = match env::var_os("SPELLX_INITRAMFS_OUT") {
        Some(path) => PathBuf::from(path),
        None => out_dir
            .join("..")
            .join("..")
            .join("..")
            .join("..")
            .join("initramfs.cpio"),
    };
    println!("cargo:rerun-if-env-changed=SPELLX_INITRAMFS_OUT");
    if let Some(parent) = archive_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut archive = Vec::new();
    let mut inode = 1u32;
    for (name, path) in programs {
        let data = fs::read(path)?;
        append_newc_entry(&mut archive, name, &data, inode)?;
        inode = inode.saturating_add(1);
    }
    if env::var_os("CARGO_FEATURE_SELFTEST").is_some() {
        append_newc_entry(&mut archive, "data", &selftest_data(), inode)?;
        inode = inode.saturating_add(1);
    }
    append_newc_entry(&mut archive, "TRAILER!!!", &[], inode)?;
    fs::write(&archive_path, &archive)?;
    Ok(archive_path)
}

/// The tests of disks and file systems read the archive back, and it has to be large enough
/// for all CPUs to work on it at once. One half of each block repeats, so LZ4 finds some work.
fn selftest_data() -> Vec<u8> {
    let mut state = 1u32;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state.to_le_bytes()
    };
    let mut data = Vec::new();
    while data.len() < 2 << 20 {
        let noise: Vec<u8> = (0..512).flat_map(|_| random()).collect();
        data.extend_from_slice(&noise);
        data.extend(random().repeat(512));
    }
    data
}

fn append_newc_entry(
    archive: &mut Vec<u8>,
    name: &str,
    data: &[u8],
    inode: u32,
) -> Result<(), io::Error> {
    let file_size = u32::try_from(data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "initramfs file too large"))?;
    let name_size = u32::try_from(name.len().saturating_add(1))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "initramfs name too large"))?;
    archive.extend_from_slice(b"070701");
    for value in [
        inode, 0o100755, 0, 0, 1, 0, file_size, 0, 0, 0, 0, name_size, 0,
    ] {
        let text = format!("{value:08x}");
        archive.extend_from_slice(text.as_bytes());
    }
    archive.extend_from_slice(name.as_bytes());
    archive.push(0);
    while !archive.len().is_multiple_of(4) {
        archive.push(0);
    }
    archive.extend_from_slice(data);
    while !archive.len().is_multiple_of(4) {
        archive.push(0);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_user_binary(
    rustc: &std::ffi::OsStr,
    target: &str,
    runtime_rlib: &Path,
    built: &Path,
    linker_script: &Path,
    name: &str,
    source: &Path,
    output: &Path,
) -> Result<(), io::Error> {
    let linker_arg = format!("-T{}", linker_script.display());
    let extern_arg = format!("runtime={}", runtime_rlib.display());
    let dependency_arg = format!("dependency={}", built.display());
    let result = Command::new(rustc)
        .arg("--crate-name")
        .arg(name)
        .arg("--crate-type")
        .arg("bin")
        .arg("--edition=2021")
        .arg("--target")
        .arg(target)
        .arg("-C")
        .arg("opt-level=2")
        .arg("-C")
        .arg("debuginfo=0")
        // The core library brings its own, more than all the code of a small program.
        .arg("-C")
        .arg("strip=symbols")
        .arg("-C")
        .arg("panic=abort")
        .arg("-C")
        .arg(format!("link-arg={linker_arg}"))
        .arg("-C")
        .arg("link-arg=--build-id=none")
        .arg("-C")
        .arg("link-arg=-zmax-page-size=0x1000")
        .arg("--extern")
        .arg(extern_arg)
        .arg("-L")
        .arg(dependency_arg)
        .arg("-o")
        .arg(output)
        .arg(source)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "userspace {name} build failed: {}",
            String::from_utf8_lossy(&result.stderr)
        )));
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Driver {
    name: String,
    class: String,
    compatibles: Vec<String>,
    virtio_devices: Vec<u32>,
}

fn select_board(target_arch: &str) -> Result<(&'static str, &'static str), io::Error> {
    match target_arch {
        "aarch64" => {
            let boards = [
                ("qemu-virt-aarch64", "CARGO_FEATURE_QEMU_VIRT_AARCH64"),
                (
                    "qemu-virt-aarch64-gic-v2",
                    "CARGO_FEATURE_QEMU_VIRT_AARCH64_GIC_V2",
                ),
                ("galaxy-a30s", "CARGO_FEATURE_GALAXY_A30S"),
            ];
            let names = boards.map(|(name, _)| name).join(", ");
            let mut chosen = boards
                .iter()
                .filter(|(_, feature)| env::var_os(feature).is_some());
            match (chosen.next(), chosen.next()) {
                (Some((name, _)), None) => Ok((name, "aarch64")),
                (None, _) => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "no board is enabled for aarch64: build with --features and one of {names}"
                    ),
                )),
                (Some(_), Some(_)) => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("several aarch64 boards are enabled: choose one of {names}"),
                )),
            }
        }
        "riscv64" => {
            if env::var_os("CARGO_FEATURE_QEMU_VIRT_RISCV64").is_some() {
                Ok(("qemu-virt-riscv64", "riscv64"))
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "board feature is not enabled for riscv64: build with --features qemu-virt-riscv64",
                ))
            }
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported target architecture: {other}"),
        )),
    }
}

const DEFAULT_AUTO_REBOOT_SECONDS: u64 = 5;
const AUTO_REBOOT_SECONDS_ENV: &str = "SPELLX_AUTO_REBOOT_SECONDS";

fn resolve_auto_reboot_seconds(declared: Option<u64>) -> Result<u64, io::Error> {
    println!("cargo:rerun-if-env-changed={AUTO_REBOOT_SECONDS_ENV}");
    if let Some(raw) = env::var_os(AUTO_REBOOT_SECONDS_ENV) {
        let raw = raw.to_string_lossy();
        let value = raw.parse::<u64>().map_err(|_| {
            invalid_data(format!(
                "{AUTO_REBOOT_SECONDS_ENV} must be a positive integer, got '{raw}'"
            ))
        })?;
        if value == 0 {
            return Err(invalid_data(format!(
                "{AUTO_REBOOT_SECONDS_ENV} must be greater than zero"
            )));
        }
        return Ok(value);
    }
    Ok(declared.unwrap_or(DEFAULT_AUTO_REBOOT_SECONDS))
}

fn select_kernel_phys_base(
    target_arch: &str,
    board_name: &str,
    declared: Option<u64>,
) -> Result<Option<u64>, io::Error> {
    if target_arch != "aarch64" {
        return Ok(None);
    }
    let base = match declared {
        Some(value) => value,
        None if board_name.starts_with("qemu-virt-aarch64") => 0x4000_0000,
        None => {
            return Err(invalid_data(format!(
                "device.toml for {board_name} is missing kernel_load_address"
            )));
        }
    };
    if base == 0 || base % 0x1000 != 0 {
        return Err(invalid_data(format!(
            "kernel_load_address 0x{base:x} for {board_name} must be page aligned"
        )));
    }
    Ok(Some(base))
}

fn generate_linker_script(
    template: &Path,
    out_dir: &Path,
    arch: &str,
    phys_base: Option<u64>,
) -> Result<PathBuf, io::Error> {
    let content = fs::read_to_string(template)?;
    let generated = if arch == "aarch64" {
        let base =
            phys_base.ok_or_else(|| invalid_data(String::from("missing kernel load base")))?;
        let marker = "KERNEL_PHYS_BASE = 0x40000000;";
        if !content.contains(marker) {
            return Err(invalid_data(format!(
                "linker template {} does not define the default KERNEL_PHYS_BASE",
                template.display()
            )));
        }
        content.replacen(marker, &format!("KERNEL_PHYS_BASE = 0x{base:x};"), 1)
    } else {
        content
    };
    let path = out_dir.join(format!("linker-{arch}.ld"));
    fs::write(&path, generated)?;
    Ok(path)
}

fn ramoops_from_metadata(
    metadata: Option<&metadata::RamoopsMetadata>,
) -> Result<Option<RamoopsRegion>, io::Error> {
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let base = usize::try_from(metadata.address)
        .map_err(|_| invalid_data(String::from("ramoops address exceeds address space")))?;
    let len = usize::try_from(metadata.size)
        .map_err(|_| invalid_data(String::from("ramoops size exceeds address space")))?;
    let record_size = usize::try_from(metadata.record_size)
        .map_err(|_| invalid_data(String::from("ramoops record_size exceeds address space")))?;
    let console_size = usize::try_from(metadata.console_size)
        .map_err(|_| invalid_data(String::from("ramoops console_size exceeds address space")))?;
    Ok(Some(RamoopsRegion::new(
        base,
        len,
        record_size,
        console_size,
    )))
}

fn prefer_firmware_dtb(fdt: &Fdt<'_>) -> bool {
    let source = fdt
        .find_by_path("/chosen")
        .and_then(|chosen| chosen.property("spellx,boot-source"));
    match source {
        Some(value) => {
            let end = value
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(value.len());
            !matches!(
                std::str::from_utf8(value.get(..end).unwrap_or(&[])),
                Ok("embedded")
            )
        }
        None => true,
    }
}

fn schema_error(path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid schema in {}: {error}", path.display()),
    )
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn driver_feature_env(name: &str) -> Option<&'static str> {
    match name {
        "pl011" => Some("CARGO_FEATURE_DRIVER_PL011"),
        "ns16550" => Some("CARGO_FEATURE_DRIVER_NS16550"),
        "gic-v2" => Some("CARGO_FEATURE_DRIVER_GIC_V2"),
        "gic-v3" => Some("CARGO_FEATURE_DRIVER_GIC_V3"),
        "plic" => Some("CARGO_FEATURE_DRIVER_PLIC"),
        "s3c2410-wdt" => Some("CARGO_FEATURE_DRIVER_S3C2410"),
        "virtio-blk" => Some("CARGO_FEATURE_DRIVER_VIRTIO_BLK"),
        _ => None,
    }
}

fn sorted_dir(path: &Path) -> Result<Vec<PathBuf>, io::Error> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        entries.push(entry?.path());
    }
    entries.sort();
    Ok(entries)
}

fn load_drivers(repo_root: &Path) -> Result<Vec<Driver>, io::Error> {
    let drivers_root = repo_root.join("drivers");
    let mut drivers = Vec::new();

    for class_dir in sorted_dir(&drivers_root)? {
        if !class_dir.is_dir() {
            continue;
        }
        for driver_dir in sorted_dir(&class_dir)? {
            if !driver_dir.is_dir() {
                continue;
            }
            let toml_path = driver_dir.join("driver.toml");
            if !toml_path.is_file() {
                continue;
            }
            println!("cargo:rerun-if-changed={}", toml_path.display());
            let content = fs::read_to_string(&toml_path)?;
            let meta = metadata::parse_driver(&content)
                .map_err(|error| schema_error(&toml_path, error))?;
            let mut compatibles = Vec::new();
            let mut virtio_devices = Vec::new();
            for entry in &meta.matches {
                match entry {
                    metadata::Match::Compatible(compatible) => {
                        compatibles.push(compatible.clone());
                    }
                    metadata::Match::Virtio(device) => virtio_devices.push(*device),
                    // USB and PCI have no bus core yet. The metadata parser still
                    // validates these entries.
                    metadata::Match::Bus { .. } => {}
                }
            }
            drivers.push(Driver {
                name: meta.name,
                class: meta.class,
                compatibles,
                virtio_devices,
            });
        }
    }

    drivers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(drivers)
}

fn probe_order(
    fdt: &Fdt<'_>,
    resolved: &BTreeMap<String, String>,
) -> Result<Vec<String>, io::Error> {
    let nodes: Vec<Node<'_>> = fdt.nodes().collect();
    let mut by_index: HashMap<usize, Node<'_>> = HashMap::new();
    let mut indegree: HashMap<usize, usize> = HashMap::new();
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();

    for node in &nodes {
        by_index.insert(node.index(), *node);
        indegree.insert(node.index(), 0);
    }

    for node in &nodes {
        let mut dependencies = Vec::new();
        if let Some(phandle) = node.u32_property("interrupt-parent") {
            push_phandle_dependency(fdt, phandle, &mut dependencies);
        }
        collect_cell_dependencies(fdt, node, "clocks", "#clock-cells", &mut dependencies);
        collect_cell_dependencies(
            fdt,
            node,
            "power-domains",
            "#power-domain-cells",
            &mut dependencies,
        );
        collect_cell_dependencies(fdt, node, "resets", "#reset-cells", &mut dependencies);

        for dependency in dependencies {
            if dependency == node.index() {
                return Err(cycle_error());
            }
            if let Some(count) = indegree.get_mut(&node.index()) {
                *count += 1;
            }
            dependents.entry(dependency).or_default().push(node.index());
        }
    }

    let mut queue = VecDeque::new();
    for node in &nodes {
        if indegree.get(&node.index()) == Some(&0) {
            queue.push_back(node.index());
        }
    }

    let mut ordered = Vec::new();
    while let Some(index) = queue.pop_front() {
        ordered.push(index);
        if let Some(consumers) = dependents.get(&index) {
            for consumer in consumers {
                if let Some(count) = indegree.get_mut(consumer) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        queue.push_back(*consumer);
                    }
                }
            }
        }
    }

    if ordered.len() != nodes.len() {
        return Err(cycle_error());
    }

    let mut paths = Vec::new();
    for index in ordered {
        let node = match by_index.get(&index) {
            Some(node) => *node,
            None => continue,
        };
        if is_bound(&node, resolved) {
            paths.push(node_path(fdt, node));
        }
    }
    Ok(paths)
}

fn push_phandle_dependency(fdt: &Fdt<'_>, phandle: u32, dependencies: &mut Vec<usize>) {
    if phandle == 0 {
        return;
    }
    if let Some(target) = fdt.node_by_phandle(phandle) {
        dependencies.push(target.index());
    }
}

fn collect_cell_dependencies(
    fdt: &Fdt<'_>,
    node: &Node<'_>,
    property: &str,
    cells_property: &str,
    dependencies: &mut Vec<usize>,
) {
    let value = match node.property(property) {
        Some(value) => value,
        None => return,
    };
    let cells: Vec<u32> = value
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_be_bytes(*chunk))
        .collect();

    let mut position = 0usize;
    while let Some(phandle) = cells.get(position).copied() {
        position = position.saturating_add(1);
        if phandle == 0 {
            continue;
        }
        let target = match fdt.node_by_phandle(phandle) {
            Some(target) => target,
            None => continue,
        };
        dependencies.push(target.index());
        let arguments = target.u32_property(cells_property).unwrap_or(0);
        position = position.saturating_add(usize::try_from(arguments).unwrap_or(0));
    }
}

fn cycle_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "dependency cycle in devicetree")
}

fn env_var(name: &str) -> Result<String, io::Error> {
    env::var(name)
        .map_err(|error| io::Error::other(format!("missing environment variable {name}: {error}")))
}

fn is_bound(node: &Node<'_>, resolved: &BTreeMap<String, String>) -> bool {
    node.compatibles()
        .any(|compatible| resolved.contains_key(compatible))
}

fn tree_matches(fdt: &Fdt<'_>, compatibles: &[String]) -> bool {
    fdt.nodes().any(|node| {
        node.compatibles()
            .any(|compatible| compatibles.iter().any(|item| item == compatible))
    })
}

fn node_path(fdt: &Fdt<'_>, node: Node<'_>) -> String {
    let mut segments = Vec::new();
    let mut current = node;
    let mut depth = 0usize;

    while let Some(parent_index) = current.parent_index() {
        if depth > 1024 {
            break;
        }
        segments.push(current.name().to_owned());
        current = match fdt.node(parent_index) {
            Some(parent) => parent,
            None => break,
        };
        depth += 1;
    }

    segments.reverse();
    if segments.is_empty() {
        String::from("/")
    } else {
        format!("/{}", segments.join("/"))
    }
}

fn to_camel_case(name: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for character in name.chars() {
        if character == '_' || character == '-' {
            upper = true;
        } else if upper {
            for converted in character.to_uppercase() {
                out.push(converted);
            }
            upper = false;
        } else {
            out.push(character);
        }
    }
    out
}

fn crate_ident(name: &str) -> String {
    name.chars()
        .map(|character| if character == '-' { '_' } else { character })
        .collect()
}

fn collect_reserved_memory(fdt: &Fdt<'_>) -> Vec<MemoryRegion> {
    let mut regions = Vec::new();
    for node in fdt.nodes() {
        if !node
            .parent_name()
            .is_some_and(|name| name.starts_with("reserved-memory"))
        {
            continue;
        }
        for region in node.regions() {
            regions.push(MemoryRegion {
                base: region.base,
                len: region.len,
            });
        }
    }
    regions
}

// Each argument is a validated board-description section consumed by the
// generated board module.
#[allow(clippy::too_many_arguments)]
fn generate_board(
    compatibles: &BTreeMap<String, String>,
    virtio: &BTreeMap<u32, String>,
    classes: &BTreeMap<String, String>,
    probe_order: &[String],
    required_paths: &BTreeSet<String>,
    unused_drivers: &BTreeSet<String>,
    reserved_memory: &[MemoryRegion],
    ramoops: Option<RamoopsRegion>,
    prefer_firmware_dtb: bool,
    probe_pmsg: &str,
    auto_reboot_seconds: u64,
) -> String {
    let mut drivers: Vec<String> = Vec::new();
    for driver in compatibles.values().chain(virtio.values()) {
        if driver != VIRTIO_BUS && !drivers.contains(driver) {
            drivers.push(driver.clone());
        }
    }
    drivers.sort();

    let mut out = String::new();
    out.push_str("// SPDX-License-Identifier: GPL-2.0-only\n\n");
    out.push_str("#[allow(dead_code)]\n");
    out.push_str("pub static DEVICETREE: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/board.dtb\"));\n\n");
    out.push_str("#[allow(dead_code)]\n");
    out.push_str(&format!(
        "pub const AUTO_REBOOT_SECONDS: u64 = {auto_reboot_seconds};\n\n"
    ));

    out.push_str("pub static RESERVED_MEMORY: &[framework::MemoryRegion] = &[\n");
    for region in reserved_memory {
        out.push_str(&format!(
            "    framework::MemoryRegion {{ base: 0x{:x}, len: 0x{:x} }},\n",
            region.base, region.len
        ));
    }
    out.push_str("];\n\n");

    out.push_str("pub static DESCRIPTION: framework::boot::BoardDescription = framework::boot::BoardDescription {\n");
    out.push_str("    reserved_memory: RESERVED_MEMORY,\n");
    match ramoops {
        Some(region) => out.push_str(&format!(
            "    ramoops: Some(framework::pstore::RamoopsRegion {{ base: 0x{:x}, len: 0x{:x}, record_size: 0x{:x}, console_size: 0x{:x} }}),\n",
            region.base, region.len, region.record_size, region.console_size
        )),
        None => out.push_str("    ramoops: None,\n"),
    }
    out.push_str(&format!(
        "    prefer_firmware_dtb: {prefer_firmware_dtb},\n"
    ));
    out.push_str(&format!("    probe_pmsg: {probe_pmsg},\n"));
    out.push_str("};\n\n");

    for driver in unused_drivers {
        let krate = crate_ident(driver);
        out.push_str(&format!("#[allow(unused_imports)]\nuse ::{krate} as _;\n"));
    }
    if !unused_drivers.is_empty() {
        out.push('\n');
    }

    if drivers.is_empty() {
        out.push_str("pub enum Device {}\n\n");
        out.push_str("impl serial::Serial for Device {\n");
        out.push_str("    async fn write<'a>(\n");
        out.push_str("        &'a mut self,\n");
        out.push_str("        _bytes: &'a [u8],\n");
        out.push_str("    ) -> Result<(), serial::SerialError> {\n");
        out.push_str("        match *self {}\n");
        out.push_str("    }\n");
        out.push_str("    fn listen(&mut self) -> Result<framework::Irq, serial::SerialError> {\n");
        out.push_str("        match *self {}\n");
        out.push_str("    }\n");
        out.push_str(
            "    fn read_ready(&mut self, _bytes: &mut [u8]) -> Result<usize, serial::SerialError> {\n",
        );
        out.push_str("        match *self {}\n");
        out.push_str("    }\n");
        out.push_str("}\n\n");
    } else {
        out.push_str("// Exists only between the probe of a device and its place in the kernel.\n");
        out.push_str("#[allow(clippy::large_enum_variant)]\n");
        out.push_str("pub enum Device {\n");
        for driver in &drivers {
            let variant = to_camel_case(driver);
            let krate = crate_ident(driver);
            out.push_str(&format!("    {variant}({krate}::{variant}),\n"));
        }
        out.push_str("}\n\n");

        out.push_str("impl serial::Serial for Device {\n");
        out.push_str("    async fn write<'a>(\n");
        out.push_str("        &'a mut self,\n");
        out.push_str("        _bytes: &'a [u8],\n");
        out.push_str("    ) -> Result<(), serial::SerialError> {\n");
        out.push_str("        match self {\n");
        for driver in &drivers {
            let variant = to_camel_case(driver);
            let class = classes.get(driver).map(String::as_str).unwrap_or("");
            if class == "serial" {
                out.push_str(&format!(
                    "            Device::{variant}(driver) => serial::Serial::write(driver, _bytes).await,\n"
                ));
            } else {
                out.push_str(&format!(
                    "            Device::{variant}(_driver) => Err(serial::SerialError::Unsupported),\n"
                ));
            }
        }
        out.push_str("        }\n");
        out.push_str("    }\n");
        for (head, call) in [
            (
                "listen(&mut self) -> Result<framework::Irq",
                "listen(driver)",
            ),
            (
                "read_ready(&mut self, _bytes: &mut [u8]) -> Result<usize",
                "read_ready(driver, _bytes)",
            ),
        ] {
            out.push_str(&format!("    fn {head}, serial::SerialError> {{\n"));
            out.push_str("        match self {\n");
            for driver in &drivers {
                let variant = to_camel_case(driver);
                let class = classes.get(driver).map(String::as_str).unwrap_or("");
                if class == "serial" {
                    out.push_str(&format!(
                        "            Device::{variant}(driver) => serial::Serial::{call},\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "            Device::{variant}(_driver) => Err(serial::SerialError::Unsupported),\n"
                    ));
                }
            }
            out.push_str("        }\n");
            out.push_str("    }\n");
        }
        out.push_str("}\n\n");

        for driver in drivers
            .iter()
            .filter(|driver| compatibles.values().any(|bound| bound == *driver))
        {
            let variant = to_camel_case(driver);
            let krate = crate_ident(driver);
            out.push_str(&format!(
                "fn probe_{}(resources: framework::Resources) -> Result<Device, framework::DriverError> {{\n",
                krate
            ));
            out.push_str(&format!(
                "    {krate}::{variant}::probe(resources).map(Device::{variant})\n"
            ));
            out.push_str("}\n\n");
        }
    }

    if !virtio.is_empty() {
        out.push_str("fn probe_virtio_bus(resources: framework::Resources) -> Result<Device, framework::DriverError> {\n");
        out.push_str("    let device = virtio::Device::open(resources)?;\n");
        out.push_str("    match device.id() {\n");
        for (device, driver) in virtio {
            let variant = to_camel_case(driver);
            let krate = crate_ident(driver);
            out.push_str(&format!(
                "        {device} => {krate}::{variant}::probe(device).map(Device::{variant}),\n"
            ));
        }
        out.push_str("        id => Err(framework::DriverError::UnknownDevice(id)),\n");
        out.push_str("    }\n}\n\n");
    }

    out.push_str("static DRIVER_TABLE: &[framework::probe::DriverEntry<Device>] = &[\n");
    for (compatible, driver) in compatibles {
        let krate = crate_ident(driver);
        out.push_str(&format!(
            "    framework::probe::DriverEntry {{\n        compatible: \"{compatible}\",\n        probe: probe_{krate},\n    }},\n"
        ));
    }
    out.push_str("];\n\n");

    out.push_str("static PROBE_ORDER: &[framework::probe::ProbeOrder] = &[\n");
    for path in probe_order {
        let required = required_paths.contains(path);
        out.push_str(&format!(
            "    framework::probe::ProbeOrder {{ path: \"{path}\", required: {required} }},\n"
        ));
    }
    out.push_str("];\n\n");

    out.push_str(
        "pub struct Board {\n    pub serial: Option<Device>,\n    pub watchdog: Option<Device>,\n",
    );
    // The boot probe of a phone looks at no disk.
    out.push_str("    #[allow(dead_code)]\n    pub disks: alloc::vec::Vec<block::Disk>,\n}\n\n");
    out.push_str("pub fn probe(\n");
    out.push_str("    dtb: &[u8],\n");
    out.push_str(") -> (Board, Option<framework::probe::RequiredDeviceFailure>) {\n");
    out.push_str(
        "    let mut board = Board {\n        serial: None,\n        watchdog: None,\n        disks: alloc::vec::Vec::new(),\n    };\n",
    );
    out.push_str("    let failure = framework::probe::run(\n");
    out.push_str("        dtb,\n");
    out.push_str("        PROBE_ORDER,\n");
    out.push_str("        DRIVER_TABLE,\n");
    out.push_str("        &mut |device| {\n");
    out.push_str("            match device {\n");
    for driver in &drivers {
        let variant = to_camel_case(driver);
        let class = classes.get(driver).map(String::as_str).unwrap_or("");
        if class == "serial" {
            out.push_str(&format!(
                "                Device::{variant}(driver) => {{\n                    if board.serial.is_none() {{\n                        board.serial = Some(Device::{variant}(driver));\n                    }}\n                }}\n"
            ));
        } else if class == "irq" {
            out.push_str(&format!(
                "                Device::{variant}(driver) => framework::irq::install_controller(driver),\n"
            ));
        } else if class == "watchdog" {
            out.push_str(&format!(
                "                Device::{variant}(driver) => {{\n                    if board.watchdog.is_none() {{\n                        board.watchdog = Some(Device::{variant}(driver));\n                    }}\n                }}\n"
            ));
        } else if class == "block" {
            // `Disk::new` refuses a device that describes itself in a way that makes no
            // sense.
            out.push_str(&format!(
                "                Device::{variant}(driver) => {{\n                    match block::Disk::new(alloc::boxed::Box::new(driver)) {{\n                        Some(disk) => board.disks.push(disk),\n                        None => framework::error!(\"disk\", \"{driver}: impossible geometry\"),\n                    }}\n                }}\n"
            ));
        } else {
            out.push_str(&format!(
                "                Device::{variant}(_driver) => {{}}\n"
            ));
        }
    }
    out.push_str("            }\n");
    out.push_str("        },\n");
    out.push_str("    );\n");
    out.push_str("    (board, failure)\n");
    out.push_str("}\n");

    out
}

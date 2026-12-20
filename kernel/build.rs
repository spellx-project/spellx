// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use framework::fdt::{Fdt, Node};

fn main() -> Result<(), io::Error> {
    let manifest_dir = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let repo_root = manifest_dir.join("..");
    let out_dir = PathBuf::from(env_var("OUT_DIR")?);
    let target_arch = env_var("CARGO_CFG_TARGET_ARCH")?;

    let (board_name, arch) = match target_arch.as_str() {
        "aarch64" => ("qemu-virt-aarch64", "aarch64"),
        "riscv64" => ("qemu-virt-riscv64", "riscv64"),
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported target architecture: {other}"),
            ));
        }
    };

    let linker_script = repo_root
        .join("framework")
        .join("linker")
        .join(format!("{arch}.ld"));
    println!("cargo:rerun-if-changed={}", linker_script.display());
    println!("cargo:rustc-link-arg=-T{}", linker_script.display());

    let board_dir = repo_root.join("devices").join(board_name);
    let device_toml = board_dir.join("device.toml");
    println!("cargo:rerun-if-changed={}", device_toml.display());
    let device_meta = parse_metadata(&device_toml)?;

    let dts_name = device_meta
        .values
        .get("devicetree")
        .cloned()
        .unwrap_or_else(|| String::from("devicetree.dts"));
    let dts_path = board_dir.join(dts_name);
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
    let fdt = Fdt::parse(&dtb)
        .map_err(|error| io::Error::other(format!("invalid devicetree: {error}")))?;

    let drivers = load_drivers(&repo_root)?;
    let disabled = device_meta
        .arrays
        .get("disabled_drivers")
        .cloned()
        .unwrap_or_default();

    let enabled_drivers = enabled_drivers(&drivers, &disabled);
    let compatibles = resolve_compatibles(&drivers, &enabled_drivers, &device_meta.overrides)?;
    let probe_order = probe_order(&fdt, &compatibles)?;

    let path = out_dir.join("board.rs");
    let generated = generate_board(&compatibles, &probe_order);
    fs::write(path, generated)?;

    Ok(())
}

#[derive(Clone, Debug, Default)]
struct ParsedFile {
    values: BTreeMap<String, String>,
    arrays: BTreeMap<String, Vec<String>>,
    overrides: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Top,
    Overrides,
    Ignored,
}

#[derive(Clone, Debug)]
struct Driver {
    name: String,
    class: String,
    compatibles: Vec<String>,
}

fn parse_metadata(path: &Path) -> Result<ParsedFile, io::Error> {
    let content = fs::read_to_string(path)?;
    let mut parsed = ParsedFile::default();
    let mut section = Section::Top;
    let mut pending = String::new();

    for raw in content.lines() {
        let cleaned = strip_comment(raw);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() && pending.trim().is_empty() {
            continue;
        }
        if !pending.is_empty() && !trimmed.is_empty() {
            pending.push(' ');
        }
        if !trimmed.is_empty() {
            pending.push_str(trimmed);
        }
        if bracket_balance(&pending) > 0 {
            continue;
        }
        let logical = pending.trim().to_owned();
        pending.clear();
        if !logical.is_empty() {
            process_line(&logical, &mut section, &mut parsed);
        }
    }

    if !pending.trim().is_empty() {
        let logical = pending.trim().to_owned();
        process_line(&logical, &mut section, &mut parsed);
    }

    Ok(parsed)
}

fn process_line(line: &str, section: &mut Section, parsed: &mut ParsedFile) {
    if line.starts_with("[[") && line.ends_with("]]") {
        *section = Section::Ignored;
        return;
    }
    if line.starts_with('[') && line.ends_with(']') {
        let inner = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or("")
            .trim();
        *section = if inner == "overrides" {
            Section::Overrides
        } else {
            Section::Ignored
        };
        return;
    }

    let (raw_key, raw_value) = match line.split_once('=') {
        Some(parts) => parts,
        None => return,
    };
    let key = parse_scalar(raw_key);
    let value = raw_value.trim();

    match *section {
        Section::Top => {
            if value.starts_with('[') {
                parsed.arrays.insert(key, parse_string_array(value));
            } else {
                parsed.values.insert(key, parse_scalar(value));
            }
        }
        Section::Overrides => {
            parsed.overrides.insert(key, parse_scalar(value));
        }
        Section::Ignored => {}
    }
}

fn strip_comment(line: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for character in line.chars() {
        if escaped {
            out.push(character);
            escaped = false;
            continue;
        }
        if in_string {
            if character == '\\' {
                escaped = true;
                out.push(character);
                continue;
            }
            if character == '"' {
                in_string = false;
            }
            out.push(character);
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                out.push(character);
            }
            '#' => break,
            _ => out.push(character),
        }
    }
    out
}

fn bracket_balance(text: &str) -> i32 {
    let mut balance = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for character in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '[' => balance += 1,
            ']' => balance -= 1,
            _ => {}
        }
    }
    balance
}

fn parse_scalar(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed)
        .to_owned()
}

fn parse_string_array(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut has_content = false;

    for character in inner.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            has_content = true;
            continue;
        }
        if in_string {
            if character == '\\' {
                escaped = true;
                continue;
            }
            if character == '"' {
                in_string = false;
                continue;
            }
            current.push(character);
            has_content = true;
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                has_content = true;
            }
            ',' => {
                if has_content {
                    items.push(current.trim().to_owned());
                    current.clear();
                    has_content = false;
                }
            }
            c if c.is_whitespace() => {}
            c => {
                current.push(c);
                has_content = true;
            }
        }
    }

    let tail = current.trim();
    if has_content && !tail.is_empty() {
        items.push(tail.to_owned());
    }
    items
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
            let meta = parse_metadata(&toml_path)?;
            let name = match meta.values.get("name") {
                Some(name) => name.clone(),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("missing name in {}", toml_path.display()),
                    ));
                }
            };
            let class = meta.values.get("class").cloned().unwrap_or_default();
            let compatibles = meta.arrays.get("compatibles").cloned().unwrap_or_default();
            drivers.push(Driver {
                name,
                class,
                compatibles,
            });
        }
    }

    drivers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(drivers)
}

fn enabled_drivers(drivers: &[Driver], disabled: &[String]) -> Vec<Driver> {
    drivers
        .iter()
        .filter(|driver| driver.class == "serial" && !disabled.contains(&driver.name))
        .cloned()
        .collect()
}

fn resolve_compatibles(
    all_drivers: &[Driver],
    enabled: &[Driver],
    overrides: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, io::Error> {
    let mut resolved = BTreeMap::new();
    for driver in enabled {
        for compatible in &driver.compatibles {
            resolved
                .entry(compatible.clone())
                .or_insert_with(|| driver.name.clone());
        }
    }

    for (compatible, target) in overrides {
        let driver = match all_drivers.iter().find(|driver| &driver.name == target) {
            Some(driver) => driver,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "override for compatible '{compatible}' names unknown driver '{target}'"
                    ),
                ));
            }
        };
        let is_enabled = enabled.iter().any(|item| item.name == driver.name);
        if is_enabled {
            resolved.insert(compatible.clone(), driver.name.clone());
        } else {
            resolved.remove(compatible);
        }
    }

    Ok(resolved)
}

fn probe_order(
    fdt: &Fdt<'_>,
    resolved: &BTreeMap<String, String>,
) -> Result<Vec<String>, io::Error> {
    let nodes = fdt.nodes();
    let mut by_index: HashMap<usize, Node<'_>> = HashMap::new();
    let mut indegree: HashMap<usize, usize> = HashMap::new();
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();

    for node in nodes {
        by_index.insert(node.index(), *node);
        indegree.insert(node.index(), 0);
    }

    for node in nodes {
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
    for node in nodes {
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

fn generate_board(compatibles: &BTreeMap<String, String>, probe_order: &[String]) -> String {
    let mut drivers: Vec<String> = Vec::new();
    for driver in compatibles.values() {
        if !drivers.contains(driver) {
            drivers.push(driver.clone());
        }
    }
    drivers.sort();

    let mut out = String::new();
    out.push_str("// SPDX-License-Identifier: GPL-2.0-only\n\n");
    out.push_str("pub static DEVICETREE: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/board.dtb\"));\n\n");

    if drivers.is_empty() {
        out.push_str("pub enum Device {}\n\n");
        out.push_str("impl serial::Serial for Device {\n");
        out.push_str("    async fn write<'a>(\n");
        out.push_str("        &'a mut self,\n");
        out.push_str("        _bytes: &'a [u8],\n");
        out.push_str("    ) -> Result<(), serial::SerialError> {\n");
        out.push_str("        match *self {}\n");
        out.push_str("    }\n");
        out.push_str("}\n\n");
    } else {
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
        out.push_str("        bytes: &'a [u8],\n");
        out.push_str("    ) -> Result<(), serial::SerialError> {\n");
        out.push_str("        match self {\n");
        for driver in &drivers {
            let variant = to_camel_case(driver);
            out.push_str(&format!(
                "            Device::{variant}(driver) => serial::Serial::write(driver, bytes).await,\n"
            ));
        }
        out.push_str("        }\n");
        out.push_str("    }\n");
        out.push_str("}\n\n");

        for driver in &drivers {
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

    out.push_str("static DRIVER_TABLE: &[framework::probe::DriverEntry<Device>] = &[\n");
    for (compatible, driver) in compatibles {
        let krate = crate_ident(driver);
        out.push_str(&format!(
            "    framework::probe::DriverEntry {{\n        compatible: \"{compatible}\",\n        probe: probe_{krate},\n    }},\n"
        ));
    }
    out.push_str("];\n\n");

    out.push_str("static PROBE_ORDER: &[&str] = &[\n");
    for path in probe_order {
        out.push_str(&format!("    \"{path}\",\n"));
    }
    out.push_str("];\n\n");

    out.push_str("pub struct Board {\n    pub serial: Option<Device>,\n}\n\n");
    out.push_str("pub fn probe(dtb: &[u8], log: &mut framework::log::Buffer) -> Board {\n");
    out.push_str("    let mut board = Board { serial: None };\n");
    out.push_str("    framework::probe::run(\n");
    out.push_str("        dtb,\n");
    out.push_str("        PROBE_ORDER,\n");
    out.push_str("        DRIVER_TABLE,\n");
    out.push_str("        log,\n");
    out.push_str("        &mut |device| {\n");
    out.push_str("            if board.serial.is_none() {\n");
    out.push_str("                board.serial = Some(device);\n");
    out.push_str("            }\n");
    out.push_str("        },\n");
    out.push_str("    );\n");
    out.push_str("    board\n");
    out.push_str("}\n");

    out
}

// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::parser::{Table, Value};
use crate::validate::{
    is_nonempty, reject_nested, reject_unknown_table, reject_unknown_values, require_integer,
    require_string,
};
use crate::{BootImageMetadata, DeviceMetadata, RamoopsMetadata, SchemaError};

const TOP_LEVEL_KEYS: [&str; 8] = [
    "name",
    "architecture",
    "chip",
    "devicetree",
    "disabled_drivers",
    "kernel_load_address",
    "initramfs_address",
    "auto_reboot_seconds",
];
const RAMOOPS_KEYS: [&str; 4] = ["address", "size", "record_size", "console_size"];
const BOOT_IMAGE_KEYS: [&str; 11] = [
    "format",
    "header_version",
    "page_size",
    "base",
    "kernel_offset",
    "ramdisk_offset",
    "second_offset",
    "tags_offset",
    "os_version",
    "board",
    "cmdline",
];

pub(crate) fn validate_device(root: &Table) -> Result<DeviceMetadata, SchemaError> {
    reject_unknown_values(root, &TOP_LEVEL_KEYS, "device")?;
    if let Some(name) = root.array_tables.keys().next() {
        return Err(SchemaError::at(format!(
            "device: unknown array table `[[{name}]]`"
        )));
    }
    reject_unknown_table(
        root,
        &["overrides", "required", "ramoops", "boot_image"],
        "device",
    )?;

    let name = require_string(root, "name", "device")?;
    let architecture = require_string(root, "architecture", "device")?;
    let chip = optional_string(root, "chip", "device")?;
    let devicetree = require_string(root, "devicetree", "device")?;
    let kernel_load_address = optional_integer(root, "kernel_load_address", "device")?;
    let initramfs_address = optional_integer(root, "initramfs_address", "device")?;
    let auto_reboot_seconds = optional_integer(root, "auto_reboot_seconds", "device")?;
    if auto_reboot_seconds == Some(0) {
        return Err(SchemaError::at(
            "device: `auto_reboot_seconds` must be greater than zero",
        ));
    }

    let disabled_drivers = match root.values.get("disabled_drivers") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            for item in items {
                if !is_nonempty(item) {
                    return Err(SchemaError::at(
                        "device: `disabled_drivers` entries must not be empty",
                    ));
                }
            }
            items.clone()
        }
        Some(_) => {
            return Err(SchemaError::at(
                "device: `disabled_drivers` must be a string array",
            ));
        }
    };

    let overrides = match root.tables.get("overrides") {
        None => BTreeMap::new(),
        Some(table) => validate_overrides(table)?,
    };

    let required = match root.tables.get("required") {
        None => BTreeMap::new(),
        Some(table) => validate_required(table)?,
    };

    let ramoops = match root.tables.get("ramoops") {
        None => None,
        Some(table) => Some(validate_ramoops(table)?),
    };

    let boot_image = match root.tables.get("boot_image") {
        None => None,
        Some(table) => Some(validate_boot_image(table)?),
    };

    Ok(DeviceMetadata {
        name,
        architecture,
        devicetree,
        chip,
        kernel_load_address,
        initramfs_address,
        auto_reboot_seconds,
        disabled_drivers,
        overrides,
        required,
        ramoops,
        boot_image,
    })
}

fn validate_overrides(table: &Table) -> Result<BTreeMap<String, String>, SchemaError> {
    reject_nested(table, "overrides")?;
    let mut overrides = BTreeMap::new();
    for (compatible, value) in &table.values {
        if !is_nonempty(compatible) {
            return Err(SchemaError::at(
                "overrides: compatible string must not be empty",
            ));
        }
        let driver = match value {
            Value::String(driver) if is_nonempty(driver) => driver.clone(),
            Value::String(_) => {
                return Err(SchemaError::at("overrides: driver name must not be empty"));
            }
            _ => {
                return Err(SchemaError::at("overrides: driver name must be a string"));
            }
        };
        overrides.insert(compatible.clone(), driver);
    }
    Ok(overrides)
}

fn validate_required(table: &Table) -> Result<BTreeMap<String, String>, SchemaError> {
    reject_nested(table, "required")?;
    let mut required = BTreeMap::new();
    for (role, value) in &table.values {
        if !is_role_identifier(role) {
            return Err(SchemaError::at(format!(
                "required: role `{role}` is not an identifier"
            )));
        }
        let path = match value {
            Value::String(path)
                if path.starts_with('/') && !path.chars().any(char::is_whitespace) =>
            {
                path.clone()
            }
            Value::String(_) => {
                return Err(SchemaError::at(format!(
                    "required: path for `{role}` must be an absolute path without whitespace"
                )));
            }
            _ => {
                return Err(SchemaError::at(format!(
                    "required: path for `{role}` must be a string"
                )));
            }
        };
        required.insert(role.clone(), path);
    }
    Ok(required)
}

fn is_role_identifier(role: &str) -> bool {
    let mut chars = role.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn optional_string(table: &Table, key: &str, context: &str) -> Result<Option<String>, SchemaError> {
    match table.values.get(key) {
        None => Ok(None),
        Some(Value::String(value)) if is_nonempty(value) => Ok(Some(value.clone())),
        Some(Value::String(_)) => Err(SchemaError::at(format!(
            "{context}: `{key}` must not be empty"
        ))),
        Some(_) => Err(SchemaError::at(format!(
            "{context}: `{key}` must be a string"
        ))),
    }
}

fn optional_integer(table: &Table, key: &str, context: &str) -> Result<Option<u64>, SchemaError> {
    match table.values.get(key) {
        None => Ok(None),
        Some(Value::Integer(value)) => Ok(Some(*value)),
        Some(_) => Err(SchemaError::at(format!(
            "{context}: `{key}` must be an integer"
        ))),
    }
}

fn optional_string_allow_empty(
    table: &Table,
    key: &str,
    context: &str,
) -> Result<Option<String>, SchemaError> {
    match table.values.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(SchemaError::at(format!(
            "{context}: `{key}` must be a string"
        ))),
    }
}

fn validate_ramoops(table: &Table) -> Result<RamoopsMetadata, SchemaError> {
    reject_nested(table, "ramoops")?;
    reject_unknown_values(table, &RAMOOPS_KEYS, "ramoops")?;

    let address = require_integer(table, "address", "ramoops")?;
    let size = require_integer(table, "size", "ramoops")?;
    let record_size = require_integer(table, "record_size", "ramoops")?;
    let console_size = require_integer(table, "console_size", "ramoops")?;

    if size == 0 {
        return Err(SchemaError::at("ramoops: `size` must be greater than zero"));
    }
    if record_size == 0 {
        return Err(SchemaError::at(
            "ramoops: `record_size` must be greater than zero",
        ));
    }
    if console_size == 0 {
        return Err(SchemaError::at(
            "ramoops: `console_size` must be greater than zero",
        ));
    }
    if record_size > size || console_size > size {
        return Err(SchemaError::at("ramoops: buffers must fit inside `size`"));
    }
    let buffers = record_size
        .checked_add(console_size)
        .ok_or_else(|| SchemaError::at("ramoops: buffer sizes overflow"))?;
    if buffers > size {
        return Err(SchemaError::at("ramoops: buffers must fit inside `size`"));
    }

    Ok(RamoopsMetadata {
        address,
        size,
        record_size,
        console_size,
    })
}

fn validate_boot_image(table: &Table) -> Result<BootImageMetadata, SchemaError> {
    reject_nested(table, "boot_image")?;
    reject_unknown_values(table, &BOOT_IMAGE_KEYS, "boot_image")?;

    let format = require_string(table, "format", "boot_image")?;
    let header_version = optional_integer(table, "header_version", "boot_image")?;
    let page_size = optional_integer(table, "page_size", "boot_image")?;
    let base = optional_integer(table, "base", "boot_image")?;
    let kernel_offset = optional_integer(table, "kernel_offset", "boot_image")?;
    let ramdisk_offset = optional_integer(table, "ramdisk_offset", "boot_image")?;
    let second_offset = optional_integer(table, "second_offset", "boot_image")?;
    let tags_offset = optional_integer(table, "tags_offset", "boot_image")?;
    let os_version = optional_integer(table, "os_version", "boot_image")?;
    let board = optional_string_allow_empty(table, "board", "boot_image")?;
    let cmdline = optional_string_allow_empty(table, "cmdline", "boot_image")?;

    if let Some(0) = page_size {
        return Err(SchemaError::at(
            "boot_image: `page_size` must be greater than zero",
        ));
    }

    Ok(BootImageMetadata {
        format,
        header_version,
        page_size,
        base,
        kernel_offset,
        ramdisk_offset,
        second_offset,
        tags_offset,
        os_version,
        board,
        cmdline,
    })
}

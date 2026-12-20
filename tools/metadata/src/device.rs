// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::parser::{Table, Value};
use crate::validate::{
    is_nonempty, reject_nested, reject_unknown_table, reject_unknown_values, require_string,
};
use crate::{DeviceMetadata, SchemaError};

const TOP_LEVEL_KEYS: [&str; 4] = ["name", "architecture", "devicetree", "disabled_drivers"];

pub(crate) fn validate_device(root: &Table) -> Result<DeviceMetadata, SchemaError> {
    reject_unknown_values(root, &TOP_LEVEL_KEYS, "device")?;
    if let Some(name) = root.array_tables.keys().next() {
        return Err(SchemaError::at(format!(
            "device: unknown array table `[[{name}]]`"
        )));
    }
    reject_unknown_table(root, &["overrides", "required"], "device")?;

    let name = require_string(root, "name", "device")?;
    let architecture = require_string(root, "architecture", "device")?;
    let devicetree = require_string(root, "devicetree", "device")?;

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

    Ok(DeviceMetadata {
        name,
        architecture,
        devicetree,
        disabled_drivers,
        overrides,
        required,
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

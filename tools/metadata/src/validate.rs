// SPDX-License-Identifier: GPL-2.0-only

use alloc::format;
use alloc::string::String;

use crate::parser::{Table, Value};
use crate::SchemaError;

pub(crate) fn is_nonempty(value: &str) -> bool {
    !value.trim().is_empty()
}

pub(crate) fn require_string(
    table: &Table,
    key: &str,
    context: &str,
) -> Result<String, SchemaError> {
    match table.values.get(key) {
        Some(Value::String(value)) if is_nonempty(value) => Ok(value.clone()),
        Some(Value::String(_)) => Err(SchemaError::at(format!(
            "{context}: `{key}` must not be empty"
        ))),
        Some(_) => Err(SchemaError::at(format!(
            "{context}: `{key}` must be a string"
        ))),
        None => Err(SchemaError::at(format!(
            "{context}: missing required key `{key}`"
        ))),
    }
}

pub(crate) fn require_integer(table: &Table, key: &str, context: &str) -> Result<u64, SchemaError> {
    match table.values.get(key) {
        Some(Value::Integer(value)) => Ok(*value),
        Some(_) => Err(SchemaError::at(format!(
            "{context}: `{key}` must be an integer"
        ))),
        None => Err(SchemaError::at(format!(
            "{context}: missing required key `{key}`"
        ))),
    }
}

pub(crate) fn reject_unknown_values(
    table: &Table,
    allowed: &[&str],
    context: &str,
) -> Result<(), SchemaError> {
    for key in table.values.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(SchemaError::at(format!("{context}: unknown key `{key}`")));
        }
    }
    Ok(())
}

pub(crate) fn reject_nested(table: &Table, context: &str) -> Result<(), SchemaError> {
    if let Some((name, _)) = table.tables.iter().next() {
        return Err(SchemaError::at(format!(
            "{context}: unknown table `[{name}]`"
        )));
    }
    if let Some((name, _)) = table.array_tables.iter().next() {
        return Err(SchemaError::at(format!(
            "{context}: unknown array table `[[{name}]]`"
        )));
    }
    Ok(())
}

pub(crate) fn reject_unknown_table(
    table: &Table,
    allowed: &[&str],
    context: &str,
) -> Result<(), SchemaError> {
    for name in table.tables.keys() {
        if !allowed.contains(&name.as_str()) {
            return Err(SchemaError::at(format!(
                "{context}: unknown table `[{name}]`"
            )));
        }
    }
    Ok(())
}

// SPDX-License-Identifier: GPL-2.0-only

use alloc::format;
use alloc::vec::Vec;

use crate::parser::{Table, Value};
use crate::validate::{
    is_nonempty, reject_nested, reject_unknown_table, reject_unknown_values, require_integer,
    require_string,
};
use crate::{DriverMetadata, Match, Quirk, QuirkSelector, SchemaError, Source};

const TOP_LEVEL_KEYS: [&str; 4] = ["name", "class", "resources", "status"];
const MATCH_KEYS: [&str; 6] = ["compatible", "bus", "vendor", "product", "class", "device"];
const BUS_KEYS: [&str; 5] = ["bus", "vendor", "product", "class", "device"];
const VIRTIO_KEYS: [&str; 2] = ["bus", "device"];
const DISCOVERED_KEYS: [&str; 4] = ["bus", "vendor", "product", "class"];
const SOURCE_KEYS: [&str; 2] = ["document", "section"];
const QUIRK_KEYS: [&str; 5] = ["name", "documentation", "test", "ids", "family"];

pub(crate) fn validate_driver(root: &Table) -> Result<DriverMetadata, SchemaError> {
    reject_unknown_values(root, &TOP_LEVEL_KEYS, "driver")?;
    reject_unknown_table(root, &[], "driver")?;
    for name in root.array_tables.keys() {
        if !matches!(name.as_str(), "match" | "sources" | "quirks") {
            return Err(SchemaError::at(format!(
                "driver: unknown array table `[[{name}]]`"
            )));
        }
    }

    let name = require_string(root, "name", "driver")?;
    let class = require_string(root, "class", "driver")?;
    let status = require_string(root, "status", "driver")?;
    if !matches!(
        status.as_str(),
        "supported" | "experimental" | "unsupported"
    ) {
        return Err(SchemaError::at(format!(
            "driver: status must be `supported`, `experimental` or `unsupported`, got `{status}`"
        )));
    }

    let resources = match root.values.get("resources") {
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(SchemaError::at("driver: `resources` must not be empty"));
            }
            for item in items {
                if item != "mmio" && item != "mmio2" && item != "irq" && item != "dma" {
                    return Err(SchemaError::at(format!(
                        "driver: unsupported resource `{item}`"
                    )));
                }
            }
            items.clone()
        }
        Some(_) => {
            return Err(SchemaError::at(
                "driver: `resources` must be a string array",
            ));
        }
        None => {
            return Err(SchemaError::at("driver: missing required key `resources`"));
        }
    };

    let matches = validate_matches(root)?;
    let sources = validate_sources(root)?;
    let quirks = validate_quirks(root)?;

    Ok(DriverMetadata {
        name,
        class,
        matches,
        resources,
        status,
        sources,
        quirks,
    })
}

fn validate_matches(root: &Table) -> Result<Vec<Match>, SchemaError> {
    let entries = root
        .array_tables
        .get("match")
        .ok_or_else(|| SchemaError::at("driver: missing required `[[match]]` table"))?;
    if entries.is_empty() {
        return Err(SchemaError::at("driver: `[[match]]` must not be empty"));
    }

    let mut matches = Vec::new();
    for entry in entries {
        reject_nested(entry, "match")?;
        reject_unknown_values(entry, &MATCH_KEYS, "match")?;
        let candidate = parse_match(entry)?;
        if matches.iter().any(|existing| existing == &candidate) {
            return Err(SchemaError::at("match: duplicate match entry"));
        }
        matches.push(candidate);
    }
    Ok(matches)
}

fn parse_match(entry: &Table) -> Result<Match, SchemaError> {
    let compatible = entry.values.contains_key("compatible");
    let has_bus_keys = BUS_KEYS.iter().any(|key| entry.values.contains_key(*key));

    if compatible && has_bus_keys {
        return Err(SchemaError::at(
            "match: cannot mix `compatible` with bus match keys",
        ));
    }

    if compatible {
        let value = require_string(entry, "compatible", "match")?;
        return Ok(Match::Compatible(value));
    }

    if has_bus_keys {
        let bus = match entry.values.get("bus") {
            Some(_) => require_string(entry, "bus", "match")?,
            None => return Err(SchemaError::at("match: bus match requires `bus`")),
        };
        let keys: &[&str] = match bus.as_str() {
            "virtio" => &VIRTIO_KEYS,
            "usb" | "pci" => &DISCOVERED_KEYS,
            _ => {
                return Err(SchemaError::at(format!(
                    "match: unsupported bus `{bus}`, expected `usb`, `pci` or `virtio`"
                )))
            }
        };
        for key in BUS_KEYS {
            let expected = keys.contains(&key);
            if expected != entry.values.contains_key(key) {
                let verb = if expected {
                    "requires"
                } else {
                    "does not take"
                };
                return Err(SchemaError::at(format!(
                    "match: `{bus}` match {verb} `{key}`"
                )));
            }
        }
        if bus == "virtio" {
            let device = require_integer(entry, "device", "match")?;
            return match u32::try_from(device) {
                Ok(device) if device != 0 => Ok(Match::Virtio(device)),
                _ => Err(SchemaError::at(
                    "match: `device` must be a virtio device number",
                )),
            };
        }
        let vendor = require_integer(entry, "vendor", "match")?;
        if vendor > 0xffff {
            return Err(SchemaError::at(
                "match: `vendor` must fit in 16 bits (at most 0xffff)",
            ));
        }
        let product = require_integer(entry, "product", "match")?;
        if product > 0xffff {
            return Err(SchemaError::at(
                "match: `product` must fit in 16 bits (at most 0xffff)",
            ));
        }
        let class = require_integer(entry, "class", "match")?;
        if class > 0xffffff {
            return Err(SchemaError::at(
                "match: `class` must fit in 24 bits (at most 0xffffff)",
            ));
        }
        let vendor = u32::try_from(vendor)
            .map_err(|_| SchemaError::at("match: `vendor` is out of range"))?;
        let product = u32::try_from(product)
            .map_err(|_| SchemaError::at("match: `product` is out of range"))?;
        let class =
            u32::try_from(class).map_err(|_| SchemaError::at("match: `class` is out of range"))?;
        return Ok(Match::Bus {
            bus,
            vendor,
            product,
            class,
        });
    }

    Err(SchemaError::at(
        "match: entry must contain `compatible` or `bus` fields",
    ))
}

fn validate_sources(root: &Table) -> Result<Vec<Source>, SchemaError> {
    let entries = root
        .array_tables
        .get("sources")
        .ok_or_else(|| SchemaError::at("driver: missing required `[[sources]]` table"))?;
    if entries.is_empty() {
        return Err(SchemaError::at("driver: `[[sources]]` must not be empty"));
    }

    let mut sources = Vec::new();
    for entry in entries {
        reject_nested(entry, "sources")?;
        reject_unknown_values(entry, &SOURCE_KEYS, "sources")?;
        let document = require_string(entry, "document", "sources")?;
        let section = require_string(entry, "section", "sources")?;
        sources.push(Source { document, section });
    }
    Ok(sources)
}

fn validate_quirks(root: &Table) -> Result<Vec<Quirk>, SchemaError> {
    let Some(entries) = root.array_tables.get("quirks") else {
        return Ok(Vec::new());
    };

    let mut quirks = Vec::new();
    for entry in entries {
        reject_nested(entry, "quirks")?;
        reject_unknown_values(entry, &QUIRK_KEYS, "quirks")?;
        let name = require_string(entry, "name", "quirks")?;
        let documentation = require_string(entry, "documentation", "quirks")?;
        let test = require_string(entry, "test", "quirks")?;
        let selector = parse_quirk_selector(entry)?;
        if quirks.iter().any(|existing: &Quirk| existing.name == name) {
            return Err(SchemaError::at(format!(
                "quirks: duplicate quirk name `{name}`"
            )));
        }
        quirks.push(Quirk {
            name,
            selector,
            documentation,
            test,
        });
    }
    Ok(quirks)
}

fn parse_quirk_selector(entry: &Table) -> Result<QuirkSelector, SchemaError> {
    let ids = entry.values.get("ids");
    let family = entry.values.get("family");
    match (ids, family) {
        (Some(_), Some(_)) => Err(SchemaError::at(
            "quirks: selector must set either `ids` or `family`, not both",
        )),
        (None, None) => Err(SchemaError::at(
            "quirks: selector must set either `ids` or `family`",
        )),
        (Some(Value::Array(items)), None) => {
            if items.is_empty() {
                return Err(SchemaError::at(
                    "quirks: `ids` must be a non-empty string array",
                ));
            }
            for item in items {
                if !is_nonempty(item) {
                    return Err(SchemaError::at("quirks: `ids` items must not be empty"));
                }
            }
            Ok(QuirkSelector::Ids(items.clone()))
        }
        (Some(_), None) => Err(SchemaError::at(
            "quirks: `ids` must be a non-empty string array",
        )),
        (None, Some(Value::String(value))) => {
            if !is_nonempty(value) {
                return Err(SchemaError::at("quirks: `family` must not be empty"));
            }
            Ok(QuirkSelector::Family(value.clone()))
        }
        (None, Some(_)) => Err(SchemaError::at("quirks: `family` must be a string")),
    }
}

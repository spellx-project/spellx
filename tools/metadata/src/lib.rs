// SPDX-License-Identifier: GPL-2.0-only

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

//! Host-side parsing and validation of `driver.toml` and `device.toml`.

extern crate alloc;

mod device;
mod driver;
mod parser;
mod validate;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A schema or syntax error found while parsing a metadata file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    line: usize,
    message: String,
}

impl SchemaError {
    pub(crate) fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    pub(crate) fn at(message: impl Into<String>) -> Self {
        Self::new(0, message)
    }
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            f.write_str(&self.message)
        } else {
            write!(f, "line {}: {}", self.line, self.message)
        }
    }
}

impl core::error::Error for SchemaError {}

/// Parsed contents of a driver's `driver.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverMetadata {
    pub name: String,
    pub class: String,
    pub matches: Vec<Match>,
    pub resources: Vec<String>,
    pub status: String,
    pub sources: Vec<Source>,
    pub quirks: Vec<Quirk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    Compatible(String),
    Bus {
        bus: String,
        vendor: u32,
        product: u32,
        class: u32,
    },
    /// The device number of the virtio specification.
    Virtio(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub document: String,
    pub section: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quirk {
    pub name: String,
    pub selector: QuirkSelector,
    pub documentation: String,
    pub test: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuirkSelector {
    Ids(Vec<String>),
    Family(String),
}

/// Parsed contents of a board's `device.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMetadata {
    pub name: String,
    pub architecture: String,
    pub devicetree: String,
    pub chip: Option<String>,
    pub kernel_load_address: Option<u64>,
    pub auto_reboot_seconds: Option<u64>,
    pub disabled_drivers: Vec<String>,
    pub overrides: BTreeMap<String, String>,
    pub required: BTreeMap<String, String>,
    pub ramoops: Option<RamoopsMetadata>,
    pub boot_image: Option<BootImageMetadata>,
}

/// Ramoops region declared in a board's `device.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamoopsMetadata {
    pub address: u64,
    pub size: u64,
    pub record_size: u64,
    pub console_size: u64,
}

/// Android boot image fields declared in a board's `device.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImageMetadata {
    pub format: String,
    pub header_version: Option<u64>,
    pub page_size: Option<u64>,
    pub base: Option<u64>,
    pub kernel_offset: Option<u64>,
    pub ramdisk_offset: Option<u64>,
    pub second_offset: Option<u64>,
    pub tags_offset: Option<u64>,
    pub os_version: Option<u64>,
    pub board: Option<String>,
    pub cmdline: Option<String>,
}

pub fn parse_driver(source: &str) -> Result<DriverMetadata, SchemaError> {
    let root = parser::parse_document(source)?;
    driver::validate_driver(&root)
}

pub fn parse_device(source: &str) -> Result<DeviceMetadata, SchemaError> {
    let root = parser::parse_document(source)?;
    device::validate_device(&root)
}

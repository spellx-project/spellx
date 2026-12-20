// SPDX-License-Identifier: GPL-2.0-only

use crate::fdt::Fdt;
use crate::log::Buffer;
use crate::resources::{DriverError, Resources};

pub struct DriverEntry<D> {
    pub compatible: &'static str,
    pub probe: fn(Resources) -> Result<D, DriverError>,
}

impl<D> Clone for DriverEntry<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D> Copy for DriverEntry<D> {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeOrder {
    pub path: &'static str,
    pub required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequiredDeviceFailure {
    pub path: &'static str,
}

pub fn run<D>(
    dtb: &[u8],
    order: &[ProbeOrder],
    table: &[DriverEntry<D>],
    log: &Buffer,
    mut sink: impl FnMut(D),
) -> Option<RequiredDeviceFailure> {
    let fdt = match Fdt::parse(dtb) {
        Ok(fdt) => fdt,
        Err(error) => {
            log.error(format_args!("fdt parse failed: {error}"));
            return None;
        }
    };

    let mut first_required_failure = None;
    for entry in order {
        let path = entry.path;
        let record_failure = |failure: &mut Option<RequiredDeviceFailure>| {
            if entry.required && failure.is_none() {
                *failure = Some(RequiredDeviceFailure { path });
            }
        };

        let node = match fdt.find_by_path(path) {
            Some(node) => node,
            None => {
                log.error(format_args!("probe {path}: node not found"));
                record_failure(&mut first_required_failure);
                continue;
            }
        };

        let mut driver = None;
        for compatible in node.compatibles() {
            if let Some(candidate) = table.iter().find(|entry| entry.compatible == compatible) {
                driver = Some(*candidate);
                break;
            }
        }
        let Some(driver) = driver else {
            log.error(format_args!("probe {path}: no matching driver"));
            record_failure(&mut first_required_failure);
            continue;
        };

        match (driver.probe)(node.resources()) {
            Ok(driver) => sink(driver),
            Err(error) => {
                log.error(format_args!("probe {path}: {error}"));
                record_failure(&mut first_required_failure);
            }
        }
    }

    first_required_failure
}

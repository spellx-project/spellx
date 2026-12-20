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

pub fn run<D>(
    dtb: &[u8],
    order: &[&str],
    table: &[DriverEntry<D>],
    log: &mut Buffer,
    mut sink: impl FnMut(D),
) {
    let fdt = match Fdt::parse(dtb) {
        Ok(fdt) => fdt,
        Err(error) => {
            log.error(format_args!("fdt parse failed: {error}"));
            return;
        }
    };

    for path in order {
        let node = match fdt.find_by_path(path) {
            Some(node) => node,
            None => {
                log.error(format_args!("probe {path}: node not found"));
                continue;
            }
        };

        let mut entry = None;
        for compatible in node.compatibles() {
            if let Some(candidate) = table.iter().find(|entry| entry.compatible == compatible) {
                entry = Some(*candidate);
                break;
            }
        }
        let Some(entry) = entry else {
            log.error(format_args!("probe {path}: no matching driver"));
            continue;
        };

        match (entry.probe)(node.resources()) {
            Ok(driver) => sink(driver),
            Err(error) => log.error(format_args!("probe {path}: {error}")),
        }
    }
}

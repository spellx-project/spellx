// SPDX-License-Identifier: GPL-2.0-only

use crate::dma::Dma;
use crate::fdt::{Fdt, Node};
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
    mut sink: impl FnMut(D),
) -> Option<RequiredDeviceFailure> {
    let mut fdt = Fdt::empty();
    if let Err(error) = fdt.parse_into(dtb) {
        crate::error!("probe", "fdt parse failed: {error}");
        return None;
    }

    let mut first_required_failure = None;
    for entry in order {
        let path = entry.path;
        let record_failure = |failure: &mut Option<RequiredDeviceFailure>| {
            if entry.required && failure.is_none() {
                *failure = Some(RequiredDeviceFailure { path });
            }
        };

        let node = match find_node(&fdt, path, table) {
            Some(node) => node,
            None => {
                crate::warning!("probe", "{path}: node not found");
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
            crate::warning!("probe", "{path}: no matching driver");
            record_failure(&mut first_required_failure);
            continue;
        };

        match (driver.probe)(resources(&fdt, node)) {
            Ok(driver) => {
                crate::debug!("probe", "{path}: found");
                sink(driver);
            }
            Err(error) => {
                // An empty slot is worth a message only when something should be there.
                if entry.required || error != DriverError::NotPresent {
                    crate::error!("probe", "{path}: {error}");
                }
                record_failure(&mut first_required_failure);
            }
        }
    }

    first_required_failure
}

/// Everything the devicetree says about the device, including what its buses add.
fn resources(fdt: &Fdt<'_>, node: Node<'_>) -> Resources {
    let mut coherent = cfg!(target_arch = "riscv64");
    let mut translated = false;
    let mut current = Some(node);
    let mut innermost = true;
    while let Some(node) = current {
        // The nearest statement counts. RISC-V devices are coherent unless the tree
        // says otherwise, all others only when it says so.
        if innermost {
            if node.property("dma-coherent").is_some() {
                (coherent, innermost) = (true, false);
            } else if node.property("dma-noncoherent").is_some() {
                (coherent, innermost) = (false, false);
            }
        }
        // An empty property means that addresses pass unchanged.
        translated |= node
            .property("dma-ranges")
            .is_some_and(|ranges| !ranges.is_empty());
        current = node.parent_index().and_then(|index| fdt.node(index));
    }
    // Cache maintenance for RISC-V devices needs an extension that no supported
    // board has.
    let usable = !translated && (coherent || !cfg!(target_arch = "riscv64"));
    Resources {
        dma: usable.then(|| Dma::new(coherent)),
        ..node.resources()
    }
}

fn find_node<'a, D>(
    fdt: &Fdt<'a>,
    path: &str,
    table: &[DriverEntry<D>],
) -> Option<crate::fdt::Node<'a>> {
    if let Some(node) = fdt.find_by_path(path) {
        return Some(node);
    }
    let split = path.rfind('/')?;
    let parent_path = if split == 0 { "/" } else { path.get(..split)? };
    let name = path.get(split + 1..)?;
    let (_, unit) = name.split_once('@')?;
    let parent = fdt.find_by_path(parent_path)?;
    fdt.subtree(parent).find(|node| {
        node.depth() == 1
            && node
                .name()
                .split_once('@')
                .is_some_and(|(_, candidate)| candidate == unit)
            && node
                .compatibles()
                .any(|compatible| table.iter().any(|entry| entry.compatible == compatible))
    })
}

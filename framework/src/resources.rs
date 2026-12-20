// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;

use crate::irq::Irq;
use crate::mmio::{MmioError, MmioRegion};

pub struct Resources {
    pub mmio: Option<MmioRegion>,
    pub mmio2: Option<MmioRegion>,
    pub irq: Option<Irq>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverError {
    MissingMmio,
    MissingMmio2,
    MissingIrq,
    InvalidSpecifier,
    Device,
    Mmio(MmioError),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMmio => f.write_str("missing MMIO resource"),
            Self::MissingMmio2 => f.write_str("missing second MMIO resource"),
            Self::MissingIrq => f.write_str("missing IRQ resource"),
            Self::InvalidSpecifier => f.write_str("invalid interrupt specifier"),
            Self::Device => f.write_str("device error"),
            Self::Mmio(error) => write!(f, "MMIO error: {error}"),
        }
    }
}

impl From<MmioError> for DriverError {
    fn from(error: MmioError) -> Self {
        Self::Mmio(error)
    }
}

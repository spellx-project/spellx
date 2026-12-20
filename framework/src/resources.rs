// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;

use crate::irq::Irq;
use crate::mmio::{MmioError, MmioRegion};

pub struct Resources {
    pub mmio: Option<MmioRegion>,
    pub irq: Option<Irq>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverError {
    MissingMmio,
    MissingIrq,
    Mmio(MmioError),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMmio => f.write_str("missing MMIO resource"),
            Self::MissingIrq => f.write_str("missing IRQ resource"),
            Self::Mmio(error) => write!(f, "MMIO error: {error}"),
        }
    }
}

impl From<MmioError> for DriverError {
    fn from(error: MmioError) -> Self {
        Self::Mmio(error)
    }
}

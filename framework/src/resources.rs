// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;

use crate::dma::{Dma, DmaError};
use crate::irq::Irq;
use crate::mmio::{MmioError, MmioRegion};

pub struct Resources {
    pub mmio: Option<MmioRegion>,
    pub mmio2: Option<MmioRegion>,
    pub irq: Option<Irq>,
    /// Missing when the devicetree describes a bus whose addresses the kernel cannot
    /// translate.
    pub dma: Option<Dma>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverError {
    MissingMmio,
    MissingMmio2,
    MissingIrq,
    MissingDma,
    InvalidSpecifier,
    /// The devicetree describes a place for a device, and it is empty.
    NotPresent,
    /// The device speaks another version of its interface.
    UnsupportedVersion,
    /// A bus found a device that no driver of this kernel knows.
    UnknownDevice(u32),
    Device,
    Mmio(MmioError),
    Dma(DmaError),
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMmio => f.write_str("missing MMIO resource"),
            Self::MissingMmio2 => f.write_str("missing second MMIO resource"),
            Self::MissingIrq => f.write_str("missing IRQ resource"),
            Self::MissingDma => f.write_str("missing DMA resource"),
            Self::InvalidSpecifier => f.write_str("invalid interrupt specifier"),
            Self::NotPresent => f.write_str("no device"),
            Self::UnsupportedVersion => f.write_str("unsupported version of the device"),
            Self::UnknownDevice(id) => write!(f, "no driver for device {id}"),
            Self::Device => f.write_str("device error"),
            Self::Mmio(error) => write!(f, "MMIO error: {error}"),
            Self::Dma(error) => write!(f, "DMA error: {error}"),
        }
    }
}

impl From<MmioError> for DriverError {
    fn from(error: MmioError) -> Self {
        Self::Mmio(error)
    }
}

impl From<DmaError> for DriverError {
    fn from(error: DmaError) -> Self {
        Self::Dma(error)
    }
}

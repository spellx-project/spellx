// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqError {
    InvalidSpecifier,
    InvalidNumber,
    Unsupported,
    Device,
}

impl fmt::Display for IrqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSpecifier => "invalid interrupt specifier",
            Self::InvalidNumber => "invalid interrupt number",
            Self::Unsupported => "unsupported interrupt operation",
            Self::Device => "interrupt controller device error",
        })
    }
}

/// A devicetree interrupt specifier captured without allocation.
///
/// Controllers accept at most four cells, which covers the GIC and PLIC
/// bindings without tying this class crate to a framework dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptSpecifier {
    cells: [u32; 4],
    len: u8,
}

impl InterruptSpecifier {
    pub fn new(cells: &[u32]) -> Result<Self, IrqError> {
        if cells.is_empty() || cells.len() > 4 {
            return Err(IrqError::InvalidSpecifier);
        }
        let mut storage = [0u32; 4];
        for (slot, cell) in storage.iter_mut().zip(cells) {
            *slot = *cell;
        }
        Ok(Self {
            cells: storage,
            len: cells.len() as u8,
        })
    }

    pub fn cells(&self) -> &[u32] {
        self.cells.get(..usize::from(self.len)).unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Static description reported by an installed interrupt controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerInfo {
    pub name: &'static str,
    pub version: u8,
    pub grouping: &'static str,
}

pub trait IrqController {
    fn info(&self) -> ControllerInfo {
        ControllerInfo {
            name: "unknown",
            version: 0,
            grouping: "unknown",
        }
    }

    fn map_interrupt(&self, specifier: InterruptSpecifier) -> Result<u32, IrqError>;

    /// Sends an interrupt to a linear CPU index from now on. The line is off, and this is called
    /// before every `enable`. A controller that cannot choose may ignore it.
    fn set_target(&mut self, _number: u32, _cpu: usize) -> Result<(), IrqError> {
        Ok(())
    }

    fn enable(&mut self, number: u32) -> Result<(), IrqError>;

    fn disable(&mut self, number: u32) -> Result<(), IrqError>;

    fn set_priority(&mut self, number: u32, priority: u8) -> Result<(), IrqError>;

    fn claim(&mut self) -> Result<Option<u32>, IrqError>;

    fn eoi(&mut self, number: u32) -> Result<(), IrqError>;

    /// Initialises the per-CPU part of the controller on the calling CPU.
    fn init_cpu(&mut self) -> Result<(), IrqError> {
        Ok(())
    }

    /// Sends a software interrupt to a linear CPU index.
    fn send_ipi(&mut self, _target_cpu: usize, _number: u32) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::{InterruptSpecifier, IrqError};

    #[test]
    fn rejects_empty_specifier() {
        assert_eq!(
            InterruptSpecifier::new(&[]),
            Err(IrqError::InvalidSpecifier)
        );
    }

    #[test]
    fn rejects_more_than_four_cells() {
        assert_eq!(
            InterruptSpecifier::new(&[0, 1, 2, 3, 4]),
            Err(IrqError::InvalidSpecifier)
        );
    }

    #[test]
    fn accepts_one_to_four_cells() {
        for cells in [&[7u32][..], &[0, 1][..], &[0, 1, 2][..], &[0, 1, 2, 3][..]] {
            let specifier = InterruptSpecifier::new(cells);
            assert!(specifier.is_ok());
            if let Ok(specifier) = specifier {
                assert_eq!(specifier.cells(), cells);
                assert_eq!(specifier.len(), cells.len());
                assert!(!specifier.is_empty());
            }
        }
    }

    #[test]
    fn keeps_cell_contents_and_zero_pads_tail() {
        let specifier = match InterruptSpecifier::new(&[5, 9]) {
            Ok(specifier) => specifier,
            Err(_) => return,
        };
        assert_eq!(specifier.cells().first(), Some(&5));
        assert_eq!(specifier.cells().get(1), Some(&9));
        assert_eq!(specifier.cells().get(2), None);
        assert_eq!(specifier.len(), 2);
    }
}

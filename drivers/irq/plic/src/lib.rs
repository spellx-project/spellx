// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, MmioError, MmioRegion, Register32, Resources};
use irq::{ControllerInfo, InterruptSpecifier, IrqController, IrqError};

const THRESHOLD_REGISTER: Register32<0x201000> = Register32::new();
const CLAIM_REGISTER: Register32<0x201004> = Register32::new();

const PRIORITY_BASE: usize = 0x0;
const ENABLE_BASE: usize = 0x2000;
const ENABLE_CONTEXT_STRIDE: usize = 0x80;
const CONTEXT_ONE: usize = 1;
const MAX_SOURCE: u32 = 1023;
const MIN_SOURCE: u32 = 1;

pub struct Plic {
    mmio: MmioRegion,
}

impl Plic {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        THRESHOLD_REGISTER.validate(&mmio)?;
        CLAIM_REGISTER.validate(&mmio)?;
        // Context 1 is the supervisor hart in the standard two-context
        // layout; accept every priority level by default.
        THRESHOLD_REGISTER.write(&mmio, 0)?;
        Ok(Self { mmio })
    }

    fn valid_source(number: u32) -> Result<u32, IrqError> {
        if !(MIN_SOURCE..=MAX_SOURCE).contains(&number) {
            Err(IrqError::InvalidNumber)
        } else {
            Ok(number)
        }
    }

    fn priority_offset(number: u32) -> Result<usize, IrqError> {
        let index = usize::try_from(number).map_err(|_| IrqError::InvalidNumber)?;
        let offset = index.checked_mul(4).ok_or(IrqError::InvalidNumber)?;
        PRIORITY_BASE
            .checked_add(offset)
            .ok_or(IrqError::InvalidNumber)
    }

    fn enable_word(number: u32) -> Result<(usize, u32), IrqError> {
        let bank = usize::try_from(number / 32).map_err(|_| IrqError::InvalidNumber)?;
        let context = CONTEXT_ONE
            .checked_mul(ENABLE_CONTEXT_STRIDE)
            .ok_or(IrqError::InvalidNumber)?;
        let offset = ENABLE_BASE
            .checked_add(context)
            .and_then(|base| bank.checked_mul(4).and_then(|bank| base.checked_add(bank)))
            .ok_or(IrqError::InvalidNumber)?;
        Ok((offset, 1u32 << (number % 32)))
    }
}

fn mmio_error(_error: MmioError) -> IrqError {
    IrqError::Device
}

impl IrqController for Plic {
    fn info(&self) -> ControllerInfo {
        ControllerInfo {
            name: "plic",
            version: 0,
            grouping: "none",
        }
    }

    fn map_interrupt(&self, specifier: InterruptSpecifier) -> Result<u32, IrqError> {
        let cells = specifier.cells();
        if cells.len() != 1 {
            return Err(IrqError::InvalidSpecifier);
        }
        let source = *cells.first().ok_or(IrqError::InvalidSpecifier)?;
        if !(MIN_SOURCE..=MAX_SOURCE).contains(&source) {
            return Err(IrqError::InvalidSpecifier);
        }
        Ok(source)
    }

    fn enable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let priority_offset = Self::priority_offset(number)?;
        let priority = self.mmio.read32(priority_offset).map_err(mmio_error)?;
        if priority == 0 {
            // A zero priority masks the source, so give it the lowest
            // non-zero level when the caller has not configured one yet.
            self.mmio.write32(priority_offset, 1).map_err(mmio_error)?;
        }
        let (offset, mask) = Self::enable_word(number)?;
        let current = self.mmio.read32(offset).map_err(mmio_error)?;
        self.mmio
            .write32(offset, current | mask)
            .map_err(mmio_error)?;
        Ok(())
    }

    fn disable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let (offset, mask) = Self::enable_word(number)?;
        let current = self.mmio.read32(offset).map_err(mmio_error)?;
        self.mmio
            .write32(offset, current & !mask)
            .map_err(mmio_error)?;
        Ok(())
    }

    fn set_priority(&mut self, number: u32, priority: u8) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let offset = Self::priority_offset(number)?;
        self.mmio
            .write32(offset, u32::from(priority))
            .map_err(mmio_error)?;
        Ok(())
    }

    fn claim(&mut self) -> Result<Option<u32>, IrqError> {
        let number = CLAIM_REGISTER.read(&self.mmio).map_err(mmio_error)?;
        if number == 0 {
            Ok(None)
        } else if number > MAX_SOURCE {
            Err(IrqError::InvalidNumber)
        } else {
            Ok(Some(number))
        }
    }

    fn eoi(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        CLAIM_REGISTER
            .write(&self.mmio, number)
            .map_err(mmio_error)?;
        Ok(())
    }
}

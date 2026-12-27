// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, MmioError, MmioRegion, Resources};
use irq::{ControllerInfo, InterruptSpecifier, IrqController, IrqError};

const PRIORITY_BASE: usize = 0x0;
const ENABLE_BASE: usize = 0x2000;
const ENABLE_CONTEXT_STRIDE: usize = 0x80;
const CONTEXT_BASE: usize = 0x200000;
const CONTEXT_STRIDE: usize = 0x1000;
const CONTEXTS_PER_HART: usize = 2;
const MAX_SOURCE: u32 = 1023;
const MIN_SOURCE: u32 = 1;

pub struct Plic {
    mmio: MmioRegion,
    context: usize,
}

impl Plic {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let context = framework::irq::output_to_boot_cpu(&mmio).unwrap_or_else(Self::usual_context);
        let threshold = Self::context_register(context, 0)?;
        let claim = threshold.checked_add(4).ok_or(DriverError::MissingMmio)?;
        let required = claim.checked_add(4).ok_or(DriverError::MissingMmio)?;
        if mmio.len() < required {
            return Err(DriverError::Mmio(MmioError::OutOfBounds));
        }
        // Let every priority through.
        mmio.write32(threshold, 0)?;
        Ok(Self { mmio, context })
    }

    /// For a devicetree that does not say it: each CPU has one for the firmware and one for
    /// the kernel.
    fn usual_context() -> usize {
        let hart = framework::cpu::hardware_id(framework::cpu::boot());
        let hart = if hart == usize::MAX { 0 } else { hart };
        hart.saturating_mul(CONTEXTS_PER_HART).saturating_add(1)
    }

    fn context_register(context: usize, within: usize) -> Result<usize, DriverError> {
        context
            .checked_mul(CONTEXT_STRIDE)
            .and_then(|offset| CONTEXT_BASE.checked_add(offset))
            .and_then(|base| base.checked_add(within))
            .ok_or(DriverError::MissingMmio)
    }

    fn claim_offset(&self) -> Result<usize, IrqError> {
        Self::context_register(self.context, 4).map_err(|_| IrqError::Device)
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

    fn enable_word(&self, number: u32) -> Result<(usize, u32), IrqError> {
        let bank = usize::try_from(number / 32).map_err(|_| IrqError::InvalidNumber)?;
        let context = self
            .context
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
        let (offset, mask) = self.enable_word(number)?;
        let current = self.mmio.read32(offset).map_err(mmio_error)?;
        self.mmio
            .write32(offset, current | mask)
            .map_err(mmio_error)?;
        // A zero priority masks the source, so it gets the lowest other one when the
        // caller has not chosen any. The write comes last and also without a change:
        // QEMU delivers an interrupt that arrived while the source was disabled only
        // after a write to a register other than the enable bits.
        self.mmio
            .write32(priority_offset, priority.max(1))
            .map_err(mmio_error)?;
        Ok(())
    }

    fn disable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let (offset, mask) = self.enable_word(number)?;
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
        let offset = self.claim_offset()?;
        let number = self.mmio.read32(offset).map_err(mmio_error)?;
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
        let offset = self.claim_offset()?;
        // The PLIC ignores the completion of a source that is disabled, and the source
        // would then never interrupt again. The kernel disables a source before it
        // completes the claim, so enable it for this one write.
        let (enable, mask) = self.enable_word(number)?;
        let enabled = self.mmio.read32(enable).map_err(mmio_error)?;
        if enabled & mask == 0 {
            self.mmio
                .write32(enable, enabled | mask)
                .map_err(mmio_error)?;
        }
        self.mmio.write32(offset, number).map_err(mmio_error)?;
        if enabled & mask == 0 {
            self.mmio.write32(enable, enabled).map_err(mmio_error)?;
        }
        Ok(())
    }
}

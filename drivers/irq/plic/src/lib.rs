// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::cpu::{self, MAX_CPUS};
use framework::{DriverError, MmioError, MmioRegion, Resources};
use irq::{ControllerInfo, InterruptSpecifier, IrqController, IrqError};

const PRIORITY_BASE: usize = 0x0;
const ENABLE_BASE: usize = 0x2000;
const ENABLE_CONTEXT_STRIDE: usize = 0x80;
const CONTEXT_BASE: usize = 0x200000;
const CONTEXT_STRIDE: usize = 0x1000;
const CONTEXTS_PER_HART: usize = 2;
const MAX_SOURCE: u32 = 1023;
const SOURCES: usize = MAX_SOURCE as usize + 1;
const MIN_SOURCE: u32 = 1;

pub struct Plic {
    mmio: MmioRegion,
    /// Where each CPU gets its interrupts, if the controller has a place for it.
    contexts: [Option<usize>; MAX_CPUS],
    /// The one of the CPU that has probed the controller.
    first: usize,
    /// The context that each source goes to, or `None` for `first`.
    targets: [Option<u16>; SOURCES],
}

impl Plic {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let mut contexts = [None; MAX_CPUS];
        for (id, slot) in contexts.iter_mut().enumerate() {
            let context =
                framework::irq::output_to_cpu(&mmio, id).or_else(|| Self::usual_context(id));
            *slot = context.filter(|context| {
                let end = Self::context_register(*context, 8);
                end.is_ok_and(|end| end <= mmio.len())
            });
        }
        let first = contexts.get(cpu::boot()).copied().flatten();
        let first = first.ok_or(DriverError::Mmio(MmioError::OutOfBounds))?;
        // Let every priority through.
        mmio.write32(Self::context_register(first, 0)?, 0)?;
        Ok(Self {
            mmio,
            contexts,
            first,
            targets: [None; SOURCES],
        })
    }

    /// For a devicetree that does not say it: each CPU has one for the firmware and one for
    /// the kernel.
    fn usual_context(id: usize) -> Option<usize> {
        let hart = match cpu::hardware_id(id) {
            usize::MAX if id == cpu::boot() => 0,
            usize::MAX => return None,
            hart => hart,
        };
        hart.checked_mul(CONTEXTS_PER_HART)?.checked_add(1)
    }

    fn context_of(&self, id: usize) -> usize {
        let context = self.contexts.get(id).copied().flatten();
        context.unwrap_or(self.first)
    }

    /// The context that a source goes to.
    fn target(&self, number: u32) -> usize {
        let target = self.targets.get(number as usize).copied().flatten();
        target.map_or(self.first, usize::from)
    }

    fn context_register(context: usize, within: usize) -> Result<usize, DriverError> {
        context
            .checked_mul(CONTEXT_STRIDE)
            .and_then(|offset| CONTEXT_BASE.checked_add(offset))
            .and_then(|base| base.checked_add(within))
            .ok_or(DriverError::MissingMmio)
    }

    fn claim_offset(&self) -> Result<usize, IrqError> {
        let context = self.context_of(cpu::current_id());
        Self::context_register(context, 4).map_err(|_| IrqError::Device)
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

    fn enable_word(context: usize, number: u32) -> Result<(usize, u32), IrqError> {
        let bank = usize::try_from(number / 32).map_err(|_| IrqError::InvalidNumber)?;
        let context = context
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

    fn init_cpu(&mut self) -> Result<(), IrqError> {
        let context = self.context_of(cpu::current_id());
        let threshold = Self::context_register(context, 0).map_err(|_| IrqError::Device)?;
        self.mmio.write32(threshold, 0).map_err(mmio_error)
    }

    fn set_target(&mut self, number: u32, cpu: usize) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let context = self.context_of(cpu);
        if context == self.target(number) {
            return Ok(());
        }
        // Every context has its own enable bits, and only one may have this source.
        self.disable(number)?;
        if let Some(target) = self.targets.get_mut(number as usize) {
            *target = Some(u16::try_from(context).map_err(|_| IrqError::Device)?);
        }
        Ok(())
    }

    fn enable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_source(number)?;
        let priority_offset = Self::priority_offset(number)?;
        let priority = self.mmio.read32(priority_offset).map_err(mmio_error)?;
        let (offset, mask) = Self::enable_word(self.target(number), number)?;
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
        let (offset, mask) = Self::enable_word(self.target(number), number)?;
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
        // completes the claim, so enable it for this one write. This is about the CPU that has
        // claimed it, although the source may go to another one by now.
        let context = self.context_of(cpu::current_id());
        let (enable, mask) = Self::enable_word(context, number)?;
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

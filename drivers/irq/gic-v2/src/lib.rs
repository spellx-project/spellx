// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, MmioError, MmioRegion, Register32, Register8, Resources};
use irq::{ControllerInfo, InterruptSpecifier, IrqController, IrqError};

const GICD_CTLR: Register32<0x000> = Register32::new();
const GICD_ISENABLER: Register32<0x100> = Register32::new();
const GICD_ICENABLER: Register32<0x180> = Register32::new();
const GICD_IPRIORITYR: Register8<0x400> = Register8::new();
const GICD_ITARGETSR: Register8<0x800> = Register8::new();
const GICC_CTLR: Register32<0x000> = Register32::new();
const GICC_PMR: Register32<0x004> = Register32::new();
const GICC_IAR: Register32<0x00c> = Register32::new();
const GICC_EOIR: Register32<0x010> = Register32::new();
const GICD_SGIR: usize = 0xf00;

/// GICv2 GICD_CTLR forwarding enable. In the secure view this is EnableGrp0.
/// The non-secure view aliases this bit to EnableGrp1, so writing only this
/// bit enables forwarding in whichever security view the CPU observes.
const GICD_CTLR_FORWARD_ENABLE: u32 = 1 << 0;

const ENABLE_WORD_BASE: usize = 0x100;
const DISABLE_WORD_BASE: usize = 0x180;
const PRIORITY_BYTE_BASE: usize = 0x400;
const TARGET_BYTE_BASE: usize = 0x800;

/// IDs 1020 and above are reserved for spurious and special signalling.
const MAX_INTID: u32 = 1019;
const SPURIOUS_MIN: u32 = 1020;
const FIRST_SPI: u32 = 32;
const MAX_PPI: u32 = 16;

pub struct GicV2 {
    distributor: MmioRegion,
    cpu: MmioRegion,
}

impl GicV2 {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let distributor = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let cpu = resources.mmio2.ok_or(DriverError::MissingMmio2)?;
        GICD_CTLR.validate(&distributor)?;
        GICD_ISENABLER.validate(&distributor)?;
        GICD_ICENABLER.validate(&distributor)?;
        GICD_IPRIORITYR.validate(&distributor)?;
        GICD_ITARGETSR.validate(&distributor)?;
        GICC_CTLR.validate(&cpu)?;
        GICC_PMR.validate(&cpu)?;
        GICC_IAR.validate(&cpu)?;
        GICC_EOIR.validate(&cpu)?;

        // Match Linux drivers/irqchip/irq-gic.c gic_dist_init(): write only the
        // forwarding enable bit and never program GICD_IGROUPR. Grouping is
        // firmware policy, and the GICD_CTLR bit is banked per security view.
        GICD_CTLR.write(&distributor, GICD_CTLR_FORWARD_ENABLE)?;
        GICC_PMR.write(&cpu, 0xff)?;
        GICC_CTLR.write(&cpu, 1)?;
        Ok(Self { distributor, cpu })
    }

    fn valid_intid(number: u32) -> Result<u32, IrqError> {
        if number > MAX_INTID {
            Err(IrqError::InvalidNumber)
        } else {
            Ok(number)
        }
    }

    fn byte_offset(base: usize, number: u32) -> Result<usize, IrqError> {
        let index = usize::try_from(number).map_err(|_| IrqError::InvalidNumber)?;
        base.checked_add(index).ok_or(IrqError::InvalidNumber)
    }

    fn bank_word(base: usize, number: u32) -> Result<(usize, u32), IrqError> {
        let bank = usize::try_from(number / 32).map_err(|_| IrqError::InvalidNumber)?;
        let offset = bank
            .checked_mul(4)
            .and_then(|offset| base.checked_add(offset))
            .ok_or(IrqError::InvalidNumber)?;
        Ok((offset, 1u32 << (number % 32)))
    }
}

fn mmio_error(_error: MmioError) -> IrqError {
    IrqError::Device
}

impl IrqController for GicV2 {
    fn info(&self) -> ControllerInfo {
        ControllerInfo {
            name: "gicv2",
            version: 2,
            grouping: "firmware",
        }
    }

    fn map_interrupt(&self, specifier: InterruptSpecifier) -> Result<u32, IrqError> {
        let cells = specifier.cells();
        if cells.len() != 3 {
            return Err(IrqError::InvalidSpecifier);
        }
        let kind = *cells.first().ok_or(IrqError::InvalidSpecifier)?;
        let number = *cells.get(1).ok_or(IrqError::InvalidSpecifier)?;
        match kind {
            // SPI: INTID 32..=1019.
            0 => {
                let intid = number
                    .checked_add(FIRST_SPI)
                    .ok_or(IrqError::InvalidSpecifier)?;
                if intid > MAX_INTID {
                    Err(IrqError::InvalidSpecifier)
                } else {
                    Ok(intid)
                }
            }
            // PPI: INTID 16..=31.
            1 => {
                if number >= MAX_PPI {
                    Err(IrqError::InvalidSpecifier)
                } else {
                    Ok(16 + number)
                }
            }
            _ => Err(IrqError::InvalidSpecifier),
        }
    }

    fn enable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let (offset, mask) = Self::bank_word(ENABLE_WORD_BASE, number)?;
        let current = self.distributor.read32(offset).map_err(mmio_error)?;
        self.distributor
            .write32(offset, current | mask)
            .map_err(mmio_error)?;
        if number >= FIRST_SPI {
            let target = Self::byte_offset(TARGET_BYTE_BASE, number)?;
            // Route SPIs to CPU interface 0 until affinity routing exists.
            self.distributor.write8(target, 0x01).map_err(mmio_error)?;
        }
        Ok(())
    }

    fn disable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let (offset, mask) = Self::bank_word(DISABLE_WORD_BASE, number)?;
        // ICENABLER bits are write-one-to-clear, so write only the target bit
        // rather than a read-modify-write that could clear other interrupts.
        self.distributor.write32(offset, mask).map_err(mmio_error)?;
        Ok(())
    }

    fn set_priority(&mut self, number: u32, priority: u8) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let offset = Self::byte_offset(PRIORITY_BYTE_BASE, number)?;
        self.distributor
            .write8(offset, priority)
            .map_err(mmio_error)?;
        Ok(())
    }

    fn claim(&mut self) -> Result<Option<u32>, IrqError> {
        let raw = GICC_IAR.read(&self.cpu).map_err(mmio_error)?;
        let number = raw & 0x3ff;
        if number >= SPURIOUS_MIN {
            Ok(None)
        } else {
            Ok(Some(number))
        }
    }

    fn eoi(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        GICC_EOIR.write(&self.cpu, number).map_err(mmio_error)?;
        Ok(())
    }

    fn init_cpu(&mut self) -> Result<(), IrqError> {
        GICC_PMR.write(&self.cpu, 0xff).map_err(mmio_error)?;
        GICC_CTLR.write(&self.cpu, 1).map_err(mmio_error)?;
        Ok(())
    }

    fn send_ipi(&mut self, target_cpu: usize, number: u32) -> Result<(), IrqError> {
        if target_cpu >= 8 || number >= 16 {
            return Err(IrqError::InvalidNumber);
        }
        // GICv2 target list bits are wired to CPU interfaces by the SoC; the
        // devicetree does not describe that mapping. Broadcast to every CPU so
        // the target receives the SGI regardless of its CPU interface bit.
        let target = 0xffu32 << 16;
        self.distributor
            .write32(GICD_SGIR, number | target)
            .map_err(mmio_error)
    }
}

// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, MmioError, MmioRegion, Register32, Register8, Resources};
use irq::{ControllerInfo, InterruptSpecifier, IrqController, IrqError};

const GICD_CTLR: Register32<0x0000> = Register32::new();
const GICD_ISENABLER: Register32<0x0100> = Register32::new();
const GICD_ICENABLER: Register32<0x0180> = Register32::new();
const GICD_IPRIORITYR: Register8<0x0400> = Register8::new();
const GICD_IROUTER: Register32<0x6000> = Register32::new();
const GICR_WAKER: Register32<0x0014> = Register32::new();

const GICD_MIN_LEN: usize = 0x10000;
const GICR_MIN_LEN: usize = 0x20000;

const GICD_CTLR_ARE_NS: u32 = 1 << 4;
const GICD_CTLR_ENABLE_GRP1: u32 = 1 << 0;
const GICD_CTLR_ENABLE_GRP1A: u32 = 1 << 1;
const GICD_CTLR_RWP: u32 = 1 << 31;
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

const PIN_TIMEOUT_ITERATIONS: u32 = 1_000_000;

const ENABLE_WORD_BASE: usize = 0x0100;
const DISABLE_WORD_BASE: usize = 0x0180;
const GROUP_WORD_BASE: usize = 0x0080;
const PRIORITY_BYTE_BASE: usize = 0x0400;
const SGI_FRAME_BASE: usize = 0x10000;
const ROUTER_WORD_BASE: usize = 0x6000;

/// IDs 1020 and above are reserved for spurious and special signalling.
const MAX_INTID: u32 = 1019;
const FIRST_SPI: u32 = 32;
const MAX_PPI: u32 = 16;

pub struct GicV3 {
    distributor: MmioRegion,
    redistributor: MmioRegion,
}

impl GicV3 {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let distributor = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let redistributor = resources.mmio2.ok_or(DriverError::MissingMmio2)?;
        if distributor.len() < GICD_MIN_LEN || redistributor.len() < GICR_MIN_LEN {
            return Err(DriverError::Mmio(MmioError::OutOfBounds));
        }
        GICD_CTLR.validate(&distributor)?;
        GICD_ISENABLER.validate(&distributor)?;
        GICD_ICENABLER.validate(&distributor)?;
        GICD_IPRIORITYR.validate(&distributor)?;
        GICD_IROUTER.validate(&distributor)?;
        GICR_WAKER.validate(&redistributor)?;

        let ctlr = GICD_CTLR.read(&distributor)?;
        GICD_CTLR.write(
            &distributor,
            ctlr | GICD_CTLR_ARE_NS | GICD_CTLR_ENABLE_GRP1 | GICD_CTLR_ENABLE_GRP1A,
        )?;
        Self::wait_for_rwp(&distributor)?;

        let waker = GICR_WAKER.read(&redistributor)?;
        GICR_WAKER.write(&redistributor, waker & !GICR_WAKER_PROCESSOR_SLEEP)?;
        Self::wait_for_children_awake(&redistributor)?;

        framework::gicv3::enable_cpu_interface().map_err(|_| DriverError::Device)?;
        Ok(Self {
            distributor,
            redistributor,
        })
    }

    fn wait_for_rwp(distributor: &MmioRegion) -> Result<(), DriverError> {
        for _ in 0..PIN_TIMEOUT_ITERATIONS {
            if GICD_CTLR.read(distributor)? & GICD_CTLR_RWP == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(DriverError::Device)
    }

    fn wait_for_children_awake(redistributor: &MmioRegion) -> Result<(), DriverError> {
        for _ in 0..PIN_TIMEOUT_ITERATIONS {
            if GICR_WAKER.read(redistributor)? & GICR_WAKER_CHILDREN_ASLEEP == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(DriverError::Device)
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

    fn router_offset(number: u32) -> Result<usize, IrqError> {
        let index = usize::try_from(number).map_err(|_| IrqError::InvalidNumber)?;
        let index = index.checked_mul(8).ok_or(IrqError::InvalidNumber)?;
        ROUTER_WORD_BASE
            .checked_add(index)
            .ok_or(IrqError::InvalidNumber)
    }
}

fn mmio_error(_error: MmioError) -> IrqError {
    IrqError::Device
}

impl IrqController for GicV3 {
    fn info(&self) -> ControllerInfo {
        ControllerInfo {
            name: "gicv3",
            version: 3,
            grouping: "group1-ns",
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
        if number >= FIRST_SPI {
            let (offset, mask) = Self::bank_word(ENABLE_WORD_BASE, number)?;
            let (group_offset, group_mask) = Self::bank_word(GROUP_WORD_BASE, number)?;
            let current = self.distributor.read32(offset).map_err(mmio_error)?;
            let group = self.distributor.read32(group_offset).map_err(mmio_error)?;
            self.distributor
                .write32(group_offset, group | group_mask)
                .map_err(mmio_error)?;
            self.distributor
                .write32(offset, current | mask)
                .map_err(mmio_error)?;
            let router = Self::router_offset(number)?;
            // Affinity 0, CPU interface 0, no 1-of-N routing.
            self.distributor.write32(router, 0).map_err(mmio_error)?;
            let router_upper = router.checked_add(4).ok_or(IrqError::InvalidNumber)?;
            self.distributor
                .write32(router_upper, 0)
                .map_err(mmio_error)?;
        } else {
            let base = SGI_FRAME_BASE
                .checked_add(ENABLE_WORD_BASE)
                .ok_or(IrqError::InvalidNumber)?;
            let (offset, mask) = Self::bank_word(base, number)?;
            let group_base = SGI_FRAME_BASE
                .checked_add(GROUP_WORD_BASE)
                .ok_or(IrqError::InvalidNumber)?;
            let (group_offset, group_mask) = Self::bank_word(group_base, number)?;
            let current = self.redistributor.read32(offset).map_err(mmio_error)?;
            let group = self
                .redistributor
                .read32(group_offset)
                .map_err(mmio_error)?;
            self.redistributor
                .write32(group_offset, group | group_mask)
                .map_err(mmio_error)?;
            self.redistributor
                .write32(offset, current | mask)
                .map_err(mmio_error)?;
        }
        Ok(())
    }

    fn disable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let base = if number >= FIRST_SPI {
            DISABLE_WORD_BASE
        } else {
            SGI_FRAME_BASE
                .checked_add(DISABLE_WORD_BASE)
                .ok_or(IrqError::InvalidNumber)?
        };
        let (offset, mask) = Self::bank_word(base, number)?;
        let region = if number >= FIRST_SPI {
            &self.distributor
        } else {
            &self.redistributor
        };
        // ICENABLER bits are write-one-to-clear, so write only the target bit.
        region.write32(offset, mask).map_err(mmio_error)?;
        Ok(())
    }

    fn set_priority(&mut self, number: u32, priority: u8) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        if number >= FIRST_SPI {
            let offset = Self::byte_offset(PRIORITY_BYTE_BASE, number)?;
            self.distributor
                .write8(offset, priority)
                .map_err(mmio_error)?;
        } else {
            let base = SGI_FRAME_BASE
                .checked_add(PRIORITY_BYTE_BASE)
                .ok_or(IrqError::InvalidNumber)?;
            let offset = Self::byte_offset(base, number)?;
            self.redistributor
                .write8(offset, priority)
                .map_err(mmio_error)?;
        }
        Ok(())
    }

    fn claim(&mut self) -> Result<Option<u32>, IrqError> {
        framework::gicv3::claim().map_err(|_| IrqError::Device)
    }

    fn eoi(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        framework::gicv3::eoi(number).map_err(|_| IrqError::Device)
    }
}

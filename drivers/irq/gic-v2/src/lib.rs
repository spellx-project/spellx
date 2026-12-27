// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::cpu;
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
const MAX_INTERFACES: usize = 8;
const ALL_INTERFACES: u8 = 0xff;
const INTID_MASK: u32 = 0x3ff;

pub struct GicV2 {
    distributor: MmioRegion,
    cpu: MmioRegion,
    /// The bit of each CPU in the registers that name CPUs, 0 until it is known. The SoC
    /// decides which one it is, and the devicetree does not say it.
    interfaces: [u8; MAX_INTERFACES],
    /// The one of the CPU that has probed the controller, for a CPU whose bit is not known.
    first: u8,
    /// What each CPU has read last from GICC_IAR. The end of a software interrupt has to
    /// name the CPU that sent it, as this value does.
    claimed: [u32; MAX_INTERFACES],
}

impl GicV2 {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let distributor = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let interface = resources.mmio2.ok_or(DriverError::MissingMmio2)?;
        GICD_CTLR.validate(&distributor)?;
        GICD_ISENABLER.validate(&distributor)?;
        GICD_ICENABLER.validate(&distributor)?;
        GICD_IPRIORITYR.validate(&distributor)?;
        GICD_ITARGETSR.validate(&distributor)?;
        GICC_CTLR.validate(&interface)?;
        GICC_PMR.validate(&interface)?;
        GICC_IAR.validate(&interface)?;
        GICC_EOIR.validate(&interface)?;

        // Match Linux drivers/irqchip/irq-gic.c gic_dist_init(): write only the
        // forwarding enable bit and never program GICD_IGROUPR. Grouping is
        // firmware policy, and the GICD_CTLR bit is banked per security view.
        GICD_CTLR.write(&distributor, GICD_CTLR_FORWARD_ENABLE)?;
        GICC_PMR.write(&interface, 0xff)?;
        GICC_CTLR.write(&interface, 1)?;
        let own = own_interface(&distributor)?;
        let mut interfaces = [0; MAX_INTERFACES];
        if let Some(slot) = interfaces.get_mut(cpu::current_id()) {
            *slot = own;
        }
        Ok(Self {
            distributor,
            cpu: interface,
            interfaces,
            // With a single CPU the registers read as 0 and are ignored.
            first: if own == 0 { 1 } else { own },
            claimed: [0; MAX_INTERFACES],
        })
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

/// Asks the controller for the bit of the calling CPU. Each CPU reads its own in the fields
/// of the interrupts that belong to a single CPU, but not in every field on every SoC.
fn own_interface(distributor: &MmioRegion) -> Result<u8, MmioError> {
    for number in 0..FIRST_SPI as usize {
        let interface = distributor.read8(TARGET_BYTE_BASE + number)?;
        if interface != 0 {
            return Ok(interface);
        }
    }
    Ok(0)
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

    fn set_target(&mut self, number: u32, cpu: usize) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        if number < FIRST_SPI {
            // Every CPU has its own.
            return Ok(());
        }
        let known = self
            .interfaces
            .get(cpu)
            .filter(|interface| **interface != 0);
        let interface = known.copied().unwrap_or(self.first);
        let target = Self::byte_offset(TARGET_BYTE_BASE, number)?;
        self.distributor
            .write8(target, interface)
            .map_err(mmio_error)
    }

    fn enable(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let (offset, mask) = Self::bank_word(ENABLE_WORD_BASE, number)?;
        let current = self.distributor.read32(offset).map_err(mmio_error)?;
        self.distributor
            .write32(offset, current | mask)
            .map_err(mmio_error)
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
        let number = raw & INTID_MASK;
        if number >= SPURIOUS_MIN {
            return Ok(None);
        }
        if let Some(claimed) = self.claimed.get_mut(cpu::current_id()) {
            *claimed = raw;
        }
        Ok(Some(number))
    }

    fn eoi(&mut self, number: u32) -> Result<(), IrqError> {
        let number = Self::valid_intid(number)?;
        let claimed = self.claimed.get(cpu::current_id()).copied();
        let value = claimed.filter(|claimed| claimed & INTID_MASK == number);
        GICC_EOIR
            .write(&self.cpu, value.unwrap_or(number))
            .map_err(mmio_error)
    }

    fn init_cpu(&mut self) -> Result<(), IrqError> {
        GICC_PMR.write(&self.cpu, 0xff).map_err(mmio_error)?;
        GICC_CTLR.write(&self.cpu, 1).map_err(mmio_error)?;
        let own = own_interface(&self.distributor).map_err(mmio_error)?;
        if let Some(slot) = self.interfaces.get_mut(cpu::current_id()) {
            *slot = own;
        }
        Ok(())
    }

    fn send_ipi(&mut self, target_cpu: usize, number: u32) -> Result<(), IrqError> {
        let Some(&interface) = self.interfaces.get(target_cpu) else {
            return Err(IrqError::InvalidNumber);
        };
        if number >= 16 {
            return Err(IrqError::InvalidNumber);
        }
        // As long as the bit is not known, everybody gets it, and so does the target.
        let targets = if interface == 0 {
            ALL_INTERFACES
        } else {
            interface
        };
        self.distributor
            .write32(GICD_SGIR, number | u32::from(targets) << 16)
            .map_err(mmio_error)
    }
}

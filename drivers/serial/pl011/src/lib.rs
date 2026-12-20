// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, Irq, MmioRegion, Register32, Resources};
use serial::{Serial, SerialError};

const UARTDR: Register32<0x000> = Register32::new();
const UARTFR: Register32<0x018> = Register32::new();
const TXFF: u32 = 1 << 5;

pub struct Pl011 {
    mmio: MmioRegion,
    irq: Irq,
}

impl Pl011 {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = match resources.mmio {
            Some(mmio) => mmio,
            None => return Err(DriverError::MissingMmio),
        };
        let irq = match resources.irq {
            Some(irq) => irq,
            None => return Err(DriverError::MissingIrq),
        };
        UARTDR.validate(&mmio)?;
        UARTFR.validate(&mmio)?;
        Ok(Self { mmio, irq })
    }

    pub fn irq(&self) -> &Irq {
        &self.irq
    }
}

impl Serial for Pl011 {
    async fn write<'a>(&'a mut self, bytes: &'a [u8]) -> Result<(), SerialError> {
        for &byte in bytes {
            // Interrupts are not wired yet, so transmit readiness is polled.
            while UARTFR.read(&self.mmio)? & TXFF != 0 {
                core::hint::spin_loop();
            }
            UARTDR.write(&self.mmio, u32::from(byte))?;
        }
        Ok(())
    }
}

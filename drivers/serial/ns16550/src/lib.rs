// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, Irq, MmioRegion, Register8, Resources};
use serial::{Serial, SerialError};

const THR: Register8<0x0> = Register8::new();
const LSR: Register8<0x5> = Register8::new();
const THRE: u8 = 1 << 5;

pub struct Ns16550 {
    mmio: MmioRegion,
    irq: Irq,
}

impl Ns16550 {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = match resources.mmio {
            Some(mmio) => mmio,
            None => return Err(DriverError::MissingMmio),
        };
        let irq = match resources.irq {
            Some(irq) => irq,
            None => return Err(DriverError::MissingIrq),
        };
        THR.validate(&mmio)?;
        LSR.validate(&mmio)?;
        Ok(Self { mmio, irq })
    }

    pub fn irq(&self) -> &Irq {
        &self.irq
    }
}

impl Serial for Ns16550 {
    async fn write<'a>(&'a mut self, bytes: &'a [u8]) -> Result<(), SerialError> {
        for &byte in bytes {
            // Interrupts are not wired yet, so transmit readiness is polled.
            while LSR.read(&self.mmio)? & THRE == 0 {
                core::hint::spin_loop();
            }
            THR.write(&self.mmio, byte)?;
        }
        Ok(())
    }
}

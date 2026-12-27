// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, Irq, MmioRegion, Register32, Resources};
use serial::{Serial, SerialError};

const UARTDR: Register32<0x000> = Register32::new();
const UARTFR: Register32<0x018> = Register32::new();
const UARTLCR_H: Register32<0x02c> = Register32::new();
const UARTCR: Register32<0x030> = Register32::new();
const UARTIMSC: Register32<0x038> = Register32::new();
const UARTRIS: Register32<0x03c> = Register32::new();
const UARTMIS: Register32<0x040> = Register32::new();
const UARTICR: Register32<0x044> = Register32::new();

const TXFF: u32 = 1 << 5;
const RXFE: u32 = 1 << 4;
const RXIM: u32 = 1 << 4;
const TXIM: u32 = 1 << 5;
const RTIM: u32 = 1 << 6;
const RXIC: u32 = 1 << 4;
const TXIC: u32 = 1 << 5;
const RTIC: u32 = 1 << 6;
const UARTEN: u32 = 1 << 0;
const TXE: u32 = 1 << 8;
const RXE: u32 = 1 << 9;
const LCR_H_8N1: u32 = 0x70;
const ICR_ALL: u32 = 0x7ff;
const CR_ENABLE: u32 = UARTEN | TXE | RXE;

pub struct Pl011 {
    mmio: MmioRegion,
    /// Until somebody listens.
    irq: Option<Irq>,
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
        UARTLCR_H.validate(&mmio)?;
        UARTCR.validate(&mmio)?;
        UARTIMSC.validate(&mmio)?;
        UARTRIS.validate(&mmio)?;
        UARTMIS.validate(&mmio)?;
        UARTICR.validate(&mmio)?;
        UARTIMSC.write(&mmio, 0)?;
        UARTICR.write(&mmio, ICR_ALL)?;
        UARTLCR_H.write(&mmio, LCR_H_8N1)?;
        UARTCR.write(&mmio, CR_ENABLE)?;
        Ok(Self {
            mmio,
            irq: Some(irq),
        })
    }
}

fn interrupts_available() -> bool {
    framework::irq::controller_ready() && framework::arch::interrupts_enabled()
}

impl Serial for Pl011 {
    async fn write<'a>(&'a mut self, bytes: &'a [u8]) -> Result<(), SerialError> {
        let mut index = 0usize;
        while let Some(&byte) = bytes.get(index) {
            if UARTFR.read(&self.mmio)? & TXFF != 0 {
                if let Some(irq) = self.irq.as_ref().filter(|_| interrupts_available()) {
                    UARTIMSC.write(&self.mmio, TXIM)?;
                    let result = irq.wait().await;
                    UARTIMSC.write(&self.mmio, 0)?;
                    UARTICR.write(&self.mmio, TXIC)?;
                    result.map_err(|_| SerialError::Device)?;
                    irq.had_reason(UARTFR.read(&self.mmio)? & TXFF == 0);
                } else {
                    core::hint::spin_loop();
                }
                continue;
            }
            UARTDR.write(&self.mmio, u32::from(byte))?;
            index += 1;
        }
        Ok(())
    }

    fn listen(&mut self) -> Result<Irq, SerialError> {
        let irq = self.irq.take().ok_or(SerialError::Unsupported)?;
        // The buffer interrupts when it is half full, or after a pause with something in it.
        UARTIMSC.write(&self.mmio, RXIM | RTIM)?;
        Ok(irq)
    }

    fn read_ready(&mut self, bytes: &mut [u8]) -> Result<usize, SerialError> {
        // First, so that a byte that arrives during the loop interrupts again.
        UARTICR.write(&self.mmio, RXIC | RTIC)?;
        let mut count = 0;
        for slot in bytes {
            if UARTFR.read(&self.mmio)? & RXFE != 0 {
                break;
            }
            *slot = (UARTDR.read(&self.mmio)? & 0xff) as u8;
            count += 1;
        }
        Ok(count)
    }
}

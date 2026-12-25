// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, Irq, MmioRegion, Register8, Resources};
use serial::{Serial, SerialError};

const RBR: Register8<0x0> = Register8::new();
const THR: Register8<0x0> = Register8::new();
const IER: Register8<0x1> = Register8::new();
const FCR: Register8<0x2> = Register8::new();
const LCR: Register8<0x3> = Register8::new();
const MCR: Register8<0x4> = Register8::new();
const LSR: Register8<0x5> = Register8::new();

const RDAIE: u8 = 1 << 0;
const THREIE: u8 = 1 << 1;
const DR: u8 = 1 << 0;
const THRE: u8 = 1 << 5;
const LCR_8N1: u8 = 0x03;
const FCR_FIFO: u8 = 0xc7;
const MCR_INIT: u8 = 0x0b;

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
        RBR.validate(&mmio)?;
        THR.validate(&mmio)?;
        IER.validate(&mmio)?;
        FCR.validate(&mmio)?;
        LCR.validate(&mmio)?;
        MCR.validate(&mmio)?;
        LSR.validate(&mmio)?;
        IER.write(&mmio, 0)?;
        LCR.write(&mmio, LCR_8N1)?;
        FCR.write(&mmio, FCR_FIFO)?;
        MCR.write(&mmio, MCR_INIT)?;
        Ok(Self { mmio, irq })
    }

    pub fn irq(&self) -> &Irq {
        &self.irq
    }
}

fn interrupts_available() -> bool {
    framework::irq::controller_ready() && framework::arch::interrupts_enabled()
}

impl Serial for Ns16550 {
    async fn write<'a>(&'a mut self, bytes: &'a [u8]) -> Result<(), SerialError> {
        let mut index = 0usize;
        while let Some(&byte) = bytes.get(index) {
            if LSR.read(&self.mmio)? & THRE == 0 {
                if interrupts_available() {
                    IER.write(&self.mmio, THREIE)?;
                    let result = self.irq.wait().await;
                    IER.write(&self.mmio, 0)?;
                    result.map_err(|_| SerialError::Device)?;
                    self.irq.had_reason(LSR.read(&self.mmio)? & THRE != 0);
                } else {
                    core::hint::spin_loop();
                }
                continue;
            }
            THR.write(&self.mmio, byte)?;
            index += 1;
        }
        IER.write(&self.mmio, 0)?;
        Ok(())
    }

    async fn read<'a>(&'a mut self, bytes: &'a mut [u8]) -> Result<usize, SerialError> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut written = 0usize;
        while written < bytes.len() {
            while LSR.read(&self.mmio)? & DR == 0 {
                if interrupts_available() {
                    IER.write(&self.mmio, RDAIE)?;
                    let result = self.irq.wait().await;
                    IER.write(&self.mmio, 0)?;
                    result.map_err(|_| SerialError::Device)?;
                    self.irq.had_reason(LSR.read(&self.mmio)? & DR != 0);
                } else {
                    core::hint::spin_loop();
                }
            }
            while written < bytes.len() && LSR.read(&self.mmio)? & DR != 0 {
                let data = RBR.read(&self.mmio)?;
                if let Some(slot) = bytes.get_mut(written) {
                    *slot = data;
                    written += 1;
                } else {
                    break;
                }
            }
            if written > 0 {
                break;
            }
        }
        IER.write(&self.mmio, 0)?;
        Ok(written)
    }
}

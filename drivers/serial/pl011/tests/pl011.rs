// SPDX-License-Identifier: GPL-2.0-only

use framework::executor::block_on;
use framework::testing::{fake_irq, fake_mmio};
use framework::{DriverError, Resources};
use pl011::Pl011;
use serial::Serial;

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let resources = Resources {
        mmio: None,
        irq: Some(fake_irq(33)),
    };
    assert!(matches!(
        Pl011::probe(resources),
        Err(DriverError::MissingMmio)
    ));
}

#[test]
fn probe_without_irq_reports_missing_irq() {
    let (mmio, _fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        irq: None,
    };
    assert!(matches!(
        Pl011::probe(resources),
        Err(DriverError::MissingIrq)
    ));
}

#[test]
fn probe_keeps_irq_number() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        irq: Some(fake_irq(33)),
    };
    let uart = Pl011::probe(resources)?;
    assert_eq!(uart.irq().number(), 33);
    Ok(())
}

#[test]
fn write_sends_bytes_to_data_register() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        irq: Some(fake_irq(33)),
    };
    let mut uart = Pl011::probe(resources)?;
    assert!(block_on(uart.write(b"Hi")).is_ok());
    assert_eq!(fake.read_u32(0x000), Some(u32::from(b'i')));
    Ok(())
}

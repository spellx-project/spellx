// SPDX-License-Identifier: GPL-2.0-only

use framework::executor::block_on;
use framework::testing::{fake_irq, fake_mmio};
use framework::{DriverError, MmioError, Resources};
use pl011::Pl011;
use serial::{Serial, SerialError};

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let resources = Resources {
        mmio: None,
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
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
        mmio2: None,
        irq: None,
        dma: None,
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
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    let mut uart = Pl011::probe(resources)?;
    assert_eq!(uart.listen().map(|irq| irq.number()), Ok(33));
    Ok(())
}

#[test]
fn probe_initializes_uart() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    Pl011::probe(resources)?;
    assert_eq!(fake.read_u32(0x02c), Some(0x70));
    assert_eq!(fake.read_u32(0x030), Some((1 << 0) | (1 << 8) | (1 << 9)));
    assert_eq!(fake.read_u32(0x038), Some(0));
    assert_eq!(fake.read_u32(0x044), Some(0x7ff));
    Ok(())
}

#[test]
fn probe_rejects_too_small_mmio_region() {
    for len in [0x1c, 0x47] {
        let (mmio, _fake) = fake_mmio(len);
        let resources = Resources {
            mmio: Some(mmio),
            mmio2: None,
            irq: Some(fake_irq(33)),
            dma: None,
        };
        assert!(matches!(
            Pl011::probe(resources),
            Err(DriverError::Mmio(MmioError::OutOfBounds))
        ));
    }
}

#[test]
fn probe_accepts_minimum_mmio_region() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x48);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    Pl011::probe(resources)?;
    Ok(())
}

#[test]
fn write_sends_bytes_to_data_register() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    let mut uart = Pl011::probe(resources)?;
    assert!(block_on(uart.write(b"Hi")).is_ok());
    assert_eq!(fake.read_u32(0x000), Some(u32::from(b'i')));
    Ok(())
}

#[test]
fn read_returns_available_bytes() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x1000);
    assert!(fake.write_u32(0x000, u32::from(b'Z')));
    assert!(fake.write_u32(0x018, 0));
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    let mut uart = Pl011::probe(resources)?;
    let mut buffer = [0u8; 1];
    assert_eq!(uart.read_ready(&mut buffer), Ok(1));
    assert_eq!(buffer, *b"Z");
    assert_eq!(fake.read_u32(0x038), Some(0));
    Ok(())
}

#[test]
fn read_empty_buffer_returns_zero() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    };
    let mut uart = Pl011::probe(resources)?;
    let mut buffer = [0u8; 0];
    assert_eq!(uart.read_ready(&mut buffer), Ok(0));
    Ok(())
}

#[test]
fn listening_leaves_the_interrupt_on_and_works_once() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x1000);
    let mut uart = Pl011::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: Some(fake_irq(33)),
        dma: None,
    })?;
    assert!(uart.listen().is_ok());
    assert!(block_on(uart.write(b"Hi")).is_ok());
    assert_eq!(fake.read_u32(0x038), Some(0x50));
    assert_eq!(uart.listen(), Err(SerialError::Unsupported));
    Ok(())
}

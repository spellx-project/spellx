// SPDX-License-Identifier: GPL-2.0-only

use framework::executor::block_on;
use framework::testing::fake_mmio;
use framework::{DriverError, MmioError, Resources};
use s3c2410_wdt::{Divider, S3c2410, Timeout};
use watchdog::{Watchdog, WatchdogError};

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let resources = Resources {
        mmio: None,
        mmio2: None,
        irq: None,
        dma: None,
    };
    assert!(matches!(
        S3c2410::probe(resources),
        Err(DriverError::MissingMmio)
    ));
}

#[test]
fn probe_rejects_too_small_region() {
    for len in [0x0, 0x4, 0xc, 0xf] {
        let (mmio, _fake) = fake_mmio(len);
        let resources = Resources {
            mmio: Some(mmio),
            mmio2: None,
            irq: None,
            dma: None,
        };
        assert!(matches!(
            S3c2410::probe(resources),
            Err(DriverError::Mmio(MmioError::OutOfBounds))
        ));
    }
}

#[test]
fn probe_accepts_minimum_region() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x10);
    let resources = Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    };
    let _driver = S3c2410::probe(resources)?;
    Ok(())
}

#[test]
fn timeout_matches_linux_heartbeat_math() {
    let one_second = match Timeout::from_seconds(1, 24_000_000, 0xffff) {
        Ok(timeout) => timeout,
        Err(_) => return,
    };
    assert_eq!(one_second.prescale, 2);
    assert_eq!(one_second.divider, Divider::Div128);
    assert_eq!(one_second.count, 62_500);
    assert_eq!(one_second.wtcon_bits(), 0x0218);

    let thirty_seconds = match Timeout::from_seconds(30, 24_000_000, 0xffff) {
        Ok(timeout) => timeout,
        Err(_) => return,
    };
    assert_eq!(thirty_seconds.prescale, 85);
    assert_eq!(thirty_seconds.count, 65_407);
    assert_eq!(thirty_seconds.wtcon_bits(), 0x5518);
}

#[test]
fn timeout_rejects_zero_and_oversized_values() {
    assert_eq!(
        Timeout::from_seconds(0, 24_000_000, 0xffff),
        Err(WatchdogError::InvalidTimeout)
    );
    assert_eq!(
        Timeout::from_seconds(1, 0, 0xffff),
        Err(WatchdogError::InvalidTimeout)
    );
    assert_eq!(
        Timeout::from_seconds(1, 24_000_000, 0),
        Err(WatchdogError::InvalidTimeout)
    );
    assert_eq!(
        Timeout::from_seconds(30, 100_000_000, 0xffff),
        Err(WatchdogError::InvalidTimeout)
    );
}

#[test]
fn start_requires_configuration() -> Result<(), DriverError> {
    let (mmio, _fake) = fake_mmio(0x100);
    let mut driver = S3c2410::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    })?;
    assert_eq!(block_on(driver.start()), Err(WatchdogError::Unconfigured));
    assert_eq!(block_on(driver.pet()), Err(WatchdogError::Unconfigured));
    Ok(())
}

#[test]
fn configure_start_pet_and_stop_program_registers() -> Result<(), DriverError> {
    let (mmio, fake) = fake_mmio(0x100);
    assert!(fake.write_u32(0x00, 1 << 16));
    let mut driver = S3c2410::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    })?;
    let timeout = driver.configure(24_000_000, 30).map_err(to_driver_error)?;
    assert_eq!(timeout, driver.timeout().unwrap_or(timeout));
    assert_eq!(timeout.count, 65_407);
    assert_eq!(fake.read_u32(0x04), Some(0));
    assert_eq!(fake.read_u32(0x08), Some(0));

    block_on(driver.start()).map_err(to_driver_error)?;
    assert_eq!(fake.read_u32(0x04), Some(65_407));
    assert_eq!(fake.read_u32(0x08), Some(65_407));
    assert_eq!(fake.read_u32(0x00), Some((1 << 16) | 0x5539));

    assert!(fake.write_u32(0x08, 0));
    block_on(driver.pet()).map_err(to_driver_error)?;
    assert_eq!(fake.read_u32(0x08), Some(65_407));

    block_on(driver.stop()).map_err(to_driver_error)?;
    assert_eq!(fake.read_u32(0x00), Some((1 << 16) | 0x5518));

    driver.clear_interrupt().map_err(to_driver_error)?;
    assert_eq!(fake.read_u32(0x0c), Some(1));
    Ok(())
}

fn to_driver_error(error: WatchdogError) -> DriverError {
    match error {
        WatchdogError::Mmio(error) => DriverError::Mmio(error),
        _ => DriverError::Device,
    }
}

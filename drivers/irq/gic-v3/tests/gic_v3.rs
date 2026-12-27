// SPDX-License-Identifier: GPL-2.0-only

use std::sync::Mutex;

use framework::gicv3::testing;
use framework::testing::fake_mmio;
use framework::{DriverError, MmioError, Resources};
use gic_v3::GicV3;
use irq::{InterruptSpecifier, IrqController, IrqError};

static TEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug)]
enum TestError {
    Driver(DriverError),
    Irq(IrqError),
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Driver(error) => write!(f, "driver error: {error}"),
            Self::Irq(error) => write!(f, "irq error: {error}"),
        }
    }
}

impl From<DriverError> for TestError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error)
    }
}

impl From<IrqError> for TestError {
    fn from(error: IrqError) -> Self {
        Self::Irq(error)
    }
}

fn resources(
    distributor_len: usize,
    redistributor_len: usize,
) -> Result<
    (
        GicV3,
        framework::testing::FakeMmio,
        framework::testing::FakeMmio,
    ),
    DriverError,
> {
    let (distributor, fake_distributor) = fake_mmio(distributor_len);
    let (redistributor, fake_redistributor) = fake_mmio(redistributor_len);
    let gic = GicV3::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(redistributor),
        irq: None,
        dma: None,
    })?;
    Ok((gic, fake_distributor, fake_redistributor))
}

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let (redistributor, _fake) = fake_mmio(0x20000);
    let resources = Resources {
        mmio: None,
        mmio2: Some(redistributor),
        irq: None,
        dma: None,
    };
    assert!(matches!(
        GicV3::probe(resources),
        Err(DriverError::MissingMmio)
    ));
}

#[test]
fn probe_without_mmio2_reports_missing_mmio2() {
    let (distributor, _fake) = fake_mmio(0x10000);
    let resources = Resources {
        mmio: Some(distributor),
        mmio2: None,
        irq: None,
        dma: None,
    };
    assert!(matches!(
        GicV3::probe(resources),
        Err(DriverError::MissingMmio2)
    ));
}

#[test]
fn probe_rejects_small_regions() {
    let (distributor, _fake) = fake_mmio(0xfff0);
    let (redistributor, _fake_r) = fake_mmio(0x20000);
    assert!(matches!(
        GicV3::probe(Resources {
            mmio: Some(distributor),
            mmio2: Some(redistributor),
            irq: None,
            dma: None,
        }),
        Err(DriverError::Mmio(MmioError::OutOfBounds))
    ));

    let (distributor, _fake) = fake_mmio(0x10000);
    let (redistributor, _fake_r) = fake_mmio(0x1ffff);
    assert!(matches!(
        GicV3::probe(Resources {
            mmio: Some(distributor),
            mmio2: Some(redistributor),
            irq: None,
            dma: None,
        }),
        Err(DriverError::Mmio(MmioError::OutOfBounds))
    ));
}

#[test]
fn probe_initializes_distributor_and_redistributor() -> Result<(), TestError> {
    let (distributor, fake_distributor) = fake_mmio(0x10000);
    let (redistributor, fake_redistributor) = fake_mmio(0x20000);
    assert!(fake_distributor.write_u32(0x0000, 1));
    assert!(fake_redistributor.write_u32(0x0014, 0x102));
    GicV3::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(redistributor),
        irq: None,
        dma: None,
    })?;
    assert_eq!(fake_distributor.read_u32(0x0000), Some(0x13));
    assert_eq!(fake_redistributor.read_u32(0x0014), Some(0x100));
    Ok(())
}

#[test]
fn probe_times_out_when_rwp_never_clears() {
    let (distributor, fake_distributor) = fake_mmio(0x10000);
    let (redistributor, _fake_r) = fake_mmio(0x20000);
    assert!(fake_distributor.write_u32(0x0000, 1 << 31));
    assert!(matches!(
        GicV3::probe(Resources {
            mmio: Some(distributor),
            mmio2: Some(redistributor),
            irq: None,
            dma: None,
        }),
        Err(DriverError::Device)
    ));
}

#[test]
fn map_interrupt_translates_spi_and_ppi() -> Result<(), TestError> {
    let (gic, _distributor, _redistributor) = resources(0x10000, 0x20000)?;
    assert_eq!(gic.map_interrupt(InterruptSpecifier::new(&[0, 5, 4])?)?, 37);
    assert_eq!(gic.map_interrupt(InterruptSpecifier::new(&[1, 3, 4])?)?, 19);
    assert_eq!(
        gic.map_interrupt(InterruptSpecifier::new(&[0, 987, 4])?)?,
        1019
    );
    Ok(())
}

#[test]
fn map_interrupt_rejects_invalid_specifiers() -> Result<(), TestError> {
    let (gic, _distributor, _redistributor) = resources(0x10000, 0x20000)?;
    assert_eq!(
        gic.map_interrupt(InterruptSpecifier::new(&[0, 5])?),
        Err(IrqError::InvalidSpecifier)
    );
    assert_eq!(
        gic.map_interrupt(InterruptSpecifier::new(&[2, 5, 4])?),
        Err(IrqError::InvalidSpecifier)
    );
    assert_eq!(
        gic.map_interrupt(InterruptSpecifier::new(&[0, 988, 4])?),
        Err(IrqError::InvalidSpecifier)
    );
    assert_eq!(
        gic.map_interrupt(InterruptSpecifier::new(&[1, 16, 4])?),
        Err(IrqError::InvalidSpecifier)
    );
    Ok(())
}

#[test]
fn enable_spi_sets_bank_bit_and_writes_router() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _redistributor) = resources(0x10000, 0x20000)?;
    assert!(fake_distributor.write_u32(0x6128, 0xdead_beef));
    assert!(fake_distributor.write_u32(0x612c, 0x1234_5678));
    gic.set_target(37, 0)?;
    gic.enable(37)?;
    assert_eq!(fake_distributor.read_u32(0x84), Some(1 << 5));
    assert_eq!(fake_distributor.read_u32(0x104), Some(1 << 5));
    assert_eq!(fake_distributor.read_u32(0x6128), Some(0));
    assert_eq!(fake_distributor.read_u32(0x612c), Some(0));
    Ok(())
}

#[test]
fn an_interrupt_goes_to_the_affinity_of_its_cpu() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _redistributor) = resources(0x10000, 0x20000)?;
    framework::testing::fake_cpu(5, 0x01_0203);
    gic.set_target(37, 5)?;
    assert_eq!(fake_distributor.read_u32(0x6128), Some(0x01_0203));
    assert_eq!(fake_distributor.read_u32(0x612c), Some(0));
    // Interrupts of a single CPU have a fixed target.
    gic.set_target(19, 5)?;
    assert_eq!(fake_distributor.read_u32(0x6098), Some(0));
    assert_eq!(gic.set_target(1020, 0), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn enable_ppi_writes_redistributor_enable() -> Result<(), TestError> {
    let (mut gic, _distributor, fake_redistributor) = resources(0x10000, 0x20000)?;
    gic.enable(19)?;
    assert_eq!(fake_redistributor.read_u32(0x10080), Some(1 << 19));
    assert_eq!(fake_redistributor.read_u32(0x10100), Some(1 << 19));
    Ok(())
}

#[test]
fn disable_writes_clear_enable_bits() -> Result<(), TestError> {
    let (mut gic, fake_distributor, fake_redistributor) = resources(0x10000, 0x20000)?;
    gic.disable(37)?;
    assert_eq!(fake_distributor.read_u32(0x184), Some(1 << 5));
    gic.disable(19)?;
    assert_eq!(fake_redistributor.read_u32(0x10180), Some(1 << 19));
    assert_eq!(gic.disable(1020), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn set_priority_writes_spi_and_ppi_bytes() -> Result<(), TestError> {
    let (mut gic, fake_distributor, fake_redistributor) = resources(0x10000, 0x20000)?;
    gic.set_priority(37, 0x80)?;
    assert_eq!(fake_distributor.read_u8(0x425), Some(0x80));
    gic.set_priority(19, 0x40)?;
    assert_eq!(fake_redistributor.read_u8(0x10413), Some(0x40));
    assert_eq!(gic.set_priority(1020, 0x80), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn claim_and_eoi_use_cpu_interface_fake() -> Result<(), TestError> {
    let guard = TEST_LOCK.lock();
    if guard.is_err() {
        return Ok(());
    }
    let _guard = match guard {
        Ok(guard) => guard,
        Err(_) => return Ok(()),
    };
    testing::reset();
    let (mut gic, _distributor, _redistributor) = resources(0x10000, 0x20000)?;

    assert_eq!(gic.claim()?, None);
    testing::queue_claim(37);
    assert_eq!(gic.claim()?, Some(37));
    assert_eq!(gic.claim()?, None);
    gic.eoi(37)?;
    assert_eq!(testing::last_eoi(), Some(37));

    testing::set_claims(&[19, 1023]);
    assert_eq!(gic.claim()?, None);
    assert_eq!(gic.claim()?, Some(19));
    assert_eq!(gic.claim()?, None);

    testing::set_last_eoi(Some(9));
    assert_eq!(gic.eoi(1020), Err(IrqError::InvalidNumber));
    assert_eq!(testing::last_eoi(), Some(9));

    testing::reset();
    Ok(())
}

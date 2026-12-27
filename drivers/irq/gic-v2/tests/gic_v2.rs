// SPDX-License-Identifier: GPL-2.0-only

use framework::testing::fake_mmio;
use framework::{DriverError, MmioError, Resources};
use gic_v2::GicV2;
use irq::{InterruptSpecifier, IrqController, IrqError};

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
    cpu_len: usize,
) -> Result<
    (
        GicV2,
        framework::testing::FakeMmio,
        framework::testing::FakeMmio,
    ),
    DriverError,
> {
    let (distributor, fake_distributor) = fake_mmio(distributor_len);
    let (cpu, fake_cpu) = fake_mmio(cpu_len);
    let gic = GicV2::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    })?;
    Ok((gic, fake_distributor, fake_cpu))
}

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let (cpu, _fake) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: None,
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    };
    assert!(matches!(
        GicV2::probe(resources),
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
        GicV2::probe(resources),
        Err(DriverError::MissingMmio2)
    ));
}

#[test]
fn probe_rejects_too_small_distributor() {
    let (distributor, _fake) = fake_mmio(0x800);
    let (cpu, _fake_cpu) = fake_mmio(0x1000);
    let resources = Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    };
    assert!(matches!(
        GicV2::probe(resources),
        Err(DriverError::Mmio(MmioError::OutOfBounds))
    ));
}

#[test]
fn probe_rejects_too_small_cpu_interface() {
    let (distributor, _fake) = fake_mmio(0x10000);
    let (cpu, _fake_cpu) = fake_mmio(0x10);
    let resources = Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    };
    assert!(matches!(
        GicV2::probe(resources),
        Err(DriverError::Mmio(MmioError::OutOfBounds))
    ));
}

#[test]
fn probe_secure_view_enables_only_group0_forwarding() -> Result<(), TestError> {
    let (distributor, fake_distributor) = fake_mmio(0x10000);
    let (cpu, fake_cpu) = fake_mmio(0x1000);
    assert!(fake_distributor.write_u32(0x000, 0x2));
    assert!(fake_distributor.write_u32(0x080, 0xdead_beef));
    GicV2::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    })?;
    assert_eq!(fake_distributor.read_u32(0x000), Some(1));
    assert_eq!(fake_distributor.read_u32(0x080), Some(0xdead_beef));
    assert_eq!(fake_cpu.read_u32(0x004), Some(0xff));
    assert_eq!(fake_cpu.read_u32(0x000), Some(1));
    Ok(())
}

#[test]
fn probe_non_secure_view_enables_only_group1_forwarding_alias() -> Result<(), TestError> {
    let (distributor, fake_distributor) = fake_mmio(0x10000);
    let (cpu, fake_cpu) = fake_mmio(0x1000);
    assert!(fake_distributor.write_u32(0x080, 0x55aa_55aa));
    GicV2::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    })?;
    assert_eq!(fake_distributor.read_u32(0x000), Some(1));
    assert_eq!(fake_distributor.read_u32(0x080), Some(0x55aa_55aa));
    assert_eq!(fake_cpu.read_u32(0x004), Some(0xff));
    assert_eq!(fake_cpu.read_u32(0x000), Some(1));
    Ok(())
}

#[test]
fn map_interrupt_translates_spi_and_ppi() -> Result<(), TestError> {
    let (gic, _distributor, _cpu) = resources(0x10000, 0x1000)?;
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
    let (gic, _distributor, _cpu) = resources(0x10000, 0x1000)?;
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
fn enable_spi_sets_bank_bit_and_routes_to_a_single_cpu() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources(0x10000, 0x1000)?;
    gic.set_target(37, 0)?;
    gic.enable(37)?;
    assert_eq!(fake_distributor.read_u32(0x104), Some(1 << 5));
    assert_eq!(fake_distributor.read_u8(0x825), Some(0x01));
    // Interrupts of a single CPU have a fixed target.
    gic.set_target(19, 0)?;
    assert_eq!(fake_distributor.read_u8(0x813), Some(0));
    assert_eq!(gic.set_target(1020, 0), Err(IrqError::InvalidNumber));
    Ok(())
}

/// Plays a CPU whose bit is the third one, as the calling CPU reads it.
fn resources_of_third_interface() -> Result<
    (
        GicV2,
        framework::testing::FakeMmio,
        framework::testing::FakeMmio,
    ),
    DriverError,
> {
    let (distributor, fake_distributor) = fake_mmio(0x10000);
    let (cpu, fake_cpu) = fake_mmio(0x1000);
    // Some controllers leave the first fields empty.
    for offset in 0x810..0x820 {
        assert!(fake_distributor.write_u8(offset, 1 << 2));
    }
    let gic = GicV2::probe(Resources {
        mmio: Some(distributor),
        mmio2: Some(cpu),
        irq: None,
        dma: None,
    })?;
    Ok((gic, fake_distributor, fake_cpu))
}

#[test]
fn an_interrupt_goes_to_the_bit_of_its_cpu() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources_of_third_interface()?;
    let own = framework::cpu::current_id();
    gic.set_target(37, own)?;
    assert_eq!(fake_distributor.read_u8(0x825), Some(1 << 2));
    // The bit of the next CPU is not known yet.
    gic.set_target(38, own + 1)?;
    assert_eq!(fake_distributor.read_u8(0x826), Some(1 << 2));
    Ok(())
}

#[test]
fn an_ipi_goes_only_to_its_target_once_that_is_known() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources_of_third_interface()?;
    let own = framework::cpu::current_id();
    gic.send_ipi(own, 3)?;
    assert_eq!(fake_distributor.read_u32(0xf00), Some(1 << 18 | 3));
    gic.send_ipi(own + 1, 3)?;
    assert_eq!(fake_distributor.read_u32(0xf00), Some(0xff << 16 | 3));
    assert_eq!(gic.send_ipi(8, 3), Err(IrqError::InvalidNumber));
    assert_eq!(gic.send_ipi(0, 16), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn the_end_of_an_ipi_names_its_sender() -> Result<(), TestError> {
    let (mut gic, _distributor, fake_cpu) = resources(0x10000, 0x1000)?;
    let from_fifth = 5 << 10 | 1;
    assert!(fake_cpu.write_u32(0x00c, from_fifth));
    assert_eq!(gic.claim()?, Some(1));
    gic.eoi(1)?;
    assert_eq!(fake_cpu.read_u32(0x010), Some(from_fifth));
    Ok(())
}

#[test]
fn enable_ppi_sets_shared_bank_bit() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources(0x10000, 0x1000)?;
    gic.enable(19)?;
    assert_eq!(fake_distributor.read_u32(0x100), Some(1 << 19));
    Ok(())
}

#[test]
fn disable_writes_clear_enable_bit() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources(0x10000, 0x1000)?;
    gic.disable(37)?;
    assert_eq!(fake_distributor.read_u32(0x184), Some(1 << 5));
    assert_eq!(gic.disable(1020), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn set_priority_writes_priority_byte() -> Result<(), TestError> {
    let (mut gic, fake_distributor, _cpu) = resources(0x10000, 0x1000)?;
    gic.set_priority(37, 0x80)?;
    assert_eq!(fake_distributor.read_u8(0x425), Some(0x80));
    assert_eq!(gic.set_priority(1020, 0x80), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn claim_reads_iar_and_reports_spurious_as_none() -> Result<(), TestError> {
    let (mut gic, _distributor, fake_cpu) = resources(0x10000, 0x1000)?;
    assert_eq!(gic.claim()?, Some(0));
    assert!(fake_cpu.write_u32(0x00c, 1023));
    assert_eq!(gic.claim()?, None);
    assert!(fake_cpu.write_u32(0x00c, 1020));
    assert_eq!(gic.claim()?, None);
    assert!(fake_cpu.write_u32(0x00c, 0x400 | 37));
    assert_eq!(gic.claim()?, Some(37));
    Ok(())
}

#[test]
fn eoi_writes_eoir_and_validates_number() -> Result<(), TestError> {
    let (mut gic, _distributor, fake_cpu) = resources(0x10000, 0x1000)?;
    gic.eoi(37)?;
    assert_eq!(fake_cpu.read_u32(0x010), Some(37));
    assert_eq!(gic.eoi(1020), Err(IrqError::InvalidNumber));
    Ok(())
}

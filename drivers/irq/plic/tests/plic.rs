// SPDX-License-Identifier: GPL-2.0-only

use framework::testing::fake_mmio;
use framework::{DriverError, MmioError, Resources};
use irq::{InterruptSpecifier, IrqController, IrqError};
use plic::Plic;

const PLIC_MIN_LEN: usize = 0x201008;
const THRESHOLD: usize = 0x201000;
const CLAIM: usize = 0x201004;
const CONTEXT1_ENABLE: usize = 0x2080;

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

fn probe() -> Result<(Plic, framework::testing::FakeMmio), DriverError> {
    let (mmio, fake) = fake_mmio(PLIC_MIN_LEN);
    let plic = Plic::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    })?;
    Ok((plic, fake))
}

#[test]
fn probe_without_mmio_reports_missing_mmio() {
    let resources = Resources {
        mmio: None,
        mmio2: None,
        irq: None,
        dma: None,
    };
    assert!(matches!(
        Plic::probe(resources),
        Err(DriverError::MissingMmio)
    ));
}

#[test]
fn probe_rejects_too_small_region() {
    for len in [0, 0x1000, 0x201007] {
        let (mmio, _fake) = fake_mmio(len);
        let resources = Resources {
            mmio: Some(mmio),
            mmio2: None,
            irq: None,
            dma: None,
        };
        assert!(matches!(
            Plic::probe(resources),
            Err(DriverError::Mmio(MmioError::OutOfBounds))
        ));
    }
}

#[test]
fn probe_clears_context_threshold() -> Result<(), TestError> {
    let (mmio, fake) = fake_mmio(PLIC_MIN_LEN);
    assert!(fake.write_u32(THRESHOLD, 7));
    Plic::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    })?;
    assert_eq!(fake.read_u32(THRESHOLD), Some(0));
    Ok(())
}

#[test]
fn map_interrupt_accepts_valid_sources() -> Result<(), TestError> {
    let (plic, _fake) = probe()?;
    assert_eq!(plic.map_interrupt(InterruptSpecifier::new(&[5])?)?, 5);
    assert_eq!(plic.map_interrupt(InterruptSpecifier::new(&[1023])?)?, 1023);
    Ok(())
}

#[test]
fn map_interrupt_rejects_invalid_specifiers() -> Result<(), TestError> {
    let (plic, _fake) = probe()?;
    assert_eq!(
        plic.map_interrupt(InterruptSpecifier::new(&[5, 1])?),
        Err(IrqError::InvalidSpecifier)
    );
    assert_eq!(
        plic.map_interrupt(InterruptSpecifier::new(&[0])?),
        Err(IrqError::InvalidSpecifier)
    );
    assert_eq!(
        plic.map_interrupt(InterruptSpecifier::new(&[1024])?),
        Err(IrqError::InvalidSpecifier)
    );
    Ok(())
}

#[test]
fn enable_sets_default_priority_and_context_enable_bit() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    plic.enable(5)?;
    assert_eq!(fake.read_u32(4 * 5), Some(1));
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(1 << 5));
    Ok(())
}

#[test]
fn enable_keeps_configured_priority_and_supports_high_sources() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    assert!(fake.write_u32(4 * 33, 4));
    plic.enable(33)?;
    assert_eq!(fake.read_u32(4 * 33), Some(4));
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE + 4), Some(1 << 1));
    Ok(())
}

#[test]
fn disable_clears_only_selected_enable_bit() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    assert!(fake.write_u32(CONTEXT1_ENABLE, 0x21));
    plic.disable(5)?;
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(0x1));
    assert_eq!(plic.disable(0), Err(IrqError::InvalidNumber));
    assert_eq!(plic.disable(1024), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn set_priority_writes_source_priority() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    plic.set_priority(5, 0x7)?;
    assert_eq!(fake.read_u32(4 * 5), Some(7));
    assert_eq!(plic.set_priority(0, 0x7), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn claim_reads_claim_register_and_reports_zero_as_none() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    assert_eq!(plic.claim()?, None);
    assert!(fake.write_u32(CLAIM, 5));
    assert_eq!(plic.claim()?, Some(5));
    assert!(fake.write_u32(CLAIM, 1024));
    assert_eq!(plic.claim(), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn eoi_completes_source_and_validates_range() -> Result<(), TestError> {
    let (mut plic, fake) = probe()?;
    assert!(fake.write_u32(CLAIM, 0));
    plic.eoi(5)?;
    assert_eq!(fake.read_u32(CLAIM), Some(5));
    assert_eq!(plic.eoi(0), Err(IrqError::InvalidNumber));
    assert_eq!(plic.eoi(1024), Err(IrqError::InvalidNumber));
    Ok(())
}

#[test]
fn a_disabled_source_is_enabled_while_its_claim_completes() -> Result<(), TestError> {
    use std::sync::{Arc, Mutex};

    let (mut plic, fake) = probe()?;
    plic.enable(5)?;
    plic.enable(6)?;
    plic.disable(5)?;
    let enabled_at_completion = Arc::new(Mutex::new(None));
    let (seen, registers) = (enabled_at_completion.clone(), fake.clone());
    fake.on_write(move |offset, _| {
        if offset == CLAIM {
            *seen.lock().unwrap_or_else(|error| error.into_inner()) =
                registers.read_u32(CONTEXT1_ENABLE);
        }
    });
    plic.eoi(5)?;
    let seen = *enabled_at_completion
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    assert_eq!(seen, Some(1 << 5 | 1 << 6));
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(1 << 6));
    Ok(())
}

/// QEMU looks at waiting interrupts again after a write to the priority, but not after
/// one to the enable bits.
#[test]
fn enabling_a_source_ends_with_a_write_to_its_priority() -> Result<(), TestError> {
    use std::sync::{Arc, Mutex};

    let (mut plic, fake) = probe()?;
    plic.set_priority(5, 3)?;
    let writes = Arc::new(Mutex::new(Vec::new()));
    let seen = writes.clone();
    fake.on_write(move |offset, value| {
        let mut writes = seen.lock().unwrap_or_else(|error| error.into_inner());
        writes.push((offset, value));
    });
    plic.enable(5)?;
    let writes = writes.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(*writes, [(CONTEXT1_ENABLE, 1 << 5), (4 * 5, 3)]);
    Ok(())
}

#[test]
fn a_source_moves_to_the_context_of_another_cpu() -> Result<(), TestError> {
    const CONTEXT5_ENABLE: usize = 0x2280;
    framework::testing::fake_cpu(3, 2);
    // Without room for its context, everything stays with the first one.
    let (mut small, fake) = probe()?;
    small.set_target(5, 3)?;
    small.enable(5)?;
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(1 << 5));

    let (mmio, fake) = fake_mmio(0x206000);
    let mut plic = Plic::probe(Resources {
        mmio: Some(mmio),
        mmio2: None,
        irq: None,
        dma: None,
    })?;
    plic.set_target(5, 0)?;
    plic.enable(5)?;
    plic.enable(6)?;
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(3 << 5));
    plic.set_target(5, 3)?;
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(1 << 6));
    assert_eq!(fake.read_u32(CONTEXT5_ENABLE), Some(0));
    plic.enable(5)?;
    assert_eq!(fake.read_u32(CONTEXT5_ENABLE), Some(1 << 5));
    // This CPU, which is not the target, completes a claim from before.
    plic.eoi(5)?;
    assert_eq!(fake.read_u32(CLAIM), Some(5));
    assert_eq!(fake.read_u32(CONTEXT1_ENABLE), Some(1 << 6));
    assert_eq!(fake.read_u32(CONTEXT5_ENABLE), Some(1 << 5));
    plic.disable(5)?;
    assert_eq!(fake.read_u32(CONTEXT5_ENABLE), Some(0));
    assert_eq!(plic.set_target(0, 0), Err(IrqError::InvalidNumber));
    Ok(())
}

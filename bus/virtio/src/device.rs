// SPDX-License-Identifier: GPL-2.0-only

use framework::irq::IrqWait;
use framework::{Dma, DriverError, Irq, MmioRegion, Register32, Resources};

use crate::queue::Queue;
use crate::FEATURE_VERSION_1;

const MAGIC: Register32<0x000> = Register32::new();
const VERSION: Register32<0x004> = Register32::new();
const DEVICE_ID: Register32<0x008> = Register32::new();
const DEVICE_FEATURES: Register32<0x010> = Register32::new();
const DEVICE_FEATURES_SEL: Register32<0x014> = Register32::new();
const DRIVER_FEATURES: Register32<0x020> = Register32::new();
const DRIVER_FEATURES_SEL: Register32<0x024> = Register32::new();
const QUEUE_SEL: Register32<0x030> = Register32::new();
const QUEUE_NUM_MAX: Register32<0x034> = Register32::new();
const QUEUE_NUM: Register32<0x038> = Register32::new();
const QUEUE_READY: Register32<0x044> = Register32::new();
const QUEUE_NOTIFY: Register32<0x050> = Register32::new();
const INTERRUPT_STATUS: Register32<0x060> = Register32::new();
const INTERRUPT_ACK: Register32<0x064> = Register32::new();
const STATUS: Register32<0x070> = Register32::new();
const QUEUE_DESC_LOW: Register32<0x080> = Register32::new();
const QUEUE_DESC_HIGH: Register32<0x084> = Register32::new();
const QUEUE_DRIVER_LOW: Register32<0x090> = Register32::new();
const QUEUE_DRIVER_HIGH: Register32<0x094> = Register32::new();
const QUEUE_DEVICE_LOW: Register32<0x0a0> = Register32::new();
const QUEUE_DEVICE_HIGH: Register32<0x0a4> = Register32::new();
const CONFIG_GENERATION: Register32<0x0fc> = Register32::new();
const CONFIG: usize = 0x100;

/// "virt" in little-endian order.
const MAGIC_VALUE: u32 = 0x7472_6976;
/// Version 1 is the interface from before the specification.
const SUPPORTED_VERSION: u32 = 2;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_NEEDS_RESET: u32 = 64;
const STATUS_FAILED: u32 = 128;

const INTERRUPT_QUEUE: u32 = 1;
const INTERRUPT_CONFIG: u32 = 2;

/// Reads of a register before a device counts as stuck.
const POLL_LIMIT: usize = 100_000;

/// Why a device interrupted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupt {
    /// It has finished requests.
    pub queue: bool,
    /// Its configuration has changed.
    pub config: bool,
}

/// One slot that holds a device.
pub struct Device {
    mmio: MmioRegion,
    irq: Irq,
    dma: Dma,
    id: u32,
}

impl Device {
    /// Looks at a slot. An empty one is `DriverError::NotPresent`, because a board can
    /// have many slots without a device.
    pub fn open(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        // Every register below the configuration lies in front of this one.
        CONFIG_GENERATION.validate(&mmio)?;
        if MAGIC.read(&mmio)? != MAGIC_VALUE {
            return Err(DriverError::Device);
        }
        let id = DEVICE_ID.read(&mmio)?;
        if id == 0 {
            return Err(DriverError::NotPresent);
        }
        if VERSION.read(&mmio)? != SUPPORTED_VERSION {
            return Err(DriverError::UnsupportedVersion);
        }
        Ok(Self {
            mmio,
            irq: resources.irq.ok_or(DriverError::MissingIrq)?,
            dma: resources.dma.ok_or(DriverError::MissingDma)?,
            id,
        })
    }

    /// The kind of device, for example 2 for a disk.
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn dma(&self) -> Dma {
        self.dma
    }

    /// Resets the device and accepts the features of `wanted` that it offers. Returns
    /// the accepted ones.
    pub fn negotiate(&self, wanted: u64) -> Result<u64, DriverError> {
        self.reset()?;
        STATUS.write(&self.mmio, STATUS_ACKNOWLEDGE)?;
        self.add_status(STATUS_DRIVER)?;
        let mut offered = 0u64;
        for word in 0..2u32 {
            DEVICE_FEATURES_SEL.write(&self.mmio, word)?;
            offered |= u64::from(DEVICE_FEATURES.read(&self.mmio)?) << (32 * word);
        }
        let accepted = offered & (wanted | FEATURE_VERSION_1);
        if accepted & FEATURE_VERSION_1 == 0 {
            self.add_status(STATUS_FAILED)?;
            return Err(DriverError::UnsupportedVersion);
        }
        for word in 0..2u32 {
            DRIVER_FEATURES_SEL.write(&self.mmio, word)?;
            DRIVER_FEATURES.write(&self.mmio, (accepted >> (32 * word)) as u32)?;
        }
        self.add_status(STATUS_FEATURES_OK)?;
        if STATUS.read(&self.mmio)? & STATUS_FEATURES_OK == 0 {
            self.add_status(STATUS_FAILED)?;
            return Err(DriverError::Device);
        }
        Ok(accepted)
    }

    /// Sets up a queue of up to `size` descriptors.
    pub fn queue(&self, index: u32, size: u16) -> Result<Queue, DriverError> {
        QUEUE_SEL.write(&self.mmio, index)?;
        if QUEUE_READY.read(&self.mmio)? != 0 {
            return Err(DriverError::Device);
        }
        let available = QUEUE_NUM_MAX.read(&self.mmio)?.min(u32::from(size));
        // The size has to be a power of two.
        let size = match available.checked_ilog2() {
            Some(exponent) => 1u16 << exponent,
            None => return Err(DriverError::Device),
        };
        let queue = Queue::new(&self.dma, index, size)?;
        QUEUE_NUM.write(&self.mmio, u32::from(size))?;
        let descriptors = queue.descriptor_address()?;
        QUEUE_DESC_LOW.write(&self.mmio, descriptors.low())?;
        QUEUE_DESC_HIGH.write(&self.mmio, descriptors.high())?;
        let driver = queue.available_address()?;
        QUEUE_DRIVER_LOW.write(&self.mmio, driver.low())?;
        QUEUE_DRIVER_HIGH.write(&self.mmio, driver.high())?;
        let device = queue.used_address()?;
        QUEUE_DEVICE_LOW.write(&self.mmio, device.low())?;
        QUEUE_DEVICE_HIGH.write(&self.mmio, device.high())?;
        QUEUE_READY.write(&self.mmio, 1)?;
        Ok(queue)
    }

    /// Lets the device work. Its queues must exist by now.
    pub fn start(&self) -> Result<(), DriverError> {
        self.add_status(STATUS_DRIVER_OK)
    }

    /// Tells the device that a queue has new requests.
    pub fn notify(&self, queue: &Queue) -> Result<(), DriverError> {
        QUEUE_NOTIFY.write(&self.mmio, queue.index())?;
        Ok(())
    }

    /// Waits until the device interrupts.
    pub fn wait(&self) -> IrqWait<'_> {
        self.irq.wait()
    }

    /// Reads and clears the reason of an interrupt.
    pub fn take_interrupt(&self) -> Result<Interrupt, DriverError> {
        let status = INTERRUPT_STATUS.read(&self.mmio)?;
        let known = status & (INTERRUPT_QUEUE | INTERRUPT_CONFIG);
        self.irq.had_reason(known != 0);
        if known != 0 {
            INTERRUPT_ACK.write(&self.mmio, known)?;
        }
        Ok(Interrupt {
            queue: status & INTERRUPT_QUEUE != 0,
            config: status & INTERRUPT_CONFIG != 0,
        })
    }

    /// Whether the device has met an error that only a reset ends.
    pub fn has_failed(&self) -> Result<bool, DriverError> {
        Ok(STATUS.read(&self.mmio)? & STATUS_NEEDS_RESET != 0)
    }

    /// Resets the device. It does not touch its queues and buffers any more after a
    /// success.
    pub fn reset(&self) -> Result<(), DriverError> {
        STATUS.write(&self.mmio, 0)?;
        for _ in 0..POLL_LIMIT {
            if STATUS.read(&self.mmio)? == 0 {
                return Ok(());
            }
        }
        Err(DriverError::Device)
    }

    pub fn config_u32(&self, offset: usize) -> Result<u32, DriverError> {
        let offset = CONFIG.checked_add(offset).ok_or(DriverError::MissingMmio)?;
        Ok(self.mmio.read32(offset)?)
    }

    /// Reads a value that the device could change between the two halves.
    pub fn config_u64(&self, offset: usize) -> Result<u64, DriverError> {
        let high = offset.checked_add(4).ok_or(DriverError::MissingMmio)?;
        for _ in 0..POLL_LIMIT {
            let before = CONFIG_GENERATION.read(&self.mmio)?;
            let value =
                u64::from(self.config_u32(offset)?) | u64::from(self.config_u32(high)?) << 32;
            if CONFIG_GENERATION.read(&self.mmio)? == before {
                return Ok(value);
            }
        }
        Err(DriverError::Device)
    }

    fn add_status(&self, bits: u32) -> Result<(), DriverError> {
        let status = STATUS.read(&self.mmio)?;
        STATUS.write(&self.mmio, status | bits)?;
        Ok(())
    }
}

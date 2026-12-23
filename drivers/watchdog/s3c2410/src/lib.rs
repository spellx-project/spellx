// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, MmioRegion, Register32, Resources};
pub use watchdog::{Watchdog, WatchdogError};

const WTCON: Register32<0x00> = Register32::new();
const WTDAT: Register32<0x04> = Register32::new();
const WTCNT: Register32<0x08> = Register32::new();
const WTCLRINT: Register32<0x0c> = Register32::new();

const WTCON_RSTEN: u32 = 1 << 0;
const WTCON_INTEN: u32 = 1 << 2;
const WTCON_ENABLE: u32 = 1 << 5;
const WTCON_DIV_MASK: u32 = 0x3 << 3;
const WTCON_PRESCALE_MASK: u32 = 0xff << 8;

const WTCON_DIV16: u32 = 0 << 3;
const WTCON_DIV32: u32 = 1 << 3;
const WTCON_DIV64: u32 = 2 << 3;
const WTCON_DIV128: u32 = 3 << 3;

const WTCON_PRESCALE_MAX: u32 = 0xff;
const WTCON_CONFIG_MASK: u32 =
    WTCON_RSTEN | WTCON_INTEN | WTCON_ENABLE | WTCON_DIV_MASK | WTCON_PRESCALE_MASK;

const WTCNT_MAXCNT_16: u32 = 0xffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Divider {
    Div16,
    Div32,
    Div64,
    Div128,
}

impl Divider {
    pub const fn bits(self) -> u32 {
        match self {
            Self::Div16 => WTCON_DIV16,
            Self::Div32 => WTCON_DIV32,
            Self::Div64 => WTCON_DIV64,
            Self::Div128 => WTCON_DIV128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout {
    pub prescale: u8,
    pub divider: Divider,
    pub count: u32,
}

impl Timeout {
    /// Converts a timeout in seconds into the prescaler and counter values
    /// used by the Samsung watchdog block. The divider is fixed at 128 as in
    /// Linux `s3c2410wdt_set_heartbeat()`; larger timeouts are reached by
    /// dividing the counter further with the prescaler.
    pub fn from_seconds(
        timeout_sec: u32,
        source_hz: u32,
        max_count: u32,
    ) -> Result<Self, WatchdogError> {
        if timeout_sec == 0 || source_hz == 0 || max_count == 0 {
            return Err(WatchdogError::InvalidTimeout);
        }
        let base_freq = u64::from(source_hz).div_ceil(128);
        let total = u64::from(timeout_sec)
            .checked_mul(base_freq)
            .ok_or(WatchdogError::InvalidTimeout)?;
        let divisor = if total > u64::from(max_count) {
            total.div_ceil(u64::from(max_count))
        } else {
            1
        };
        if divisor > u64::from(WTCON_PRESCALE_MAX) + 1 {
            return Err(WatchdogError::InvalidTimeout);
        }
        let count = total.div_ceil(divisor);
        let count = u32::try_from(count).map_err(|_| WatchdogError::InvalidTimeout)?;
        if count == 0 || count > max_count {
            return Err(WatchdogError::InvalidTimeout);
        }
        let prescale = u8::try_from(divisor - 1).map_err(|_| WatchdogError::InvalidTimeout)?;
        Ok(Self {
            prescale,
            divider: Divider::Div128,
            count,
        })
    }

    pub const fn wtcon_bits(self) -> u32 {
        (self.prescale as u32) << 8 | self.divider.bits()
    }
}

pub struct S3c2410Wdt {
    mmio: MmioRegion,
    timeout: Option<Timeout>,
}

impl S3c2410Wdt {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        WTCON.validate(&mmio)?;
        WTDAT.validate(&mmio)?;
        WTCNT.validate(&mmio)?;
        WTCLRINT.validate(&mmio)?;
        Ok(Self {
            mmio,
            timeout: None,
        })
    }

    pub fn configure(
        &mut self,
        source_hz: u32,
        timeout_sec: u32,
    ) -> Result<Timeout, WatchdogError> {
        let timeout = Timeout::from_seconds(timeout_sec, source_hz, WTCNT_MAXCNT_16)?;
        self.timeout = Some(timeout);
        Ok(timeout)
    }

    pub fn timeout(&self) -> Option<Timeout> {
        self.timeout
    }

    pub fn clear_interrupt(&mut self) -> Result<(), WatchdogError> {
        WTCLRINT.write(&self.mmio, 1)?;
        Ok(())
    }
}

impl Watchdog for S3c2410Wdt {
    async fn start(&mut self) -> Result<(), WatchdogError> {
        let timeout = self.timeout.ok_or(WatchdogError::Unconfigured)?;
        let current = WTCON.read(&self.mmio)?;
        let mut value = current & !WTCON_CONFIG_MASK;
        value |= WTCON_ENABLE | WTCON_RSTEN | timeout.wtcon_bits();
        WTDAT.write(&self.mmio, timeout.count)?;
        WTCNT.write(&self.mmio, timeout.count)?;
        WTCON.write(&self.mmio, value)?;
        Ok(())
    }

    async fn stop(&mut self) -> Result<(), WatchdogError> {
        let current = WTCON.read(&self.mmio)?;
        let value = current & !(WTCON_ENABLE | WTCON_RSTEN);
        WTCON.write(&self.mmio, value)?;
        Ok(())
    }

    async fn pet(&mut self) -> Result<(), WatchdogError> {
        let timeout = self.timeout.ok_or(WatchdogError::Unconfigured)?;
        WTCNT.write(&self.mmio, timeout.count)?;
        Ok(())
    }
}

pub use S3c2410Wdt as S3c2410;

// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogError {
    Unsupported,
    Device,
    Unconfigured,
    InvalidTimeout,
    Mmio(framework::MmioError),
}

impl fmt::Display for WatchdogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("unsupported watchdog operation"),
            Self::Device => f.write_str("watchdog device error"),
            Self::Unconfigured => f.write_str("watchdog timeout is not configured"),
            Self::InvalidTimeout => f.write_str("invalid watchdog timeout"),
            Self::Mmio(error) => write!(f, "MMIO error: {error}"),
        }
    }
}

impl From<framework::MmioError> for WatchdogError {
    fn from(error: framework::MmioError) -> Self {
        Self::Mmio(error)
    }
}

// Hand-written in the shape the IDL code generator will emit.
pub trait Watchdog {
    fn start<'a>(
        &'a mut self,
    ) -> impl core::future::Future<Output = Result<(), WatchdogError>> + 'a;

    fn stop<'a>(&'a mut self)
        -> impl core::future::Future<Output = Result<(), WatchdogError>> + 'a;

    fn pet<'a>(&'a mut self) -> impl core::future::Future<Output = Result<(), WatchdogError>> + 'a;
}

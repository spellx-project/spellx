// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

use framework::Irq;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialError {
    Unsupported,
    Device,
    Mmio(framework::MmioError),
}

impl From<framework::MmioError> for SerialError {
    fn from(error: framework::MmioError) -> Self {
        Self::Mmio(error)
    }
}

pub trait Serial {
    fn write<'a>(
        &'a mut self,
        bytes: &'a [u8],
    ) -> impl core::future::Future<Output = Result<(), SerialError>> + 'a;

    /// Starts receiving and hands out the interrupt, which only the first call gets. It comes
    /// when there is something for `read_ready`. From then on, `write` works without interrupts.
    fn listen(&mut self) -> Result<Irq, SerialError>;

    /// Takes what has arrived, without waiting. Returns how many bytes that were.
    fn read_ready(&mut self, bytes: &mut [u8]) -> Result<usize, SerialError>;
}

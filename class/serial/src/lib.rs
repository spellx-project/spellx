// SPDX-License-Identifier: GPL-2.0-only

#![no_std]
#![forbid(unsafe_code)]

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

// Hand-written in the shape the IDL code generator will emit.
pub trait Serial {
    fn write<'a>(
        &'a mut self,
        bytes: &'a [u8],
    ) -> impl core::future::Future<Output = Result<(), SerialError>> + 'a;

    fn read<'a>(
        &'a mut self,
        bytes: &'a mut [u8],
    ) -> impl core::future::Future<Output = Result<usize, SerialError>> + 'a;
}

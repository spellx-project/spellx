// SPDX-License-Identifier: GPL-2.0-only

#[derive(Debug, PartialEq, Eq)]
pub struct Irq {
    number: u32,
}

impl Irq {
    pub(crate) fn new(number: u32) -> Self {
        Self { number }
    }

    pub fn number(&self) -> u32 {
        self.number
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! Exynos 7885 volume and power key polling.

use framework::fdt::Fdt;
use framework::mmio::{MmioRegion, Register32};

const PINCTRL_ALIVE_BASE: usize = 0x11cb_0000;
const GPA1_OFFSET: usize = 0x60;
const GPA1_DAT: Register32<0x64> = Register32::new();
const KEY_VOLUME_UP_PIN: u32 = 5;
const KEY_VOLUME_DOWN_PIN: u32 = 6;
const KEY_POWER_PIN: u32 = 7;
const DEBOUNCE_POLLS: u8 = 2;
const KEY_UP: u8 = 1 << 0;
const KEY_DOWN: u8 = 1 << 1;
const KEY_POWER: u8 = 1 << 2;
const _: () = assert!(GPA1_OFFSET + 0x04 == 0x64);

pub const KEY_UP_BYTE: u8 = b'u';
pub const KEY_DOWN_BYTE: u8 = b'd';
pub const KEY_POWER_BYTE: u8 = b'p';

pub struct Keys {
    region: MmioRegion,
    last_raw: u8,
    stable: u8,
    stable_count: u8,
    pending: u8,
}

fn pinctrl_region(dtb: &'static [u8]) -> Option<MmioRegion> {
    let mut fdt: Fdt<'static> = Fdt::empty();
    fdt.parse_into(dtb).ok()?;
    fdt.nodes()
        .find(|node| {
            node.compatibles()
                .any(|compatible| compatible == "samsung,exynos7885-pinctrl")
                && node
                    .mmio()
                    .is_some_and(|region| region.base() == PINCTRL_ALIVE_BASE)
        })
        .and_then(|node| node.mmio())
}

impl Keys {
    pub fn probe(dtb: &'static [u8], fallback: &'static [u8]) -> Result<Self, &'static str> {
        let region = pinctrl_region(dtb)
            .or_else(|| pinctrl_region(fallback))
            .ok_or("missing Exynos 7885 pinctrl alive node")?;
        GPA1_DAT
            .validate(&region)
            .map_err(|_| "invalid Exynos 7885 pinctrl region")?;
        Ok(Self {
            region,
            last_raw: 0,
            stable: 0,
            stable_count: 0,
            pending: 0,
        })
    }

    fn read_raw(&self) -> Result<u8, &'static str> {
        let value = GPA1_DAT
            .read(&self.region)
            .map_err(|_| "pinctrl key read failed")?;
        let mut raw = 0u8;
        if value & (1 << KEY_VOLUME_UP_PIN) == 0 {
            raw |= KEY_UP;
        }
        if value & (1 << KEY_VOLUME_DOWN_PIN) == 0 {
            raw |= KEY_DOWN;
        }
        if value & (1 << KEY_POWER_PIN) == 0 {
            raw |= KEY_POWER;
        }
        Ok(raw)
    }

    pub fn poll(&mut self) -> Option<u8> {
        let raw = self.read_raw().ok()?;
        if raw == self.last_raw {
            self.stable_count = self.stable_count.saturating_add(1);
        } else {
            self.last_raw = raw;
            self.stable_count = 0;
        }
        if self.stable_count >= DEBOUNCE_POLLS && raw != self.stable {
            self.pending |= raw & !self.stable;
            self.stable = raw;
        }
        if self.pending & KEY_UP != 0 {
            self.pending &= !KEY_UP;
            return Some(KEY_UP_BYTE);
        }
        if self.pending & KEY_DOWN != 0 {
            self.pending &= !KEY_DOWN;
            return Some(KEY_DOWN_BYTE);
        }
        if self.pending & KEY_POWER != 0 {
            self.pending &= !KEY_POWER;
            return Some(KEY_POWER_BYTE);
        }
        None
    }
}

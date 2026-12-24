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
const MAX_PENDING: usize = 24;

const CODE_VOLUME_UP: u32 = 1;
const CODE_VOLUME_DOWN: u32 = 2;
const CODE_POWER: u32 = 3;

pub struct Keys {
    region: MmioRegion,
    last_raw: u8,
    stable: u8,
    stable_count: u8,
    pending: [(u32, bool, u64); MAX_PENDING],
    head: usize,
    len: usize,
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
            pending: [(0, false, 0); MAX_PENDING],
            head: 0,
            len: 0,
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

    fn push(&mut self, code: u32, pressed: bool, timestamp: u64) {
        if self.len >= MAX_PENDING {
            return;
        }
        let index = (self.head + self.len) % MAX_PENDING;
        if let Some(entry) = self.pending.get_mut(index) {
            *entry = (code, pressed, timestamp);
            self.len += 1;
        }
    }

    fn collect_changes(&mut self, changed: u8, pressed: bool, timestamp: u64) {
        if changed & KEY_UP != 0 {
            self.push(CODE_VOLUME_UP, pressed, timestamp);
        }
        if changed & KEY_DOWN != 0 {
            self.push(CODE_VOLUME_DOWN, pressed, timestamp);
        }
        if changed & KEY_POWER != 0 {
            self.push(CODE_POWER, pressed, timestamp);
        }
    }

    pub fn poll(&mut self, now_us: u64) -> Option<(u32, bool)> {
        if self.len > 0 {
            let entry = self.pending.get(self.head).copied();
            if let Some((code, pressed, _timestamp)) = entry {
                self.head = (self.head + 1) % MAX_PENDING;
                self.len -= 1;
                return Some((code, pressed));
            }
        }
        let raw = self.read_raw().ok()?;
        if raw == self.last_raw {
            self.stable_count = self.stable_count.saturating_add(1);
        } else {
            self.last_raw = raw;
            self.stable_count = 0;
        }
        if self.stable_count >= DEBOUNCE_POLLS && raw != self.stable {
            let changed = raw ^ self.stable;
            self.stable = raw;
            self.collect_changes(changed & raw, true, now_us);
            self.collect_changes(changed & !raw, false, now_us);
        }
        if self.len > 0 {
            let entry = self.pending.get(self.head).copied();
            if let Some((code, pressed, _timestamp)) = entry {
                self.head = (self.head + 1) % MAX_PENDING;
                self.len -= 1;
                return Some((code, pressed));
            }
        }
        None
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! PSCI conduit selection and calls from the firmware devicetree.

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::fdt::{Fdt, Node};

pub const PSCI_VERSION: u64 = 0x8400_0000;
pub const PSCI_CPU_OFF: u64 = 0x8400_0002;
pub const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
pub const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;
pub const PSCI_CPU_ON_64: u64 = 0xc400_0003;
pub const PSCI_AFFINITY_INFO_64: u64 = 0xc400_0004;

const CONDUIT_NONE: u8 = 0;
const CONDUIT_SMC: u8 = 1;
const CONDUIT_HVC: u8 = 2;

#[cfg_attr(target_os = "none", unsafe(link_section = ".sealed"))]
static CONDUIT: AtomicU8 = AtomicU8::new(CONDUIT_NONE);
#[cfg(feature = "simulate-psci-0-1")]
static ALREADY_ON_LEFT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "simulate-psci-0-1")]
static ALREADY_ON_SEEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conduit {
    Smc,
    Hvc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsciError {
    InvalidDevicetree,
    MissingNode,
    MissingMethod,
    InvalidConduit,
    NoConduit,
    NotSupported,
    InvalidParams,
    Denied,
    AlreadyOn,
    OnPending,
    ResetReturned,
    CpuOffReturned,
    Unknown(i64),
}

impl fmt::Display for PsciError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDevicetree => f.write_str("invalid devicetree"),
            Self::MissingNode => f.write_str("no PSCI node in devicetree"),
            Self::MissingMethod => f.write_str("PSCI node has no method property"),
            Self::InvalidConduit => f.write_str("PSCI method is neither smc nor hvc"),
            Self::NoConduit => f.write_str("PSCI conduit was not installed"),
            Self::NotSupported => f.write_str("PSCI call is not supported"),
            Self::InvalidParams => f.write_str("PSCI call rejected its parameters"),
            Self::Denied => f.write_str("PSCI call was denied"),
            Self::AlreadyOn => f.write_str("target CPU is already on"),
            Self::OnPending => f.write_str("target CPU power on is pending"),
            Self::ResetReturned => f.write_str("PSCI SYSTEM_RESET returned"),
            Self::CpuOffReturned => f.write_str("PSCI CPU_OFF returned"),
            Self::Unknown(code) => write!(f, "unexpected PSCI return value {code}"),
        }
    }
}

pub fn conduit_from_fdt(fdt: &Fdt<'_>) -> Result<Conduit, PsciError> {
    let node = psci_node(fdt).ok_or(PsciError::MissingNode)?;
    let method = node.property("method").ok_or(PsciError::MissingMethod)?;
    let method = cstr(method).ok_or(PsciError::InvalidConduit)?;
    match method {
        "smc" => Ok(Conduit::Smc),
        "hvc" => Ok(Conduit::Hvc),
        _ => Err(PsciError::InvalidConduit),
    }
}

pub fn parse_conduit(dtb: &[u8]) -> Result<Conduit, PsciError> {
    let mut fdt = Fdt::empty();
    fdt.parse_into(dtb)
        .map_err(|_| PsciError::InvalidDevicetree)?;
    conduit_from_fdt(&fdt)
}

pub fn init_from_dtb(dtb: &[u8]) -> Result<Conduit, PsciError> {
    let conduit = parse_conduit(dtb)?;
    CONDUIT.store(conduit_code(conduit), Ordering::Release);
    Ok(conduit)
}

pub fn installed_conduit() -> Option<Conduit> {
    match CONDUIT.load(Ordering::Acquire) {
        CONDUIT_SMC => Some(Conduit::Smc),
        CONDUIT_HVC => Some(Conduit::Hvc),
        _ => None,
    }
}

pub fn psci_version() -> Result<u32, PsciError> {
    decode_result(psci_version_raw()?).map(|version| version as u32)
}

/// The value that firmware returned for `PSCI_VERSION`, including a negative error code.
pub fn psci_version_raw() -> Result<i64, PsciError> {
    invoke_raw(PSCI_VERSION, 0, 0, 0)
}

pub fn cpu_off() -> Result<(), PsciError> {
    let _ = invoke(PSCI_CPU_OFF, 0, 0, 0)?;
    Err(PsciError::CpuOffReturned)
}

pub fn cpu_on(affinity: u64, entry: u64, context: u64) -> Result<(), PsciError> {
    invoke(PSCI_CPU_ON_64, affinity, entry, context).map(|_| ())
}

pub fn affinity_info(affinity: u64, level: u64) -> Result<u32, PsciError> {
    decode_result(affinity_info_raw(affinity, level)?).map(|value| value as u32)
}

/// The value that firmware returned for `AFFINITY_INFO`, including a negative error code.
pub fn affinity_info_raw(affinity: u64, level: u64) -> Result<i64, PsciError> {
    invoke_raw(PSCI_AFFINITY_INFO_64, affinity, level, 0)
}

/// Test builds answer `ALREADY_ON` to the next `count` calls of `CPU_ON`.
#[cfg(feature = "simulate-psci-0-1")]
pub fn simulate_already_on(count: u32) {
    ALREADY_ON_SEEN.store(0, Ordering::Release);
    ALREADY_ON_LEFT.store(count, Ordering::Release);
}

pub fn system_reset() -> Result<(), PsciError> {
    let _ = invoke(PSCI_SYSTEM_RESET, 0, 0, 0)?;
    Err(PsciError::ResetReturned)
}

pub fn system_off() -> Result<(), PsciError> {
    let _ = invoke(PSCI_SYSTEM_OFF, 0, 0, 0)?;
    Err(PsciError::ResetReturned)
}

fn invoke(function: u64, arg0: u64, arg1: u64, arg2: u64) -> Result<u64, PsciError> {
    decode_result(invoke_raw(function, arg0, arg1, arg2)?)
}

/// Calls firmware without decoding its answer. An error means that there is no way to call it.
fn invoke_raw(function: u64, arg0: u64, arg1: u64, arg2: u64) -> Result<i64, PsciError> {
    let conduit = installed_conduit().ok_or(PsciError::NoConduit)?;
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        #[cfg(feature = "simulate-psci-0-1")]
        if function == PSCI_AFFINITY_INFO_64 {
            return Ok(-1);
        }
        #[cfg(feature = "simulate-psci-0-1")]
        if function == PSCI_CPU_ON_64 && simulated_already_on(arg0) {
            return Ok(-4);
        }
        // SAFETY: the smc/hvc instruction transfers control to firmware using
        // the SMCCC register convention; the call site supplies x0..x3 and
        // treats the remaining caller-saved registers as clobbered.
        Ok(unsafe { call_conduit(conduit, function, arg0, arg1, arg2) })
    }
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    {
        let _ = (conduit, function, arg0, arg1, arg2);
        Err(PsciError::NotSupported)
    }
}

#[cfg(feature = "simulate-psci-0-1")]
fn simulated_already_on(affinity: u64) -> bool {
    let left = ALREADY_ON_LEFT.load(Ordering::Acquire);
    if left == 0 {
        return false;
    }
    if !cfg!(feature = "simulate-already-on-forever") {
        ALREADY_ON_LEFT.store(left - 1, Ordering::Release);
    }
    let seen = ALREADY_ON_SEEN.fetch_add(1, Ordering::Relaxed) + 1;
    if seen <= 3 {
        crate::info!(
            "psci",
            "simulated ALREADY_ON for affinity={affinity} left={left}"
        );
    }
    true
}

fn decode_result(result: i64) -> Result<u64, PsciError> {
    if result >= 0 {
        return Ok(result as u64);
    }
    Err(match result {
        -1 => PsciError::NotSupported,
        -2 => PsciError::InvalidParams,
        -3 => PsciError::Denied,
        -4 => PsciError::AlreadyOn,
        -5 => PsciError::OnPending,
        other => PsciError::Unknown(other),
    })
}

fn conduit_code(conduit: Conduit) -> u8 {
    match conduit {
        Conduit::Smc => CONDUIT_SMC,
        Conduit::Hvc => CONDUIT_HVC,
    }
}

fn psci_node<'a>(fdt: &Fdt<'a>) -> Option<Node<'a>> {
    if let Some(node) = fdt.find_by_path("/psci") {
        return Some(node);
    }
    fdt.nodes().find(|node| {
        node.compatibles()
            .any(|compatible| matches!(compatible, "arm,psci" | "arm,psci-0.2" | "arm,psci-1.0"))
    })
}

fn cstr(value: &[u8]) -> Option<&str> {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    core::str::from_utf8(value.get(..end)?).ok()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParkReport {
    pub requested: usize,
    pub parked: usize,
    pub already_on: usize,
    pub failed: usize,
}

/// Brings every secondary CPU listed in `/cpus` to a park entry that powers
/// itself off through PSCI. CPUs already running are left untouched.
pub fn park_secondaries(dtb: &[u8]) -> Result<ParkReport, PsciError> {
    #[cfg(all(target_os = "none", target_arch = "aarch64"))]
    {
        let conduit = installed_conduit().ok_or(PsciError::NoConduit)?;
        let mut fdt = Fdt::empty();
        fdt.parse_into(dtb)
            .map_err(|_| PsciError::InvalidDevicetree)?;
        let cpus = fdt.find_by_path("/cpus").ok_or(PsciError::MissingNode)?;
        let entry = park_entry(conduit)?;
        let boot_affinity = crate::arch::aarch64::read_mpidr_el1() & 0x00ff_ffff;
        let mut report = ParkReport::default();
        for node in fdt.nodes() {
            if node.parent_index() != Some(cpus.index()) {
                continue;
            }
            if !is_cpu_node(node) {
                continue;
            }
            let Some(region) = node.regions().next() else {
                continue;
            };
            let affinity = region.base as u64;
            if affinity & 0x00ff_ffff == boot_affinity {
                continue;
            }
            report.requested += 1;
            match cpu_on(affinity, entry, 0) {
                Ok(()) => report.parked += 1,
                Err(PsciError::AlreadyOn) => report.already_on += 1,
                Err(_) => report.failed += 1,
            }
        }
        Ok(report)
    }
    #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
    {
        let _ = dtb;
        Err(PsciError::NotSupported)
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn is_cpu_node(node: Node<'_>) -> bool {
    match node.property("device_type") {
        Some(value) => cstr(value) == Some("cpu"),
        None => node.name().starts_with("cpu@"),
    }
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn park_entry(conduit: Conduit) -> Result<u64, PsciError> {
    let virtual_entry = match conduit {
        Conduit::Smc => spellx_psci_park_smc as *const () as usize,
        Conduit::Hvc => spellx_psci_park_hvc as *const () as usize,
    };
    let physical =
        crate::mm::kernel::virtual_to_physical(virtual_entry).ok_or(PsciError::InvalidParams)?;
    Ok(physical as u64)
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
unsafe extern "C" {
    fn spellx_psci_park_smc();
    fn spellx_psci_park_hvc();
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
unsafe fn call_conduit(conduit: Conduit, function: u64, arg0: u64, arg1: u64, arg2: u64) -> i64 {
    let mut result = function;
    let mut second = arg0;
    let mut third = arg1;
    let mut fourth = arg2;
    match conduit {
        Conduit::Smc => {
            // SAFETY: SMCCC smc call; x0..x3 hold the function and arguments on
            // entry and the return value on exit. x4..x17 are marked clobbered
            // because firmware may use the extended call argument registers.
            unsafe {
                core::arch::asm!(
                    "smc #0",
                    inout("x0") result,
                    inout("x1") second,
                    inout("x2") third,
                    inout("x3") fourth,
                    lateout("x4") _,
                    lateout("x5") _,
                    lateout("x6") _,
                    lateout("x7") _,
                    lateout("x8") _,
                    lateout("x9") _,
                    lateout("x10") _,
                    lateout("x11") _,
                    lateout("x12") _,
                    lateout("x13") _,
                    lateout("x14") _,
                    lateout("x15") _,
                    lateout("x16") _,
                    lateout("x17") _,
                    options(nostack)
                );
            }
        }
        Conduit::Hvc => {
            // SAFETY: SMCCC hvc call with the same register contract as smc.
            unsafe {
                core::arch::asm!(
                    "hvc #0",
                    inout("x0") result,
                    inout("x1") second,
                    inout("x2") third,
                    inout("x3") fourth,
                    lateout("x4") _,
                    lateout("x5") _,
                    lateout("x6") _,
                    lateout("x7") _,
                    lateout("x8") _,
                    lateout("x9") _,
                    lateout("x10") _,
                    lateout("x11") _,
                    lateout("x12") _,
                    lateout("x13") _,
                    lateout("x14") _,
                    lateout("x15") _,
                    lateout("x16") _,
                    lateout("x17") _,
                    options(nostack)
                );
            }
        }
    }
    // SMCCC leaves x1..x3 caller-saved; discard the clobbered values.
    let _ = (second, third, fourth);
    result as i64
}

#[cfg(all(target_os = "none", target_arch = "aarch64"))]
core::arch::global_asm!(
    r#"
.section .text
.global spellx_psci_park_smc
spellx_psci_park_smc:
    movz x0, #0x0002
    movk x0, #0x8400, lsl #16
    smc #0
.Lpark_smc_wfi:
    wfi
    b .Lpark_smc_wfi

.global spellx_psci_park_hvc
spellx_psci_park_hvc:
    movz x0, #0x0002
    movk x0, #0x8400, lsl #16
    hvc #0
.Lpark_hvc_wfi:
    wfi
    b .Lpark_hvc_wfi
"#
);

#[cfg(test)]
mod tests {
    use super::*;

    struct DtbBuilder {
        strings: Vec<u8>,
        struct_block: Vec<u8>,
    }

    impl DtbBuilder {
        fn new() -> Self {
            Self {
                strings: Vec::new(),
                struct_block: Vec::new(),
            }
        }

        fn push_u32(&mut self, value: u32) {
            self.struct_block.extend_from_slice(&value.to_be_bytes());
        }

        fn align(&mut self) {
            while !self.struct_block.len().is_multiple_of(4) {
                self.struct_block.push(0);
            }
        }

        fn add_string(&mut self, name: &str) -> u32 {
            let offset = self.strings.len() as u32;
            self.strings.extend_from_slice(name.as_bytes());
            self.strings.push(0);
            offset
        }

        fn begin_node(&mut self, name: &str) {
            self.push_u32(1);
            self.struct_block.extend_from_slice(name.as_bytes());
            self.struct_block.push(0);
            self.align();
        }

        fn end_node(&mut self) {
            self.push_u32(2);
        }

        fn prop(&mut self, name: &str, value: &[u8]) {
            self.push_u32(3);
            self.push_u32(value.len() as u32);
            let nameoff = self.add_string(name);
            self.push_u32(nameoff);
            self.struct_block.extend_from_slice(value);
            self.align();
        }

        fn end(&mut self) {
            self.push_u32(9);
        }

        fn finish(self) -> Vec<u8> {
            let off_struct = 40u32;
            let size_struct = self.struct_block.len() as u32;
            let off_strings = off_struct + size_struct;
            let size_strings = self.strings.len() as u32;
            let totalsize = off_strings + size_strings;
            let mut dtb = Vec::new();
            for word in [
                0xd00d_feedu32,
                totalsize,
                off_struct,
                off_strings,
                40,
                17,
                16,
                0,
                size_strings,
                size_struct,
            ] {
                dtb.extend_from_slice(&word.to_be_bytes());
            }
            dtb.extend_from_slice(&self.struct_block);
            dtb.extend_from_slice(&self.strings);
            dtb
        }
    }

    fn psci_dtb(compatible: &str, method: Option<&str>) -> Vec<u8> {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("#address-cells", &[0, 0, 0, 2]);
        builder.prop("#size-cells", &[0, 0, 0, 2]);
        builder.begin_node("psci");
        let mut compat = compatible.as_bytes().to_vec();
        compat.push(0);
        builder.prop("compatible", &compat);
        if let Some(method) = method {
            let mut value = method.as_bytes().to_vec();
            value.push(0);
            builder.prop("method", &value);
        }
        builder.end_node();
        builder.end_node();
        builder.end();
        builder.finish()
    }

    #[test]
    fn parses_smc_and_hvc_conduits_from_firmware_dtb() {
        for (compatible, method, expected) in [
            ("arm,psci", "smc", Conduit::Smc),
            ("arm,psci-0.2", "hvc", Conduit::Hvc),
            ("arm,psci-1.0", "smc", Conduit::Smc),
        ] {
            let dtb = psci_dtb(compatible, Some(method));
            assert_eq!(parse_conduit(&dtb), Ok(expected));
        }
    }

    #[test]
    fn rejects_missing_or_invalid_psci_nodes() {
        let missing_node = psci_dtb("arm,psci", Some("smc"));
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.end_node();
        builder.end();
        let empty = builder.finish();
        assert_eq!(parse_conduit(&empty), Err(PsciError::MissingNode));

        let missing_method = psci_dtb("arm,psci", None);
        assert_eq!(
            parse_conduit(&missing_method),
            Err(PsciError::MissingMethod)
        );
        let invalid = psci_dtb("arm,psci", Some("other"));
        assert_eq!(parse_conduit(&invalid), Err(PsciError::InvalidConduit));
        assert_eq!(
            parse_conduit(b"not a dtb"),
            Err(PsciError::InvalidDevicetree)
        );
        let _ = missing_node;
    }

    #[test]
    fn decodes_psci_return_codes() {
        assert_eq!(decode_result(0), Ok(0));
        assert_eq!(decode_result(3), Ok(3));
        assert_eq!(decode_result(-1), Err(PsciError::NotSupported));
        assert_eq!(decode_result(-2), Err(PsciError::InvalidParams));
        assert_eq!(decode_result(-3), Err(PsciError::Denied));
        assert_eq!(decode_result(-4), Err(PsciError::AlreadyOn));
        assert_eq!(decode_result(-5), Err(PsciError::OnPending));
        assert_eq!(decode_result(-9), Err(PsciError::Unknown(-9)));
    }

    #[test]
    fn standard_psci_function_ids_match_specification() {
        assert_eq!(PSCI_CPU_OFF, 0x8400_0002);
        assert_eq!(PSCI_SYSTEM_RESET, 0x8400_0009);
        assert_eq!(PSCI_CPU_ON_64, 0xc400_0003);
    }
}

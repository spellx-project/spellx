// SPDX-License-Identifier: GPL-2.0-only

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use crate::executor::{block_on, yield_now};
use crate::fdt::{Fdt, FdtError};
use crate::log::Buffer;
use crate::probe::{self, DriverEntry};
use crate::resources::{DriverError, Resources};
use crate::testing::{fake_irq, fake_mmio};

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
        while self.struct_block.len() % 4 != 0 {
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

    fn nop(&mut self) {
        self.push_u32(4);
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

fn cells(values: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for value in values {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    bytes
}

fn strings(values: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for value in values {
        bytes.extend_from_slice(value.as_bytes());
        bytes.push(0);
    }
    bytes
}

fn test_dtb() -> Vec<u8> {
    let mut builder = DtbBuilder::new();
    builder.begin_node("");
    builder.prop("#address-cells", &cells(&[2]));
    builder.prop("#size-cells", &cells(&[2]));
    builder.prop("compatible", &strings(&["spellx,test", "simple-bus"]));

    builder.begin_node("interrupt-controller@8000000");
    builder.prop("compatible", &strings(&["arm,gic-v3"]));
    builder.prop("phandle", &cells(&[1]));
    builder.prop("#interrupt-cells", &cells(&[3]));
    builder.prop("reg", &cells(&[0, 0x0800_0000, 0, 0x1_0000]));
    builder.end_node();

    builder.begin_node("plic@c000000");
    builder.prop("compatible", &strings(&["riscv,plic0"]));
    builder.prop("phandle", &cells(&[2]));
    builder.prop("#interrupt-cells", &cells(&[1]));
    builder.end_node();

    builder.begin_node("uart@9000000");
    builder.prop("compatible", &strings(&["arm,pl011", "arm,primecell"]));
    builder.prop("reg", &cells(&[0, 0x0900_0000, 0, 0x1000]));
    builder.prop("interrupt-parent", &cells(&[1]));
    builder.prop("interrupts", &cells(&[0, 1, 4]));
    builder.nop();
    builder.end_node();

    builder.begin_node("serial@10000000");
    builder.prop("compatible", &strings(&["ns16550a"]));
    builder.prop("interrupt-parent", &cells(&[2]));
    builder.prop("interrupts", &cells(&[10]));
    builder.end_node();

    builder.begin_node("timer@0");
    builder.prop("compatible", &strings(&["arm,armv8-timer"]));
    builder.prop("interrupt-parent", &cells(&[1]));
    builder.prop("interrupts", &cells(&[1, 13, 4]));
    builder.end_node();

    builder.end_node();
    builder.end();
    builder.finish()
}

#[test]
fn fdt_parses_tree_properties_and_resources() {
    let dtb = test_dtb();
    let fdt = Fdt::parse(&dtb).expect("valid devicetree");

    let root = fdt.root();
    assert_eq!(root.name(), "");
    assert_eq!(root.index(), 0);
    assert_eq!(root.parent_index(), None);
    assert_eq!(root.phandle(), None);
    assert_eq!(
        root.compatibles().collect::<Vec<_>>(),
        vec!["spellx,test", "simple-bus"]
    );
    assert_eq!(fdt.nodes().len(), 6);
    assert_eq!(fdt.node(0).unwrap().index(), 0);
    assert!(fdt.node(99).is_none());
    assert_eq!(fdt.find_by_path("/").unwrap().index(), 0);

    let uart = fdt.find_by_path("/uart@9000000").unwrap();
    assert_eq!(uart.parent_index(), Some(0));
    assert_eq!(
        uart.compatibles().collect::<Vec<_>>(),
        vec!["arm,pl011", "arm,primecell"]
    );
    assert_eq!(uart.property("reg").unwrap().len(), 16);
    assert_eq!(uart.u32_property("#interrupt-cells"), None);
    let mmio = uart.mmio().unwrap();
    assert_eq!(mmio.base(), 0x0900_0000);
    assert_eq!(mmio.len(), 0x1000);
    assert!(!mmio.is_empty());
    assert_eq!(uart.irq().unwrap().number(), 33);
    let resources = uart.resources();
    assert_eq!(resources.mmio.unwrap().base(), 0x0900_0000);
    assert_eq!(resources.irq.unwrap().number(), 33);

    let gic = fdt.find_by_path("/interrupt-controller@8000000").unwrap();
    assert_eq!(gic.phandle(), Some(1));
    assert_eq!(gic.u32_property("#interrupt-cells"), Some(3));
    assert_eq!(gic.mmio().unwrap().base(), 0x0800_0000);
    assert_eq!(fdt.node_by_phandle(1).unwrap().index(), gic.index());
    assert_eq!(fdt.node_by_phandle(2).unwrap().name(), "plic@c000000");
    assert!(fdt.node_by_phandle(99).is_none());
    assert!(fdt.find_by_path("/missing").is_none());

    let serial = fdt.find_by_path("/serial@10000000").unwrap();
    assert_eq!(serial.irq().unwrap().number(), 10);
    let timer = fdt.find_by_path("/timer@0").unwrap();
    assert_eq!(timer.irq().unwrap().number(), 29);
}

#[test]
fn fdt_rejects_malformed_input() {
    let dtb = test_dtb();
    assert_eq!(Fdt::parse(&dtb[..20]).unwrap_err(), FdtError::Truncated);

    let mut bad_magic = dtb.clone();
    bad_magic[..4].copy_from_slice(b"BAD!");
    assert_eq!(Fdt::parse(&bad_magic).unwrap_err(), FdtError::InvalidMagic);

    let mut bad_totalsize = dtb.clone();
    bad_totalsize[4..8].copy_from_slice(&(dtb.len() as u32 + 4).to_be_bytes());
    assert_eq!(
        Fdt::parse(&bad_totalsize).unwrap_err(),
        FdtError::InvalidHeader
    );

    let mut bad_offset = dtb.clone();
    bad_offset[8..12].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
    assert_eq!(
        Fdt::parse(&bad_offset).unwrap_err(),
        FdtError::InvalidOffset
    );

    let off_struct = u32::from_be_bytes(dtb[8..12].try_into().unwrap()) as usize;
    let size_struct = u32::from_be_bytes(dtb[36..40].try_into().unwrap()) as usize;

    let mut bad_token = dtb.clone();
    bad_token[off_struct..off_struct + 4].copy_from_slice(&7u32.to_be_bytes());
    assert_eq!(
        Fdt::parse(&bad_token).unwrap_err(),
        FdtError::UnexpectedToken
    );

    let mut missing_end = dtb.clone();
    let end = off_struct + size_struct - 4;
    missing_end[end..end + 4].copy_from_slice(&4u32.to_be_bytes());
    assert_eq!(Fdt::parse(&missing_end).unwrap_err(), FdtError::MissingEnd);
}

#[test]
fn fake_mmio_reads_and_writes_shared_bytes() {
    let (region, fake) = fake_mmio(16);
    assert_eq!(region.base(), 0);
    assert_eq!(region.len(), 16);
    assert!(!region.is_empty());
    assert_eq!(fake.read_u32(0), Some(0));

    region.write32(4, 0x1234_5678);
    assert_eq!(fake.read_u32(4), Some(0x1234_5678));
    assert_eq!(fake.read_u8(4), Some(0x78));
    assert_eq!(fake.read_u8(7), Some(0x12));

    assert!(fake.write_u8(8, 0xab));
    assert_eq!(region.read8(8), 0xab);
    region.write8(9, 0xcd);
    assert_eq!(fake.read_u8(9), Some(0xcd));

    assert!(!fake.write_u32(13, 1));
    assert_eq!(fake.read_u32(13), None);
    assert!(!fake.write_u8(16, 1));
    assert_eq!(fake.read_u8(16), None);
}

#[test]
fn fake_irq_exposes_number() {
    let irq = fake_irq(45);
    assert_eq!(irq.number(), 45);
}

#[test]
fn executor_yields_and_completes() {
    let mut polls = 0usize;
    let output = block_on(async {
        polls += 1;
        yield_now().await;
        polls += 1;
        7
    });
    assert_eq!(output, 7);
    assert_eq!(polls, 2);

    struct CheckFirstPoll;
    impl Future for CheckFirstPoll {
        type Output = bool;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
            let first = core::pin::pin!(yield_now()).poll(cx);
            Poll::Ready(matches!(first, Poll::Pending))
        }
    }
    assert!(block_on(CheckFirstPoll));
}

#[test]
fn log_buffer_appends_display_errors() {
    let mut buffer = Buffer::new();
    assert!(buffer.as_bytes().is_empty());
    buffer.error(DriverError::MissingMmio);
    buffer.error(format_args!("value {}", 5));
    let text = core::str::from_utf8(buffer.as_bytes()).unwrap();
    assert_eq!(text, "missing MMIO resource\nvalue 5\n");
}

struct DummyDriver {
    base: usize,
    irq: u32,
}

fn probe_ok(resources: Resources) -> Result<DummyDriver, DriverError> {
    let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
    let irq = resources.irq.ok_or(DriverError::MissingIrq)?;
    Ok(DummyDriver {
        base: mmio.base(),
        irq: irq.number(),
    })
}

fn probe_fail(_resources: Resources) -> Result<DummyDriver, DriverError> {
    Err(DriverError::MissingIrq)
}

#[test]
fn probe_runs_matches_and_logs_failures() {
    let dtb = test_dtb();
    let table = [
        DriverEntry {
            compatible: "arm,pl011",
            probe: probe_ok,
        },
        DriverEntry {
            compatible: "ns16550a",
            probe: probe_fail,
        },
    ];
    let mut log = Buffer::new();
    let mut seen = Vec::new();
    probe::run(
        &dtb,
        &["/uart@9000000", "/serial@10000000", "/missing"],
        &table,
        &mut log,
        |driver| seen.push(driver),
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].base, 0x0900_0000);
    assert_eq!(seen[0].irq, 33);
    let text = core::str::from_utf8(log.as_bytes()).unwrap();
    assert!(text.contains("missing IRQ resource"));
    assert!(text.contains("node not found"));
}

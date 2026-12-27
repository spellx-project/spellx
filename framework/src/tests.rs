// SPDX-License-Identifier: GPL-2.0-only

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use crate::executor::{block_on, yield_now};
use crate::fdt::{Fdt, FdtError};
use crate::mmio::{MmioError, Register32, Register8};
use crate::probe::{self, DriverEntry, ProbeOrder};
use crate::resources::{DriverError, Resources};
use crate::spin::{IrqSpinLock, SpinLock};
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

    let root = fdt.root().expect("root node");
    assert_eq!(root.name(), "");
    assert_eq!(root.index(), 0);
    assert_eq!(root.parent_index(), None);
    assert_eq!(root.phandle(), None);
    assert_eq!(
        root.compatibles().collect::<Vec<_>>(),
        vec!["spellx,test", "simple-bus"]
    );
    assert_eq!(fdt.nodes().count(), 6);
    assert_eq!(fdt.node(0).unwrap().index(), 0);
    assert!(fdt.node(99).is_none());
    assert_eq!(fdt.find_by_path("/").unwrap().index(), 0);

    let uart = fdt.find_by_path("/uart@9000000").unwrap();
    assert_eq!(uart.parent_index(), Some(0));
    assert_eq!(uart.parent_name(), Some(""));
    assert_eq!(uart.depth(), 1);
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
    assert_eq!(fdt.subtree(root).count(), 6);
}

#[test]
fn fdt_rejects_excessive_nesting() {
    let mut builder = DtbBuilder::new();
    builder.begin_node("");
    for _ in 0..crate::fdt::MAX_DEPTH {
        builder.begin_node("nested");
    }
    for _ in 0..crate::fdt::MAX_DEPTH {
        builder.end_node();
    }
    builder.end_node();
    builder.end();
    let dtb = builder.finish();
    assert_eq!(Fdt::parse(&dtb).unwrap_err(), FdtError::TooDeep);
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

    region.write32(4, 0x1234_5678).unwrap();
    assert_eq!(fake.read_u32(4), Some(0x1234_5678));
    assert_eq!(fake.read_u8(4), Some(0x78));
    assert_eq!(fake.read_u8(7), Some(0x12));

    assert!(fake.write_u8(8, 0xab));
    assert_eq!(region.read8(8).unwrap(), 0xab);
    region.write8(9, 0xcd).unwrap();
    assert_eq!(fake.read_u8(9), Some(0xcd));

    assert!(!fake.write_u32(13, 1));
    assert_eq!(fake.read_u32(13), None);
    assert!(!fake.write_u8(16, 1));
    assert_eq!(fake.read_u8(16), None);
}

#[test]
fn mmio_rejects_out_of_bounds_and_preserves_memory() {
    let (region, fake) = fake_mmio(6);
    region.write32(0, 0xdead_beef).unwrap();
    region.write8(4, 0x5a).unwrap();

    assert_eq!(region.read8(8), Err(MmioError::OutOfBounds));
    assert_eq!(region.write8(8, 0xff), Err(MmioError::OutOfBounds));
    assert_eq!(region.read32(4), Err(MmioError::OutOfBounds));
    assert_eq!(region.write32(4, 0xffff_ffff), Err(MmioError::OutOfBounds));
    assert_eq!(region.read8(usize::MAX), Err(MmioError::OutOfBounds));
    assert_eq!(region.write8(usize::MAX, 1), Err(MmioError::OutOfBounds));
    assert_eq!(region.read32(usize::MAX - 3), Err(MmioError::OutOfBounds));

    assert_eq!(fake.read_u32(0), Some(0xdead_beef));
    assert_eq!(fake.read_u8(4), Some(0x5a));
    assert_eq!(fake.read_u8(5), Some(0));
}

#[test]
fn mmio_rejects_misaligned_32bit_accesses() {
    let (region, fake) = fake_mmio(16);
    region.write32(0, 0x1122_3344).unwrap();

    assert_eq!(region.read32(1), Err(MmioError::Misaligned));
    assert_eq!(region.read32(2), Err(MmioError::Misaligned));
    assert_eq!(region.write32(3, 0xffff_ffff), Err(MmioError::Misaligned));
    assert_eq!(fake.read_u32(0), Some(0x1122_3344));
    assert_eq!(fake.read_u8(1), Some(0x33));
    assert_eq!(fake.read_u8(3), Some(0x11));

    // Byte accesses have alignment 1 and remain valid at any offset.
    assert_eq!(region.write8(1, 0xaa), Ok(()));
    assert_eq!(region.read8(1), Ok(0xaa));
}

#[test]
fn typed_registers_use_offsets_and_validate() {
    let (region, fake) = fake_mmio(16);
    let byte_reg: Register8<3> = Register8::new();
    let word_reg: Register32<4> = Register32::new();

    assert_eq!(byte_reg.offset(), 3);
    assert_eq!(word_reg.offset(), 4);
    assert_eq!(word_reg.validate(&region), Ok(()));
    assert!(Register32::<12>::new().validate(&region).is_ok());
    assert_eq!(
        Register32::<8>::new().validate(&fake_mmio(8).0),
        Err(MmioError::OutOfBounds)
    );

    byte_reg.write(&region, 0x7f).unwrap();
    assert_eq!(byte_reg.read(&region), Ok(0x7f));
    word_reg.write(&region, 0x0102_0304).unwrap();
    assert_eq!(word_reg.read(&region), Ok(0x0102_0304));
    assert_eq!(fake.read_u8(3), Some(0x7f));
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
fn spin_lock_guards_mutation_and_try_lock_reports_contention() {
    let lock = SpinLock::new(7u32);
    {
        let mut guard = lock.lock();
        *guard = 9;
        assert!(lock.try_lock().is_none());
    }
    let guard = lock.try_lock().expect("released lock");
    assert_eq!(*guard, 9);
}

#[test]
fn irq_spin_lock_releases_the_lock_when_the_guard_drops() {
    let lock = IrqSpinLock::new(7u32);
    *lock.lock() += 2;
    assert_eq!(*lock.lock(), 9);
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
    let mut seen = Vec::new();
    let order = [
        ProbeOrder {
            path: "/uart@9000000",
            required: true,
        },
        ProbeOrder {
            path: "/serial@10000000",
            required: false,
        },
        ProbeOrder {
            path: "/missing",
            required: false,
        },
    ];
    let failure = probe::run(&dtb, &order, &table, |driver| seen.push(driver));
    assert_eq!(failure, None);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].base, 0x0900_0000);
    assert_eq!(seen[0].irq, 33);
    let text = core::str::from_utf8(crate::console::early_log()).unwrap();
    assert!(text.contains("/serial@10000000: missing IRQ resource"));
    assert!(text.contains("/missing: node not found"));
}

#[test]
fn probe_returns_required_failures_and_keeps_probing() {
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
    let mut seen = Vec::new();
    let order = [
        ProbeOrder {
            path: "/missing",
            required: true,
        },
        ProbeOrder {
            path: "/serial@10000000",
            required: true,
        },
        ProbeOrder {
            path: "/uart@9000000",
            required: false,
        },
    ];
    let failure = probe::run(&dtb, &order, &table, |driver| seen.push(driver));
    assert_eq!(
        failure,
        Some(probe::RequiredDeviceFailure { path: "/missing" })
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].base, 0x0900_0000);
    let text = core::str::from_utf8(crate::console::early_log()).unwrap();
    assert!(text.contains("/missing: node not found"));
    assert!(text.contains("/serial@10000000: missing IRQ resource"));
}

#[test]
fn probe_required_probe_error_returns_path() {
    let dtb = test_dtb();
    let table = [DriverEntry {
        compatible: "ns16550a",
        probe: probe_fail,
    }];
    let order = [ProbeOrder {
        path: "/serial@10000000",
        required: true,
    }];
    let failure = probe::run(&dtb, &order, &table, |_| {});
    assert_eq!(
        failure,
        Some(probe::RequiredDeviceFailure {
            path: "/serial@10000000"
        })
    );
}

#[test]
fn required_console_failure_writes_probe_error_to_ramoops_record() {
    let dtb = test_dtb();
    let table = [DriverEntry {
        compatible: "arm,pl011",
        probe: probe_fail,
    }];
    let order = [ProbeOrder {
        path: "/uart@9000000",
        required: true,
    }];
    let failure = probe::run(&dtb, &order, &table, |_| {});
    assert_eq!(
        failure,
        Some(probe::RequiredDeviceFailure {
            path: "/uart@9000000"
        })
    );

    let text = core::str::from_utf8(crate::console::early_log()).expect("utf8 log");
    assert!(text.contains("error: probe: /uart@9000000: missing IRQ resource\n"));

    let board = crate::pstore::RamoopsRegion::new(0x8400_0000, 0x1_0000, 0x4000, 0x4000);
    let region =
        crate::pstore::select_ramoops(Some(&dtb), Some(board)).expect("board fallback ramoops");
    assert_eq!(region, board);

    let message = b"probe: /uart@9000000: missing IRQ resource\n";
    let mut record = vec![0u8; region.record_size];
    let payload_len = crate::pstore::encode_record(&mut record, region.record_size, message, &[])
        .expect("encoded probe failure");

    let header = record.get(..12).expect("record header");
    assert_eq!(
        u32::from_le_bytes(
            header
                .get(..4)
                .expect("signature")
                .try_into()
                .expect("four bytes")
        ),
        crate::pstore::PERSISTENT_RAM_SIG
    );
    assert_eq!(
        u32::from_le_bytes(
            header
                .get(8..12)
                .expect("size")
                .try_into()
                .expect("four bytes")
        ),
        u32::try_from(payload_len).expect("payload length fits")
    );
    let payload = record.get(12..12 + payload_len).expect("record payload");
    let (prefix, stored) = payload.split_at(crate::pstore::RECORD_HEADER.len());
    assert_eq!(prefix, crate::pstore::RECORD_HEADER);
    assert_eq!(stored, message);
}

#[test]
fn probe_optional_failures_return_none() {
    let dtb = test_dtb();
    let table = [DriverEntry {
        compatible: "ns16550a",
        probe: probe_fail,
    }];
    let order = [
        ProbeOrder {
            path: "/missing",
            required: false,
        },
        ProbeOrder {
            path: "/serial@10000000",
            required: false,
        },
        ProbeOrder {
            path: "/uart@9000000",
            required: false,
        },
    ];
    let failure = probe::run(&dtb, &order, &table, |_| {});
    assert_eq!(failure, None);
}

struct FramebufferSpec<'a> {
    width: u32,
    height: u32,
    stride: u32,
    format: &'a str,
    base: u32,
    len: u32,
}

impl FramebufferSpec<'static> {
    fn a30s() -> Self {
        Self {
            width: 720,
            height: 1560,
            stride: 2880,
            format: "a8r8g8b8",
            base: 0xec00_0000,
            len: 0x0044_8e00,
        }
    }
}

fn framebuffer_dtb(
    spec: &FramebufferSpec<'_>,
    with_chosen: bool,
    with_framebuffer: bool,
) -> Vec<u8> {
    let mut builder = DtbBuilder::new();
    builder.begin_node("");
    builder.prop("#address-cells", &cells(&[2]));
    builder.prop("#size-cells", &cells(&[1]));

    if with_chosen {
        builder.begin_node("aliases");
        builder.prop("display0", &strings(&["/chosen/framebuffer@ec000000"]));
        builder.end_node();

        builder.begin_node("chosen");
        builder.prop("#address-cells", &cells(&[2]));
        builder.prop("#size-cells", &cells(&[1]));
        builder.prop("stdout-path", &strings(&["display0"]));
        if with_framebuffer {
            builder.begin_node("framebuffer@ec000000");
            builder.prop("compatible", &strings(&["simple-framebuffer"]));
            builder.prop("reg", &cells(&[0, spec.base, spec.len]));
            builder.prop("width", &cells(&[spec.width]));
            builder.prop("height", &cells(&[spec.height]));
            builder.prop("stride", &cells(&[spec.stride]));
            builder.prop("format", &strings(&[spec.format]));
            builder.end_node();
        }
        builder.end_node();
    }

    builder.end_node();
    builder.end();
    builder.finish()
}

#[test]
fn framebuffer_parses_a30s_chosen_node() {
    let dtb = framebuffer_dtb(&FramebufferSpec::a30s(), true, true);
    let info =
        crate::framebuffer::FramebufferInfo::from_dtb(&dtb).expect("A30s framebuffer node parses");
    assert_eq!(info.base, 0xec00_0000);
    assert_eq!(info.len, 0x0044_8e00);
    assert_eq!(info.width, 720);
    assert_eq!(info.height, 1560);
    assert_eq!(info.stride, 2880);
    assert_eq!(info.validate(), Ok(()));
}

#[test]
fn framebuffer_reports_missing_chosen_and_framebuffer() {
    let dtb = framebuffer_dtb(&FramebufferSpec::a30s(), false, false);
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&dtb),
        Err(crate::framebuffer::FramebufferError::MissingChosen)
    );

    let dtb = framebuffer_dtb(&FramebufferSpec::a30s(), true, false);
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&dtb),
        Err(crate::framebuffer::FramebufferError::MissingFramebuffer)
    );
}

#[test]
fn framebuffer_rejects_bad_format_geometry_and_bounds() {
    let bad_format = framebuffer_dtb(
        &FramebufferSpec {
            format: "r5g6b5",
            ..FramebufferSpec::a30s()
        },
        true,
        true,
    );
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&bad_format),
        Err(crate::framebuffer::FramebufferError::InvalidFormat)
    );

    let narrow_stride = framebuffer_dtb(
        &FramebufferSpec {
            stride: 2876,
            ..FramebufferSpec::a30s()
        },
        true,
        true,
    );
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&narrow_stride),
        Err(crate::framebuffer::FramebufferError::InvalidGeometry)
    );

    let misaligned = framebuffer_dtb(
        &FramebufferSpec {
            base: 0xec00_0001,
            ..FramebufferSpec::a30s()
        },
        true,
        true,
    );
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&misaligned),
        Err(crate::framebuffer::FramebufferError::InvalidGeometry)
    );

    let short_region = framebuffer_dtb(
        &FramebufferSpec {
            len: 0x1000,
            ..FramebufferSpec::a30s()
        },
        true,
        true,
    );
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&short_region),
        Err(crate::framebuffer::FramebufferError::RegionTooSmall)
    );

    let zero_width = framebuffer_dtb(
        &FramebufferSpec {
            width: 0,
            ..FramebufferSpec::a30s()
        },
        true,
        true,
    );
    assert_eq!(
        crate::framebuffer::FramebufferInfo::from_dtb(&zero_width),
        Err(crate::framebuffer::FramebufferError::InvalidGeometry)
    );
}

#[test]
fn framebuffer_renders_glyph_pixels() {
    let info = crate::framebuffer::FramebufferInfo {
        base: 0,
        len: 8 * 8 * 4,
        width: 8,
        height: 8,
        stride: 32,
    };
    let (region, fake) = fake_mmio(info.len);
    let mut console = crate::framebuffer::TextConsole::from_region(info, region)
        .expect("valid framebuffer region");
    console.clear().expect("clear framebuffer");
    assert_eq!(fake.read_u32(0), Some(crate::framebuffer::BACKGROUND));

    console.write_bytes(b"A").expect("render glyph A");
    assert_eq!(fake.read_u32(0), Some(crate::framebuffer::BACKGROUND));
    assert_eq!(fake.read_u32(2 * 4), Some(crate::framebuffer::FOREGROUND));
    assert_eq!(fake.read_u32(32), Some(crate::framebuffer::BACKGROUND));
    assert_eq!(fake.read_u32(32 + 4), Some(crate::framebuffer::FOREGROUND));
    assert_eq!(fake.read_u32(5 * 4), Some(crate::framebuffer::BACKGROUND));
}

#[test]
fn framebuffer_handles_newline_wrap_and_scroll() {
    let info = crate::framebuffer::FramebufferInfo {
        base: 0,
        len: 8 * 16 * 4,
        width: 8,
        height: 16,
        stride: 32,
    };
    let (region, fake) = fake_mmio(info.len);
    let mut console = crate::framebuffer::TextConsole::from_region(info, region)
        .expect("valid framebuffer region");
    console.clear().expect("clear framebuffer");
    console.write_bytes(b"AB").expect("write two rows");
    assert_eq!(fake.read_u32(2 * 4), Some(crate::framebuffer::FOREGROUND));
    assert_eq!(
        fake.read_u32(8 * 32 + 2 * 4),
        Some(crate::framebuffer::FOREGROUND)
    );

    console.write_bytes(b"C").expect("write after wrap");
    assert_eq!(fake.read_u32(0), Some(crate::framebuffer::FOREGROUND));
    assert_eq!(fake.read_u32(8 * 32), Some(crate::framebuffer::BACKGROUND));
    assert_eq!(
        fake.read_u32(8 * 32 + 4),
        Some(crate::framebuffer::FOREGROUND)
    );

    core::fmt::Write::write_str(&mut console, "D").expect("fmt::Write adapter");
    assert_eq!(
        fake.read_u32(8 * 32 + 4),
        Some(crate::framebuffer::FOREGROUND)
    );
}

#[test]
fn framebuffer_console_clips_tiny_geometry() {
    let info = crate::framebuffer::FramebufferInfo {
        base: 0,
        len: 6 * 6 * 4,
        width: 6,
        height: 6,
        stride: 24,
    };
    let (region, fake) = fake_mmio(info.len);
    let mut console = crate::framebuffer::TextConsole::from_region(info, region)
        .expect("valid framebuffer region");
    console.write_bytes(b"hello\nworld").expect("clip output");
    assert_eq!(fake.read_u32(0), Some(0));
}

#[test]
fn cpu_topology_parses_a30s_eight_core_capacity_fallback() {
    let mut builder = DtbBuilder::new();
    builder.begin_node("");
    builder.prop("#address-cells", &cells(&[2]));
    builder.prop("#size-cells", &cells(&[2]));
    builder.begin_node("cpus");
    builder.prop("#address-cells", &cells(&[1]));
    builder.prop("#size-cells", &cells(&[0]));
    builder.begin_node("cpu-map");
    builder.begin_node("cluster0");
    for index in 0..6u32 {
        let core = ["core0", "core1", "core2", "core3", "core4", "core5"]
            .get(index as usize)
            .copied()
            .unwrap_or("core0");
        builder.begin_node(core);
        builder.prop("cpu", &cells(&[0x10 + index]));
        builder.end_node();
    }
    builder.end_node();
    builder.begin_node("cluster1");
    for index in 0..2u32 {
        let core = ["core0", "core1"]
            .get(index as usize)
            .copied()
            .unwrap_or("core0");
        builder.begin_node(core);
        builder.prop("cpu", &cells(&[0x16 + index]));
        builder.end_node();
    }
    builder.end_node();
    builder.end_node();
    for (index, address) in [0x100u32, 0x101, 0x102, 0x103, 0x200, 0x201]
        .into_iter()
        .enumerate()
    {
        builder.begin_node(&alloc::format!("cpu@{address:x}"));
        builder.prop("device_type", &strings(&["cpu"]));
        builder.prop("compatible", &strings(&["arm,cortex-a53"]));
        builder.prop("reg", &cells(&[address]));
        builder.prop("enable-method", &strings(&["psci"]));
        builder.prop("phandle", &cells(&[0x10 + index as u32]));
        builder.end_node();
    }
    for (index, address) in [0u32, 1].into_iter().enumerate() {
        builder.begin_node(&alloc::format!("cpu@{address:x}"));
        builder.prop("device_type", &strings(&["cpu"]));
        builder.prop("compatible", &strings(&["arm,cortex-a73"]));
        builder.prop("reg", &cells(&[address]));
        builder.prop("enable-method", &strings(&["psci"]));
        builder.prop("phandle", &cells(&[0x16 + index as u32]));
        builder.end_node();
    }
    builder.end_node();
    builder.end_node();
    builder.end();
    let dtb = builder.finish();

    let report = crate::cpu::init(&dtb).expect("A30s-like devicetree parses");
    assert_eq!(report.count, 8);
    assert_eq!(report.boot, 0);
    assert_eq!(report.clusters, 2);
    assert_eq!(report.with_capacity_property, 0);
    assert_eq!(crate::cpu::hardware_id(0), 0x100);
    assert_eq!(crate::cpu::hardware_id(5), 0x201);
    assert_eq!(crate::cpu::hardware_id(6), 0);
    assert_eq!(crate::cpu::hardware_id(7), 1);
    for id in 0..6 {
        assert_eq!(crate::cpu::kind(id), crate::cpu::CpuKind::CortexA53);
        assert_eq!(crate::cpu::capacity(id), 400);
        assert_eq!(crate::cpu::capacity_source(id).name(), "compatible");
        assert_eq!(crate::cpu::cluster(id), 0);
    }
    for id in 6..8 {
        assert_eq!(crate::cpu::kind(id), crate::cpu::CpuKind::CortexA73);
        assert_eq!(crate::cpu::capacity(id), 1000);
        assert_eq!(crate::cpu::capacity_source(id).name(), "compatible");
        assert_eq!(crate::cpu::cluster(id), 1);
    }
}

/// The CPUs and the interrupt controller of the JH7110: the first CPU is a small one that the
/// firmware keeps. `with_lists` adds the newer description of the extensions.
fn jh7110_dtb(with_lists: bool) -> Vec<u8> {
    let mut builder = DtbBuilder::new();
    builder.begin_node("");
    builder.prop("#address-cells", &cells(&[2]));
    builder.prop("#size-cells", &cells(&[2]));
    builder.begin_node("cpus");
    builder.prop("#address-cells", &cells(&[1]));
    builder.prop("#size-cells", &cells(&[0]));
    for hart in 0..3u32 {
        builder.begin_node(&format!("cpu@{hart}"));
        builder.prop("device_type", &strings(&["cpu"]));
        builder.prop("reg", &cells(&[hart]));
        let (isa, status): (&str, &str) = match hart {
            0 => ("rv64imac_zba_zbb", "disabled"),
            _ => ("rv64imafdc_zba_zbb", "okay"),
        };
        builder.prop("status", &strings(&[status]));
        builder.prop("riscv,isa", &strings(&[isa]));
        if with_lists {
            let mut list = vec!["i", "m", "a", "c", "zba", "zbb", "sstc"];
            if hart != 0 {
                list.extend(["f", "d"]);
            }
            if hart == 2 {
                list.retain(|name| *name != "zbb");
            }
            builder.prop("riscv,isa-extensions", &strings(&list));
        }
        builder.begin_node("interrupt-controller");
        builder.prop("#interrupt-cells", &cells(&[1]));
        builder.prop("phandle", &cells(&[10 + hart]));
        builder.end_node();
        builder.end_node();
    }
    builder.begin_node("cpu-map");
    builder.end_node();
    builder.end_node();
    builder.begin_node("interrupt-controller@c000000");
    builder.prop("reg", &cells(&[0, 0xc00_0000, 0, 0x400_0000]));
    let machine = u32::MAX;
    let outputs = [10, machine, 11, machine, 11, 9, 12, machine, 12, 9];
    builder.prop("interrupts-extended", &cells(&outputs));
    builder.end_node();
    builder.end_node();
    builder.end();
    builder.finish()
}

#[test]
fn a_cpu_that_cannot_run_the_kernel_is_left_out() {
    for with_lists in [false, true] {
        let dtb = jh7110_dtb(with_lists);
        let fdt = Fdt::parse(&dtb).unwrap();
        let usable = |cpu: &crate::fdt::Node<'_>| crate::isa::is_usable(*cpu);
        assert_eq!(crate::cpu::nodes(&fdt).count(), 3);
        let harts = crate::cpu::nodes(&fdt).filter(usable);
        let harts: Vec<_> = harts.filter_map(crate::cpu::node_hardware_id).collect();
        assert_eq!(harts, [1, 2]);
    }
}

#[test]
fn an_extension_counts_only_if_all_cpus_have_it() {
    let has = |with_lists, name| {
        let dtb = jh7110_dtb(with_lists);
        let fdt = Fdt::parse(&dtb).unwrap();
        crate::isa::every_cpu_has(&fdt, name)
    };
    assert!(has(false, "zbb") && has(false, "f"));
    assert!(!has(false, "sstc") && !has(false, "zb") && !has(false, "z"));
    // The list counts if there are both. Only one of the CPUs has Zbb there.
    assert!(has(true, "sstc") && has(true, "f"));
    assert!(!has(true, "zbb"));
}

#[test]
fn the_string_of_extensions_has_several_forms() {
    for (isa, sstc, float) in [
        ("rv64gc_sstc", true, true),
        ("rv64imafdcsstc", true, true),
        ("rv64imafdc_zicsr_sstc_svpbmt", true, true),
        ("rv64imac_zfh_sstcx", false, false),
        ("rv32imafdc_sstc", false, false),
        ("", false, false),
    ] {
        let mut builder = DtbBuilder::new();
        builder.begin_node("");
        builder.prop("riscv,isa", &strings(&[isa]));
        builder.end_node();
        builder.end();
        let dtb = builder.finish();
        let fdt = Fdt::parse(&dtb).unwrap();
        let node = fdt.root().unwrap();
        assert_eq!(crate::isa::has_extension(node, "sstc"), sstc, "{isa}");
        assert_eq!(crate::isa::has_extension(node, "d"), float, "{isa}");
        assert_eq!(crate::isa::is_usable(node), float, "{isa}");
    }
}

#[test]
fn the_output_to_a_cpu_depends_on_the_ones_before_it() {
    let dtb = jh7110_dtb(false);
    let fdt = Fdt::parse(&dtb).unwrap();
    for (hart, output) in [(0, None), (1, Some(2)), (2, Some(4)), (3, None)] {
        assert_eq!(crate::irq::output_to_hart(&fdt, 0xc00_0000, hart), output);
    }
    assert_eq!(crate::irq::output_to_hart(&fdt, 0, 1), None);
}

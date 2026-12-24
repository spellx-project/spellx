// SPDX-License-Identifier: GPL-2.0-only

use metadata::{parse_device, parse_driver, Match, QuirkSelector, SchemaError};

fn assert_error<T>(result: Result<T, SchemaError>, needle: &str) {
    assert!(
        result.is_err(),
        "expected an error containing `{needle}`, got success"
    );
    if let Err(error) = result {
        let text = error.to_string();
        assert!(
            text.contains(needle),
            "expected error `{text}` to contain `{needle}`"
        );
    }
}

fn driver_with_match(match_body: &str) -> String {
    format!(
        r#"name = "pl011"
class = "serial"
resources = ["mmio", "irq"]
status = "supported"

[[match]]
{match_body}

[[sources]]
document = "ARM PrimeCell UART Technical Reference Manual"
section = "3.3"
"#
    )
}

fn driver_with_quirks(quirks: &str) -> String {
    format!(
        r#"name = "pl011"
class = "serial"
resources = ["mmio", "irq"]
status = "supported"

[[match]]
compatible = "arm,pl011"

[[sources]]
document = "ARM PrimeCell UART Technical Reference Manual"
section = "3.3"

{quirks}
"#
    )
}

fn device_with(sections: &str) -> String {
    format!(
        r#"name = "qemu-virt-aarch64"
architecture = "aarch64"
devicetree = "devicetree.dts"
disabled_drivers = []

{sections}
"#
    )
}

#[test]
fn compatible_driver_is_accepted() {
    let driver = parse_driver(&driver_with_match(r#"compatible = "arm,pl011""#))
        .unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.name, "pl011");
    assert_eq!(driver.class, "serial");
    assert_eq!(driver.resources, vec!["mmio", "irq"]);
    assert_eq!(driver.status, "supported");
    assert_eq!(driver.matches, vec![Match::Compatible("arm,pl011".into())]);
    assert_eq!(driver.sources.len(), 1);
    assert!(driver.quirks.is_empty());
}

fn gap_error(error: SchemaError) -> ! {
    eprintln!("unexpected parse error: {error}");
    std::process::exit(1);
}

fn missing(what: &str) -> ! {
    eprintln!("missing {what}");
    std::process::exit(1);
}

#[test]
fn multiline_resources_array_is_accepted() {
    let source = r#"name = "pl011"
class = "serial"
resources = [
    "mmio", # register window
    "irq",
]
status = "supported"

[[match]]
compatible = "arm,pl011"

[[sources]]
document = "TRM"
section = "3.3"
"#;
    let driver = parse_driver(source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.resources, vec!["mmio", "irq"]);
}

#[test]
fn usb_bus_match_is_accepted() {
    let source = driver_with_match(
        r#"bus = "usb"
vendor = 0x1234
product = 4660
class = 0x0a"#,
    );
    let driver = parse_driver(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(
        driver.matches,
        vec![Match::Bus {
            bus: "usb".into(),
            vendor: 0x1234,
            product: 4660,
            class: 0x0a,
        }]
    );
}

#[test]
fn pci_bus_match_is_accepted() {
    let source = driver_with_match(
        r#"bus = "pci"
vendor = 0x8086
product = 0xffff
class = 0xffffff"#,
    );
    let driver = parse_driver(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(
        driver.matches,
        vec![Match::Bus {
            bus: "pci".into(),
            vendor: 0x8086,
            product: 0xffff,
            class: 0xffffff,
        }]
    );
}

#[test]
fn virtio_match_names_the_device() {
    let source = driver_with_match("bus = \"virtio\"\ndevice = 2");
    let driver = parse_driver(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.matches, vec![Match::Virtio(2)]);

    for (entry, error) in [
        ("bus = \"virtio\"", "requires `device`"),
        ("bus = \"virtio\"\ndevice = 0", "virtio device number"),
        (
            "bus = \"virtio\"\ndevice = 0x100000000",
            "virtio device number",
        ),
        (
            "bus = \"virtio\"\ndevice = 2\nvendor = 1",
            "does not take `vendor`",
        ),
        ("device = 2", "requires `bus`"),
        (
            "bus = \"pci\"\nvendor = 1\nproduct = 2\nclass = 3\ndevice = 4",
            "does not take `device`",
        ),
    ] {
        assert_error(parse_driver(&driver_with_match(entry)), error);
    }
}

#[test]
fn mixed_compatible_and_bus_match_is_rejected() {
    let source = driver_with_match(
        r#"compatible = "arm,pl011"
bus = "usb"
vendor = 0x1234
product = 0x5678
class = 0"#,
    );
    assert_error(parse_driver(&source), "cannot mix");
}

#[test]
fn partial_bus_match_is_rejected() {
    let source = driver_with_match(
        r#"bus = "usb"
vendor = 0x1234
product = 0x5678"#,
    );
    assert_error(parse_driver(&source), "requires `class`");
}

#[test]
fn invalid_bus_name_is_rejected() {
    let source = driver_with_match(
        r#"bus = "i2c"
vendor = 1
product = 2
class = 3"#,
    );
    assert_error(parse_driver(&source), "unsupported bus");
}

#[test]
fn nonnumeric_bus_field_is_rejected() {
    let source = driver_with_match(
        r#"bus = "usb"
vendor = "0x1234"
product = 2
class = 3"#,
    );
    assert_error(parse_driver(&source), "must be an integer");
}

#[test]
fn overflowing_bus_fields_are_rejected() {
    let vendor = driver_with_match(
        r#"bus = "pci"
vendor = 0x10000
product = 0
class = 0"#,
    );
    assert_error(parse_driver(&vendor), "vendor");

    let product = driver_with_match(
        r#"bus = "pci"
vendor = 0
product = 0x10000
class = 0"#,
    );
    assert_error(parse_driver(&product), "product");

    let class = driver_with_match(
        r#"bus = "pci"
vendor = 0
product = 0
class = 0x1000000"#,
    );
    assert_error(parse_driver(&class), "class");

    let huge = driver_with_match(
        r#"bus = "pci"
vendor = 999999999999999999999999999999999
product = 0
class = 0"#,
    );
    assert_error(parse_driver(&huge), "overflows");
}

#[test]
fn unknown_match_key_is_rejected() {
    let source = driver_with_match(
        r#"compatible = "arm,pl011"
extra = "nope""#,
    );
    assert_error(parse_driver(&source), "unknown key");
}

#[test]
fn missing_match_selector_is_rejected() {
    let source = driver_with_match("vendor = 1");
    assert_error(parse_driver(&source), "requires `bus`");

    let source = driver_with_match("# empty match entry");
    assert_error(parse_driver(&source), "must contain `compatible` or `bus`");
}

#[test]
fn duplicate_match_is_rejected() {
    let source = r#"name = "pl011"
class = "serial"
resources = ["mmio"]
status = "supported"

[[match]]
compatible = "arm,pl011"

[[match]]
compatible = "arm,pl011"

[[sources]]
document = "TRM"
section = "3.3"
"#;
    assert_error(parse_driver(source), "duplicate match");
}

#[test]
fn missing_match_or_sources_is_rejected() {
    let no_match = r#"name = "pl011"
class = "serial"
resources = ["mmio"]
status = "supported"

[[sources]]
document = "TRM"
section = "3.3"
"#;
    assert_error(parse_driver(no_match), "missing required `[[match]]`");

    let no_sources = r#"name = "pl011"
class = "serial"
resources = ["mmio"]
status = "supported"

[[match]]
compatible = "arm,pl011"
"#;
    assert_error(parse_driver(no_sources), "missing required `[[sources]]`");
}

#[test]
fn unknown_top_level_key_and_invalid_values_are_rejected() {
    let unknown = driver_with_match(r#"compatible = "arm,pl011""#).replace(
        "class = \"serial\"",
        "class = \"serial\"\ncompatibles = [\"x\"]",
    );
    assert_error(parse_driver(&unknown), "unknown key");

    let bad_status = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("status = \"supported\"", "status = \"maybe\"");
    assert_error(parse_driver(&bad_status), "status must be");

    let bad_resource = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("resources = [\"mmio\", \"irq\"]", "resources = [\"gpio\"]");
    assert_error(parse_driver(&bad_resource), "unsupported resource");

    let empty_resources = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("resources = [\"mmio\", \"irq\"]", "resources = []");
    assert_error(parse_driver(&empty_resources), "must not be empty");
}

#[test]
fn unknown_tables_and_array_tables_are_rejected() {
    let unknown_array = driver_with_quirks("[[widgets]]\nname = \"x\"");
    assert_error(parse_driver(&unknown_array), "unknown array table");

    let unknown_table = driver_with_quirks("[widgets]\nname = \"x\"");
    assert_error(parse_driver(&unknown_table), "unknown table");
}

#[test]
fn duplicate_keys_and_malformed_syntax_are_rejected() {
    let duplicate = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("name = \"pl011\"", "name = \"pl011\"\nname = \"pl012\"");
    assert_error(parse_driver(&duplicate), "duplicate key");

    let unterminated_string = driver_with_match(r#"compatible = "arm,pl011"#);
    assert_error(parse_driver(&unterminated_string), "unterminated string");

    let unterminated_array = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("resources = [\"mmio\", \"irq\"]", "resources = [\"mmio\"");
    assert_error(parse_driver(&unterminated_array), "in array");

    let missing_equals = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("class = \"serial\"", "class \"serial\"");
    assert_error(parse_driver(&missing_equals), "expected `=`");

    let bad_escape = driver_with_match(r#"compatible = "arm,pl011""#)
        .replace("name = \"pl011\"", "name = \"pl\\q011\"");
    assert_error(parse_driver(&bad_escape), "unknown escape");

    let trailing = driver_with_match(r#"compatible = "arm,pl011" extra"#);
    assert_error(parse_driver(&trailing), "unexpected trailing characters");
}

#[test]
fn explicit_ids_quirk_is_accepted() {
    let source = driver_with_quirks(
        r#"[[quirks]]
name = "broken-fifo"
ids = ["arm,pl011", "arm,primecell"]
documentation = "docs/drivers/pl011.md#fifo"
test = "pl011_quirk_tests::fifo""#,
    );
    let driver = parse_driver(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.quirks.len(), 1);
    let quirk = &driver.quirks;
    assert_eq!(quirk.len(), 1);
    if let Some(first) = quirk.first() {
        assert_eq!(first.name, "broken-fifo");
        assert_eq!(
            first.selector,
            QuirkSelector::Ids(vec!["arm,pl011".into(), "arm,primecell".into()])
        );
        assert_eq!(first.documentation, "docs/drivers/pl011.md#fifo");
        assert_eq!(first.test, "pl011_quirk_tests::fifo");
    }
}

#[test]
fn family_quirk_is_accepted() {
    let source = driver_with_quirks(
        r#"[[quirks]]
name = "clock-gate"
family = "pl011"
documentation = "docs/drivers/pl011.md#clock"
test = "pl011_quirk_tests::clock""#,
    );
    let driver = parse_driver(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.quirks.len(), 1);
    if let Some(first) = driver.quirks.first() {
        assert_eq!(first.selector, QuirkSelector::Family("pl011".into()));
    }
}

#[test]
fn invalid_quirks_are_rejected() {
    let missing_doc = driver_with_quirks(
        r#"[[quirks]]
name = "x"
family = "pl011"
test = "t""#,
    );
    assert_error(parse_driver(&missing_doc), "documentation");

    let missing_test = driver_with_quirks(
        r#"[[quirks]]
name = "x"
family = "pl011"
documentation = "d""#,
    );
    assert_error(parse_driver(&missing_test), "test");

    let both = driver_with_quirks(
        r#"[[quirks]]
name = "x"
family = "pl011"
ids = ["a"]
documentation = "d"
test = "t""#,
    );
    assert_error(parse_driver(&both), "not both");

    let neither = driver_with_quirks(
        r#"[[quirks]]
name = "x"
documentation = "d"
test = "t""#,
    );
    assert_error(parse_driver(&neither), "either `ids` or `family`");

    let empty_ids = driver_with_quirks(
        r#"[[quirks]]
name = "x"
ids = []
documentation = "d"
test = "t""#,
    );
    assert_error(parse_driver(&empty_ids), "non-empty string array");

    let unknown_key = driver_with_quirks(
        r#"[[quirks]]
name = "x"
family = "pl011"
documentation = "d"
test = "t"
extra = "nope""#,
    );
    assert_error(parse_driver(&unknown_key), "unknown key");

    let duplicate = driver_with_quirks(
        r#"[[quirks]]
name = "x"
family = "pl011"
documentation = "d"
test = "t"

[[quirks]]
name = "x"
ids = ["a"]
documentation = "d"
test = "t""#,
    );
    assert_error(parse_driver(&duplicate), "duplicate quirk name");
}

#[test]
fn device_with_required_and_overrides_is_accepted() {
    let source = device_with(
        r#"[overrides]
"arm,pl011" = "pl011"

[required]
console = "/soc/serial@9000000""#,
    );
    let device = parse_device(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.name, "qemu-virt-aarch64");
    assert_eq!(device.architecture, "aarch64");
    assert_eq!(device.devicetree, "devicetree.dts");
    assert!(device.disabled_drivers.is_empty());
    assert_eq!(
        device.overrides.get("arm,pl011").map(String::as_str),
        Some("pl011")
    );
    assert_eq!(
        device.required.get("console").map(String::as_str),
        Some("/soc/serial@9000000")
    );
}

#[test]
fn device_auto_reboot_seconds_is_accepted() {
    let source = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nauto_reboot_seconds = 10",
    );
    let device = parse_device(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.auto_reboot_seconds, Some(10));
}

#[test]
fn invalid_device_auto_reboot_seconds_is_rejected() {
    let zero = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nauto_reboot_seconds = 0",
    );
    assert_error(parse_device(&zero), "greater than zero");

    let wrong_type = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nauto_reboot_seconds = \"10\"",
    );
    assert_error(parse_device(&wrong_type), "must be an integer");
}

#[test]
fn device_without_optional_sections_is_accepted() {
    let source = r#"name = "board"
architecture = "riscv64"
devicetree = "devicetree.dts"
"#;
    let device = parse_device(source).unwrap_or_else(|error| gap_error(error));
    assert!(device.disabled_drivers.is_empty());
    assert!(device.overrides.is_empty());
    assert!(device.required.is_empty());
}

#[test]
fn device_with_chip_ramoops_and_boot_image_is_accepted() {
    let source = device_with(
        r#"chip = "exynos7904"
kernel_load_address = 0x10008000

[overrides]

[required]
console = "/serial@13820000"

[ramoops]
address = 0xba400000
size = 0x200000
record_size = 0x40000
console_size = 0x100000

[boot_image]
format = "android-boot"
header_version = 0
page_size = 2048
base = 0x10000000
kernel_offset = 0x00008000
ramdisk_offset = 0x01000000
second_offset = 0
tags_offset = 0x00000100
board = ""
cmdline = ""
os_version = 0x1a00017b
"#,
    );
    let device = parse_device(&source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.chip.as_deref(), Some("exynos7904"));
    assert_eq!(device.kernel_load_address, Some(0x10008000));
    let ramoops = device
        .ramoops
        .as_ref()
        .unwrap_or_else(|| missing("ramoops"));
    assert_eq!(ramoops.address, 0xba400000);
    assert_eq!(ramoops.size, 0x200000);
    assert_eq!(ramoops.record_size, 0x40000);
    assert_eq!(ramoops.console_size, 0x100000);
    let boot_image = device
        .boot_image
        .as_ref()
        .unwrap_or_else(|| missing("boot image"));
    assert_eq!(boot_image.format, "android-boot");
    assert_eq!(boot_image.header_version, Some(0));
    assert_eq!(boot_image.page_size, Some(2048));
    assert_eq!(boot_image.base, Some(0x10000000));
    assert_eq!(boot_image.kernel_offset, Some(0x8000));
    assert_eq!(boot_image.ramdisk_offset, Some(0x1000000));
    assert_eq!(boot_image.second_offset, Some(0));
    assert_eq!(boot_image.tags_offset, Some(0x100));
    assert_eq!(boot_image.os_version, Some(0x1a00017b));
    assert_eq!(boot_image.board.as_deref(), Some(""));
    assert_eq!(boot_image.cmdline.as_deref(), Some(""));
}

#[test]
fn invalid_device_extensions_are_rejected() {
    let empty_chip = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nchip = \"\"",
    );
    assert_error(parse_device(&empty_chip), "must not be empty");

    let chip_wrong_type = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nchip = 7904",
    );
    assert_error(parse_device(&chip_wrong_type), "must be a string");

    let kernel_load_wrong_type = device_with("").replace(
        "devicetree = \"devicetree.dts\"",
        "devicetree = \"devicetree.dts\"\nkernel_load_address = \"0x10008000\"",
    );
    assert_error(parse_device(&kernel_load_wrong_type), "must be an integer");

    let missing_ramoops_key = device_with(
        r#"[ramoops]
address = 0x80000000
size = 0x10000
record_size = 0x4000"#,
    );
    assert_error(parse_device(&missing_ramoops_key), "console_size");

    let oversized_ramoops = device_with(
        r#"[ramoops]
address = 0x80000000
size = 0x7000
record_size = 0x4000
console_size = 0x4000"#,
    );
    assert_error(parse_device(&oversized_ramoops), "buffers must fit");

    let zero_ramoops = device_with(
        r#"[ramoops]
address = 0x80000000
size = 0x10000
record_size = 0
console_size = 0x4000"#,
    );
    assert_error(parse_device(&zero_ramoops), "record_size");

    let unknown_ramoops_key = device_with(
        r#"[ramoops]
address = 0x80000000
size = 0x10000
record_size = 0x4000
console_size = 0x4000
pmsg_size = 0x1000"#,
    );
    assert_error(parse_device(&unknown_ramoops_key), "unknown key");

    let missing_boot_format = device_with("[boot_image]\npage_size = 2048");
    assert_error(parse_device(&missing_boot_format), "format");

    let nasty_boot_image = device_with(
        r#"[boot_image]
format = "android-boot"
page_size = 0"#,
    );
    assert_error(parse_device(&nasty_boot_image), "greater than zero");

    let bad_boot_image_type = device_with(
        r#"[boot_image]
format = "android-boot"
header_version = "1""#,
    );
    assert_error(parse_device(&bad_boot_image_type), "must be an integer");

    let bad_os_version_type = device_with(
        r#"[boot_image]
format = "android-boot"
os_version = "0x1a00017b""#,
    );
    assert_error(parse_device(&bad_os_version_type), "must be an integer");

    let unknown_boot_image_key = device_with(
        r#"[boot_image]
format = "android-boot"
mystery = 1"#,
    );
    assert_error(parse_device(&unknown_boot_image_key), "unknown key");
}

#[test]
fn invalid_devices_are_rejected() {
    let relative_path = device_with(
        r#"[required]
console = "soc/serial@9000000""#,
    );
    assert_error(parse_device(&relative_path), "absolute path");

    let whitespace_path = device_with(
        r#"[required]
console = "/soc/serial @9000000""#,
    );
    assert_error(parse_device(&whitespace_path), "absolute path");

    let unknown_section = device_with("[mystery]\nkey = \"value\"");
    assert_error(parse_device(&unknown_section), "unknown table");

    let unknown_array = device_with("[[mystery]]\nkey = \"value\"");
    assert_error(parse_device(&unknown_array), "unknown array table");

    let unknown_key = device_with("extra = \"value\"");
    assert_error(parse_device(&unknown_key), "unknown key");

    let bad_disabled =
        device_with("").replace("disabled_drivers = []", "disabled_drivers = [\"\"]");
    assert_error(parse_device(&bad_disabled), "must not be empty");

    let bad_disabled_type =
        device_with("").replace("disabled_drivers = []", "disabled_drivers = \"pl011\"");
    assert_error(parse_device(&bad_disabled_type), "must be a string array");

    let bad_override = device_with("[overrides]\n\"arm,pl011\" = \"\"");
    assert_error(parse_device(&bad_override), "driver name must not be empty");

    let bad_role = device_with("[required]\n\"bad role\" = \"/soc/serial\"");
    assert_error(parse_device(&bad_role), "not an identifier");
}

#[test]
fn real_pl011_metadata_parses() {
    let source = include_str!("../../../drivers/serial/pl011/driver.toml");
    let driver = parse_driver(source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.name, "pl011");
    assert_eq!(driver.class, "serial");
    assert!(!driver.matches.is_empty());
    assert!(!driver.sources.is_empty());
    assert_eq!(driver.status, "supported");
}

#[test]
fn real_ns16550_metadata_parses() {
    let source = include_str!("../../../drivers/serial/ns16550/driver.toml");
    let driver = parse_driver(source).unwrap_or_else(|error| gap_error(error));
    assert_eq!(driver.name, "ns16550");
    assert_eq!(driver.class, "serial");
    assert!(!driver.matches.is_empty());
    assert!(!driver.sources.is_empty());
}

#[test]
fn real_device_metadata_parses() {
    let aarch64 = include_str!("../../../devices/qemu-virt-aarch64/device.toml");
    let device = parse_device(aarch64).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.name, "qemu-virt-aarch64");
    assert_eq!(device.architecture, "aarch64");
    assert!(device.required.contains_key("console"));

    let riscv64 = include_str!("../../../devices/qemu-virt-riscv64/device.toml");
    let device = parse_device(riscv64).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.name, "qemu-virt-riscv64");
    assert_eq!(device.architecture, "riscv64");
    assert!(device.required.contains_key("console"));

    let a30s = include_str!("../../../devices/galaxy-a30s/device.toml");
    let device = parse_device(a30s).unwrap_or_else(|error| gap_error(error));
    assert_eq!(device.name, "galaxy-a30s");
    assert_eq!(device.architecture, "aarch64");
    assert_eq!(device.chip.as_deref(), Some("exynos7904"));
    assert_eq!(device.devicetree, "devicetree.dts");
    assert_eq!(device.kernel_load_address, Some(0x10008000));
    assert_eq!(device.auto_reboot_seconds, Some(10));
    assert!(device.required.is_empty());
    let ramoops = device
        .ramoops
        .as_ref()
        .unwrap_or_else(|| missing("ramoops"));
    assert_eq!(ramoops.address, 0xba400000);
    assert_eq!(ramoops.size, 0x200000);
    assert_eq!(ramoops.record_size, 0x40000);
    assert_eq!(ramoops.console_size, 0x100000);
    let boot_image = device
        .boot_image
        .as_ref()
        .unwrap_or_else(|| missing("boot image"));
    assert_eq!(boot_image.format, "android-boot");
    assert_eq!(boot_image.header_version, Some(0));
    assert_eq!(boot_image.page_size, Some(2048));
    assert_eq!(boot_image.base, Some(0x10000000));
    assert_eq!(boot_image.kernel_offset, Some(0x8000));
    assert_eq!(boot_image.ramdisk_offset, Some(0x1000000));
    assert_eq!(boot_image.second_offset, Some(0));
    assert_eq!(boot_image.tags_offset, Some(0x100));
    assert_eq!(boot_image.os_version, Some(0x1a00017b));
    assert_eq!(boot_image.board.as_deref(), Some(""));
    assert_eq!(boot_image.cmdline.as_deref(), Some(""));
}

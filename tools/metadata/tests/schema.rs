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
        .replace("resources = [\"mmio\", \"irq\"]", "resources = [\"dma\"]");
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
}

<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Writing a driver

A driver is a crate of safe Rust. It gets the registers and the interrupt of one device, and
memory that the device can access. It implements the trait of its class and cannot reach anything
else. `drivers/serial/pl011/` is a complete example of about 110 lines.

## 1. Describe the device

Create `drivers/<class>/<name>/` with a `driver.toml`:

```toml
# SPDX-License-Identifier: GPL-2.0-only

name = "pl011"
class = "serial"
resources = ["mmio", "irq"]
status = "supported"

[[match]]
compatible = "arm,pl011"

[[sources]]
document = "ARM PrimeCell UART (PL011) Technical Reference Manual"
section = "3.3 Programmer's model"
```

| Key | Values |
|---|---|
| `class` | `serial`, `irq`, `watchdog` or `block`. Another class needs a trait in `class/` and support in `kernel/build.rs` |
| `resources` | `mmio`, `mmio2`, `irq`, `dma` |
| `status` | `supported`, `experimental` or `unsupported` |
| `[[match]]` | a `compatible` string of the devicetree, or `bus = "virtio"` with the number of the `device` |
| `[[sources]]` | the public document that the driver was written from |

Do not copy code from another kernel. Its behaviour may point you to a document, and the
document is what you name.

## 2. Write the crate

`Cargo.toml` depends on `framework` and on the crate of the class. For tests it adds
`framework` again with the feature `test-support`. Copy the file of an existing driver.

`src/lib.rs` exports a type with the name of the driver in camel case, so `gic-v3`
becomes `GicV3`:

```rust
#![no_std]
#![forbid(unsafe_code)]

use framework::{DriverError, Irq, MmioRegion, Register32, Resources};

const STATUS: Register32<0x18> = Register32::new();

pub struct Example {
    mmio: MmioRegion,
    irq: Irq,
}

impl Example {
    pub fn probe(resources: Resources) -> Result<Self, DriverError> {
        let mmio = resources.mmio.ok_or(DriverError::MissingMmio)?;
        let irq = resources.irq.ok_or(DriverError::MissingIrq)?;
        STATUS.validate(&mmio)?;
        Ok(Self { mmio, irq })
    }
}
```

`probe` checks that every register lies inside the region, brings the device into a known
state and returns. It must not wait for an interrupt.

Then implement the trait. These rules keep a driver from taking the kernel down:

- Return an error in place of `panic!`, `unwrap`, `expect` or an index that can be out of
  range.
- Wait with `self.irq.wait().await`. The line is enabled while something waits and is
  disabled again when the interrupt arrives. Clear the cause in the device before the next
  wait, or it arrives at once.
- Call `self.irq.had_reason(...)` after each interrupt and say whether the device had one. A
  line that is stuck, or shared with a device without a driver, would otherwise keep a CPU
  busy for ever. After a hundred interrupts in a row without a reason, the line is enabled
  only every 100 ms. The bus code does this for virtio drivers.
- Put a limit on every loop that polls a register.
- Expect wrong values from the device. Check a length or an index that it reports before
  using it.

### DMA

A device that reads and writes memory by itself needs the resource `dma`:

```rust
let dma = resources
    .dma
    .ok_or(DriverError::MissingDma)?
    .with_address_bits(32);
let ring = dma.shared(4096)?;
let buffer = dma.buffer(512)?.into_device();
```

- Give the device `buffer.address()`. Take the buffer back with `into_cpu` only after the
  device has reported that it is done. It returns `None` for the memory of a program, which
  a class can hand to a driver in the same way.
- Write a descriptor first, then call `framework::dma::order_writes()`, then write the
  index that publishes it. Use `order_reads()` between reading an index and the entry
  behind it. A register write needs no barrier.

[Architecture](ARCHITECTURE.md) explains why these types exist.

## 3. Test it

Tests in `tests/` run on the host against registers in memory:

```rust
let (mmio, registers) = framework::testing::fake_mmio(0x1000);
let device = Example::probe(Resources {
    mmio: Some(mmio),
    mmio2: None,
    irq: Some(framework::testing::fake_irq(33)),
    dma: None,
});
assert!(device.is_ok());
assert_eq!(registers.read_u32(0x18), Some(0));
```

`registers.on_write` calls the test after each write of the driver, so that the test can
answer like the device, and `raise_irq` ends a wait for an interrupt.
`executor::block_on` runs a method, `fake_dma` hands out memory, and `device_read` and
`device_write` access that memory as the device would. Test at least a missing resource, a
region that is too short, the values written during the probe, and every error the device
can report.

A workaround for a broken device is a `[[quirks]]` entry in `driver.toml` with a name, the
documentation, the devices it applies to and the name of its test.

## 4. Connect it to the kernel

1. Add the crate to `members` and `default-members` in the root `Cargo.toml`.
2. In `kernel/Cargo.toml`, add it as an optional dependency, add a feature
   `driver-<name>`, and add that feature to the boards that have the device.
3. In `kernel/build.rs`, add the driver to `driver_feature_env`.
4. Describe it in `docs/drivers/<class>/<name>.md`, in the form of
   [the others](drivers/serial/pl011.md): how it binds, the registers it uses, what one cannot see
   in the code at once, what it does not support, and the sources. Add it to the list in
   [docs/README.md](README.md).

The build fails if a board has a matching device and the feature is missing, or if two
drivers match the same string. When the kernel starts, it reports every device that fails to
probe.

Run the checks of [Testing](testing.md) before you send the driver.

# Architecture

This document describes the design of SpellX. The framework and driver layer and the first milestone 2 pieces are implemented; most kernel services are not yet. When the code and this document disagree, the code is right and this document must be fixed.

## Overview

SpellX is a framekernel written in Rust for AArch64 and RV64 systems.

### Framekernel definition

A framekernel runs the kernel in a single address space, as in a monolithic kernel. Unlike a monolithic kernel, only the framework may contain `unsafe` code:

- There is one address space. All kernel components run together with no context switch between subsystems.
- `framework/` is the only place that may use `unsafe`. It wraps every hardware and memory primitive in typed objects, such as `MmioRegion`, `Irq`, `BootContext` and the executor.
- Every other crate, drivers included, is safe Rust compiled with `#![forbid(unsafe_code)]`. It can only use the typed objects it is given at boot or probe time.
- Components talk to each other through typed interfaces only. They do not reach into each other's memory or hardware state.

This keeps the cost of a monolithic kernel while limiting the code that has to be trusted to a small, reviewable core.

The framework's `unsafe` code may be split into several crates under `framework/`. Each such crate must be explicitly allowlisted in `ci/unsafe-allowlist` as a directory prefix. `scripts/check-unsafe.sh` scans tracked Rust sources for the standalone `unsafe` token and `allow(unsafe_code)` attributes, and tracked `Cargo.toml` files for `unsafe_code = "allow"`. Every match must live under an allowlisted prefix. CI fails on unsafe code anywhere else.

## Layers

| Layer | Crate or directory | Responsibility |
|---|---|---|
| Framework | `framework/` | Boot, MMIO and interrupt resources, FDT parsing, executor, probe, logging, test fakes, the only `unsafe` code |
| Kernel | `kernel/` | Scheduler, memory manager, handles, IPC, syscall ABIs |
| Driver classes | `class/<class>/` | Traits every driver of a kind implements, for example `class/serial/` |
| Drivers | `drivers/<class>/<name>/` | One crate per driver, for example `drivers/serial/pl011/` and `drivers/serial/ns16550/` |
| Buses | `bus/` | Future bus cores such as `usb-core` and `pci-core`, one crate each |
| Chips | `chips/` | Drivers and support shared by all boards with a given SoC |
| Devices | `devices/<name>/` | One board: its `device.toml`, devicetree and board-specific glue |
| Metadata | `tools/metadata/` | Host crate that parses and validates `device.toml` and `driver.toml` and generates driver tables at build time |
| IDL | `idl/` | Interface definitions and the generator for kernel traits, client libraries and docs |
| Driver docs | `docs/drivers/` | Per-driver notes: supported devices, registers used and hardware references |
| RFCs | `docs/rfc/` | Short design records for breaking changes, with `0000-template.md` as the template |

## Discovery and binding

SoC devices are described in the devicetree and bound at build time through `driver.toml` matches. Buses such as USB and PCIe enumerate devices at runtime later, through their bus cores.

A driver declares its bindings with `[[match]]` entries in `driver.toml`. Each entry is either a devicetree compatible string or a set of bus IDs:

```toml
[[match]]
compatible = "arm,pl011"

[[match]]
bus = "usb"
vendor = 0x1234
product = 0x5678
class = 0x0a
```

The schema is defined and validated now by `tools/metadata`. Validation rules:

- A devicetree match requires a nonempty `compatible` string and cannot carry bus fields.
- A bus match requires `bus` equal to `"usb"` or `"pci"`, plus `vendor` at most `0xffff`, `product` at most `0xffff` and `class` at most `0xffffff`.
- A match is either a compatible match or a bus match, never both or neither.

The match table is generated at build time. Compatible matches are emitted into the static probe table. Bus matches are validated and recorded, but they are not generated into the runtime probe table until the bus cores exist. This milestone contains no USB or PCIe code.

For devicetree matches, the build combines the board description with every driver description into a static table. Probe order follows the devicetree dependency graph, and a dependency cycle is a build error rather than a runtime discovery.

## Drivers

### Classes and drivers

A driver class defines the interface a device kind exposes to the kernel. `class/serial/` defines the `Serial` trait: an asynchronous `write` method returning a `Future` with a `Result`. The trait is currently written by hand in the same shape the IDL will generate.

A driver lives in its own crate under `drivers/<class>/<name>/`. Each driver has a `driver.toml` that records its name, class, `[[match]]` entries, the resources it needs (`mmio`, `irq`), its quirks and the hardware documents it was written from. The PL011 and NS16550 serial drivers implement `Serial` for `arm,pl011`/`arm,primecell` and `ns16550a`/`ns16550` respectively. Per-driver documentation lives in `docs/drivers/`.

Drivers are safe Rust. They do not use `unsafe`, `panic!`, `unwrap`, `expect` or slice indexing. Every failure is returned as an error. Hardware is accessed only through the framework's safe `MmioRegion` and `Irq` handles, which are passed to the driver at probe time.

### Driver quirks

Hardware quirks are declared in `[[quirks]]` entries in `driver.toml` and must be scoped, documented and tested:

```toml
[[quirks]]
name = "fifo-stuck"
documentation = "docs/drivers/serial/example.md#fifo"
test = "fifo_stuck_is_worked_around"
family = "ns16550"
```

The schema requires every quirk to have a nonempty `name`, `documentation` and `test`, and exactly one selector: `ids` as a nonempty array of strings, or `family` as a nonempty string. Validation rejects missing documentation or test fields and rejects entries with both selectors or neither. Quirks apply only to the explicit IDs or the named family they select. The PL011 and NS16550 drivers declare no quirks today. Quirk metadata is parsed and validated by the metadata crate and consumed during the kernel build.

## Buses

Buses are their own layer. Future bus cores such as `usb-core` and `pci-core` live in separate crates under `bus/`. A controller driver for a bus and a device driver attached to that bus are separate crates with explicit dependencies between them. They do not share a crate or reach into each other's internals.

DMA buffers used by bus drivers are owned through framework types, so drivers never construct raw DMA addresses or manage memory mappings directly.

This layer is documentation only for this milestone. There are no USB or PCIe crates or runtime enumeration yet.

## GPU

GPU support is documented only at this stage. `class/gpu/` is the interface between the kernel and GPU drivers. Kernel GPU drivers live in `drivers/gpu/<name>/` and cover GPU memory, DMA ownership, submission, scheduling and synchronization.

Userspace GPU drivers such as a Vulkan driver, shader compiler or command generation library receive GPU buffers only as handles from the kernel. They never get MMIO access or DMA control. The GPU MMU confines device access to the buffers a process was given. Whether the user space side follows Mesa or a native implementation is deferred.

## Interfaces, IDL and RFCs

The IDL lives in `idl/` and generates kernel traits, client libraries and documentation from interface definitions. Internal interfaces and the IDL are unstable before 1.0.

A breaking change to an internal interface or the IDL requires a short RFC in `docs/rfc/` using `docs/rfc/0000-template.md`. The commit that introduces the breaking change must mark it in the commit message with the RFC number, for example `RFC 0001`. `docs/rfc/0001-milestone-2-interfaces.md` records the interface changes introduced with milestone 2.

## Framework, boot and devices

### Devicetree binding and board description

A board is described by `devices/<name>/device.toml` and a devicetree source file. The devicetree lists the devices present on the board with their MMIO regions, interrupts and `compatible` strings. `device.toml` names the board and architecture, points at the devicetree, and can override driver bindings or disable individual drivers with `disabled_drivers` and `[overrides]`. It also declares required devices in `[required]`; the console is required on the QEMU boards:

```toml
[required]
console = "/pl011@9000000"
```

At build time the board description and driver descriptions are combined through `tools/metadata` into a static driver table. Compatible matches bind devicetree nodes to drivers, and probe order is derived from the devicetree dependency graph. If a required device fails to probe, the failure is logged and the kernel halts. Optional device failures are logged and probing continues.

### Framework support

The framework provides the parts drivers and tests rely on:

- **FDT:** parses the board devicetree into device nodes with compatible strings, MMIO regions and interrupts.
- **Resources:** `MmioRegion` for typed register access and `Irq` for interrupt lines. Drivers receive them from `probe`; missing resources are reported as driver errors.
- **Checked MMIO:** `MmioRegion` accessors return `Result` values with `MmioError::OutOfBounds` and `MmioError::Misaligned`. `Register8` and `Register32` carry their register offset as a const generic, so register alignment is checked at compile time. An MMIO error disables only the offending device; other devices continue to probe.
- **Probe:** matches devices to drivers and creates each driver with its resources. `probe::run` returns the first required device failure so the kernel can decide whether to halt.
- **Boot context:** the boot backend for both boards constructs a `BootContext` and passes it to the kernel entry point. It carries `dtb: DtbSource`, `memory_map`, `command_line` and `boot_source`. The entry takes the pointer the firmware passes (`x0` on AArch64, `a1` on RISC-V); if it is non-zero and has the FDT magic `0xd00dfeed`, the source is `DtbSource::Firmware(addr)`, otherwise it is `DtbSource::Embedded` using the board devicetree embedded by `kernel/build.rs`. QEMU AArch64 with an ELF kernel passes no pointer and uses the embedded tree; RISC-V QEMU passes `a1` and uses the firmware tree. Physical bootloaders pass `x0` and use the firmware tree.
- **Executor:** runs the futures returned by asynchronous driver methods.
- **Log and console:** a fixed error buffer for probe failures, flushed to the serial console once a console driver probes.
- **Panic records:** the panic handler formats the panic message and the global error log to the registered console. It also writes a Linux pstore ramoops record into the reserved-memory region: a `persistent_ram_buffer` header with signature `0x43474244`, start and size fields, and data beginning with the `====0.000000-D\n` prefix. Both QEMU boards reserve 64 KiB of ramoops memory with `record-size = 0x4000`.
- **Fakes:** in-memory MMIO and interrupt stand-ins enabled with the `test-support` feature, so drivers can be tested on the host without hardware.

### Kernel board features

The kernel's driver crates are optional and selected by board feature. `qemu-virt-aarch64` enables `driver-pl011`, and `qemu-virt-riscv64` enables `driver-ns16550`. The default feature set is empty, so build, clippy and boot commands must pass a board feature, for example `--features spellx-kernel/qemu-virt-aarch64`.

### Testing

Driver and framework logic is tested on the host with `cargo test --workspace --exclude spellx-kernel`. Host clippy covers all host targets including tests with `cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support`. These tests run against the framework fakes and never touch real hardware.

Boot tests build the kernel for each architecture with its board feature and run it in QEMU: `scripts/run-qemu-aarch64.sh` and `scripts/run-qemu-riscv64.sh` pass the generated board devicetree and check that the kernel reaches the serial console and prints `SpellX`.

### Toolchain

The toolchain is pinned in `rust-toolchain.toml` to the dated nightly `nightly-2026-12-19` with `rust-src`, `llvm-tools`, `rustfmt`, `clippy` and the `aarch64-unknown-none` and `riscv64gc-unknown-none-elf` targets. Workspace lints deny compiler warnings and forbid `unsafe_code`; clippy denies `panic`, `unwrap_used`, `expect_used` and `indexing_slicing`. The workspace profiles use `panic = "abort"` because the bare-metal kernel has no unwinding runtime. `.cargo/config.toml` sets no default build target so host tests build for the host while kernel builds select a bare-metal target explicitly.

## Handles

Every kernel object is reached through a handle: a process-local, typed reference with a set of rights. There are no global names. A process can only use the objects it was given.

Handles can be duplicated with fewer rights and transferred over channels. Rights can be reduced, never raised.

## IPC

- **Channels** carry messages. A message holds bytes and handles.
- **Rings** are shared-memory queues for submissions and completions, used for I/O and event delivery.
- The native ABI is asynchronous. A blocking call is a submission followed by a wait.
- Data copied from userspace is copied first and validated after, so it cannot change between the check and the use.

## System call ABIs

SpellX has two ABIs:

1. **Native:** handles, channels and rings, described in the IDL.
2. **Linux compatibility:** a separate kernel module that implements Linux system calls on top of native objects, so unmodified Linux programs can run.

## Scheduling

The scheduler is energy-aware and supports heterogeneous CPU clusters. CPU capacities and the energy model are read from the devicetree. Tasks are placed on the cluster that meets their demand at the lowest energy cost.

## Power management

Devices are off by default.

- A driver holds clock, regulator and power-domain handles for as long as it needs the hardware.
- When the last handle is released, the framework gates the resource.
- Wakeups come from named wake sources, so every wakeup can be attributed.
- Power-up and power-down order follows the dependency graph from the devicetree.

System states: Active, Idle, Doze, Suspend, Off.
Device states: On, Idle, Retention, Off.

## Adding a device

1. If the SoC is new, add its shared support under `chips/<soc>/`.
2. Create `devices/<name>/` with a `device.toml` and the board's devicetree.
3. Implement only what is specific to the board. Everything else comes from `chips/`, `drivers/` and `class/`.

## Milestone 2 implementation

Milestone 2 adds checked MMIO and boot context to the framework, required-device handling and crash records to boot, metadata validation for matches and quirks, and optional drivers selected per board. In this document these are covered by the checked MMIO, boot context, probe, panic record, metadata and board feature sections above. The interface changes are recorded in `docs/rfc/0001-milestone-2-interfaces.md`.

## Testing

- Every change is built and tested on the host and booted in QEMU in CI for both architectures.
- Only builds that pass CI are tested on physical hardware.
- Power regressions are tracked through idle residency and wakeup counts.

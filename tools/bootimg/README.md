<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Boot image tool

`tools/bootimg` is a host-only Rust crate with no external dependencies. It
parses, validates, inspects and builds Android boot images in header versions 0,
1 and 2, validates and generates arm64 Linux Image headers, and verifies the
CI marker used before flashing a boot image.

It never talks to a phone. Building an image only needs a kernel image, an
optional ramdisk or DTB, and format facts from a known boot image or explicit
options.

## Commands

```sh
cargo run -p bootimg -- inspect boot.img
cargo run -p bootimg -- check boot.img
cargo run -p bootimg -- check --require-kernel-header boot.img
cargo run -p bootimg -- validate-kernel Image
cargo run -p bootimg -- validate-kernel target/aarch64-unknown-none/debug/spellx
cargo run -p bootimg -- arm64-header Image
cargo run -p bootimg -- hash boot.img
```

Kernel inputs to `build`, `validate-kernel` and `arm64-header <Image>` may be
either a raw arm64 Linux Image or an ELF64 little-endian AArch64 executable.
ELF input must have type `ET_EXEC` and machine `EM_AARCH64`. The tool collects
`PT_LOAD` program headers with file data in ascending physical load address,
fills gaps between them with zeros (the same layout as `objcopy -O binary`),
requires the lowest loaded address to match the ELF entry point unless a valid
arm64 Image header is present at offset 0, and validates the resulting arm64
Image header at offset 0. The kernel payload stored in the built boot image is
always raw arm64 Image bytes, matching the output of `objcopy -O binary`.

`inspect` reports the header version, header size, page size, derived base
(`kernel_addr - 0x00008000`), load addresses, payload sizes, page offsets,
command line, name, `os_version`, `id`, SHA-1 id validity, arm64 Linux Image
header validation, whether the DTB is separate or appended, and any trailing
bytes.

`check` parses the image, verifies its SHA-1 id against the payload sections,
reports the header fields, and checks the arm64 kernel header. Stock Samsung
boot images may carry a compressed kernel without an arm64 Linux Image magic, so
`--require-kernel-header` is opt-in; CI and the A30s build script pass it for
SpellX images.

`build` needs a kernel and output path. The remaining format facts come from a
template boot image, a `[boot_image]` table in `device.toml`, or explicit
options. Missing facts are an error; the tool does not invent addresses,
offsets or page sizes.

```sh
cargo run -p bootimg -- build \
    --kernel Image \
    --header-version 0 \
    --page-size 2048 \
    --kernel-addr 0x10008000 \
    --ramdisk-addr 0x11000000 \
    --second-addr 0x0 \
    --tags-addr 0x10000100 \
    --os-version 0x1a00017b \
    --name "" \
    --cmdline "" \
    --dtb-mode none \
    --output boot.img
```

The ramdisk is empty unless `--ramdisk` is passed. A boot v0 image has no
separate DTB or recovery_dtbo header fields; use `--dtb-mode none` to keep any
DTB already embedded in the kernel image. Template mode copies the header
version, page size, load addresses, command line, name, `os_version`, DTB
placement, appended DTB offset and trailing bytes from the reference image. It
then compares the rebuilt header and the arm64 kernel header fields
(`text_offset`, `flags`, magic) against the template and refuses differences
unless `--allow-header-change` is passed. Expected size changes are not treated
as header differences.

Explicit format fields accepted by `build`:

- `--header-version`, `--page-size`
- `--kernel-addr`, `--ramdisk-addr`, `--second-addr`, `--tags-addr`, `--dtb-addr`
- `--os-version`, `--name`, `--cmdline`
- `--dtb-mode separate|appended|none`
- `--dtb-offset` for an appended DTB offset inside the kernel section

Optional payloads: `--ramdisk`, `--second`, `--recovery-dtbo`, `--trailer`, and
`--no-trailer`.

## `device.toml` fields

When `--device-toml` is passed, the tool reads a `[boot_image]` table if it
exists and ignores all other tables. Supported keys mirror the build options.
The authoritative Galaxy A30s values from the backed-up current BOOT image
(working Linux/uniLoader droidloom, not stock Android) are:

```toml
[boot_image]
header_version = 0
page_size = 2048
kernel_addr = 0x10008000
ramdisk_addr = 0x11000000
second_addr = 0x0
tags_addr = 0x10000100
os_version = 0x1a00017b
name = ""
cmdline = ""
dtb_mode = "none"
```

The values for a physical device must be taken from its backed-up boot image.
Do not fill them from a different device or from assumptions. A `base` value
plus `kernel_offset`, `ramdisk_offset`, `second_offset`, `tags_offset` or
`dtb_offset` may be used instead of explicit address keys. Metadata keys such
as `format` and `board` are accepted and ignored. When `--template` is also
passed, template facts override `device.toml`, and explicit command-line
options override both; the repack comparison still reports any header changes.

## arm64 Linux Image header

The Linux arm64 Image header is 64 bytes. `validate-kernel` and
`arm64-header <Image>` validate it and report `code0`, `code1`, `text_offset`,
`image_size`, `flags` and the `0x644d5241` (`ARMd`) magic. Flag bit 0 is
endianness (0 little-endian, 1 big-endian); bits 1-2 encode the page size
(0 unspecified, 1 for 4 KiB, 2 for 16 KiB, 3 for 64 KiB); bit 3 selects the
physical placement rule (0 for a 2 MiB aligned base as close as possible to the
DRAM base, 1 for a 2 MiB aligned base such that all `image_size` bytes fit in
48-bit addressable physical memory); bits 4-63 are reserved. The default A30s
working Linux Image has `text_offset = 0`, `flags = 0xa` (little-endian,
4096-byte pages, 48-bit physical placement) and `image_size = 0x2310000`.

`image_size` is the loaded image size, so it is normally at least the actual
file size because the loaded image includes BSS. The tool rejects an
`image_size` smaller than the file size and reports how many bytes larger than
the file it is; `image_size = 0` is accepted as the legacy unchecked form.

`arm64-header` can also generate an Image around a raw payload:

```sh
cargo run -p bootimg -- arm64-header --payload kernel.bin --output Image \
    --code0 0xd503201f --code1 0 --text-offset 0 --flags 0xa
```

The magic is fixed to `ARM64_IMAGE_MAGIC` and `--image-size` defaults to the
generated file size if omitted.

## CI marker scheme

A boot image is considered verified only when a matching sidecar marker exists.
CI writes the marker after tests and boot checks pass:

```sh
bootimg ci-mark --image boot.img --marker boot.img.ci \
    --commit <git-commit> --run-id <ci-run-id>
```

The marker format is:

```text
spellx-bootimg-ci-marker 1
status=passed
image_sha256=<sha256 of boot.img>
commit=<7 to 64 hex characters>
run_id=<nonempty token without whitespace>
```

`ci-mark` refuses to write a marker for an image that does not parse or has an
invalid arm64 kernel header. `ci-verify` refuses missing, malformed, non-passed
or mismatched markers and also revalidates the image and kernel header. The
marker is bound to the exact image bytes by SHA-256; altering the image after
marking requires a new marker. The marker records CI's result rather than
acting as a cryptographic signature, so only CI jobs should create it.

The marker records CI status. Where the image came from and which run was
verified on the host is recorded separately by `scripts/a30s-fetch-image.sh`
in an `<image>.fetched` provenance sidecar; the fetch script never creates or
modifies `.ci` markers.

On a push to `main`, the CI `a30s-image` job runs after all other checks and
builds `boot.img`, `boot-selftest.img` and `boot-probe.img` for
`galaxy-a30s`. It validates each kernel with `validate-kernel`, validates
each image with `check --require-kernel-header`, writes an `<image>.sha256`
sidecar and a `.ci` marker for every image, and uploads the three images and
their sidecars as the `a30s-boot-artifacts` artifact. Pull-request runs build
and validate the images but do not write markers or upload artifacts. A local
rebuild has no accepted provenance and is not flashable.

## A30s scripts

The bench scripts in `scripts/` use the backed-up A30s boot v0 values above:

- `scripts/a30s-boot-image.sh` builds a boot v0 image with page 2048, kernel
  `0x10008000`, ramdisk `0x11000000`, second `0x0`, tags `0x10000100`,
  `os_version 0x1a00017b`, empty name/cmdline, no DTB fields and an empty
  ramdisk unless `--ramdisk` is passed, then runs `bootimg check`. Its default
  kernel is the ELF64 AArch64 SpellX binary at
  `target/aarch64-unknown-none/debug/spellx`, which bootimg converts to raw
  arm64 Image bytes; an explicit `--kernel` may be either an ELF or a raw Image.
- `scripts/a30s-fetch-image.sh` downloads the `a30s-boot-artifacts` artifact
  with `gh` from a successful `CI` workflow push run on `main` whose head SHA
  matches the checked-out commit (or `--commit`); an explicit `--run-id` is
  verified against the same workflow, event, branch, conclusion and head SHA
  fields. It verifies each `.sha256` sidecar and `.ci` marker, checks that the
  marker commit and run id match the selected run, and atomically installs the
  requested images plus a generated `<image>.fetched` provenance sidecar. It
  never creates or modifies CI markers. Options:
  `--name boot|boot-selftest|boot-probe|all` (default `all`) and
  `--output DIR` (default `target/a30s`).
- `scripts/a30s-flash.sh` requires a verified original BOOT backup with
  SHA-256, the image `.sha256` sidecar, the `.fetched` provenance sidecar, a
  verified CI marker whose commit matches both the provenance and the current
  git HEAD and whose run id and image digest match, and
  `bootimg check --require-kernel-header`. It only runs
  `heimdall flash --BOOT <image>` and prompts for confirmation unless `--yes`
  is passed. Use `--check` to stop before flashing. A local rebuild has no
  accepted provenance and is not flashable by this script.
- `scripts/a30s-restore.sh` restores the saved original BOOT image from the
  backup path with matching SHA-256, either via `heimdall flash --BOOT` in
  Download mode or with `--twrp` through TWRP adb (host and on-device SHA-256
  checks, `dd` to the BOOT block device and a reboot back into TWRP without
  starting the restored image), after confirmation. `--save-backup` records an
  existing backup and its hash.
- `scripts/a30s-read-log.sh` pulls `/sys/fs/pstore` over adb (TWRP or Linux)
  and falls back to capturing a debug UART serial port when adb or pstore files
  are unavailable. It reads selftest and probe ramoops records and never
  writes to the phone.

None of the scripts request root; only Heimdall may need udev permissions or
explicit user elevation on the host. No script flashes automatically, and no
script flashes any partition other than `BOOT`.

## Tests

```sh
cargo test -p bootimg
bash -n scripts/a30s-boot-image.sh scripts/a30s-fetch-image.sh \
    scripts/a30s-flash.sh scripts/a30s-read-log.sh scripts/a30s-restore.sh \
    scripts/run-qemu-aarch64.sh scripts/run-qemu-aarch64-relocated.sh \
    scripts/run-qemu-probe.sh scripts/run-qemu-riscv64.sh
```

The crate tests cover synthetic version 0, 1 and 2 images, appended and
separate DTBs, reproducible builds, arm64 header validation and generation,
ELF64 AArch64 kernel layout conversion and rejection cases, repack comparison,
SHA-1 id verification, CI marker verification and `[boot_image]` parsing.
`tests/scripts.rs` runs `bash -n` and checks the bench scripts for the
authoritative values, BOOT-only flashing, CI marker and fetch provenance sidecar
requirements, read-only logging and the QEMU boot script syntax.

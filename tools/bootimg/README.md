<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Boot images

`bootimg` reads, checks and builds Android boot images of the versions 0, 1 and 2, and the header that
AArch64 kernels start with. It runs on the computer, has no dependencies and never talks to a phone.

```sh
cargo run -p bootimg -- inspect boot.img
```

| Command | Purpose |
|---|---|
| `inspect` `<image>` | show the header, the parts and where the devicetree is |
| `check` `<image>` | check the layout and the checksum. `--require-kernel-header` also wants a valid AArch64 kernel, which images of Samsung do not have |
| `validate-kernel` `<kernel>` | check the header of a kernel |
| `arm64-header` | the same, or put such a header in front of a file |
| `build` | make an image |
| `hash` `<file>` | print the SHA-256 |
| `ci-mark`, `ci-verify` | write and check the marker of CI, see below |

`--help` lists all options.

## Kernels

A kernel can be an ELF file or a raw image. An ELF file is turned into what `objcopy -O binary` would
make, so the image always contains the raw form.

The header takes the first 64 bytes. Its `image_size` counts memory that the file does not contain,
such as the BSS, so it is usually larger than the file. A smaller one is an error.

## Building

`build` never guesses an address or a page size. It takes them from these places, the later ones first:

1. a `[boot_image]` table, with `--device-toml devices/<board>/device.toml`
2. an image that is known to work, with `--template <image>`
3. options such as `--kernel-addr`

With a template, the result is compared with it, and a header that differs in more than sizes is
refused. `--allow-header-change` turns this off.

The keys of the table are `header_version`, `page_size`, `os_version`, `name`, `cmdline`, `dtb_mode` and
the addresses `kernel_addr`, `ramdisk_addr`, `second_addr`, `tags_addr` and `dtb_addr`. Offsets from a
`base`, as `mkbootimg` uses them, work as well. Take the values from a boot image of the same device.

For the Galaxy A30s, `scripts/a30s-boot-image.sh` calls `build` with the right values.

## The marker of CI

A phone should only get an image that has passed all checks. After them, CI writes a file next to the
image:

```text
spellx-bootimg-ci-marker 1
status=passed
image_sha256=<checksum of the image>
commit=<commit>
run_id=<number of the run>
```

`ci-verify` refuses the image if the file is missing or the checksum is another one. The marker is not a
signature, and anybody could write one by hand. It protects from mistakes and not from an attacker.

`scripts/a30s-fetch-image.sh` checks on GitHub that the run exists and has succeeded, and
`scripts/a30s-flash.sh` refuses images without that. [Galaxy
A30s](../../docs/devices/galaxy-a30s.md) shows the way from a commit to a running phone.

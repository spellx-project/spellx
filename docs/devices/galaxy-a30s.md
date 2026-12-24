<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Samsung Galaxy A30s (SM-A307F family)

This guide is for a Samsung Galaxy A30s with the Exynos 7904 SoC, 2 Cortex-A73
and 6 Cortex-A53 CPUs, a GIC-400, the ARM architected timer, the Exynos UART
blocks and an Android boot v0 boot image. The board description lives in
`devices/galaxy-a30s/device.toml` and `devices/galaxy-a30s/devicetree.dts`. SoC
facts and their sources are in `chips/exynos7904/README.md`.

Values in this board description come from the working Linux A30s devicetree
(`linux/arch/arm64/boot/dts/exynos/exynos7885-a30s.dts`
and `exynos7885.dtsi`), the stock live devicetree dump
(`ft/dtb.img.fdt0.dtb.dts` and
`ft/live-dt/`), the working Galaxy A40 Exynos 7885 reference for the ramoops
node (`a40-gentoo-ref/mainline/kernel/exynos7885-a40.dts`)
and the current BOOT backup
`../reports/a30s-boot-backup.img`
(SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`),
which is the working Linux/uniLoader droidloom boot image, not stock Android.
The A30s has no required console driver. Only the BOOT partition is supported
for flashing and restoring.

Read the whole guide before connecting the phone. Flashing a boot image can
prevent the phone from booting. Back up the current BOOT partition first, or use
the existing backup above with `scripts/a30s-restore.sh --save-backup`.

## CPU topology and capacity

The Exynos 7885 is an eight-core, three-cluster design with six Cortex-A53 cores
and two Cortex-A73 cores. In `exynos7885.dtsi` the six Cortex-A53 cores use
MPIDR affinity values `0x100`..`0x103` and `0x200`..`0x201` (two A53 clusters),
while the two Cortex-A73 cores use `0x0` and `0x1`. The devicetree `cpu-map`
groups the six A53 cores under `cluster0` and the two A73 cores under
`cluster1`, which is the grouping the board devicetree mirrors and the one the
framework reports as `clusters=2`.

The board devicetree declares eight CPUs under `/cpus`: six Cortex-A53 cores
(`cpu@100`, `cpu@101`, `cpu@102`, `cpu@103`, `cpu@200`, `cpu@201`) and two
Cortex-A73 cores (`cpu@0`, `cpu@1`). `reg` holds each core's MPIDR affinity
value and `enable-method = "psci"` selects PSCI `CPU_ON` for secondary
bring-up.

The board devicetree does not provide `capacity-dmips-mhz`. The framework's
compatible-string fallback therefore assigns capacity 1000 to each Cortex-A73
and 400 to each Cortex-A53, with `source=compatible`; if a firmware devicetree
supplies `capacity-dmips-mhz`, that property takes precedence and is reported
as `source=capacity-dmips-mhz`. An unknown CPU type falls back to 1000 with
`source=default`.

At CPU init the boot core, identified from `MPIDR_EL1`, is moved to logical
id 0, so the logical ids and `hardware_id` field in the boot log need not match
the devicetree labels. Boot prints:

```text
cpu: count=8 boot=0 clusters=2 capacity_property=0
cpu: id=0 hardware_id=0x... cluster=... kind=... capacity=... source=...
```

Selftest starts all seven secondaries, reports
`selftest: smp cpus=8 online=8 started=7 already_online=0 failed=0 pass=true`
and measures an IPI round trip to each online secondary.

## Boot image facts

The current BOOT backup is the working Linux/uniLoader droidloom boot image,
not stock Android. Its kernel starts with uniLoader rather than an arm64 Linux
Image header, so `bootimg check` passes without `--require-kernel-header`.
Parsing it as an Android boot image gives these exact header fields:

| Field | Value |
|---|---|
| `header_version` | `0` |
| `page_size` | `2048` |
| `base` | `0x10000000` |
| `kernel_offset` | `0x8000` |
| `kernel_addr` | `0x10008000` |
| `ramdisk_offset` | `0x1000000` |
| `ramdisk_addr` | `0x11000000` |
| `second_offset` | `0` |
| `tags_offset` | `0x100` |
| `tags_addr` | `0x10000100` |
| `board` | empty |
| `cmdline` | empty |
| `os_version` | `0x1a00017b` |
| `dtb` / `recovery_dtbo` | absent in header version 0 |

`device.toml` records these fields in `[boot_image]` plus top-level
`kernel_load_address = 0x10008000` from `kernel_addr`. Header version 0 has no
`recovery_dtbo` or `dtb` fields.

### Load-address evidence

The header field `kernel_addr = 0x10008000` is Android boot v0 header metadata
from the backup. It does not by itself prove where S-Boot places the Android
kernel payload.

The backup kernel payload is byte-for-byte the compiled uniLoader binary, not
an arm64 Linux Image or a stock Android kernel. uniLoader `a30s_defconfig`
sets `POSITION_INDEPENDENT=y` with `TEXT_BASE = 0x87000000`,
`PAYLOAD_ENTRY = 0x90000000` and `RAMDISK_ENTRY = 0x89000000`; uniLoader copies
its embedded Image to `0x90000000` and jumps there. The working and stock
devicetrees, the BOOT backup header and payload, and the uniLoader build
configuration and compiled binary are the sources for this layout. Together
they show that the header `kernel_addr` is not a reliable placement claim for
this image.

SpellX therefore derives its runtime physical image base in early AArch64 boot
from the PC-relative address of `boot_image_start` and maps the linked high
virtual image to that runtime base. The linker physical base remains the
boot-image header value recorded in `device.toml` and the generated linker
script. The `a30s-probe` image surfaces the runtime physical base, entry EL and
boot DTB pointer as described below.

## 1. Install the host tools

On Debian or Ubuntu:

```sh
sudo apt install heimdall-flash android-tools-adb device-tree-compiler python3-pip
pip install --user --break-system-packages mkbootimg
```

`mkbootimg` is in the AOSP `system/tools/mkbootimg` project:
<https://android.googlesource.com/platform/system/tools/mkbootimg/>. The boot
image header layout is defined in `include/bootimg/bootimg.h` in that project.

Check that the tools are present:

```sh
heimdall version
adb version
dtc --version
mkbootimg --help
```

## 2. Build and validate the board description and kernel

Run the metadata tests on the PC:

```sh
cargo test -p metadata
```

Validate the devicetree syntax:

```sh
dtc -I dts -O dtb -o /tmp/galaxy-a30s.dtb devices/galaxy-a30s/devicetree.dts
```

Build the kernel for AArch64 with the board feature for this board:

```sh
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s
```

The `galaxy-a30s` feature selects `devices/galaxy-a30s/device.toml` and
`devices/galaxy-a30s/devicetree.dts` and enables the GIC-400 and S3C2410
watchdog drivers. The board has no required console driver. The kernel binary is
produced under `target/aarch64-unknown-none/debug/spellx`.

The generated linker script uses `kernel_load_address = 0x10008000` from
`device.toml`, and the kernel entry starts with an arm64 Linux Image header.
The bootloader passes the firmware devicetree in `x0`; the kernel prefers a
valid firmware devicetree and falls back to the embedded board devicetree, and
the reserved-memory regions are excluded from the frame allocator.

Build the selftest variant with both features:

```sh
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s,spellx-kernel/selftest
```

The selftest records the runtime boot fields, memory-map summary, CPU topology
and capacity lines, interrupt controller name, version and grouping, timer
frequency and fired interrupt count, timer interval statistics including a
background-load run, watchdog state, measured peak kernel stack use, SMP and
IPI latency lines, and per-test results for timer sleep, timer intervals,
serial echo when a console is present, allocation restoration, userspace init
and child execution, handle rights reduction, stale handle rejection, handle
transfer, oversized message rejection, bad user pointer rejection, peer
closure, ring completion, ring write/read, ring out-of-order completion, ring
full backpressure, ring handle transfer, user fault isolation, user preemption, placement and
promotion, scheduler statistics, userspace frame restoration and stack bound.
It writes `SELFTEST PASS` or `SELFTEST FAIL` to
the TWRP pmsg record, sets the recovery reason, keeps the S3C2410 watchdog armed
and resets through PMU `SWRESET` with a PSCI fallback, so the phone returns to
TWRP where `scripts/a30s-read-log.sh` can capture the record.

Build the probe variant with both features:

```sh
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s,spellx-kernel/a30s-probe
```

The probe image runs the normal boot, memory, framebuffer, board-probe and PSCI
initialisation and then writes one ramoops dmesg record in the selected ramoops
region using the existing pstore record writer. The record contains the text
format below followed by the early boot log, and the line is also printed to
the console and framebuffer console when available:

```text
probe: runtime_base=0x... entry_el=... dtb_pointer=0x...
```

As soon as final device mappings are active, before framebuffer and board
probe, the probe writes Samsung's recovery reboot reason and arms the
S3C2410 watchdog. The PMU base comes from the live firmware devicetree
`/reboot/pmu_base` and `/system-controller@11c80000` (`0x11c80000`). The
reason values come from the Samsung 4.4 kernel tree:
`drivers/staging/samsung/sec_reboot.c` sets `INFORM2 = 0x12345678` and
`INFORM3 = 0x12345674` for recovery (`include/linux/sec_ext.h` offsets
`0x0808` and `0x080c`); `drivers/soc/samsung/exynos-reboot.c` also writes
`SYSIP_DAT0 = 0xff` (`0x0810`). The watchdog uses the live
`watchdog@10060000` node, `timeout-sec = 30`, and the 26 MHz OSCCLK from
Samsung `clk-exynos7885.c` (`fin_pll`).

The probe writes the record to SpellX's `0xba400000` ramoops and also writes a
persistent_ram record to TWRP's pmsg zone. TWRP reports
`mem_address=0x92400000`, `mem_size=0x8000`, `record_size=0x4000`,
`pmsg_size=0x4000` and `console_size=0` through
`/sys/module/ramoops/parameters`; the Samsung 4.4 ramoops layout places the
pmsg zone at `0x92404000`. The board devicetree reserves the 32 KiB range so
SpellX does not allocate over it. `RamoopsRegion::write_panic_record` cleans
the written cache lines with `dc civac` and `dsb sy` before reset so the
record reaches DRAM.

The probe then prints `probe: auto-reboot in <seconds>s`, waits for
`auto_reboot_seconds` from `devices/galaxy-a30s/device.toml` (currently 10
seconds), prints `probe: delay complete`, writes the recovery reason again and
prints `probe: resetting through PMU SWRESET`. It then writes PMU `SWRESET`
(`0x0400`) as the Samsung source does; if that fails it falls back to PSCI
`SYSTEM_RESET`. If the wait or reset hangs, the armed watchdog resets the
phone; the early recovery reason is intended to make that reset land in TWRP. Build the probe
with `SPELLX_AUTO_REBOOT_SECONDS=<seconds>` to override the metadata delay for
a local QEMU or image build; the QEMU probe script uses
`SPELLX_AUTO_REBOOT_SECONDS=1`. If the SpellX ramoops record write fails, the
probe prints the error and halts without resetting. The probe, selftest and
console-shell images arm the watchdog explicitly; other normal images leave
it in whatever state S-Boot configured.

The normal `galaxy-a30s` image includes `console-shell`: it runs the userspace
framebuffer shell for `auto_reboot_seconds`, writes the console pstore record
and resets through PMU `SWRESET` with a PSCI fallback. The `auto-reboot`
feature applies the same configured delay and PSCI reset after normal kernel
initialisation on boards whose normal image does not run the console shell.
Normal images without either feature halt instead.

### Autonomous probe loop

`scripts/a30s-autonomous-probe.sh` drives the userless probe or selftest loop
over a phone that is already in TWRP and connected over adb. It runs
`adb shell reboot download`, waits for Heimdall, runs
`scripts/a30s-flash.sh` on the selected image with `--yes` (which verifies the
backup, image, CI marker and current HEAD and flashes BOOT only), waits for
the image to boot and auto-reboot back to TWRP, pulls `/sys/fs/pstore` with
`scripts/a30s-read-log.sh`, and checks the newest log directory for the
selected marker. By default it flashes `target/a30s/boot-probe.img` and looks
for `probe: runtime_base=`. `--selftest` selects
`target/a30s/boot-selftest.img` and `SELFTEST PASS`; `--console` selects
`target/a30s/boot.img` and `console: shell pass=true`; `--image PATH` and
`--marker TEXT` select custom values. Other options include `--serial`,
`--iterations N`, `--timeout SECONDS` and `--restore`; `--restore` reboots to
`scripts/a30s-restore.sh --twrp --serial <serial> --yes` while the phone is in
TWRP. That command verifies the backup SHA-256 on the host and on the phone,
writes only the BOOT block device through TWRP, syncs and reboots straight
back into TWRP without starting the restored boot image, leaving the phone in
TWRP. If the phone is not in TWRP when restore is needed, the script stops and
prints the Volume Up + Power instructions instead of rebooting the restored
image.

`scripts/a30s-boot-image.sh` builds the Android boot v0 image using defaults
matching the backed-up `[boot_image]` values recorded in `device.toml` (page
size 2048, kernel `0x10008000`, ramdisk `0x11000000`, tags `0x10000100`,
`os_version 0x1a00017b`, empty name and command line); pass `--device-toml
devices/galaxy-a30s/device.toml` to read that table directly. It accepts the
SpellX ELF kernel and converts it to raw arm64 Image bytes through
`tools/bootimg`, then validates the image. Pass the archive that the kernel build
wrote next to the kernel with
`--ramdisk target/aarch64-unknown-none/debug/initramfs.cpio`; the kernel does not
read compressed archives. See
[`tools/bootimg/README.md`](../../tools/bootimg/README.md) for the builder and
inspector commands. The equivalent direct `mkbootimg` invocation is:

```sh
mkbootimg \
  --header_version 0 \
  --pagesize 2048 \
  --base 0x10000000 \
  --kernel_offset 0x8000 \
  --ramdisk_offset 0x1000000 \
  --second_offset 0 \
  --tags_offset 0x100 \
  --os_version 0x1a00017b \
  --board "" \
  --cmdline "" \
  --kernel Image \
  --ramdisk initramfs.cpio \
  -o boot.img
```

Use `bootimg` on the current BOOT backup to inspect the same fields:

```sh
cargo run -p bootimg -- inspect ../reports/a30s-boot-backup.img
```

## Framebuffer console and keys

The normal `galaxy-a30s` BOOT image includes the `console-shell` feature. It
installs the `simple-framebuffer` text console at `0xec000000` (720x1560,
`a8r8g8b8`, stride 2880) and starts `/init` from the initramfs. `init` starts
the console shell, which draws its screen through the display channel and reads
keys from the input channel; `docs/handles.md` lists the handles. The shell
offers `help`, `keys`, `status` and `about`; Volume Up and Volume Down move the
selection and Power runs the selected command.

The volume and power keys are read from the Exynos 7885 pin controller ALIVE
block at `0x11cb0000`: the GPA1 data register is at offset `0x64` and pins 5,
6 and 7 are active-low Volume Up, Volume Down and Power. The board devicetree
adds the pinctrl node as an embedded fallback and the live firmware devicetree
supply the same node on the phone. The kernel reads GPA1 DAT without changing
the pinmux, debounces each press for two 10 ms polls and sends press and
release events with a timestamp to the input channel. The key source has not
been validated on physical hardware.

The three CI images carry the initramfs as the ramdisk of the boot image. The
kernel finds it through `linux,initrd-start` and `linux,initrd-end` in the
devicetree that the bootloader passes. Whether S-Boot fills these in for this
image has not been checked on the phone. Every image prints the answer as one line,
`initramfs: base=0x... len=...` or `initramfs: none`, and the probe image writes
it into its ramoops record. Without an initramfs from the bootloader the console
image prints `console: no initramfs from firmware, using the built-in one` and
starts the copy inside the kernel, and the selftest image reports
`selftest: boot initramfs pass=false`.

The shell runs for the board `auto_reboot_seconds` delay (10 seconds). The
kernel arms the S3C2410 watchdog for 30 seconds before starting the shell,
closes the input channel when the delay expires, waits for the shell to exit,
prints `console: shell pass=true` or `console: shell pass=false`, writes the
marker and early boot log to the TWRP pmsg ramoops record at `0x92404000`,
sets the Samsung recovery reason and resets through PMU `SWRESET` with a PSCI
fallback. `scripts/a30s-read-log.sh` captures that pmsg record after TWRP
starts. `scripts/a30s-autonomous-probe.sh --console` can flash the CI-built
console image and look for the console marker.

Related documentation:

- [`tools/bootimg/README.md`](../../tools/bootimg/README.md): boot image
  builder and inspector, arm64 Linux Image header validation and CI marker.
- [`docs/drivers/watchdog/s3c2410.md`](../drivers/watchdog/s3c2410.md): Samsung
  S3C2410 watchdog class driver for `watchdog@10060000`.
- [`docs/framebuffer.md`](../framebuffer.md): simple-framebuffer text console
  over the handover framebuffer at `0xec000000`.

## 3. Put the phone into Download mode

1. Power the phone off completely.
2. Hold **Volume Down** and **Volume Up** at the same time.
3. While holding both keys, connect the USB-C cable from the phone to the PC.
4. Release the keys when the Download mode warning screen appears.
5. Press **Volume Up** once to accept the warning and enter Download mode.

The screen shows a blue or black Download mode page. The phone now exposes a
Samsung USB device to `heimdall`.

To leave Download mode without flashing, hold **Power** and **Volume Down** for
about seven seconds until the phone restarts. You can also press **Volume Down**
and **Power** on the Download mode screen to reboot.

Check the connection and list the partition table:

```sh
heimdall detect
heimdall print-pit --no-reboot > a30s-pit.txt
less a30s-pit.txt
```

The PIT file names the partitions. The boot partition is normally called `BOOT`
or `KERNEL`. Use the exact name shown by `print-pit` in the commands below. Save
the PIT file as part of the backup:

```sh
heimdall download-pit --output a30s.pit
```

If `heimdall` reports permission errors, add a udev rule for Samsung devices or
run the commands with `sudo`.

## 4. Back up the BOOT partition

### Option A: back up from TWRP with adb

Boot the phone into an already available TWRP recovery (Power then Volume Up),
enable ADB if needed, and check the device:

```sh
adb devices
adb shell
```

In the shell, find the by-name directory:

```sh
ls -l /dev/block/platform/13500000.dwmmc0/by-name/
```

The stock A30s device tree uses this path for its block device. If the path does
not exist, run `ls -l /dev/block/by-name/` and use the path that appears.

Back up only the boot partition to the SD card or internal storage:

```sh
dd if=/dev/block/platform/13500000.dwmmc0/by-name/boot of=/sdcard/boot-backup.img bs=4096
```

Pull the file to the PC and keep a copy off the phone:

```sh
adb pull /sdcard/boot-backup.img
```

### Option B: back up with Heimdall

If the phone can enter Download mode and you do not want to boot TWRP, check
`heimdall --help` for the `dump` action of your Heimdall version and dump the
exact PIT boot partition name to a file. Keep the `a30s-pit.txt` file, the PIT
file and the dumped image.

The existing backup is
`../reports/a30s-boot-backup.img`
with SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`.
Save a copy for the restore tool with:

```sh
scripts/a30s-restore.sh --save-backup ../reports/a30s-boot-backup.img
```

## 5. Fetch and flash the CI-built boot image

Only images built by CI are flashable. On a push to `main`, the `a30s-image`
job runs after all other checks and builds `boot.img`, `boot-selftest.img` and
`boot-probe.img` for `galaxy-a30s`. It validates each kernel with
`bootimg validate-kernel`, validates each image with
`bootimg check --require-kernel-header`, writes an `<image>.sha256` sidecar and
a CI marker `<image>.ci`, and uploads the three images and their sidecars as
the `a30s-boot-artifacts` artifact. A local rebuild has no accepted provenance
and is not flashable.

Fetch the artifact for the checked-out commit and install it under
`target/a30s`:

```sh
scripts/a30s-fetch-image.sh
```

The script accepts only a successful `CI` workflow push run on `main` whose
head SHA matches the requested commit (`--commit`, default `git rev-parse
HEAD`) or an explicit `--run-id` that passes the same checks. It verifies every
`.sha256` sidecar and `.ci` marker against the image and selected run, then
atomically installs the images plus a `<image>.fetched` provenance sidecar. Use
`--name boot|boot-selftest|boot-probe|all` to select images. It never creates
or modifies CI markers.

Fetch the probe image:

```sh
scripts/a30s-fetch-image.sh --name boot-probe
```

Put the phone into Download mode again, then verify and flash:

```sh
scripts/a30s-flash.sh target/a30s/boot-probe.img --check
scripts/a30s-flash.sh target/a30s/boot-probe.img
```

`scripts/a30s-flash.sh` requires the image, its `.sha256`, `.ci` and `.fetched`
sidecars with a commit matching the current git HEAD, the saved backup hash, a
valid `bootimg check --require-kernel-header` result, a device detected by
heimdall, and an interactive confirmation unless `--yes` is passed. It only
runs `heimdall flash --BOOT <image>`. Use `--check` to verify without flashing.

The probe image records the runtime boot fields and resets through PSCI as
described in Probe record and reset retention below. For the normal image,
fetch with `--name boot` and pass `target/a30s/boot.img` to the flash script;
for the selftest image use `--name boot-selftest` and
`target/a30s/boot-selftest.img`.

Use the exact boot partition name printed by `heimdall print-pit`;
`scripts/a30s-flash.sh` flashes `BOOT` only. A direct `heimdall flash` bypasses
these verification checks and is not the supported workflow for SpellX images.
Only BOOT is supported; do not flash recovery, DTBO or vbmeta.

After flashing, hold **Power** and **Volume Down** for about seven seconds to
reboot. If the phone boots the restored Linux image, connect the USB cable and
run:

```sh
adb devices
```

## 6. Read the boot and crash logs

The board devicetree declares the ramoops region at `0xba400000` with size
`0x200000`, `record-size = <0x40000>` and `console-size = <0x100000>`. We
borrowed the region sizes from the working Galaxy A40 Exynos 7885 reference
devicetree because the working A30s devicetree has no ramoops node, but
deliberately omit `pmsg-size` so the single early writer layout matches Linux
ramoops: `record-size` dmesg zones fill the region from base through
`size - console-size` (`0xba400000..0xba4fffff`), followed by `console-size`
(`0x100000`) at the end (`0xba500000..0xba5fffff`). The address follows the same bank rule as that reference: the
A40 puts its 2 MiB ramoops at the last 2 MiB of its first bank (bank ends at
`0xbda00000`, ramoops at `0xbd800000`), and the A30s first bank ends at
`0xba600000`, giving `0xba400000..0xba5fffff`. Phone evidence,
`adb shell 'cat /proc/iomem'`, reports A30s System RAM as
`80000000-ba5fffff`, `c0000000-ffffffff` and `880000000-8fffffff`; the ramoops
region lies inside `80000000-ba5fffff`, while `0xbd800000` falls in the hole
`0xba600000..0xbfffffff` and is not System RAM. The same region is recorded in
`device.toml`.

### Probe record and reset retention

The probe image writes one record containing `probe: runtime_base=0x...
entry_el=... dtb_pointer=0x...`, writes a pmsg record for TWRP at
`0x92404000`, arms the watchdog and recovery reason, waits, then requests
PMU software reset with a PSCI fallback. The A30s ramoops region and
TWRP's pmsg region are inside System RAM according to the `/proc/iomem`
evidence above. Cache lines are cleaned before reset, but retention across
this phone's S-Boot reset path is still being tested on hardware; a power loss
clears it. After a probe reset, check for the record with
`scripts/a30s-read-log.sh` or from TWRP as described below.

Because the BOOT partition still contains the probe image, a successful PSCI
reset can boot the probe again and overwrite the same record. Stop the loop by
entering Download mode, or boot TWRP and restore the saved backup.

### From the running Linux system

```sh
adb shell
cat /proc/cmdline
dmesg
ls -l /sys/fs/pstore
exit
adb pull /sys/fs/pstore/ .
```

The SpellX ramoops files are usually named `console-ramoops-0` and
`dmesg-ramoops-0`; SpellX does not configure pmsg in its own region. TWRP's
recovery kernel does configure pmsg and exposes `pmsg-ramoops-0` from its own
region at `0x92400000`. The probe writes its TWRP pmsg record at `0x92404000`
so TWRP's `pmsg-ramoops-0` contains the probe line and early boot log. The
kernel writes early console output into the console zone at the end of the
SpellX region and writes panic and fault records into the dmesg record zone,
both in the Linux pstore ramoops format, so read them from `/sys/fs/pstore`
first. On the A30s the selftest build, like the probe build, installs the TWRP
pmsg region as its current record target after final mappings, writes
`SELFTEST PASS` or `SELFTEST FAIL` and the early boot log there, and returns to
TWRP through the recovery reason and PMU `SWRESET` while the watchdog remains
armed. On QEMU selftest images without a serial console, the selftest resets
through PSCI. No UART driver is required for this board.

### After a crash or a failed boot

Boot an already available TWRP recovery again and pull the same files:

```sh
adb devices
adb shell ls -l /sys/fs/pstore
adb pull /sys/fs/pstore/ .
```

TWRP may need `/sys` mounted read-write for `pstore` to be visible. Do not read
or overwrite the `0xba400000` ramoops region with `dd`.

## 7. Restore the saved BOOT backup

To restore without starting the restored boot image, use the TWRP path while
the phone is in TWRP recovery with adb:

```sh
scripts/a30s-restore.sh --twrp --serial <serial> --check
scripts/a30s-restore.sh --twrp --serial <serial> --yes
```

It verifies the backup and its SHA-256 on the host, pushes it to TWRP,
verifies the on-device SHA-256, writes `/dev/block/by-name/boot` with `dd`,
syncs and runs `adb reboot recovery`, so the phone never boots the restored
image and ends in TWRP.

1. Enter Download mode with **Volume Down + Volume Up** while connecting USB,
   then press **Volume Up** to accept.
2. Check the partition names again with `heimdall print-pit --no-reboot`.
3. Restore only BOOT, or use the saved backup verification tool:

   ```sh
   heimdall flash --BOOT boot-backup.img --no-reboot
   scripts/a30s-restore.sh
   ```

   Use the exact boot partition name from the PIT file. The backup above with
   SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`
   restores the current working Linux/uniLoader boot that was present when the
   backup was made, not stock Android.
4. Hold **Power** and **Volume Down** for about seven seconds to reboot.
5. The phone should boot the restored Linux image. Keep the backup image and PIT
   file until you have verified normal operation.

If the phone cannot enter Download mode, charge it for at least 30 minutes and
try the key combination again with the phone fully powered off.

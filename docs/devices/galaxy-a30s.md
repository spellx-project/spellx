<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Samsung Galaxy A30s (SM-A307F family)

This guide is for a Samsung Galaxy A30s with the Exynos 7904 SoC, 2 Cortex-A73
and 6 Cortex-A53 CPUs, a GIC-400, the ARM architected timer, the Exynos UART
blocks and an Android boot v0 boot image. The board description lives in
`devices/galaxy-a30s/device.toml` and `devices/galaxy-a30s/devicetree.dts`. SoC
facts and their sources are in `chips/exynos7904/README.md`.

Values in this board description come from the working Linux A30s devicetree
(`/run/media/x32db/SASASASASAS/homebox/a30s-port/linux/arch/arm64/boot/dts/exynos/exynos7885-a30s.dts`
and `exynos7885.dtsi`), the stock live devicetree dump
(`/run/media/x32db/SASASASASAS/homebox/a30s-port/ft/dtb.img.fdt0.dtb.dts` and
`ft/live-dt/`), the working Galaxy A40 Exynos 7885 reference for the ramoops
node (`/run/media/x32db/SASASASASAS/homebox/a30s-port/a40-gentoo-ref/mainline/kernel/exynos7885-a40.dts`)
and the current BOOT backup
`/home/x32db/Desktop/projects/spellx-project/reports/a30s-boot-backup.img`
(SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`),
which is the working Linux/uniLoader droidloom boot image, not stock Android.
The A30s has no required console driver. Only the BOOT partition is supported
for flashing and restoring.

Read the whole guide before connecting the phone. Flashing a boot image can
prevent the phone from booting. Back up the current BOOT partition first, or use
the existing backup above with `scripts/a30s-restore.sh --save-backup`.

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
cargo build --workspace --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s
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
cargo build --workspace --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s,spellx-kernel/selftest
```

The selftest checks the timer, allocation counters and serial echo when a
serial console is present, writes `SELFTEST PASS` or `SELFTEST FAIL` to the
ramoops dmesg record, and resets the phone through PSCI when no serial console
is present.

`scripts/a30s-boot-image.sh` builds the Android boot v0 image using defaults
matching the backed-up `[boot_image]` values recorded in `device.toml` (page
size 2048, kernel `0x10008000`, ramdisk `0x11000000`, tags `0x10000100`,
`os_version 0x1a00017b`, empty name and command line); pass `--device-toml
devices/galaxy-a30s/device.toml` to read that table directly. It accepts the
SpellX ELF kernel and converts it to raw arm64 Image bytes through
`tools/bootimg`, then validates the image. See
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
  --ramdisk initramfs.cpio.gz \
  -o boot.img
```

Use `bootimg` on the current BOOT backup to inspect the same fields:

```sh
cargo run -p bootimg -- inspect /home/x32db/Desktop/projects/spellx-project/reports/a30s-boot-backup.img
```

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
`/home/x32db/Desktop/projects/spellx-project/reports/a30s-boot-backup.img`
with SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`.
Save a copy for the restore tool with:

```sh
scripts/a30s-restore.sh --save-backup /home/x32db/Desktop/projects/spellx-project/reports/a30s-boot-backup.img
```

## 5. Flash the new boot image

Put the phone into Download mode again. `scripts/a30s-flash.sh` verifies the
boot image CI marker and flashes only BOOT, or flash directly with:

```sh
heimdall flash --BOOT boot.img --no-reboot
```

Replace `BOOT` with the boot partition name printed by `heimdall print-pit`.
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
`adb -s RZ8N2126NWA shell 'cat /proc/iomem'`, reports A30s System RAM as
`80000000-ba5fffff`, `c0000000-ffffffff` and `880000000-8fffffff`; the ramoops
region lies inside `80000000-ba5fffff`, while `0xbd800000` falls in the hole
`0xba600000..0xbfffffff` and is not System RAM. The same region is recorded in
`device.toml`.

### From the running Linux system

```sh
adb shell
cat /proc/cmdline
dmesg
ls -l /sys/fs/pstore
exit
adb pull /sys/fs/pstore/ .
```

The ramoops files are usually named `console-ramoops-0` and `dmesg-ramoops-0`
(a `pmsg-ramoops-0` file appears only if pmsg is configured, which it is not
here). The kernel writes early console output into the console zone at the end
of the region and writes panic, fault and selftest records into the dmesg
record zone, both in the Linux pstore ramoops format, so read them from
`/sys/fs/pstore` first. The selftest build writes `SELFTEST PASS` or
`SELFTEST FAIL` to the dmesg record and resets through PSCI when no serial
console is present. No UART driver is required for this board.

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

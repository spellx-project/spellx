<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Samsung Galaxy A30s

How to run SpellX on a Galaxy A30s (SM-A307F family), read what it did, and get back to the previous
system. The addresses and other facts about the hardware are in
[Exynos 7904](../../chips/exynos7904/README.md).

> [!WARNING]
> Flashing replaces the kernel of the system on the phone. Without a backup of the BOOT partition you
> cannot undo it. Use a phone that you do not need.

## What works

| Works | Missing |
|---|---|
| all eight CPUs, interrupts and timers | storage, USB, Wi-Fi, sound and touch |
| text on the screen, the console shell | graphics beyond the picture of the bootloader |
| the watchdog, and restarting into the recovery | power management |
| logs that survive a restart | |

Not tested on the phone yet:

- any kernel after commit `4e5bf2c`. Later ones have run only in QEMU with the same number of CPUs and
  the same kind of interrupt controller.
- the volume and power keys.
- the initramfs that the bootloader loads. The kernel says at boot where it is, `initramfs: base=`, or
  `initramfs: none`. The console image can do without it, because it contains a copy.

## What you need

- A phone with an unlocked bootloader, and TWRP as its recovery.
- A USB cable, and a computer with `adb`, `heimdall`, `gh` and the tools to build the kernel. On Debian
  and Ubuntu, the first three are in `adb`, `heimdall-flash` and `gh`.
- `gh auth login`, because images are downloaded from GitHub.

If `heimdall` has no permission to use the phone, add a udev rule for the USB vendor `04e8`.

**Keys.** Start with the phone switched off.

| Goal | Keys |
|---|---|
| Download mode | hold Volume Up and Volume Down and connect the USB cable. Then press Volume Up to accept |
| leave Download mode | hold Volume Down and Power for about seven seconds |
| TWRP | hold Volume Up and Power |

## 1. Back up BOOT

Start TWRP, connect the cable and copy the partition to the computer:

```sh
adb shell dd if=/dev/block/by-name/boot of=/tmp/original-boot.img bs=4096
adb pull /tmp/original-boot.img
scripts/a30s-restore.sh --save-backup original-boot.img
```

The last command checks the image and puts it with its checksum into `target/a30s/`. The other
scripts refuse to flash without it. `cargo clean` deletes this folder, so keep the first file somewhere
else.

## 2. Get an image

CI builds three images for every commit on `main`:

| Image | What it does | A good run says |
|---|---|---|
| `boot.img` | the console shell, for ten seconds | `console: shell pass=true` |
| `boot-selftest.img` | [the tests inside the kernel](../testing.md#the-selftest) | `SELFTEST PASS` |
| `boot-probe.img` | reports where and how the bootloader has started the kernel | `probe: runtime_base=` |

```sh
git checkout main
git pull
scripts/a30s-fetch-image.sh
```

This downloads the images of the commit that is checked out and verifies them. Only images from CI can
be flashed: the script below refuses everything that has not passed all checks there, or that belongs
to another commit.

Begin with the probe when something about booting has changed. It does the least.

## 3. Flash and run

Put the phone into Download mode and connect it.

```sh
scripts/a30s-flash.sh target/a30s/boot-probe.img --check
scripts/a30s-flash.sh target/a30s/boot-probe.img
```

The first command only checks everything. The second one asks and then writes the BOOT partition, never
another one. Leave Download mode with the keys above if the phone does not restart by itself.

Each image restarts the phone into TWRP when it is done. A watchdog does the same after 30 seconds if
the kernel hangs.

## 4. Read what happened

```sh
scripts/a30s-read-log.sh
```

This copies the logs from TWRP to a new folder in `target/a30s/pstore/`. The result of the run and the
beginning of the boot log are in `pmsg-ramoops-0`. A line `fault:` or `panic` with the calls below it is
explained in [Architecture](../ARCHITECTURE.md#when-something-goes-wrong).

If there is no such file, the kernel did not get far enough to write one, or the phone lost its power in
between. Try the probe image.

## 5. Restore

With the phone in TWRP:

```sh
scripts/a30s-restore.sh --twrp
```

This checks the backup on both sides, writes it to BOOT and restarts into TWRP. Without `--twrp`, the
script does the same through Download mode.

## All steps at once

With the phone in TWRP and connected, this flashes an image, waits for the phone to come back, reads the
logs, looks for the line that a good run prints, and restores the backup:

```sh
scripts/a30s-autonomous-probe.sh --selftest --restore
```

`--console` runs the shell, and without either of them it is the probe. `--iterations` repeats the run.
Every script explains its options with `--help`.

## If the phone does not start

1. Start TWRP with the keys above and restore the backup.
2. If TWRP does not start, enter Download mode and run `scripts/a30s-restore.sh`.
3. If neither works, charge the phone for half an hour with the original charger and try again.

Only BOOT is ever written, so Download mode and TWRP stay as they were.

## Background

**Logs.** TWRP reads a log from a fixed place in memory, 16 KiB at `0x92404000`. The images write their
result there before they restart. The kernel also has a larger area of its own at `0xba400000`, which a
Linux with the same settings can read.

At boot, before it starts the other CPUs, the kernel logs the raw number that firmware returns for
`PSCI_VERSION` and for `AFFINITY_INFO` of one secondary CPU, in the line `psci: version=`. The
devicetree of this phone names PSCI as `arm,psci`, which does not define `AFFINITY_INFO`; that line
says what the firmware itself answers. If a CPU cannot be switched back on, the error names the step
that timed out and gives the raw affinity answer and `smp::stage` of the CPU. If firmware answers
that `AFFINITY_INFO` is not supported, the kernel calls `CPU_ON` again while it answers `ALREADY_ON`,
within the same five seconds. This does not say what the firmware of this phone does.

**Restarting into TWRP.** The kernel writes the reason for the restart into registers of the power
management unit, where the bootloader looks for it, and then resets the chip there. If that fails, it
asks the firmware through PSCI. The reason is written early, so a restart by the watchdog leads to TWRP
too.

**Load address.** The header of the boot image says `0x10008000`, which is not RAM on this phone. The
kernel does not rely on it and finds out where it runs. RFC 0002 has the details.

**Building an image yourself.** `scripts/a30s-boot-image.sh` packs a kernel that you have built, which is
useful for looking at it with [bootimg](../../tools/bootimg/README.md). It cannot be flashed with the
scripts above.

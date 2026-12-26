<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Guidelines for agents

[CONTRIBUTING.md](CONTRIBUTING.md) has the rules for code, commits and documentation. They apply to
everybody. This page adds what an agent needs to know.

## Where things are

| Path | What |
|---|---|
| `framework/src/` | boot, memory, traps, tasks, scheduling. The only place for `unsafe`, see `ci/unsafe-allowlist` |
| `framework/userspace/` | the programs, one folder each. `runtime/` is their library, `child/` their tests |
| `framework/src/user_abi.rs` | the numbers that the kernel and programs share |
| `kernel/src/userland.rs` | system calls, handles, channels, rings, processes |
| `kernel/src/main.rs` | the start of the kernel and most of the selftest |
| `kernel/build.rs` | choice of the board, generated driver tables, programs, initramfs |
| `class/`, `drivers/`, `bus/` | the interface of each kind of driver, the drivers, the buses |
| `storage/` | partitions, EROFS, LZ4. Everything they read may be hostile |
| `devices/`, `chips/` | boards, and facts about chips with their sources |
| `tools/metadata/` | the rules for `device.toml` and `driver.toml` |
| `docs/README.md` | the index of the documentation |

## Working

- Read the page that describes a part before you change it, and change the page with the code.
- Pass the feature of a board to every build of the kernel. Without one it does not build.
- Facts about hardware need a source. If you have none, say so and do not guess.
- A change of an interface needs an RFC first, see `docs/rfc/README.md`.
- Do not push, flash a device or change files outside the repository unless you were asked to.

## Before you report

Run `scripts/check.sh` and the QEMU scripts for your change, see `docs/testing.md`. For the kernel or the
framework, these are at least:

```sh
SELFTEST_LIGHT_LOAD=1 scripts/run-qemu-selftest.sh aarch64
SELFTEST_LIGHT_LOAD=1 scripts/run-qemu-selftest.sh riscv64
scripts/run-qemu-console.sh aarch64
```

The selftest measures time, so nothing else should run next to it. Say which commands you have run, and
which you could not run and why. A check that did not run has not passed.

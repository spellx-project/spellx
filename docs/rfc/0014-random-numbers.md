<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0014: Random numbers

## Summary

The kernel collects what nobody can predict and makes random numbers from it with ChaCha20. Programs get
them with one system call, which never returns a number that is easy to guess.

## Motivation

Keys, network protocols and random addresses need numbers that an attacker cannot guess. A program cannot
make them itself: all that it sees is its own code and a clock.

## Breaking changes

None. There is one new system call and one new error.

## Design

### System call

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 28 | `random_fill` | `buffer`, `length` | 0 |

It fills up to 256 bytes. More fails with `ERR_INVALID_ARGUMENT`: whoever needs a lot takes a key from
the kernel and stretches it. The call needs no handle, because random numbers give nobody any power, and
a program without them would only invent worse ones.

The first program starts when the kernel has collected enough. If that takes longer than two seconds, it
starts anyway, and the call fails with `ERR_NOT_READY` until there is enough. It never returns something
weak instead, and there is no second, weaker call.

### Sources

| Source | Counts for |
|---|---|
| `rng-seed` in the devicetree of the firmware | at most 128 bits |
| random instruction of the CPU, `RNDR` | at most 128 bits |
| drivers, for example of a hardware generator | at most 128 bits together |
| when interrupts arrive | 1 bit for 64 of them |
| how late a short sleep ends, measured at boot | 1 bit for each that surprises |

The kernel is ready with 256 bits. Whatever comes from outside may be known to its maker, so none of these
sources is enough alone. A sleep surprises if the differences between the times, the differences between
those and once more the differences between them are all at least 4 ticks, so sleeps that are late in a
regular way do not count.

Everything else that differs between machines goes in without counting, like the devicetree. Drivers can
add what they like in the same way.

### From noise to numbers

The design follows Fortuna. The events go into 32 pools in turn, each of them a running SHA-256. The
first key comes from all pools. After that, the key is renewed at most once in a second, and pool *n* takes
part only every 2^n times. If somebody learns the key and also controls some of the sources, one of the
pools still collects enough of what they do not know, and the numbers become secret again.

Each CPU has its own key, so programs on different CPUs do not wait for each other. A request makes
ChaCha20 blocks with it. The first of them replaces the key before the program gets the others, so
nobody who reads the memory of the kernel later can find out earlier numbers.

ChaCha20 needs only additions, rotations and exclusive or. It takes the same time for every key, and it is
fast without special instructions.

## Alternatives

- **A handle.** Everything else in this kernel needs one. Here it would only be one more thing to pass to
  every program, and to forget.
- **Waiting in the call.** A program could hang at boot without any message. The kernel waits before the
  first program instead, where it can say so.
- **Only the random instruction of the CPU.** Few boards have it, and nobody can check it.
- **AES in counter mode.** Slow or open to timing attacks on CPUs without instructions for it.

## Drawbacks

- The estimates of how much noise there is are guesses, as in every system. They are low on purpose.
- Two copies of a running virtual machine give the same numbers until the next new key.
- The seed of the firmware stays in the memory of the kernel, as part of the devicetree.

## Migration

None.

## Testing

ChaCha20 is compared with the test vectors of RFC 8439. Host tests check the pools, the limits of the
sources, and that old keys are gone. In the selftest, programs on all CPUs ask for numbers, compare them,
count their bits, and try sizes and addresses that are not allowed.

## Open questions

- A seed that is saved for the next start needs a file system for data.
- Drivers for hardware generators, first virtio and the one of the Exynos 7904.
- Random addresses for programs and the kernel, which can now follow.

<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0017: A terminal on the serial port

## Summary

`init` gets a channel to the serial port. A small program reads commands from it and answers them, so a board
without a screen can be used.

## Motivation

A program can draw on a screen and read keys, but many boards have neither a usable display nor buttons. All
of them have a serial port, and until now it only showed the log.

## Breaking changes

- The driver interface `Serial` has no `read` any more. It has `listen` and `read_ready` in its place.

What programs see only grows: `init` finds one more handle in place 5 if there is a serial port.

## Design

### The channel

The terminal is a channel with the kernel at the other end, like the log. There is no new system call.

- **Reading** gives the bytes that have arrived, as they came. One message has up to 256 of them. While
  nobody reads, the kernel adds new bytes to the last message, so 2 KiB fit. After that it drops them.
- **Writing** sends the bytes as they are. It returns how many it has sent, which can be fewer than the message
  had, and the program goes on with the rest. A program that writes a lot waits for its own output, and nobody
  else does.

What goes through the terminal is neither in the log nor in the memory that survives a crash, because people
type passwords.

The kernel knows nothing about lines. Echo, corrections and Ctrl-C belong to the program that reads.

### The driver

Waiting for a byte must not keep others from writing, so the driver only says what has arrived:

```rust
/// Starts receiving and hands out the interrupt.
fn listen(&mut self) -> Result<Irq, SerialError>;
/// Takes what has arrived, without waiting.
fn read_ready(&mut self, bytes: &mut [u8]) -> Result<usize, SerialError>;
```

A kernel task waits for the interrupt and passes the bytes on.

### The program

`init` starts `prompt` if there is a terminal, and the menu if there is a screen. `prompt` has the terminal,
the log, the initramfs and the disks, but may not write to a disk. A program that it starts gets the log and a
channel. `prompt` sends what is typed there and prints what comes back.

## Alternatives

- **A system call for the serial port.** A channel works with rings, lending and everything else already.
- **A line editor in the kernel**, as Unix has it. Programs that want single keys would have to turn it off.
- **Messages in `idl/`.** There is only one kind of message, and it is a row of bytes.
- **Printing the terminal through the log.** That would put passwords into the memory that survives a crash.

## Drawbacks

Whoever reaches the serial port can use the board. There are no users and no passwords yet.

## Migration

A serial driver outside this repository has to replace `read`. Both drivers here are changed.

## Testing

Host tests for both drivers. `scripts/run-qemu-terminal.sh <arch> --test` types commands into the serial port of
QEMU and compares the answers.

## Open questions

- Several serial ports, and one that is for the log only.
- Size of the window and colours, once a program needs them.

<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Writing a program

A program is one Rust file without the standard library. It starts with a few handles and can reach
nothing else. This guide goes through `framework/userspace/hello/`, which greets everybody who
writes to its channel, and through the code in `init` that starts it.

[Programs and handles](programs.md) explains the ideas, and [System calls](system-calls.md) has
every call.

## 1. The program

Create `framework/userspace/<name>/src/main.rs`. The folder is all that is needed: the next build
of the kernel finds it, builds it for the architecture of the board and puts it into the initramfs
under its name.

```rust
#![no_std]
#![no_main]

use runtime::abi;

runtime::entry!(main);

fn main(_argument: u64) -> ! {
    let log = abi::initial_handle(0);
    let clients = abi::initial_handle(1);
    let _ = runtime::log_line(log, b"hello: ready\n");
```

- `runtime` has a function for each system call, a type for rings and a few helpers for drawing.
  `runtime::abi` contains the numbers that the kernel and programs share.
- `entry!` makes `main` the start of the program. The argument is a number that whoever starts the
  program can choose.
- `initial_handle(0)` is the first handle that the program was given, `initial_handle(1)` the
  second. What they are is an agreement between a program and whoever starts it, so write it down.
- `main` never returns. A program ends with `runtime::exit`, and a panic ends it with code 2.
- There is no heap. Data lives on the stack of 64 KiB or in memory objects.

The rest waits for messages and answers them:

```rust
    let mut name = [0; 32];
    loop {
        match runtime::channel_read(clients, &mut name, &mut []) {
            Ok((length, _)) => {
                let _ = runtime::channel_write(clients, b"hello, ", &[]);
                let _ = runtime::channel_write(clients, &name[..length], &[]);
            }
            // Nobody has the other end any more.
            Err(abi::ERR_PEER_CLOSED) => runtime::exit(0),
            Err(_) => runtime::exit(1),
        }
    }
}
```

`channel_read` sleeps until a message arrives. It fails with `ERR_PEER_CLOSED` when nobody can write
any more, which is the normal way for such a program to learn that its work is done.

## 2. Starting it

Only a program that has a handle for the initramfs can start others from it. At first, that is
`init`. This function of `framework/userspace/init/src/main.rs` starts `hello`:

```rust
    let (ours, theirs) = runtime::channel_create()?;
    let its_log = runtime::handle_duplicate(log, abi::RIGHT_WRITE | abi::RIGHT_TRANSFER)?;
    let image = runtime::initramfs_open(initramfs, b"hello")?;
    let hello = runtime::spawn(image, &[its_log, theirs], 0)?;
```

- A channel has two ends. One stays here and the other goes to the new program.
- `spawn` moves the handles in the list and the one of the image into the new program or closes
  them. To keep using the log, `init` passes on a duplicate. The duplicate has fewer rights than the
  original: the new program can write to the log and nothing else.
- The order of the list decides what `initial_handle(0)` and `initial_handle(1)` are.

Then it talks to the program and waits for its end:

```rust
    // Without the other end of its channel, the program ends.
    runtime::handle_close(ours)?;
    let code = runtime::process_wait(hello)?;
    runtime::handle_close(hello)?;
```

## 3. Running it

The prompt on the serial port starts every program of the initramfs like this, with the log and a
channel. Boot the kernel, and use `riscv64` for the other architecture:

```sh
scripts/run-qemu-terminal.sh aarch64
```

Then type its name. What you type goes into the channel, and the answers appear below it. Ctrl-D closes
the channel, and Ctrl-A X ends QEMU:

```text
> run hello
hello: ready
world
hello, world
```

A program that needs other handles has to be started by `init`. Give it a `Service` in `supervise`.

## Going further

- **Waiting for several things.** A blocking call waits for one object. To wait for messages, events,
  other programs and deadlines at once, use a [ring](rings.md).
- **Larger data.** A message holds at most 256 bytes. Put more into a memory object, write to it
  through `memory_map` and send a handle for it.
- **Protocols.** Do not parse messages by hand. Describe them in a file in `idl/`, and the generator
  writes the code for both sides. `idl/display.idl` is an example, and the shell in
  `framework/userspace/shell/` uses it to draw.
- **Limits.** Start programs in a group to limit their memory, to end them together or to give them a
  larger part of the CPUs.
- **Tests.** `framework/userspace/child/` contains the programs of the selftest. A new system call or
  a new rule gets a test there.

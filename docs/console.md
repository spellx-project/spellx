<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Screen, keys and serial port

The kernel can show text without a graphics driver, and it lends the screen, the keys and the serial port
to programs. A menu uses the first two, and a prompt for commands the last one.

## The screen

Many bootloaders leave the display running and describe its memory in the devicetree. The kernel uses
the node that `stdout-path` in `/chosen` names, or else the first one in `/chosen` with this
`compatible`:

```dts
framebuffer@ec000000 {
    compatible = "simple-framebuffer";
    reg = <0x0 0xec000000 0x448e00>;
    width = <720>;
    height = <1560>;
    stride = <2880>;
    format = "a8r8g8b8";
};
```

Only this format works: 32 bits per pixel with alpha in the highest byte, then red, green and blue. If
the devicetree of the firmware has no such node, the kernel looks into that of the board. A size that
does not fit the memory is refused.

`framework/src/framebuffer.rs` has two views of this memory:

- `TextConsole` writes text with a built-in font of 8 by 8 pixels, wraps long lines and scrolls. The
  kernel log appears there until the first program starts. A panic always appears there.
- `Framebuffer` copies pictures of programs to the screen.

Text also goes to the serial port, if the board has one.

## Services for programs

The kernel is at the other end of four channels that `init` gets, see [Programs and
handles](programs.md#the-first-program). Their messages are defined in `idl/`.

**Display** (`idl/display.idl`). `get_mode` tells the size of the screen. A program draws into a memory
object of that size and sends a handle for it with `present`, together with the rectangle that has
changed. The kernel copies this part. The first program that presents something owns the screen until
it ends, and all others are refused. There is no vertical sync, so a moving picture can tear.

**Keys** (`idl/input.idl`). The kernel sends an event for each press and release, with a time in
microseconds. When 8 events wait, it drops new ones and later says how many.

**Log.** Programs write text to it, or events of `idl/shell.idl`, which the kernel turns into lines.

**Terminal.** Plain bytes from and to the serial port, without any message format. `init` gets this channel
only if the board has a serial port. A read returns what has arrived, and up to 2 KiB wait until somebody
reads. A write returns how many bytes it has sent, which can be only the first ones, and
`runtime::terminal_write` sends the rest. Echo, corrections and Ctrl-C are the work of the program. What goes
through the terminal is not in the log, so passwords do not end up there (RFC 0017).

## The prompt on the serial port

A board without a screen can be used from another computer over its serial port, with 8 data bits, no
parity, one stop bit and the speed that the bootloader has set. Try it in QEMU, where Ctrl-A X is the end:

```sh
scripts/run-qemu-terminal.sh aarch64
```

`init` starts `framework/userspace/prompt/` there. It knows these commands:

| Command | Effect |
|---|---|
| `help` | lists the commands |
| `echo <text>` | prints the text |
| `uptime` | the time since the start of the machine |
| `cpus`, `cpus off <n>`, `cpus on <n>` | lists the CPUs, switches one off or on |
| `disks` | lists the partitions |
| `use <partition>` | takes the files from this partition, by its number or name |
| `ls [folder]`, `cat <file>` | lists a folder, prints a file |
| `run <program>` | starts a program of the initramfs, or a file if there is a `/` in it |

A program gets the log as its first handle and a channel as its second one. Each line that is typed goes into
the channel, and what comes back appears on the terminal. Ctrl-D closes the channel and Ctrl-C ends the program:

```text
> run hello
world
hello, world
```

The prompt can read disks but not write to them. Log lines of the kernel and of programs appear between its own,
because there is only one port. `log=error` on the command line of the kernel keeps most of them away.

Anybody who can reach the serial port can use the board. There are no users and no passwords.

## The console shell

`init` starts `framework/userspace/shell/`, a menu with the commands `help`, `keys`, `status` and
`about`. The volume keys move the selection and the power key runs it.

| Kernel | Where the keys come from | How long it runs |
|---|---|---|
| for the Galaxy A30s | the buttons, read every 10 ms | 10 seconds, then the phone restarts into its recovery |
| for QEMU with the feature `console-shell` | a fixed list of key presses | 2 seconds |
| for QEMU without it | nowhere | until it is stopped |

When the time is over, the kernel closes the channel with the keys. The shell notices this and exits,
and the kernel prints `console: shell pass=true`.

`scripts/run-qemu-console.sh aarch64` runs the second one and checks what it prints. The keys of the
phone have not been tested on the device yet.

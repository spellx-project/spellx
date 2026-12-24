<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0005: Interface definition language

## Summary

Describe every message protocol between a process and a service in a small
interface definition language. One `.idl` file defines one interface, and a
generator in `idl/` turns it into Rust types, bounds-checked encoders and
decoders, a client and a server dispatcher. The kernel display and input
services and the console shell are the first users.

## Motivation

A channel carries bytes and handles and gives them no meaning. Without a shared
definition, each side writes its own parsing code, and the two drift apart. The
parser on the receiving side also reads data from another process, so it is
exactly the code that must not be written by hand each time.

A definition file gives both sides the same layout, gives every message a
version, and leaves one place to test against malformed input. It is also the
source for client libraries in other languages later.

## Breaking changes

- The kernel key channel no longer carries one-byte `u`, `d` and `p` messages.
  It carries the `Input` interface.
- `init` receives four handles in a fixed order: log, initramfs, display and
  input. The shell receives log, display and input.
- Interface definitions are not stable before 1.0. A change to a wire layout
  raises the interface version.

## Design

### Language

A file holds one package, one version, any number of types and one interface:

```
package display;
version 1;

struct Damage {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

enum Error {
    InvalidArgument = 1,
    AccessDenied = 2,
}

interface Display {
    method present(buffer: handle Memory { read }, damage: Damage) -> Result<PresentResult, Error>;
}
```

- `package` is a lower-case name and becomes the module name.
- `version` is a non-zero 16-bit number and is part of every message.
- Field types are `u32`, `u64`, `i32`, `i64`, enums and structs. There are no
  strings, arrays or optional fields. Bulk data travels in a memory object.
- Enum values are explicit 32-bit numbers. Unknown values are rejected.
- `handle Kind { rights }` names an object type and the rights `read` and
  `write`. It is allowed only as a method argument.
- A `method` takes arguments and returns `Result<T, Error>`. All methods of an
  interface share one error enum, and its values are not zero.
- An `event` has no answer and carries at most one value.
- Comments start with `//`.

The generator rejects duplicate names and values, unknown types, a struct that
contains itself, and any message that could exceed 256 bytes or four handles.

### Wire format

Every message is one channel message: a 16-byte header and a payload. All
values are little endian and there is no padding.

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic, `0x44495853`, the bytes `SXID` |
| 4 | 2 | interface version |
| 6 | 2 | kind: 0 request, 1 response, 2 event |
| 8 | 2 | method or event number |
| 10 | 2 | flags, always 0 |
| 12 | 4 | payload length |

Methods are numbered from 1 in the order of the file, and events are numbered
from 1 separately. New members are therefore added at the end. Structs are
their fields in order. Enums are `u32`.

A handle argument is a `u32` index into the handles of the same channel message.
The index must be smaller than the number of handles received.

A response payload starts with a `u32` status. Zero is followed by the result,
and any other value is the error.

A decoder accepts a message only if the magic, version, kind, number, flags and
length all match, and if the payload has exactly the expected size. It never
panics and never reads past the message.

### Generated code

`idl/generated/spellx_ipc.rs` is checked in, so building the kernel does not run
the generator. It has no dependencies, uses `core` only and contains no `unsafe`
code. For each interface it provides:

- the types with `encode` and `decode`
- `<Name>Request`, `<Name>Response` and `<Name>Event`
- `<Name>Client`, generic over a `Transport` that sends and receives messages
- `<Name>Server`, a trait, and a function that decodes one message and calls it

`scripts/check-idl.sh` runs the generator and fails when the file differs. CI
runs it with every change.

### Rights

The rights in the definition document what the server needs. The type system
does not enforce them, so a server still checks the kind and the rights of each
handle it receives. The display server does so before it reads a buffer.

### Display

`get_mode` returns width, height, stride in bytes and format 1, which is
`a8r8g8b8`. `flags` is 0: the display does not report vertical sync.

`present` moves a memory handle with READ to the kernel, which copies the damaged
rectangle to the screen and closes the handle. The caller keeps its own handle and
sends a duplicate. The buffer covers the whole screen with the same stride. The
copy is not synchronised with the panel, so tearing is possible.

The first process that presents owns the display until it exits. Others get
`AccessDenied`.

### Input

`key` reports a key code, the state and a timestamp in microseconds from the
architected counter. The codes are volume up, volume down and power. Codes from
`0x100` are reserved for touch, which does not exist yet.

The queue holds eight messages. When it is full, new events are dropped and
counted, and `lost` reports the count once there is room again. The channel
reports `ERR_PEER_CLOSED` when the kernel stops delivering input and the queue
is empty.

### Shell

The console shell reports what it does to the kernel log with the `ConsoleShell`
events. The kernel decodes them and writes a readable line for each.

## Alternatives

- **Hand-written structs shared by both sides.** They give the layout but not the
  checks, and every new service repeats the parsing code.
- **An existing schema language.** Those formats bring variable-size data,
  a runtime or a build dependency. Fixed-size messages of at most 256 bytes need
  none of it, and handles would have to be added on top.
- **Generating at build time.** The generator would then be part of every kernel
  build. A checked-in file with a CI check can be read in review.
- **Direct system calls for display and input.** A channel can be handed to
  another process, restricted and served by a user process later.

## Drawbacks

The language is small, so a protocol with text or lists has to put them in a
memory object. Members can only be added at the end. The generated file is long,
and it appears in every diff that changes an interface.

## Migration

The shell, `init` and the kernel move to the generated types together. No other
program uses these channels.

## Testing

Host tests encode and decode every declared type, cut a valid message at every
length, flip its bytes and decode pseudo-random messages of every length. Schema
tests cover each rejected construct and malformed source text. In QEMU, the
selftest checks the display server, the overflow of the input queue and the
restart of a crashed shell, and `scripts/run-qemu-console.sh` runs the shell with
a scripted key sequence on both architectures.

## Open questions

- How a client asks which version a server speaks, before two versions of one
  interface exist.
- Whether the kernel should check the declared rights before a server sees the
  message.
- The layout of touch events.

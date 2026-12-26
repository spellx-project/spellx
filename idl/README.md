<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# Interface definitions

Each `.idl` file describes the messages between two sides that are connected by a channel. A generator
turns them into Rust types, code that packs and checks messages, and a client and a server.

| File | Between |
|---|---|
| `display.idl` | a program and the screen |
| `input.idl` | the keys and a program |
| `shell.idl` | the console shell and the log |

RFC 0005 in `docs/rfc/` specifies the language. After a change, run the generator and commit the result:

```sh
cargo run -p idl -- generate --output idl/generated/spellx_ipc.rs idl/display.idl idl/input.idl idl/shell.idl
```

`scripts/check-idl.sh` compares the two. A new file has to be added to that script and to the command
above.

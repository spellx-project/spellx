<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# IDL

This directory holds SpellX interface definitions and the generator that
produces kernel traits, client libraries and documentation from them.
Interface definitions live here so that every consumer shares one source of
truth.

The language is specified in `docs/rfc/0005-interface-definition-language.md`.
Interface files are `display.idl`, `input.idl` and `shell.idl`; the generated
Rust file is `generated/spellx_ipc.rs`. Regenerate it with:

```sh
cargo run -p idl -- generate --output idl/generated/spellx_ipc.rs idl/display.idl idl/input.idl idl/shell.idl
```

`scripts/check-idl.sh` verifies that the checked-in file matches the generator.

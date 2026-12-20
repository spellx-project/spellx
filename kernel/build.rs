// SPDX-License-Identifier: GPL-2.0-only

use std::env;
use std::path::PathBuf;

fn main() {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH is set by cargo");
    let script = match arch.as_str() {
        "aarch64" => "aarch64.ld",
        "riscv64" => "riscv64.ld",
        other => panic!("unsupported target architecture: {other}"),
    };

    let linker_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"))
            .join("../framework/linker");
    let path = linker_dir.join(script);

    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rustc-link-arg=-T{}", path.display());
}

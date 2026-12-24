// SPDX-License-Identifier: MIT OR Apache-2.0

use std::env;
use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("idl: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let command = args.next().ok_or_else(|| String::from("missing command"))?;
    if command != "generate" {
        return Err(format!("unknown command '{command}'"));
    }
    let mut output = None;
    let mut inputs = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--output" {
            output = Some(
                args.next()
                    .ok_or_else(|| String::from("missing output path"))?,
            );
        } else if arg.starts_with('-') {
            return Err(format!("unknown option '{arg}'"));
        } else {
            inputs.push(arg);
        }
    }
    let output = output.ok_or_else(|| String::from("missing --output"))?;
    if inputs.is_empty() {
        return Err(String::from("no input files"));
    }
    let mut schemas = Vec::new();
    for path in &inputs {
        let source = fs::read_to_string(path).map_err(|error| format!("read {path}: {error}"))?;
        let schema = idl::parse_schema(&source).map_err(|error| format!("{path}: {error}"))?;
        schemas.push(schema);
    }
    let generated = idl::generate(&schemas)?;
    fs::write(&output, generated).map_err(|error| format!("write {output}: {error}"))?;
    Ok(())
}

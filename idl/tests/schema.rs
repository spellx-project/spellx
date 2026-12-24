// SPDX-License-Identifier: MIT OR Apache-2.0

#![allow(clippy::expect_used, clippy::indexing_slicing)]

use idl::parse_schema;

fn schema(types: &str, members: &str) -> String {
    format!("package sample;\nversion 1;\n{types}\ninterface Sample {{ {members} }}\n")
}

fn error(types: &str, members: &str) -> String {
    parse_schema(&schema(types, members)).expect_err("schema must be rejected")
}

#[test]
fn error_enum_with_zero_is_rejected() {
    let message = error(
        "enum Error { Bad = 0, }",
        "method run() -> Result<u32, Error>;",
    );
    assert!(message.contains("value 0"), "{message}");
}

#[test]
fn event_with_a_handle_is_rejected() {
    let message = error("", "event ready(handle Memory { read });");
    assert!(message.contains("cannot carry a handle"), "{message}");
}

#[test]
fn struct_that_contains_itself_is_rejected() {
    for types in [
        "struct A { a: A, }",
        "struct A { b: B, } struct B { a: A, }",
    ] {
        let message = error(types, "event ready();");
        assert!(message.contains("contains itself"), "{message}");
    }
}

#[test]
fn nested_structs_are_sized_against_the_message_limit() {
    let types = "struct A { v: u64, w: u32, } struct B { a: A, b: A, } struct C { a: B, b: A, }";
    assert!(parse_schema(&schema(types, "event ready(C);")).is_ok());
    let large = (0..61).map(|n| format!("f{n}: u32,")).collect::<String>();
    let message = error(&format!("struct A {{ {large} }}"), "event ready(A);");
    assert!(message.contains("exceeds 256 bytes"), "{message}");
}

#[test]
fn malformed_sources_never_panic() {
    let source = schema(
        "struct A { v: u64, } enum Error { Bad = 1, }",
        "method run(a: A, memory: handle Memory { read, write }) -> Result<A, Error>; event done(A);",
    );
    parse_schema(&source).expect("valid schema");
    for cut in 0..source.len() - 2 {
        assert!(parse_schema(&source[..cut]).is_err(), "cut at {cut}");
    }
    for index in 0..source.len() {
        for byte in *b"{;0~ " {
            let mut changed = source.clone().into_bytes();
            changed[index] = byte;
            let text = String::from_utf8(changed).expect("ascii source");
            let _ = parse_schema(&text);
        }
    }
}

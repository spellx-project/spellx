// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parser and Rust generator for the SpellX interface definition language.

use std::collections::BTreeSet;
use std::fmt::Write as _;

const WIRE_MAX_MESSAGE: usize = 256;
const WIRE_MAX_HANDLES: usize = 4;
const WIRE_HEADER: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub package: String,
    pub version: u16,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub interface: InterfaceDef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceDef {
    pub name: String,
    pub error: Option<String>,
    pub methods: Vec<Method>,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Method {
    pub name: String,
    pub args: Vec<Field>,
    pub result: Type,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub name: String,
    pub payload: Option<Type>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    U32,
    U64,
    I32,
    I64,
    Named(String),
    Handle { kind: String, rights: Vec<String> },
}

impl Type {
    fn is_handle(&self) -> bool {
        matches!(self, Self::Handle { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Ident(String),
    Number(u32),
    LBrace,
    RBrace,
    LParen,
    RParen,
    Colon,
    Semi,
    Comma,
    Arrow,
    Lt,
    Gt,
    Equals,
}

fn tokenize(source: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let bytes = source.as_bytes();
    let mut index = 0usize;
    while let Some(&byte) = bytes.get(index) {
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' {
            if bytes.get(index + 1) == Some(&b'/') {
                index += 2;
                while let Some(&next) = bytes.get(index) {
                    index += 1;
                    if next == b'\n' {
                        break;
                    }
                }
                continue;
            }
            return Err(format!("unexpected '/' at byte {index}"));
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            while let Some(&next) = bytes.get(index) {
                if next.is_ascii_alphanumeric() || next == b'_' {
                    index += 1;
                } else {
                    break;
                }
            }
            let word = source
                .get(start..index)
                .ok_or_else(|| String::from("identifier is outside source"))?;
            tokens.push(Token::Ident(word.to_string()));
            continue;
        }
        if byte.is_ascii_digit() {
            let start = index;
            while let Some(&next) = bytes.get(index) {
                if next.is_ascii_digit() {
                    index += 1;
                } else {
                    break;
                }
            }
            let digits = source
                .get(start..index)
                .ok_or_else(|| String::from("number is outside source"))?;
            let value = digits
                .parse::<u32>()
                .map_err(|_| format!("invalid number '{digits}'"))?;
            tokens.push(Token::Number(value));
            continue;
        }
        let simple = match byte {
            b'{' => Some(Token::LBrace),
            b'}' => Some(Token::RBrace),
            b'(' => Some(Token::LParen),
            b')' => Some(Token::RParen),
            b':' => Some(Token::Colon),
            b';' => Some(Token::Semi),
            b',' => Some(Token::Comma),
            b'<' => Some(Token::Lt),
            b'>' => Some(Token::Gt),
            b'=' => Some(Token::Equals),
            b'-' if bytes.get(index + 1) == Some(&b'>') => {
                index += 2;
                tokens.push(Token::Arrow);
                continue;
            }
            _ => None,
        };
        if let Some(token) = simple {
            tokens.push(token);
            index += 1;
            continue;
        }
        return Err(format!("unexpected byte 0x{byte:02x} at byte {index}"));
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned();
        if token.is_some() {
            self.position += 1;
        }
        token
    }

    fn peek_is(&self, expected: &Token) -> bool {
        self.tokens.get(self.position) == Some(expected)
    }

    fn expect(&mut self, expected: Token, context: &str) -> Result<(), String> {
        match self.next() {
            Some(token) if token == expected => Ok(()),
            Some(token) => Err(format!("expected {context}, found {token:?}")),
            None => Err(format!("expected {context}, reached end of file")),
        }
    }

    fn ident(&mut self, context: &str) -> Result<String, String> {
        match self.next() {
            Some(Token::Ident(value)) => Ok(value),
            Some(token) => Err(format!("expected {context}, found {token:?}")),
            None => Err(format!("expected {context}, reached end of file")),
        }
    }

    fn number(&mut self, context: &str) -> Result<u32, String> {
        match self.next() {
            Some(Token::Number(value)) => Ok(value),
            Some(token) => Err(format!("expected {context}, found {token:?}")),
            None => Err(format!("expected {context}, reached end of file")),
        }
    }

    fn ty(&mut self) -> Result<Type, String> {
        let name = self.ident("type")?;
        match name.as_str() {
            "u32" => Ok(Type::U32),
            "u64" => Ok(Type::U64),
            "i32" => Ok(Type::I32),
            "i64" => Ok(Type::I64),
            "handle" => {
                let kind = self.ident("handle kind")?;
                self.expect(Token::LBrace, "'{' after handle kind")?;
                let mut rights = Vec::new();
                loop {
                    let right = self.ident("handle right")?;
                    if right != "read" && right != "write" {
                        return Err(format!("unsupported handle right '{right}'"));
                    }
                    if rights.contains(&right) {
                        return Err(format!("duplicate handle right '{right}'"));
                    }
                    rights.push(right);
                    if self.peek_is(&Token::Comma) {
                        let _ = self.next();
                        continue;
                    }
                    self.expect(Token::RBrace, "'}' after handle rights")?;
                    break;
                }
                rights.sort();
                Ok(Type::Handle { kind, rights })
            }
            other => {
                if other.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    Ok(Type::Named(other.to_string()))
                } else {
                    Err(format!("unknown type '{other}'"))
                }
            }
        }
    }
}

pub fn parse_schema(source: &str) -> Result<Schema, String> {
    let tokens = tokenize(source)?;
    let mut parser = Parser {
        tokens,
        position: 0,
    };
    let mut package = None;
    let mut version = None;
    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut interface = None;
    while let Some(token) = parser.next() {
        let Token::Ident(keyword) = token else {
            return Err(format!("expected top-level declaration, found {token:?}"));
        };
        match keyword.as_str() {
            "package" => {
                if package.is_some() {
                    return Err(String::from("duplicate package declaration"));
                }
                let name = parser.ident("package name")?;
                parser.expect(Token::Semi, "';' after package")?;
                package = Some(name);
            }
            "version" => {
                if version.is_some() {
                    return Err(String::from("duplicate version declaration"));
                }
                let value = parser.number("version number")?;
                if value == 0 || value > u16::MAX as u32 {
                    return Err(String::from("version must fit in u16 and be non-zero"));
                }
                parser.expect(Token::Semi, "';' after version")?;
                version = Some(value as u16);
            }
            "struct" => {
                let name = parser.ident("struct name")?;
                parser.expect(Token::LBrace, "'{' after struct name")?;
                let mut fields = Vec::new();
                while !parser.peek_is(&Token::RBrace) {
                    let field_name = parser.ident("field name")?;
                    parser.expect(Token::Colon, "':' after field name")?;
                    let field_type = parser.ty()?;
                    match parser.next() {
                        Some(Token::Semi) | Some(Token::Comma) => {}
                        Some(token) => {
                            return Err(format!("expected field separator, found {token:?}"))
                        }
                        None => return Err(String::from("unterminated struct")),
                    }
                    fields.push(Field {
                        name: field_name,
                        ty: field_type,
                    });
                }
                parser.expect(Token::RBrace, "'}' after struct")?;
                structs.push(StructDef { name, fields });
            }
            "enum" => {
                let name = parser.ident("enum name")?;
                parser.expect(Token::LBrace, "'{' after enum name")?;
                let mut variants = Vec::new();
                while !parser.peek_is(&Token::RBrace) {
                    let variant = parser.ident("enum variant")?;
                    parser.expect(Token::Equals, "'=' after enum variant")?;
                    let value = parser.number("enum value")?;
                    match parser.next() {
                        Some(Token::Semi) | Some(Token::Comma) => {}
                        Some(token) => {
                            return Err(format!("expected enum separator, found {token:?}"))
                        }
                        None => return Err(String::from("unterminated enum")),
                    }
                    variants.push((variant, value));
                }
                parser.expect(Token::RBrace, "'}' after enum")?;
                enums.push(EnumDef { name, variants });
            }
            "interface" => {
                if interface.is_some() {
                    return Err(String::from("only one interface per package is supported"));
                }
                let name = parser.ident("interface name")?;
                parser.expect(Token::LBrace, "'{' after interface name")?;
                let mut methods = Vec::new();
                let mut events = Vec::new();
                let mut error = None;
                while !parser.peek_is(&Token::RBrace) {
                    let kind = parser.ident("method or event")?;
                    match kind.as_str() {
                        "method" => {
                            let method_name = parser.ident("method name")?;
                            parser.expect(Token::LParen, "'(' after method name")?;
                            let mut args = Vec::new();
                            if !parser.peek_is(&Token::RParen) {
                                loop {
                                    let arg_name = parser.ident("argument name")?;
                                    parser.expect(Token::Colon, "':' after argument name")?;
                                    let arg_type = parser.ty()?;
                                    args.push(Field {
                                        name: arg_name,
                                        ty: arg_type,
                                    });
                                    if parser.peek_is(&Token::Comma) {
                                        let _ = parser.next();
                                        continue;
                                    }
                                    break;
                                }
                            }
                            parser.expect(Token::RParen, "')' after method arguments")?;
                            parser.expect(Token::Arrow, "'->' after method arguments")?;
                            let result_name = parser.ident("Result")?;
                            if result_name != "Result" {
                                return Err(format!(
                                    "method result must be Result<T, Error>, found '{result_name}'"
                                ));
                            }
                            parser.expect(Token::Lt, "'<' after Result")?;
                            let result = parser.ty()?;
                            parser.expect(Token::Comma, "',' between result type and error")?;
                            let error_name = parser.ident("error enum")?;
                            parser.expect(Token::Gt, "'>' after error enum")?;
                            parser.expect(Token::Semi, "';' after method")?;
                            if let Some(existing) = &error {
                                if existing != &error_name {
                                    return Err(String::from(
                                        "all methods in an interface must use one error enum",
                                    ));
                                }
                            } else {
                                error = Some(error_name.clone());
                            }
                            methods.push(Method {
                                name: method_name,
                                args,
                                result,
                                error: error_name,
                            });
                        }
                        "event" => {
                            let event_name = parser.ident("event name")?;
                            parser.expect(Token::LParen, "'(' after event name")?;
                            let payload = if parser.peek_is(&Token::RParen) {
                                None
                            } else {
                                Some(parser.ty()?)
                            };
                            parser.expect(Token::RParen, "')' after event")?;
                            parser.expect(Token::Semi, "';' after event")?;
                            events.push(Event {
                                name: event_name,
                                payload,
                            });
                        }
                        other => return Err(format!("expected method or event, found '{other}'")),
                    }
                }
                parser.expect(Token::RBrace, "'}' after interface")?;
                interface = Some(InterfaceDef {
                    name,
                    error,
                    methods,
                    events,
                });
            }
            other => return Err(format!("unknown declaration '{other}'")),
        }
    }
    let package = package.ok_or_else(|| String::from("missing package declaration"))?;
    let version = version.ok_or_else(|| String::from("missing version declaration"))?;
    let interface = interface.ok_or_else(|| String::from("missing interface declaration"))?;
    let schema = Schema {
        package,
        version,
        structs,
        enums,
        interface,
    };
    validate_schema(&schema)?;
    Ok(schema)
}

fn find_struct<'a>(schema: &'a Schema, name: &str) -> Option<&'a StructDef> {
    schema.structs.iter().find(|item| item.name == name)
}

fn find_enum<'a>(schema: &'a Schema, name: &str) -> Option<&'a EnumDef> {
    schema.enums.iter().find(|item| item.name == name)
}

fn validate_schema(schema: &Schema) -> Result<(), String> {
    if !schema
        .package
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!("invalid package name '{}'", schema.package));
    }
    let mut type_names = BTreeSet::new();
    for item in &schema.structs {
        if !type_names.insert(item.name.clone()) {
            return Err(format!("duplicate type '{}'", item.name));
        }
    }
    for item in &schema.enums {
        if !type_names.insert(item.name.clone()) {
            return Err(format!("duplicate type '{}'", item.name));
        }
    }
    for item in &schema.structs {
        let mut field_names = BTreeSet::new();
        for field in &item.fields {
            if !field_names.insert(field.name.clone()) {
                return Err(format!(
                    "duplicate field '{}' in struct '{}'",
                    field.name, item.name
                ));
            }
            if field.ty.is_handle() {
                return Err(format!(
                    "handle field '{}' must be a method argument",
                    field.name
                ));
            }
            validate_type(schema, &field.ty)?;
        }
    }
    for item in &schema.structs {
        type_size(schema, &Type::Named(item.name.clone()))?;
    }
    for item in &schema.enums {
        if item.variants.is_empty() {
            return Err(format!("enum '{}' has no variants", item.name));
        }
        let mut names = BTreeSet::new();
        let mut values = BTreeSet::new();
        for (name, value) in &item.variants {
            if !names.insert(name.clone()) {
                return Err(format!(
                    "duplicate variant '{name}' in enum '{}'",
                    item.name
                ));
            }
            if !values.insert(*value) {
                return Err(format!("duplicate value {value} in enum '{}'", item.name));
            }
        }
    }
    if let Some(error) = &schema.interface.error {
        let Some(item) = find_enum(schema, error) else {
            return Err(format!("unknown error enum '{error}'"));
        };
        // A response starts with the error value, and zero there means success.
        if item.variants.iter().any(|(_, value)| *value == 0) {
            return Err(format!("error enum '{error}' uses the value 0"));
        }
    }
    let mut member_names = BTreeSet::new();
    for method in &schema.interface.methods {
        if !member_names.insert(method.name.clone()) {
            return Err(format!("duplicate interface member '{}'", method.name));
        }
        if method.result.is_handle() {
            return Err(format!("method '{}' cannot return a handle", method.name));
        }
        validate_type(schema, &method.result)?;
        let mut arg_names = BTreeSet::new();
        for arg in &method.args {
            if !arg_names.insert(arg.name.clone()) {
                return Err(format!(
                    "duplicate argument '{}' in method '{}'",
                    arg.name, method.name
                ));
            }
            validate_type(schema, &arg.ty)?;
        }
        let handles = method.args.iter().filter(|arg| arg.ty.is_handle()).count();
        if handles > WIRE_MAX_HANDLES {
            return Err(format!(
                "method '{}' exceeds {WIRE_MAX_HANDLES} handles",
                method.name
            ));
        }
        let mut request_size = 0usize;
        for arg in &method.args {
            request_size = request_size
                .checked_add(type_size(schema, &arg.ty)?)
                .ok_or_else(|| String::from("message size overflow"))?;
        }
        if WIRE_HEADER + request_size > WIRE_MAX_MESSAGE {
            return Err(format!(
                "method '{}' request exceeds {WIRE_MAX_MESSAGE} bytes",
                method.name
            ));
        }
        let response_size = 4usize
            .checked_add(type_size(schema, &method.result)?)
            .ok_or_else(|| String::from("message size overflow"))?;
        if WIRE_HEADER + response_size > WIRE_MAX_MESSAGE {
            return Err(format!(
                "method '{}' response exceeds {WIRE_MAX_MESSAGE} bytes",
                method.name
            ));
        }
    }
    for event in &schema.interface.events {
        if !member_names.insert(event.name.clone()) {
            return Err(format!("duplicate interface member '{}'", event.name));
        }
        if let Some(payload) = &event.payload {
            if payload.is_handle() {
                return Err(format!("event '{}' cannot carry a handle", event.name));
            }
            validate_type(schema, payload)?;
            let size = type_size(schema, payload)?;
            if WIRE_HEADER + size > WIRE_MAX_MESSAGE {
                return Err(format!(
                    "event '{}' exceeds {WIRE_MAX_MESSAGE} bytes",
                    event.name
                ));
            }
        }
    }
    Ok(())
}

fn validate_type(schema: &Schema, ty: &Type) -> Result<(), String> {
    match ty {
        Type::Named(name) => {
            if find_struct(schema, name).is_none() && find_enum(schema, name).is_none() {
                return Err(format!("unknown type '{name}'"));
            }
            Ok(())
        }
        Type::Handle { kind, .. } => {
            if kind.is_empty() {
                return Err(String::from("handle kind is empty"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn type_size(schema: &Schema, ty: &Type) -> Result<usize, String> {
    nested_type_size(schema, ty, 0)
}

fn nested_type_size(schema: &Schema, ty: &Type, depth: usize) -> Result<usize, String> {
    match ty {
        Type::U32 | Type::I32 => Ok(4),
        Type::U64 | Type::I64 => Ok(8),
        Type::Handle { .. } => Ok(4),
        Type::Named(name) => {
            if find_enum(schema, name).is_some() {
                return Ok(4);
            }
            let item = find_struct(schema, name).ok_or_else(|| format!("unknown type '{name}'"))?;
            // Nesting deeper than the number of structs has to repeat one.
            if depth >= schema.structs.len() {
                return Err(format!("struct '{name}' contains itself"));
            }
            let mut total = 0usize;
            for field in &item.fields {
                total = total
                    .checked_add(nested_type_size(schema, &field.ty, depth + 1)?)
                    .ok_or_else(|| String::from("message size overflow"))?;
            }
            Ok(total)
        }
    }
}

fn snake_case(name: &str) -> String {
    let mut output = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_uppercase() {
            if index > 0 {
                output.push('_');
            }
            output.push(character.to_ascii_lowercase());
        } else {
            output.push(character);
        }
    }
    output
}

fn pascal_case(name: &str) -> String {
    let mut output = String::new();
    for part in name.split('_') {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            output.push(first.to_ascii_uppercase());
            output.push_str(chars.as_str());
        }
    }
    output
}

fn handle_wrapper_name(kind: &str, rights: &[String]) -> String {
    let mut name = kind.to_string();
    for right in rights {
        let mut chars = right.chars();
        if let Some(first) = chars.next() {
            name.push(first.to_ascii_uppercase());
            name.push_str(chars.as_str());
        }
    }
    name.push_str("Handle");
    name
}

fn rust_type(schema: &Schema, ty: &Type) -> String {
    match ty {
        Type::U32 => String::from("u32"),
        Type::U64 => String::from("u64"),
        Type::I32 => String::from("i32"),
        Type::I64 => String::from("i64"),
        Type::Named(name) => {
            let _ = schema;
            name.clone()
        }
        Type::Handle { kind, rights } => handle_wrapper_name(kind, rights),
    }
}

fn line(out: &mut String, text: &str) {
    let _ = writeln!(out, "{text}");
}

fn write_common(out: &mut String) {
    line(out, "// SPDX-License-Identifier: MIT OR Apache-2.0");
    line(
        out,
        "// Generated by the SpellX IDL generator; do not edit.",
    );
    line(out, "");
    line(out, "#![allow(dead_code)]");
    line(out, "#![allow(unused_imports)]");
    line(out, "");
    line(out, "pub const MAX_MESSAGE_BYTES: usize = 256;");
    line(out, "pub const MAX_MESSAGE_HANDLES: usize = 4;");
    line(out, "pub const HEADER_LEN: usize = 16;");
    line(out, "pub const WIRE_MAGIC: u32 = 0x4449_5853;");
    line(out, "pub const KIND_REQUEST: u16 = 0;");
    line(out, "pub const KIND_RESPONSE: u16 = 1;");
    line(out, "pub const KIND_EVENT: u16 = 2;");
    line(out, "");
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, "pub enum EncodeError {");
    line(out, "    BufferTooSmall,");
    line(out, "    MessageTooLarge,");
    line(out, "}");
    line(out, "");
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, "pub enum DecodeError {");
    line(out, "    TooShort,");
    line(out, "    BadMagic,");
    line(out, "    BadVersion,");
    line(out, "    BadKind,");
    line(out, "    BadId,");
    line(out, "    InvalidFlags,");
    line(out, "    BadLength,");
    line(out, "    PayloadTooLarge,");
    line(out, "    Truncated,");
    line(out, "    TrailingBytes,");
    line(out, "    InvalidEnum,");
    line(out, "    InvalidHandle,");
    line(out, "}");
    line(out, "");
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, "pub enum CallError<E> {");
    line(out, "    Transport(i64),");
    line(out, "    Encode(EncodeError),");
    line(out, "    Decode(DecodeError),");
    line(out, "    Remote(E),");
    line(out, "}");
    line(out, "");
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, "pub enum EventError {");
    line(out, "    Transport(i64),");
    line(out, "    Encode(EncodeError),");
    line(out, "    Decode(DecodeError),");
    line(out, "}");
    line(out, "");
    line(out, "pub trait Transport {");
    line(out, "    fn call(");
    line(out, "        &mut self,");
    line(out, "        request: &[u8],");
    line(out, "        handles: &[u64],");
    line(out, "        response: &mut [u8],");
    line(out, "        response_handles: &mut [u64],");
    line(out, "    ) -> Result<(usize, usize), i64>;");
    line(
        out,
        "    fn send_event(&mut self, event: &[u8], handles: &[u64]) -> Result<usize, i64>;",
    );
    line(out, "    fn receive_event(");
    line(out, "        &mut self,");
    line(out, "        event: &mut [u8],");
    line(out, "        handles: &mut [u64],");
    line(out, "    ) -> Result<(usize, usize), i64>;");
    line(out, "}");
    line(out, "");
    line(out, "struct Writer<'a> {");
    line(out, "    out: &'a mut [u8],");
    line(out, "    position: usize,");
    line(out, "}");
    line(out, "");
    line(out, "impl<'a> Writer<'a> {");
    line(
        out,
        "    fn new(out: &'a mut [u8], position: usize) -> Result<Self, EncodeError> {",
    );
    line(out, "        if position > out.len() {");
    line(out, "            return Err(EncodeError::BufferTooSmall);");
    line(out, "        }");
    line(out, "        Ok(Self { out, position })");
    line(out, "    }");
    line(
        out,
        "    fn bytes(&mut self, bytes: &[u8]) -> Result<(), EncodeError> {",
    );
    line(out, "        let end = self");
    line(out, "            .position");
    line(out, "            .checked_add(bytes.len())");
    line(out, "            .ok_or(EncodeError::MessageTooLarge)?;");
    line(out, "        let slot = self");
    line(out, "            .out");
    line(out, "            .get_mut(self.position..end)");
    line(out, "            .ok_or(EncodeError::BufferTooSmall)?;");
    line(out, "        slot.copy_from_slice(bytes);");
    line(out, "        self.position = end;");
    line(out, "        Ok(())");
    line(out, "    }");
    line(
        out,
        "    fn u16(&mut self, value: u16) -> Result<(), EncodeError> {",
    );
    line(out, "        self.bytes(&value.to_le_bytes())");
    line(out, "    }");
    line(
        out,
        "    fn u32(&mut self, value: u32) -> Result<(), EncodeError> {",
    );
    line(out, "        self.bytes(&value.to_le_bytes())");
    line(out, "    }");
    line(
        out,
        "    fn u64(&mut self, value: u64) -> Result<(), EncodeError> {",
    );
    line(out, "        self.bytes(&value.to_le_bytes())");
    line(out, "    }");
    line(
        out,
        "    fn i32(&mut self, value: i32) -> Result<(), EncodeError> {",
    );
    line(out, "        self.bytes(&value.to_le_bytes())");
    line(out, "    }");
    line(
        out,
        "    fn i64(&mut self, value: i64) -> Result<(), EncodeError> {",
    );
    line(out, "        self.bytes(&value.to_le_bytes())");
    line(out, "    }");
    line(out, "    fn finish(self) -> usize {");
    line(out, "        self.position");
    line(out, "    }");
    line(out, "}");
    line(out, "");
    line(out, "struct Reader<'a> {");
    line(out, "    input: &'a [u8],");
    line(out, "    position: usize,");
    line(out, "}");
    line(out, "");
    line(out, "impl<'a> Reader<'a> {");
    line(out, "    fn new(input: &'a [u8]) -> Self {");
    line(out, "        Self { input, position: 0 }");
    line(out, "    }");
    line(
        out,
        "    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {",
    );
    line(out, "        let end = self");
    line(out, "            .position");
    line(out, "            .checked_add(len)");
    line(out, "            .ok_or(DecodeError::Truncated)?;");
    line(out, "        let slice = self");
    line(out, "            .input");
    line(out, "            .get(self.position..end)");
    line(out, "            .ok_or(DecodeError::Truncated)?;");
    line(out, "        self.position = end;");
    line(out, "        Ok(slice)");
    line(out, "    }");
    line(out, "    fn u16(&mut self) -> Result<u16, DecodeError> {");
    line(out, "        let bytes: [u8; 2] = self");
    line(out, "            .take(2)?");
    line(out, "            .try_into()");
    line(out, "            .map_err(|_| DecodeError::Truncated)?;");
    line(out, "        Ok(u16::from_le_bytes(bytes))");
    line(out, "    }");
    line(out, "    fn u32(&mut self) -> Result<u32, DecodeError> {");
    line(out, "        let bytes: [u8; 4] = self");
    line(out, "            .take(4)?");
    line(out, "            .try_into()");
    line(out, "            .map_err(|_| DecodeError::Truncated)?;");
    line(out, "        Ok(u32::from_le_bytes(bytes))");
    line(out, "    }");
    line(out, "    fn u64(&mut self) -> Result<u64, DecodeError> {");
    line(out, "        let bytes: [u8; 8] = self");
    line(out, "            .take(8)?");
    line(out, "            .try_into()");
    line(out, "            .map_err(|_| DecodeError::Truncated)?;");
    line(out, "        Ok(u64::from_le_bytes(bytes))");
    line(out, "    }");
    line(out, "    fn i32(&mut self) -> Result<i32, DecodeError> {");
    line(out, "        Ok(self.u32()? as i32)");
    line(out, "    }");
    line(out, "    fn i64(&mut self) -> Result<i64, DecodeError> {");
    line(out, "        Ok(self.u64()? as i64)");
    line(out, "    }");
    line(out, "    fn finish(self) -> Result<(), DecodeError> {");
    line(out, "        if self.position == self.input.len() {");
    line(out, "            Ok(())");
    line(out, "        } else {");
    line(out, "            Err(DecodeError::TrailingBytes)");
    line(out, "        }");
    line(out, "    }");
    line(out, "}");
    line(out, "");
    line(out, "fn encode_frame(");
    line(out, "    version: u16,");
    line(out, "    kind: u16,");
    line(out, "    id: u16,");
    line(out, "    payload: &[u8],");
    line(out, "    out: &mut [u8],");
    line(out, ") -> Result<usize, EncodeError> {");
    line(out, "    let total = HEADER_LEN");
    line(out, "        .checked_add(payload.len())");
    line(out, "        .ok_or(EncodeError::MessageTooLarge)?;");
    line(out, "    if total > MAX_MESSAGE_BYTES {");
    line(out, "        return Err(EncodeError::MessageTooLarge);");
    line(out, "    }");
    line(out, "    if out.len() < total {");
    line(out, "        return Err(EncodeError::BufferTooSmall);");
    line(out, "    }");
    line(out, "    let mut writer = Writer::new(out, 0)?;");
    line(out, "    writer.u32(WIRE_MAGIC)?;");
    line(out, "    writer.u16(version)?;");
    line(out, "    writer.u16(kind)?;");
    line(out, "    writer.u16(id)?;");
    line(out, "    writer.u16(0)?;");
    line(out, "    let payload_len =");
    line(
        out,
        "        u32::try_from(payload.len()).map_err(|_| EncodeError::MessageTooLarge)?;",
    );
    line(out, "    writer.u32(payload_len)?;");
    line(out, "    writer.bytes(payload)?;");
    line(out, "    Ok(writer.finish())");
    line(out, "}");
    line(out, "");
    line(out, "struct Frame<'a> {");
    line(out, "    id: u16,");
    line(out, "    payload: &'a [u8],");
    line(out, "}");
    line(out, "");
    line(out, "fn decode_frame<'a>(");
    line(out, "    bytes: &'a [u8],");
    line(out, "    version: u16,");
    line(out, "    kind: u16,");
    line(out, ") -> Result<Frame<'a>, DecodeError> {");
    line(out, "    if bytes.len() < HEADER_LEN {");
    line(out, "        return Err(DecodeError::TooShort);");
    line(out, "    }");
    line(out, "    let mut reader = Reader::new(bytes);");
    line(out, "    if reader.u32()? != WIRE_MAGIC {");
    line(out, "        return Err(DecodeError::BadMagic);");
    line(out, "    }");
    line(out, "    if reader.u16()? != version {");
    line(out, "        return Err(DecodeError::BadVersion);");
    line(out, "    }");
    line(out, "    if reader.u16()? != kind {");
    line(out, "        return Err(DecodeError::BadKind);");
    line(out, "    }");
    line(out, "    let id = reader.u16()?;");
    line(out, "    if id == 0 {");
    line(out, "        return Err(DecodeError::BadId);");
    line(out, "    }");
    line(out, "    if reader.u16()? != 0 {");
    line(out, "        return Err(DecodeError::InvalidFlags);");
    line(out, "    }");
    line(out, "    let payload_len = reader.u32()? as usize;");
    line(out, "    if payload_len > MAX_MESSAGE_BYTES - HEADER_LEN {");
    line(out, "        return Err(DecodeError::PayloadTooLarge);");
    line(out, "    }");
    line(out, "    let total = HEADER_LEN");
    line(out, "        .checked_add(payload_len)");
    line(out, "        .ok_or(DecodeError::BadLength)?;");
    line(out, "    if bytes.len() < total {");
    line(out, "        return Err(DecodeError::Truncated);");
    line(out, "    }");
    line(out, "    if bytes.len() > total {");
    line(out, "        return Err(DecodeError::TrailingBytes);");
    line(out, "    }");
    line(out, "    let payload = bytes");
    line(out, "        .get(HEADER_LEN..total)");
    line(out, "        .ok_or(DecodeError::BadLength)?;");
    line(out, "    Ok(Frame { id, payload })");
    line(out, "}");
    line(out, "");
}

fn write_value(
    schema: &Schema,
    out: &mut String,
    ty: &Type,
    expr: &str,
    writer_is_ref: bool,
) -> Result<(), String> {
    match ty {
        Type::U32 => line(out, &format!("        writer.u32({expr})?;")),
        Type::U64 => line(out, &format!("        writer.u64({expr})?;")),
        Type::I32 => line(out, &format!("        writer.i32({expr})?;")),
        Type::I64 => line(out, &format!("        writer.i64({expr})?;")),
        Type::Named(name) => {
            if find_enum(schema, name).is_some() {
                line(out, &format!("        writer.u32({expr}.as_u32())?;"));
            } else {
                let writer_expr = if writer_is_ref {
                    "writer"
                } else {
                    "&mut writer"
                };
                line(out, &format!("        {expr}.write({writer_expr})?;"));
            }
        }
        Type::Handle { .. } => line(out, &format!("        writer.u32({expr}.index)?;")),
    }
    Ok(())
}

fn read_value(
    schema: &Schema,
    out: &mut String,
    ty: &Type,
    label: &str,
    handle_count_expr: Option<&str>,
    reader_is_ref: bool,
) -> Result<(), String> {
    match ty {
        Type::U32 => line(out, &format!("        let {label} = reader.u32()?;")),
        Type::U64 => line(out, &format!("        let {label} = reader.u64()?;")),
        Type::I32 => line(out, &format!("        let {label} = reader.i32()?;")),
        Type::I64 => line(out, &format!("        let {label} = reader.i64()?;")),
        Type::Named(name) => {
            if find_enum(schema, name).is_some() {
                line(
                    out,
                    &format!("        let {label} = {name}::from_u32(reader.u32()?)?;"),
                );
            } else {
                let reader_expr = if reader_is_ref {
                    "reader"
                } else {
                    "&mut reader"
                };
                line(
                    out,
                    &format!("        let {label} = {name}::read({reader_expr})?;"),
                );
            }
        }
        Type::Handle { kind, rights } => {
            let wrapper = handle_wrapper_name(kind, rights);
            let count = handle_count_expr.unwrap_or("0");
            let reader_expr = if reader_is_ref {
                "reader"
            } else {
                "&mut reader"
            };
            line(
                out,
                &format!("        let {label} = {wrapper}::read({reader_expr}, {count})?;"),
            );
        }
    }
    Ok(())
}

fn write_handle_types(out: &mut String, schema: &Schema) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for method in &schema.interface.methods {
        for arg in &method.args {
            if let Type::Handle { kind, rights } = &arg.ty {
                let name = handle_wrapper_name(kind, rights);
                if !seen.insert(name.clone()) {
                    continue;
                }
                line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
                line(out, &format!("pub struct {name} {{"));
                line(out, "    pub index: u32,");
                line(out, "}");
                line(out, "");
                line(out, &format!("impl {name} {{"));
                line(
                    out,
                    "    fn read(reader: &mut Reader<'_>, handle_count: usize) -> Result<Self, DecodeError> {",
                );
                line(out, "        let index = reader.u32()?;");
                line(out, "        let count = u32::try_from(handle_count)");
                line(
                    out,
                    "            .map_err(|_| DecodeError::InvalidHandle)?;",
                );
                line(out, "        if index >= count {");
                line(out, "            return Err(DecodeError::InvalidHandle);");
                line(out, "        }");
                line(out, "        Ok(Self { index })");
                line(out, "    }");
                line(out, "}");
                line(out, "");
            }
        }
    }
    Ok(())
}

fn generate_struct(out: &mut String, schema: &Schema, item: &StructDef) -> Result<(), String> {
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, &format!("pub struct {} {{", item.name));
    for field in &item.fields {
        line(
            out,
            &format!("    pub {}: {},", field.name, rust_type(schema, &field.ty)),
        );
    }
    line(out, "}");
    line(out, "");
    line(out, &format!("impl {} {{", item.name));
    line(
        out,
        "    pub fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeError> {",
    );
    line(out, "        let mut writer = Writer::new(out, 0)?;");
    line(out, "        self.write(&mut writer)?;");
    line(out, "        Ok(writer.finish())");
    line(out, "    }");
    line(
        out,
        "    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {",
    );
    line(out, "        let mut reader = Reader::new(bytes);");
    line(out, "        let value = Self::read(&mut reader)?;");
    line(out, "        reader.finish()?;");
    line(out, "        Ok(value)");
    line(out, "    }");
    line(
        out,
        "    fn write(&self, writer: &mut Writer<'_>) -> Result<(), EncodeError> {",
    );
    for field in &item.fields {
        let expr = format!("self.{}", field.name);
        write_value(schema, out, &field.ty, &expr, true)?;
    }
    line(out, "        Ok(())");
    line(out, "    }");
    line(
        out,
        "    fn read(reader: &mut Reader<'_>) -> Result<Self, DecodeError> {",
    );
    for field in &item.fields {
        let label = format!("value_{}", field.name);
        read_value(schema, out, &field.ty, &label, None, true)?;
    }
    line(out, "        Ok(Self {");
    for field in &item.fields {
        line(
            out,
            &format!("            {}: value_{},", field.name, field.name),
        );
    }
    line(out, "        })");
    line(out, "    }");
    line(out, "}");
    line(out, "");
    Ok(())
}

fn generate_enum(out: &mut String, item: &EnumDef) {
    line(out, "#[repr(u32)]");
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, &format!("pub enum {} {{", item.name));
    for (name, value) in &item.variants {
        line(out, &format!("    {name} = {value},"));
    }
    line(out, "}");
    line(out, "");
    line(out, &format!("impl {} {{", item.name));
    line(
        out,
        "    pub fn from_u32(value: u32) -> Result<Self, DecodeError> {",
    );
    line(out, "        match value {");
    for (name, value) in &item.variants {
        line(out, &format!("            {value} => Ok(Self::{name}),"));
    }
    line(out, "            _ => Err(DecodeError::InvalidEnum),");
    line(out, "        }");
    line(out, "    }");
    line(out, "    pub fn as_u32(self) -> u32 {");
    line(out, "        match self {");
    for (name, value) in &item.variants {
        line(out, &format!("            Self::{name} => {value},"));
    }
    line(out, "        }");
    line(out, "    }");
    line(out, "    pub fn as_str(self) -> &'static str {");
    line(out, "        match self {");
    for (name, _) in &item.variants {
        line(
            out,
            &format!("            Self::{name} => \"{}\",", snake_case(name)),
        );
    }
    line(out, "        }");
    line(out, "    }");
    line(out, "}");
    line(out, "");
}

fn generate_request_response(
    out: &mut String,
    schema: &Schema,
    interface: &InterfaceDef,
) -> Result<(), String> {
    let interface_name = &interface.name;
    if interface.methods.is_empty() {
        return Ok(());
    }
    let error_type = interface
        .error
        .clone()
        .ok_or_else(|| String::from("interface with methods needs an error enum"))?;
    {
        line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
        line(out, &format!("pub enum {interface_name}Request {{"));
        for method in &interface.methods {
            if method.args.is_empty() {
                line(out, &format!("    {},", pascal_case(&method.name)));
            } else {
                line(out, &format!("    {} {{", pascal_case(&method.name)));
                for arg in &method.args {
                    line(
                        out,
                        &format!("        {}: {},", arg.name, rust_type(schema, &arg.ty)),
                    );
                }
                line(out, "    },");
            }
        }
        line(out, "}");
        line(out, "");
        line(out, &format!("impl {interface_name}Request {{"));
        line(
            out,
            "    pub fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeError> {",
        );
        line(out, "        let mut payload = [0u8; MAX_MESSAGE_BYTES];");
        line(
            out,
            "        let mut writer = Writer::new(&mut payload, 0)?;",
        );
        line(out, "        let id = match self {");
        for (index, method) in interface.methods.iter().enumerate() {
            let id = index + 1;
            let variant = pascal_case(&method.name);
            if method.args.is_empty() {
                line(out, &format!("            Self::{variant} => {id}u16,"));
            } else {
                line(out, &format!("            Self::{variant} {{"));
                for arg in &method.args {
                    line(out, &format!("                {},", arg.name));
                }
                line(out, "            } => {");
                for arg in &method.args {
                    write_value(schema, out, &arg.ty, &arg.name, false)?;
                }
                line(out, &format!("                {id}u16"));
                line(out, "            }");
            }
        }
        line(out, "        };");
        line(out, "        let length = writer.finish();");
        line(
            out,
            "        let payload = payload.get(..length).ok_or(EncodeError::MessageTooLarge)?;",
        );
        line(
            out,
            "        encode_frame(VERSION, KIND_REQUEST, id, payload, out)",
        );
        line(out, "    }");
        line(
            out,
            "    pub fn decode(bytes: &[u8], handle_count: usize) -> Result<Self, DecodeError> {",
        );
        line(out, "        let _ = handle_count;");
        line(
            out,
            "        let frame = decode_frame(bytes, VERSION, KIND_REQUEST)?;",
        );
        line(out, "        let mut reader = Reader::new(frame.payload);");
        line(out, "        let value = match frame.id {");
        for (index, method) in interface.methods.iter().enumerate() {
            let id = index + 1;
            let variant = pascal_case(&method.name);
            line(out, &format!("            {id} => {{"));
            let mut fields = Vec::new();
            for arg in &method.args {
                let label = format!("value_{}", arg.name);
                read_value(schema, out, &arg.ty, &label, Some("handle_count"), false)?;
                fields.push((arg.name.clone(), label));
            }
            line(out, "                reader.finish()?;");
            if fields.is_empty() {
                line(out, &format!("                Self::{variant}"));
            } else {
                line(out, &format!("                Self::{variant} {{"));
                for (name, label) in fields {
                    line(out, &format!("                    {name}: {label},"));
                }
                line(out, "                }");
            }
            line(out, "            }");
        }
        line(out, "            _ => return Err(DecodeError::BadId),");
        line(out, "        };");
        line(out, "        Ok(value)");
        line(out, "    }");
        line(out, "}");
        line(out, "");
    }
    // Response enum always has at least one method.
    if !interface.methods.is_empty() {
        line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
        line(out, &format!("pub enum {interface_name}Response {{"));
        for method in &interface.methods {
            let result = rust_type(schema, &method.result);
            line(
                out,
                &format!(
                    "    {}(Result<{result}, {error_type}>),",
                    pascal_case(&method.name)
                ),
            );
        }
        line(out, "}");
        line(out, "");
        line(out, &format!("impl {interface_name}Response {{"));
        line(
            out,
            "    pub fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeError> {",
        );
        line(out, "        let mut payload = [0u8; MAX_MESSAGE_BYTES];");
        line(
            out,
            "        let mut writer = Writer::new(&mut payload, 0)?;",
        );
        line(out, "        let id = match self {");
        for (index, method) in interface.methods.iter().enumerate() {
            let id = index + 1;
            let variant = pascal_case(&method.name);
            line(out, &format!("            Self::{variant}(result) => {{"));
            line(out, "                match result {");
            line(out, "                    Ok(value) => {");
            line(out, "                        writer.u32(0)?;");
            write_value(schema, out, &method.result, "value", false)?;
            line(out, "                    }");
            line(out, "                    Err(error) => {");
            line(out, "                        writer.u32(error.as_u32())?;");
            line(out, "                    }");
            line(out, "                }");
            line(out, &format!("                {id}u16"));
            line(out, "            }");
        }
        line(out, "        };");
        line(out, "        let length = writer.finish();");
        line(
            out,
            "        let payload = payload.get(..length).ok_or(EncodeError::MessageTooLarge)?;",
        );
        line(
            out,
            "        encode_frame(VERSION, KIND_RESPONSE, id, payload, out)",
        );
        line(out, "    }");
        line(
            out,
            "    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {",
        );
        line(
            out,
            "        let frame = decode_frame(bytes, VERSION, KIND_RESPONSE)?;",
        );
        line(out, "        let mut reader = Reader::new(frame.payload);");
        line(out, "        let value = match frame.id {");
        for (index, method) in interface.methods.iter().enumerate() {
            let id = index + 1;
            let variant = pascal_case(&method.name);
            line(out, &format!("            {id} => {{"));
            line(out, "                let status = reader.u32()?;");
            line(out, "                let result = if status == 0 {");
            let label = String::from("value");
            read_value(schema, out, &method.result, &label, None, false)?;
            line(out, "                    Ok(value)");
            line(out, "                } else {");
            line(
                out,
                &format!("                    Err({error_type}::from_u32(status)?)"),
            );
            line(out, "                };");
            line(out, "                reader.finish()?;");
            line(out, &format!("                Self::{variant}(result)"));
            line(out, "            }");
        }
        line(out, "            _ => return Err(DecodeError::BadId),");
        line(out, "        };");
        line(out, "        Ok(value)");
        line(out, "    }");
        line(out, "}");
        line(out, "");
    }
    Ok(())
}

fn generate_method_client(
    out: &mut String,
    schema: &Schema,
    interface: &InterfaceDef,
) -> Result<(), String> {
    let interface_name = &interface.name;
    let error_type = interface
        .error
        .clone()
        .ok_or_else(|| String::from("interface with methods needs an error enum"))?;
    line(
        out,
        &format!("pub struct {interface_name}Client<T: Transport> {{"),
    );
    line(out, "    transport: T,");
    line(out, "}");
    line(out, "");
    line(
        out,
        &format!("impl<T: Transport> {interface_name}Client<T> {{"),
    );
    line(out, "    pub fn new(transport: T) -> Self {");
    line(out, "        Self { transport }");
    line(out, "    }");
    for (index, method) in interface.methods.iter().enumerate() {
        let _method_id = index + 1;
        let variant = pascal_case(&method.name);
        let result_type = rust_type(schema, &method.result);
        let mut signature = String::from("&mut self");
        for arg in &method.args {
            let decl = if arg.ty.is_handle() {
                String::from("u64")
            } else {
                rust_type(schema, &arg.ty)
            };
            let _ = write!(signature, ", {}: {decl}", arg.name);
        }
        line(
            out,
            &format!(
                "    pub fn {}({signature}) -> Result<{result_type}, CallError<{error_type}>> {{",
                method.name
            ),
        );
        line(out, "        let request = ");
        if method.args.is_empty() {
            line(
                out,
                &format!("            {interface_name}Request::{variant};"),
            );
        } else {
            line(
                out,
                &format!("            {interface_name}Request::{variant} {{"),
            );
            for arg in &method.args {
                if arg.ty.is_handle() {
                    let wrapper = rust_type(schema, &arg.ty);
                    line(
                        out,
                        &format!("                {}: {wrapper} {{ index: 0 }},", arg.name),
                    );
                } else {
                    line(out, &format!("                {},", arg.name));
                }
            }
            line(out, "            };");
        }
        line(
            out,
            "        let mut request_bytes = [0u8; MAX_MESSAGE_BYTES];",
        );
        line(
            out,
            "        let request_len = request.encode(&mut request_bytes).map_err(CallError::Encode)?;",
        );
        let handle_args: Vec<&Field> = method
            .args
            .iter()
            .filter(|arg| arg.ty.is_handle())
            .collect();
        if handle_args.is_empty() {
            line(out, "        let handles: [u64; 0] = [];");
        } else {
            line(out, "        let handles = [");
            for arg in &handle_args {
                line(out, &format!("            {},", arg.name));
            }
            line(out, "        ];");
        }
        line(
            out,
            "        let mut response_bytes = [0u8; MAX_MESSAGE_BYTES];",
        );
        line(
            out,
            "        let mut response_handles = [0u64; MAX_MESSAGE_HANDLES];",
        );
        line(out, "        let request_slice = request_bytes");
        line(out, "            .get(..request_len)");
        line(
            out,
            "            .ok_or(CallError::Decode(DecodeError::BadLength))?;",
        );
        line(out, "        let (response_len, received_handles) = self");
        line(out, "            .transport");
        line(out, "            .call(");
        line(out, "                request_slice,");
        line(out, "                &handles,");
        line(out, "                &mut response_bytes,");
        line(out, "                &mut response_handles,");
        line(out, "            )");
        line(out, "            .map_err(CallError::Transport)?;");
        line(out, "        let response_slice = response_bytes");
        line(out, "            .get(..response_len)");
        line(
            out,
            "            .ok_or(CallError::Decode(DecodeError::BadLength))?;",
        );
        line(out, "        if received_handles != 0 {");
        line(
            out,
            "            return Err(CallError::Decode(DecodeError::InvalidHandle));",
        );
        line(out, "        }");
        line(out, "        let response =");
        line(
            out,
            &format!("            {interface_name}Response::decode(response_slice)"),
        );
        line(out, "            .map_err(CallError::Decode)?;");
        line(out, "        match response {");
        line(
            out,
            &format!("            {interface_name}Response::{variant}(result) => {{"),
        );
        line(out, "                match result {");
        line(out, "                    Ok(value) => Ok(value),");
        line(
            out,
            "                    Err(error) => Err(CallError::Remote(error)),",
        );
        line(out, "                }");
        line(out, "            }");
        line(
            out,
            "            _ => Err(CallError::Decode(DecodeError::BadId)),",
        );
        line(out, "        }");
        line(out, "    }");
    }
    line(out, "}");
    line(out, "");
    Ok(())
}

fn generate_server_trait(
    out: &mut String,
    schema: &Schema,
    interface: &InterfaceDef,
) -> Result<(), String> {
    let interface_name = &interface.name;
    let error_type = interface
        .error
        .clone()
        .unwrap_or_else(|| String::from("()"));
    line(out, &format!("pub trait {interface_name}Server {{"));
    for method in &interface.methods {
        let mut signature = String::from("&mut self");
        for arg in &method.args {
            let ty = rust_type(schema, &arg.ty);
            let _ = write!(signature, ", {}: {ty}", arg.name);
        }
        let result = rust_type(schema, &method.result);
        line(
            out,
            &format!(
                "    fn {}({signature}) -> Result<{result}, {error_type}>;",
                method.name
            ),
        );
    }
    for event in &interface.events {
        let mut signature = String::from("&mut self");
        if let Some(payload) = &event.payload {
            let ty = rust_type(schema, payload);
            let _ = write!(signature, ", value: {ty}");
        }
        line(out, &format!("    fn {}({signature});", event.name));
    }
    line(out, "}");
    line(out, "");
    if !interface.methods.is_empty() {
        line(
            out,
            &format!(
                "pub fn dispatch_{}<S: {interface_name}Server>(",
                snake_case(interface_name)
            ),
        );
        line(out, "    server: &mut S,");
        line(out, "    bytes: &[u8],");
        line(out, "    handle_count: usize,");
        line(
            out,
            &format!(") -> Result<{interface_name}Response, DecodeError> {{"),
        );
        if interface
            .methods
            .iter()
            .any(|method| method.args.iter().any(|arg| arg.ty.is_handle()))
        {
            line(
                out,
                &format!(
                    "    let request = {interface_name}Request::decode(bytes, handle_count)?;"
                ),
            );
        } else {
            line(out, "    let _ = handle_count;");
            line(
                out,
                &format!("    let request = {interface_name}Request::decode(bytes, 0)?;"),
            );
        }
        line(out, "    Ok(match request {");
        for method in &interface.methods {
            let variant = pascal_case(&method.name);
            if method.args.is_empty() {
                line(
                    out,
                    &format!(
                        "        {interface_name}Request::{variant} => {interface_name}Response::{variant}(server.{}()),",
                        method.name
                    ),
                );
            } else {
                line(
                    out,
                    &format!("        {interface_name}Request::{variant} {{"),
                );
                for arg in &method.args {
                    line(out, &format!("            {},", arg.name));
                }
                line(out, "        } => {");
                let mut call = format!("server.{}(", method.name);
                for (index, arg) in method.args.iter().enumerate() {
                    if index > 0 {
                        call.push_str(", ");
                    }
                    call.push_str(&arg.name);
                }
                call.push(')');
                line(out, &format!("            let result = {call};"));
                line(
                    out,
                    &format!("            {interface_name}Response::{variant}(result)"),
                );
                line(out, "        }");
            }
        }
        line(out, "    })");
        line(out, "}");
        line(out, "");
    }
    Ok(())
}

fn generate_events(
    out: &mut String,
    schema: &Schema,
    interface: &InterfaceDef,
) -> Result<(), String> {
    let interface_name = &interface.name;
    if interface.events.is_empty() {
        return Ok(());
    }
    line(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
    line(out, &format!("pub enum {interface_name}Event {{"));
    for event in &interface.events {
        let variant = pascal_case(&event.name);
        if let Some(payload) = &event.payload {
            let ty = rust_type(schema, payload);
            line(out, &format!("    {variant}({ty}),"));
        } else {
            line(out, &format!("    {variant},"));
        }
    }
    line(out, "}");
    line(out, "");
    line(out, &format!("impl {interface_name}Event {{"));
    line(
        out,
        "    pub fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeError> {",
    );
    line(out, "        let mut payload = [0u8; MAX_MESSAGE_BYTES];");
    line(
        out,
        "        let mut writer = Writer::new(&mut payload, 0)?;",
    );
    line(out, "        let id = match self {");
    for (index, event) in interface.events.iter().enumerate() {
        let id = index + 1;
        let variant = pascal_case(&event.name);
        if let Some(payload_ty) = &event.payload {
            line(out, &format!("            Self::{variant}(value) => {{"));
            write_value(schema, out, payload_ty, "value", false)?;
            line(out, &format!("                {id}u16"));
            line(out, "            }");
        } else {
            line(out, &format!("            Self::{variant} => {id}u16,"));
        }
    }
    line(out, "        };");
    line(out, "        let length = writer.finish();");
    line(
        out,
        "        let payload = payload.get(..length).ok_or(EncodeError::MessageTooLarge)?;",
    );
    line(
        out,
        "        encode_frame(VERSION, KIND_EVENT, id, payload, out)",
    );
    line(out, "    }");
    line(
        out,
        "    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {",
    );
    line(
        out,
        "        let frame = decode_frame(bytes, VERSION, KIND_EVENT)?;",
    );
    line(out, "        let mut reader = Reader::new(frame.payload);");
    line(out, "        let value = match frame.id {");
    for (index, event) in interface.events.iter().enumerate() {
        let id = index + 1;
        let variant = pascal_case(&event.name);
        line(out, &format!("            {id} => {{"));
        if let Some(payload_ty) = &event.payload {
            read_value(schema, out, payload_ty, "value", None, false)?;
            line(out, "                reader.finish()?;");
            line(out, &format!("                Self::{variant}(value)"));
        } else {
            line(out, "                reader.finish()?;");
            line(out, &format!("                Self::{variant}"));
        }
        line(out, "            }");
    }
    line(out, "            _ => return Err(DecodeError::BadId),");
    line(out, "        };");
    line(out, "        Ok(value)");
    line(out, "    }");
    line(out, "}");
    line(out, "");
    if !interface.events.is_empty() {
        line(
            out,
            &format!(
                "pub fn dispatch_{}_event<S: {interface_name}Server>(",
                snake_case(interface_name)
            ),
        );
        line(out, "    server: &mut S,");
        line(out, "    bytes: &[u8],");
        line(out, ") -> Result<(), DecodeError> {");
        line(
            out,
            &format!("    let event = {interface_name}Event::decode(bytes)?;"),
        );
        line(out, "    match event {");
        for event in &interface.events {
            let variant = pascal_case(&event.name);
            if event.payload.is_some() {
                line(
                    out,
                    &format!(
                        "        {interface_name}Event::{variant}(value) => server.{}(value),",
                        event.name
                    ),
                );
            } else {
                line(
                    out,
                    &format!(
                        "        {interface_name}Event::{variant} => server.{}(),",
                        event.name
                    ),
                );
            }
        }
        line(out, "    }");
        line(out, "    Ok(())");
        line(out, "}");
        line(out, "");
    }
    // Event client stub for event-only or multi-event interfaces.
    line(
        out,
        &format!("pub struct {interface_name}Client<T: Transport> {{"),
    );
    line(out, "    transport: T,");
    line(out, "}");
    line(out, "");
    line(
        out,
        &format!("impl<T: Transport> {interface_name}Client<T> {{"),
    );
    line(out, "    pub fn new(transport: T) -> Self {");
    line(out, "        Self { transport }");
    line(out, "    }");
    if interface.methods.is_empty() {
        line(
            out,
            &format!(
                "    pub fn next_event(&mut self) -> Result<{interface_name}Event, EventError> {{"
            ),
        );
        line(out, "        let mut bytes = [0u8; MAX_MESSAGE_BYTES];");
        line(
            out,
            "        let mut handles = [0u64; MAX_MESSAGE_HANDLES];",
        );
        line(out, "        let (length, handle_count) = self");
        line(out, "            .transport");
        line(out, "            .receive_event(&mut bytes, &mut handles)");
        line(out, "            .map_err(EventError::Transport)?;");
        line(out, "        if handle_count != 0 {");
        line(
            out,
            "            return Err(EventError::Decode(DecodeError::InvalidHandle));",
        );
        line(out, "        }");
        line(out, "        let slice = bytes");
        line(out, "            .get(..length)");
        line(
            out,
            "            .ok_or(EventError::Decode(DecodeError::BadLength))?;",
        );
        line(
            out,
            &format!("        {interface_name}Event::decode(slice).map_err(EventError::Decode)"),
        );
        line(out, "    }");
    }
    for event in &interface.events {
        let variant = pascal_case(&event.name);
        let mut signature = String::from("&mut self");
        if let Some(payload) = &event.payload {
            let ty = rust_type(schema, payload);
            let _ = write!(signature, ", value: {ty}");
        }
        line(
            out,
            &format!(
                "    pub fn {}({signature}) -> Result<(), EventError> {{",
                event.name
            ),
        );
        if event.payload.is_some() {
            line(
                out,
                &format!("        let event = {interface_name}Event::{variant}(value);"),
            );
        } else {
            line(
                out,
                &format!("        let event = {interface_name}Event::{variant};"),
            );
        }
        line(out, "        let mut bytes = [0u8; MAX_MESSAGE_BYTES];");
        line(
            out,
            "        let length = event.encode(&mut bytes).map_err(EventError::Encode)?;",
        );
        line(out, "        let slice = bytes");
        line(out, "            .get(..length)");
        line(
            out,
            "            .ok_or(EventError::Decode(DecodeError::BadLength))?;",
        );
        line(
            out,
            "        self.transport.send_event(slice, &[]).map_err(EventError::Transport)?;",
        );
        line(out, "        Ok(())");
        line(out, "    }");
    }
    line(out, "}");
    line(out, "");
    Ok(())
}

fn generate_schema(out: &mut String, schema: &Schema) -> Result<(), String> {
    line(out, &format!("pub mod {} {{", schema.package));
    line(out, "    use super::{");
    line(
        out,
        "        CallError, DecodeError, EncodeError, EventError, Frame,",
    );
    line(
        out,
        "        Reader, Transport, Writer, HEADER_LEN, KIND_EVENT, KIND_REQUEST,",
    );
    line(
        out,
        "        KIND_RESPONSE, MAX_MESSAGE_BYTES, MAX_MESSAGE_HANDLES, WIRE_MAGIC,",
    );
    line(out, "    };");
    line(out, "    use super::{decode_frame, encode_frame};");
    line(out, "");
    line(
        out,
        &format!("    pub const VERSION: u16 = {};", schema.version),
    );
    line(out, "");
    let mut body = String::new();
    for item in &schema.enums {
        generate_enum(&mut body, item);
    }
    write_handle_types(&mut body, schema)?;
    for item in &schema.structs {
        generate_struct(&mut body, schema, item)?;
    }
    generate_request_response(&mut body, schema, &schema.interface)?;
    if !schema.interface.methods.is_empty() {
        generate_method_client(&mut body, schema, &schema.interface)?;
    }
    generate_server_trait(&mut body, schema, &schema.interface)?;
    generate_events(&mut body, schema, &schema.interface)?;
    for body_line in body.lines() {
        line(out, &format!("    {body_line}"));
    }
    line(out, "}");
    line(out, "");
    Ok(())
}

pub fn generate(schemas: &[Schema]) -> Result<String, String> {
    let mut out = String::new();
    write_common(&mut out);
    for schema in schemas {
        generate_schema(&mut out, schema)?;
    }
    Ok(out)
}

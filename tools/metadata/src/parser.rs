// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::SchemaError;

/// A value in the supported TOML subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    String(String),
    Integer(u64),
    Array(Vec<String>),
}

/// One table of the parsed document.
#[derive(Debug, Default)]
pub(crate) struct Table {
    pub(crate) values: BTreeMap<String, Value>,
    pub(crate) tables: BTreeMap<String, Table>,
    pub(crate) array_tables: BTreeMap<String, Vec<Table>>,
}

impl Table {
    fn insert_value(&mut self, line: usize, key: String, value: Value) -> Result<(), SchemaError> {
        if self.values.contains_key(&key)
            || self.tables.contains_key(&key)
            || self.array_tables.contains_key(&key)
        {
            return Err(SchemaError::new(line, format!("duplicate key `{key}`")));
        }
        self.values.insert(key, value);
        Ok(())
    }

    fn add_section(&mut self, pending: PendingSection) -> Result<(), SchemaError> {
        let PendingSection {
            name,
            array,
            line,
            table,
        } = pending;
        if self.values.contains_key(&name) {
            return Err(SchemaError::new(
                line,
                format!("section `{name}` conflicts with a key of the same name"),
            ));
        }
        if array {
            if self.tables.contains_key(&name) {
                return Err(SchemaError::new(
                    line,
                    format!("array table `{name}` conflicts with a table of the same name"),
                ));
            }
            self.array_tables.entry(name).or_default().push(table);
        } else {
            if self.tables.contains_key(&name) || self.array_tables.contains_key(&name) {
                return Err(SchemaError::new(
                    line,
                    format!("duplicate section `{name}`"),
                ));
            }
            self.tables.insert(name, table);
        }
        Ok(())
    }
}

struct PendingSection {
    name: String,
    array: bool,
    line: usize,
    table: Table,
}

pub(crate) fn parse_document(source: &str) -> Result<Table, SchemaError> {
    Parser::new(source).parse_document()
}

struct Parser<'a> {
    source: &'a str,
    position: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            position: 0,
            line: 1,
        }
    }

    fn rest(&self) -> &'a str {
        self.source.get(self.position..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> SchemaError {
        SchemaError::new(self.line, message)
    }

    fn skip_inline_whitespace(&mut self) {
        while let Some(ch) = self.peek() {
            if ch == ' ' || ch == '\t' || ch == '\r' {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() != Some('#') {
            return;
        }
        while let Some(ch) = self.peek() {
            if ch == '\n' {
                break;
            }
            self.bump();
        }
    }

    fn skip_trivia(&mut self) {
        loop {
            match self.peek() {
                Some(ch) if ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n' => {
                    self.bump();
                }
                Some('#') => self.skip_comment(),
                _ => break,
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<(), SchemaError> {
        self.skip_inline_whitespace();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.bump();
                Ok(())
            }
            Some(_) => Err(self.error("unexpected trailing characters")),
        }
    }

    fn parse_document(mut self) -> Result<Table, SchemaError> {
        let mut root = Table::default();
        let mut pending: Option<PendingSection> = None;

        loop {
            self.skip_trivia();
            if self.peek().is_none() {
                break;
            }
            if self.peek() == Some('[') {
                let (name, array, line) = self.parse_header()?;
                self.expect_line_end()?;
                if let Some(section) = pending.take() {
                    root.add_section(section)?;
                }
                pending = Some(PendingSection {
                    name,
                    array,
                    line,
                    table: Table::default(),
                });
            } else {
                let line = self.line;
                let (key, value) = self.parse_key_value()?;
                self.expect_line_end()?;
                if let Some(section) = pending.as_mut() {
                    section.table.insert_value(line, key, value)?;
                } else {
                    root.insert_value(line, key, value)?;
                }
            }
        }

        if let Some(section) = pending.take() {
            root.add_section(section)?;
        }
        Ok(root)
    }

    fn parse_header(&mut self) -> Result<(String, bool, usize), SchemaError> {
        let line = self.line;
        self.bump();
        let array = self.peek() == Some('[');
        if array {
            self.bump();
        }
        self.skip_inline_whitespace();
        let name = self.parse_identifier()?;
        self.skip_inline_whitespace();
        if self.peek() != Some(']') {
            return Err(SchemaError::new(line, "unterminated section header"));
        }
        self.bump();
        if array {
            if self.peek() != Some(']') {
                return Err(SchemaError::new(line, "expected `]]` to close array table"));
            }
            self.bump();
        }
        Ok((name, array, line))
    }

    fn parse_identifier(&mut self) -> Result<String, SchemaError> {
        let line = self.line;
        let start = self.position;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                self.bump();
            } else {
                break;
            }
        }
        let name = self.source.get(start..self.position).unwrap_or("");
        if name.is_empty() {
            return Err(SchemaError::new(line, "expected identifier"));
        }
        Ok(name.to_string())
    }

    fn parse_key(&mut self) -> Result<String, SchemaError> {
        if self.peek() == Some('"') {
            let line = self.line;
            let key = self.parse_quoted()?;
            if key.is_empty() {
                return Err(SchemaError::new(line, "key must not be empty"));
            }
            Ok(key)
        } else {
            self.parse_identifier()
        }
    }

    fn parse_key_value(&mut self) -> Result<(String, Value), SchemaError> {
        let key = self.parse_key()?;
        self.skip_inline_whitespace();
        if self.peek() != Some('=') {
            return Err(self.error("expected `=` after key"));
        }
        self.bump();
        self.skip_inline_whitespace();
        let value = self.parse_value()?;
        Ok((key, value))
    }

    fn parse_value(&mut self) -> Result<Value, SchemaError> {
        match self.peek() {
            None => Err(self.error("expected value")),
            Some('"') => Ok(Value::String(self.parse_quoted()?)),
            Some('[') => Ok(Value::Array(self.parse_string_array()?)),
            Some(ch) if ch.is_ascii_digit() => Ok(Value::Integer(self.parse_integer()?)),
            Some('-') => Err(self.error("negative numbers are not supported")),
            Some(_) => Err(self.error("expected string, integer or string array")),
        }
    }

    fn parse_integer(&mut self) -> Result<u64, SchemaError> {
        let line = self.line;
        if self.rest().starts_with("0x") || self.rest().starts_with("0X") {
            self.bump();
            self.bump();
            let mut digits = String::new();
            while let Some(ch) = self.peek() {
                if ch.is_ascii_hexdigit() {
                    digits.push(ch);
                    self.bump();
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return Err(SchemaError::new(
                    line,
                    "expected hexadecimal digits after `0x`",
                ));
            }
            return u64::from_str_radix(&digits, 16)
                .map_err(|_| SchemaError::new(line, "integer overflows u64"));
        }

        let mut digits = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                self.bump();
            } else {
                break;
            }
        }
        digits
            .parse::<u64>()
            .map_err(|_| SchemaError::new(line, "integer overflows u64"))
    }

    fn parse_quoted(&mut self) -> Result<String, SchemaError> {
        let line = self.line;
        self.bump();
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(SchemaError::new(line, "unterminated string")),
                Some('"') => return Ok(out),
                Some('\n') => return Err(SchemaError::new(line, "unterminated string")),
                Some('\\') => {
                    let escaped = self.parse_escape(line)?;
                    out.push(escaped);
                }
                Some(ch) if ch.is_control() => {
                    return Err(SchemaError::new(line, "control character in string"));
                }
                Some(ch) => out.push(ch),
            }
        }
    }

    fn parse_escape(&mut self, line: usize) -> Result<char, SchemaError> {
        match self.bump() {
            None => Err(SchemaError::new(line, "unterminated string")),
            Some('"') => Ok('"'),
            Some('\\') => Ok('\\'),
            Some('n') => Ok('\n'),
            Some('t') => Ok('\t'),
            Some('r') => Ok('\r'),
            Some('b') => Ok('\u{0008}'),
            Some('f') => Ok('\u{000c}'),
            Some('u') => {
                let mut code = 0u32;
                for _ in 0..4 {
                    let ch = self
                        .bump()
                        .ok_or_else(|| SchemaError::new(line, "incomplete unicode escape"))?;
                    let digit = ch
                        .to_digit(16)
                        .ok_or_else(|| SchemaError::new(line, "invalid unicode escape"))?;
                    code = code * 16 + digit;
                }
                char::from_u32(code)
                    .ok_or_else(|| SchemaError::new(line, "invalid unicode scalar value"))
            }
            Some(other) => Err(SchemaError::new(
                line,
                format!("unknown escape `\\{other}`"),
            )),
        }
    }

    fn parse_string_array(&mut self) -> Result<Vec<String>, SchemaError> {
        let line = self.line;
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_trivia();
            match self.peek() {
                None => return Err(SchemaError::new(line, "unterminated array")),
                Some(']') => {
                    self.bump();
                    return Ok(items);
                }
                Some('"') => {
                    items.push(self.parse_quoted()?);
                    self.skip_trivia();
                    match self.peek() {
                        Some(',') => {
                            self.bump();
                        }
                        Some(']') => {
                            self.bump();
                            return Ok(items);
                        }
                        None => return Err(SchemaError::new(line, "unterminated array")),
                        Some(_) => return Err(self.error("expected `,` or `]` in array")),
                    }
                }
                Some(_) => return Err(self.error("array elements must be strings")),
            }
        }
    }
}

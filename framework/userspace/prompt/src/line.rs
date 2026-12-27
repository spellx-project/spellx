// SPDX-License-Identifier: GPL-2.0-only

//! Typing a line, with corrections.

use crate::Terminal;
use runtime::abi;

/// Bytes from the terminal that nobody has looked at yet.
pub struct Input {
    bytes: [u8; abi::MAX_MESSAGE_BYTES],
    start: usize,
    end: usize,
}

impl Input {
    pub fn new() -> Self {
        Self {
            bytes: [0; abi::MAX_MESSAGE_BYTES],
            start: 0,
            end: 0,
        }
    }

    pub fn next(&mut self) -> Option<u8> {
        let byte = *self.bytes[..self.end].get(self.start)?;
        self.start += 1;
        Some(byte)
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// Waits for more. Only when nothing is left.
    pub fn wait(&mut self, terminal: u64) -> Result<(), i64> {
        let (length, _) = runtime::channel_read(terminal, &mut self.bytes, &mut [])?;
        self.received(length);
        Ok(())
    }

    /// The address and the size for a ring that reads. Only when nothing is left.
    pub fn buffer(&mut self) -> (u64, u64) {
        (self.bytes.as_mut_ptr() as u64, self.bytes.len() as u64)
    }

    pub fn received(&mut self, length: usize) {
        self.start = 0;
        self.end = length.min(self.bytes.len());
    }
}

pub enum Key {
    Enter,
    /// Ctrl-C
    Interrupt,
    /// Ctrl-D in an empty line
    End,
    Other,
}

#[derive(PartialEq)]
enum Escape {
    No,
    Started,
    /// Goes on until a letter or `~`.
    Sequence,
}

pub struct Line {
    bytes: [u8; Self::ROOM],
    length: usize,
    escape: Escape,
}

impl Line {
    pub const ROOM: usize = 200;

    pub fn new() -> Self {
        Self {
            bytes: [0; Self::ROOM],
            length: 0,
            escape: Escape::No,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }

    /// Takes a byte and shows what it does to the line.
    pub fn press(&mut self, terminal: Terminal, byte: u8) -> Key {
        // Arrows and the like come as several bytes and do nothing here.
        match self.escape {
            Escape::Started if byte == b'[' || byte == b'O' => {
                self.escape = Escape::Sequence;
                return Key::Other;
            }
            Escape::Sequence => {
                if (0x40..=0x7e).contains(&byte) {
                    self.escape = Escape::No;
                }
                return Key::Other;
            }
            _ => self.escape = Escape::No,
        }
        match byte {
            b'\r' | b'\n' => {
                terminal.send(b"\r\n");
                return Key::Enter;
            }
            0x03 => {
                terminal.send(b"^C\r\n");
                return Key::Interrupt;
            }
            0x04 if self.length == 0 => return Key::End,
            // Backspace, which some terminals send as 8
            0x7f | 0x08 => self.take_back(terminal),
            // Ctrl-U
            0x15 => {
                while self.length != 0 {
                    self.take_back(terminal);
                }
            }
            0x1b => self.escape = Escape::Started,
            b' '..=b'~' | 0x80.. if self.length < Self::ROOM => {
                self.bytes[self.length] = byte;
                self.length += 1;
                terminal.send(&[byte]);
            }
            _ => {}
        }
        Key::Other
    }

    /// Removes the last character, which can have several bytes.
    fn take_back(&mut self, terminal: Terminal) {
        if self.length == 0 {
            return;
        }
        loop {
            self.length -= 1;
            let is_first = self.bytes[self.length] & 0xc0 != 0x80;
            if is_first || self.length == 0 {
                break;
            }
        }
        terminal.send(b"\x08 \x08");
    }
}

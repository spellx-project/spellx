// SPDX-License-Identifier: GPL-2.0-only

//! Minimal text console over a firmware-provided simple framebuffer.

use core::fmt;

use crate::fdt::{Fdt, FdtError, Node};
use crate::mmio::{MmioError, MmioRegion};

pub const PIXEL_FORMAT_A8R8G8B8: &str = "a8r8g8b8";
pub const BYTES_PER_PIXEL: u32 = 4;
pub const GLYPH_WIDTH: u32 = 8;
pub const GLYPH_HEIGHT: u32 = 8;
pub const BACKGROUND: u32 = 0xff00_0000;
pub const FOREGROUND: u32 = 0xffff_ffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramebufferError {
    Fdt(FdtError),
    MissingChosen,
    MissingFramebuffer,
    MissingProperty(&'static str),
    InvalidFormat,
    InvalidGeometry,
    RegionTooSmall,
    Mmio(MmioError),
}

impl fmt::Display for FramebufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fdt(error) => write!(f, "devicetree error: {error}"),
            Self::MissingChosen => f.write_str("devicetree has no chosen node"),
            Self::MissingFramebuffer => f.write_str("chosen node has no simple framebuffer"),
            Self::MissingProperty(name) => write!(f, "framebuffer property `{name}` is missing"),
            Self::InvalidFormat => f.write_str("unsupported framebuffer format"),
            Self::InvalidGeometry => f.write_str("invalid framebuffer geometry"),
            Self::RegionTooSmall => f.write_str("framebuffer region is too small"),
            Self::Mmio(error) => write!(f, "MMIO error: {error}"),
        }
    }
}

impl From<FdtError> for FramebufferError {
    fn from(error: FdtError) -> Self {
        Self::Fdt(error)
    }
}

impl From<MmioError> for FramebufferError {
    fn from(error: MmioError) -> Self {
        Self::Mmio(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferInfo {
    pub base: usize,
    pub len: usize,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

impl FramebufferInfo {
    pub fn from_dtb(dtb: &[u8]) -> Result<Self, FramebufferError> {
        let mut fdt = Fdt::empty();
        fdt.parse_into(dtb)?;
        Self::from_fdt(&fdt)
    }

    pub fn from_fdt(fdt: &Fdt<'_>) -> Result<Self, FramebufferError> {
        let node = find_framebuffer_node(fdt)?;
        Self::from_node(node)
    }

    pub fn from_node(node: Node<'_>) -> Result<Self, FramebufferError> {
        let region = node
            .regions()
            .next()
            .ok_or(FramebufferError::MissingProperty("reg"))?;
        let width = node
            .u32_property("width")
            .ok_or(FramebufferError::MissingProperty("width"))?;
        let height = node
            .u32_property("height")
            .ok_or(FramebufferError::MissingProperty("height"))?;
        let stride = node
            .u32_property("stride")
            .ok_or(FramebufferError::MissingProperty("stride"))?;
        let format_bytes = node
            .property("format")
            .ok_or(FramebufferError::MissingProperty("format"))?;
        let format = property_str(format_bytes).ok_or(FramebufferError::InvalidFormat)?;
        if format != PIXEL_FORMAT_A8R8G8B8 {
            return Err(FramebufferError::InvalidFormat);
        }
        let info = Self {
            base: region.base,
            len: region.len,
            width,
            height,
            stride,
        };
        info.validate()?;
        Ok(info)
    }

    pub fn validate(&self) -> Result<(), FramebufferError> {
        if self.width == 0 || self.height == 0 {
            return Err(FramebufferError::InvalidGeometry);
        }
        if !self.stride.is_multiple_of(4) || !self.base.is_multiple_of(4) {
            return Err(FramebufferError::InvalidGeometry);
        }
        let minimum_stride = u64::from(self.width) * u64::from(BYTES_PER_PIXEL);
        if u64::from(self.stride) < minimum_stride {
            return Err(FramebufferError::InvalidGeometry);
        }
        self.base
            .checked_add(self.len)
            .ok_or(FramebufferError::InvalidGeometry)?;
        let required = u64::from(self.stride)
            .checked_mul(u64::from(self.height))
            .ok_or(FramebufferError::InvalidGeometry)?;
        let required = usize::try_from(required).map_err(|_| FramebufferError::InvalidGeometry)?;
        if self.len == 0 || required > self.len {
            return Err(FramebufferError::RegionTooSmall);
        }
        Ok(())
    }
}

fn find_framebuffer_node<'a>(fdt: &Fdt<'a>) -> Result<Node<'a>, FramebufferError> {
    let chosen = fdt
        .find_by_path("/chosen")
        .ok_or(FramebufferError::MissingChosen)?;
    if let Some(node) = resolve_stdout(fdt, chosen) {
        if is_simple_framebuffer(node) {
            return Ok(node);
        }
    }
    for node in fdt.nodes() {
        if is_descendant(fdt, *node, chosen.index()) && is_simple_framebuffer(*node) {
            return Ok(*node);
        }
    }
    Err(FramebufferError::MissingFramebuffer)
}

fn resolve_stdout<'a>(fdt: &Fdt<'a>, chosen: Node<'a>) -> Option<Node<'a>> {
    let value = chosen.property("stdout-path")?;
    let stdout = property_str(value)?;
    let stdout = stdout.split(':').next()?;
    if stdout.starts_with('/') {
        return fdt.find_by_path(stdout);
    }
    let aliases = fdt.find_by_path("/aliases")?;
    let alias = aliases.property(stdout)?;
    let alias_path = property_str(alias)?;
    let alias_path = alias_path.split(':').next()?;
    fdt.find_by_path(alias_path)
}

fn is_simple_framebuffer(node: Node<'_>) -> bool {
    node.compatibles()
        .any(|compatible| compatible == "simple-framebuffer")
}

fn is_descendant(fdt: &Fdt<'_>, node: Node<'_>, ancestor: usize) -> bool {
    let mut current = node.parent_index();
    let mut depth = 0usize;
    while let Some(index) = current {
        if index == ancestor {
            return true;
        }
        if depth > 64 {
            return false;
        }
        current = match fdt.node(index) {
            Some(parent) => parent.parent_index(),
            None => return false,
        };
        depth += 1;
    }
    false
}

fn property_str(value: &[u8]) -> Option<&str> {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    core::str::from_utf8(value.get(..end)?).ok()
}

pub struct TextConsole {
    info: FramebufferInfo,
    region: MmioRegion,
    col: u32,
    row: u32,
    cols: u32,
    rows: u32,
    foreground: u32,
    background: u32,
}

impl TextConsole {
    pub fn open(info: FramebufferInfo) -> Result<Self, FramebufferError> {
        info.validate()?;
        let region = MmioRegion::memory(info.base, info.len);
        Self::with_region(info, region)
    }

    #[cfg(test)]
    pub(crate) fn from_region(
        info: FramebufferInfo,
        region: MmioRegion,
    ) -> Result<Self, FramebufferError> {
        Self::with_region(info, region)
    }

    fn with_region(info: FramebufferInfo, region: MmioRegion) -> Result<Self, FramebufferError> {
        info.validate()?;
        if region.len() < info.len {
            return Err(FramebufferError::RegionTooSmall);
        }
        if region.base() != info.base {
            return Err(FramebufferError::InvalidGeometry);
        }
        let cols = info.width / GLYPH_WIDTH;
        let rows = info.height / GLYPH_HEIGHT;
        Ok(Self {
            info,
            region,
            col: 0,
            row: 0,
            cols,
            rows,
            foreground: FOREGROUND,
            background: BACKGROUND,
        })
    }

    pub fn info(&self) -> FramebufferInfo {
        self.info
    }

    pub fn set_colors(&mut self, foreground: u32, background: u32) {
        self.foreground = foreground;
        self.background = background;
    }

    pub fn clear(&mut self) -> Result<(), FramebufferError> {
        let words =
            usize::try_from(self.info.stride / 4).map_err(|_| FramebufferError::InvalidGeometry)?;
        for y in 0..self.info.height {
            let base = self.row_offset(y)?;
            for word in 0..words {
                let offset = word
                    .checked_mul(4)
                    .and_then(|offset| base.checked_add(offset))
                    .ok_or(FramebufferError::InvalidGeometry)?;
                self.region.write32(offset, self.background)?;
            }
        }
        self.col = 0;
        self.row = 0;
        Ok(())
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), FramebufferError> {
        for &byte in bytes {
            self.write_byte(byte)?;
        }
        Ok(())
    }

    fn write_byte(&mut self, byte: u8) -> Result<(), FramebufferError> {
        match byte {
            b'\n' => {
                self.col = 0;
                self.advance_row()?;
            }
            b'\r' => {
                self.col = 0;
            }
            b'\t' => {
                let spaces = GLYPH_WIDTH - (self.col % GLYPH_WIDTH);
                for _ in 0..spaces {
                    self.put_char(b' ')?;
                }
            }
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                    let col = self.col;
                    let row = self.row;
                    self.draw_glyph(col, row, b' ')?;
                }
            }
            0x20..=0x7e => self.put_char(byte)?,
            _ => {}
        }
        Ok(())
    }

    fn put_char(&mut self, byte: u8) -> Result<(), FramebufferError> {
        if self.cols == 0 || self.rows == 0 {
            return Ok(());
        }
        if self.col >= self.cols {
            self.col = 0;
            self.advance_row()?;
        }
        let col = self.col;
        let row = self.row;
        self.draw_glyph(col, row, byte)?;
        self.col += 1;
        Ok(())
    }

    fn advance_row(&mut self) -> Result<(), FramebufferError> {
        if self.rows == 0 {
            return Ok(());
        }
        if self.row.saturating_add(1) < self.rows {
            self.row += 1;
            return Ok(());
        }
        self.scroll_up()?;
        self.row = self.rows - 1;
        Ok(())
    }

    fn scroll_up(&mut self) -> Result<(), FramebufferError> {
        if self.info.height <= GLYPH_HEIGHT {
            return self.clear();
        }
        for y in GLYPH_HEIGHT..self.info.height {
            self.copy_row(y, y - GLYPH_HEIGHT)?;
        }
        let clear_start = self
            .rows
            .saturating_sub(1)
            .checked_mul(GLYPH_HEIGHT)
            .ok_or(FramebufferError::InvalidGeometry)?;
        let words =
            usize::try_from(self.info.stride / 4).map_err(|_| FramebufferError::InvalidGeometry)?;
        for y in clear_start..self.info.height {
            let base = self.row_offset(y)?;
            for word in 0..words {
                let offset = word
                    .checked_mul(4)
                    .and_then(|offset| base.checked_add(offset))
                    .ok_or(FramebufferError::InvalidGeometry)?;
                self.region.write32(offset, self.background)?;
            }
        }
        Ok(())
    }

    fn copy_row(&self, source_y: u32, destination_y: u32) -> Result<(), FramebufferError> {
        let source = self.row_offset(source_y)?;
        let destination = self.row_offset(destination_y)?;
        let words =
            usize::try_from(self.info.stride / 4).map_err(|_| FramebufferError::InvalidGeometry)?;
        for word in 0..words {
            let byte_offset = word
                .checked_mul(4)
                .ok_or(FramebufferError::InvalidGeometry)?;
            let source_offset = source
                .checked_add(byte_offset)
                .ok_or(FramebufferError::InvalidGeometry)?;
            let destination_offset = destination
                .checked_add(byte_offset)
                .ok_or(FramebufferError::InvalidGeometry)?;
            let value = self.region.read32(source_offset)?;
            self.region.write32(destination_offset, value)?;
        }
        Ok(())
    }

    fn draw_glyph(&self, col: u32, row: u32, byte: u8) -> Result<(), FramebufferError> {
        let glyph = glyph(byte);
        let base_x = col
            .checked_mul(GLYPH_WIDTH)
            .ok_or(FramebufferError::InvalidGeometry)?;
        let base_y = row
            .checked_mul(GLYPH_HEIGHT)
            .ok_or(FramebufferError::InvalidGeometry)?;
        for glyph_y in 0..GLYPH_HEIGHT {
            let bits = glyph.get(glyph_y as usize).copied().unwrap_or(0);
            let y = base_y
                .checked_add(glyph_y)
                .ok_or(FramebufferError::InvalidGeometry)?;
            if y >= self.info.height {
                break;
            }
            for glyph_x in 0..GLYPH_WIDTH {
                let x = base_x
                    .checked_add(glyph_x)
                    .ok_or(FramebufferError::InvalidGeometry)?;
                if x >= self.info.width {
                    break;
                }
                let mask = 0x80u8 >> glyph_x;
                let color = if bits & mask != 0 {
                    self.foreground
                } else {
                    self.background
                };
                self.write_pixel(x, y, color)?;
            }
        }
        Ok(())
    }

    fn write_pixel(&self, x: u32, y: u32, color: u32) -> Result<(), FramebufferError> {
        if x >= self.info.width || y >= self.info.height {
            return Ok(());
        }
        let row_base = self.row_offset(y)?;
        let column = usize::try_from(x)
            .ok()
            .and_then(|x| x.checked_mul(BYTES_PER_PIXEL as usize))
            .ok_or(FramebufferError::InvalidGeometry)?;
        let offset = row_base
            .checked_add(column)
            .ok_or(FramebufferError::InvalidGeometry)?;
        let end = offset
            .checked_add(4)
            .ok_or(FramebufferError::InvalidGeometry)?;
        if end > self.info.len {
            return Err(FramebufferError::RegionTooSmall);
        }
        self.region.write32(offset, color)?;
        Ok(())
    }

    fn row_offset(&self, y: u32) -> Result<usize, FramebufferError> {
        let stride =
            usize::try_from(self.info.stride).map_err(|_| FramebufferError::InvalidGeometry)?;
        usize::try_from(y)
            .ok()
            .and_then(|y| y.checked_mul(stride))
            .ok_or(FramebufferError::InvalidGeometry)
    }
}

impl fmt::Write for TextConsole {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.write_bytes(text.as_bytes()).map_err(|_| fmt::Error)
    }
}

const BLANK_GLYPH: [u8; 8] = [0; 8];

fn glyph(byte: u8) -> &'static [u8; 8] {
    let index = usize::from(byte.saturating_sub(0x20));
    match FONT.get(index) {
        Some(glyph) => glyph,
        None => match FONT.get(usize::from(b'?' - 0x20)) {
            Some(glyph) => glyph,
            None => &BLANK_GLYPH,
        },
    }
}

// Generated 8x8 console glyphs for printable ASCII 0x20..=0x7e.
// Each glyph is eight rows; bit 7 is the leftmost pixel and the 5x7
// pattern occupies bits 7..3.
const FONT: [[u8; 8]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x20 ' '
    [0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x20, 0x00], // 0x21 '!'
    [0x50, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x22 '"'
    [0x50, 0x50, 0xf8, 0x50, 0xf8, 0x50, 0x50, 0x00], // 0x23 '#'
    [0x20, 0x78, 0xa0, 0x70, 0x28, 0xf0, 0x20, 0x00], // 0x24 '$'
    [0xc8, 0xc8, 0x10, 0x20, 0x40, 0x98, 0x98, 0x00], // 0x25 '%'
    [0x60, 0x90, 0xa0, 0x40, 0xa8, 0x90, 0x68, 0x00], // 0x26 '&'
    [0x20, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x27 "'"
    [0x10, 0x20, 0x40, 0x40, 0x40, 0x20, 0x10, 0x00], // 0x28 '('
    [0x40, 0x20, 0x10, 0x10, 0x10, 0x20, 0x40, 0x00], // 0x29 ')'
    [0x00, 0xa8, 0x70, 0xf8, 0x70, 0xa8, 0x00, 0x00], // 0x2a '*'
    [0x00, 0x20, 0x20, 0xf8, 0x20, 0x20, 0x00, 0x00], // 0x2b '+'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x40, 0x00], // 0x2c ','
    [0x00, 0x00, 0x00, 0xf8, 0x00, 0x00, 0x00, 0x00], // 0x2d '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00], // 0x2e '.'
    [0x08, 0x10, 0x10, 0x20, 0x40, 0x80, 0x80, 0x00], // 0x2f '/'
    [0x70, 0x88, 0x98, 0xa8, 0xc8, 0x88, 0x70, 0x00], // 0x30 '0'
    [0x20, 0x60, 0x20, 0x20, 0x20, 0x20, 0x70, 0x00], // 0x31 '1'
    [0x70, 0x88, 0x08, 0x10, 0x20, 0x40, 0xf8, 0x00], // 0x32 '2'
    [0x70, 0x88, 0x08, 0x30, 0x08, 0x88, 0x70, 0x00], // 0x33 '3'
    [0x10, 0x30, 0x50, 0x90, 0xf8, 0x10, 0x10, 0x00], // 0x34 '4'
    [0xf8, 0x80, 0xf0, 0x08, 0x08, 0x88, 0x70, 0x00], // 0x35 '5'
    [0x70, 0x80, 0x80, 0xf0, 0x88, 0x88, 0x70, 0x00], // 0x36 '6'
    [0xf8, 0x08, 0x10, 0x20, 0x40, 0x40, 0x40, 0x00], // 0x37 '7'
    [0x70, 0x88, 0x88, 0x70, 0x88, 0x88, 0x70, 0x00], // 0x38 '8'
    [0x70, 0x88, 0x88, 0x78, 0x08, 0x08, 0x70, 0x00], // 0x39 '9'
    [0x00, 0x20, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00], // 0x3a ':'
    [0x00, 0x20, 0x00, 0x00, 0x20, 0x20, 0x40, 0x00], // 0x3b ';'
    [0x10, 0x20, 0x40, 0x80, 0x40, 0x20, 0x10, 0x00], // 0x3c '<'
    [0x00, 0x00, 0xf8, 0x00, 0xf8, 0x00, 0x00, 0x00], // 0x3d '='
    [0x40, 0x20, 0x10, 0x08, 0x10, 0x20, 0x40, 0x00], // 0x3e '>'
    [0x70, 0x88, 0x08, 0x10, 0x20, 0x00, 0x20, 0x00], // 0x3f '?'
    [0x70, 0x88, 0xb8, 0xa8, 0xb8, 0x80, 0x70, 0x00], // 0x40 '@'
    [0x20, 0x50, 0x88, 0x88, 0xf8, 0x88, 0x88, 0x00], // 0x41 'A'
    [0xf0, 0x88, 0x88, 0xf0, 0x88, 0x88, 0xf0, 0x00], // 0x42 'B'
    [0x70, 0x88, 0x80, 0x80, 0x80, 0x88, 0x70, 0x00], // 0x43 'C'
    [0xe0, 0x90, 0x88, 0x88, 0x88, 0x90, 0xe0, 0x00], // 0x44 'D'
    [0xf8, 0x80, 0x80, 0xf0, 0x80, 0x80, 0xf8, 0x00], // 0x45 'E'
    [0xf8, 0x80, 0x80, 0xf0, 0x80, 0x80, 0x80, 0x00], // 0x46 'F'
    [0x70, 0x88, 0x80, 0xb8, 0x88, 0x88, 0x70, 0x00], // 0x47 'G'
    [0x88, 0x88, 0x88, 0xf8, 0x88, 0x88, 0x88, 0x00], // 0x48 'H'
    [0x70, 0x20, 0x20, 0x20, 0x20, 0x20, 0x70, 0x00], // 0x49 'I'
    [0x38, 0x10, 0x10, 0x10, 0x10, 0x90, 0x60, 0x00], // 0x4a 'J'
    [0x88, 0x90, 0xa0, 0xc0, 0xa0, 0x90, 0x88, 0x00], // 0x4b 'K'
    [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0xf8, 0x00], // 0x4c 'L'
    [0x88, 0xd8, 0xa8, 0xa8, 0x88, 0x88, 0x88, 0x00], // 0x4d 'M'
    [0x88, 0xc8, 0xa8, 0x98, 0x88, 0x88, 0x88, 0x00], // 0x4e 'N'
    [0x70, 0x88, 0x88, 0x88, 0x88, 0x88, 0x70, 0x00], // 0x4f 'O'
    [0xf0, 0x88, 0x88, 0xf0, 0x80, 0x80, 0x80, 0x00], // 0x50 'P'
    [0x70, 0x88, 0x88, 0x88, 0xa8, 0x90, 0x68, 0x00], // 0x51 'Q'
    [0xf0, 0x88, 0x88, 0xf0, 0xa0, 0x90, 0x88, 0x00], // 0x52 'R'
    [0x70, 0x88, 0x80, 0x70, 0x08, 0x88, 0x70, 0x00], // 0x53 'S'
    [0xf8, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00], // 0x54 'T'
    [0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x70, 0x00], // 0x55 'U'
    [0x88, 0x88, 0x88, 0x88, 0x88, 0x50, 0x20, 0x00], // 0x56 'V'
    [0x88, 0x88, 0x88, 0xa8, 0xa8, 0xd8, 0x88, 0x00], // 0x57 'W'
    [0x88, 0x88, 0x50, 0x20, 0x50, 0x88, 0x88, 0x00], // 0x58 'X'
    [0x88, 0x88, 0x50, 0x20, 0x20, 0x20, 0x20, 0x00], // 0x59 'Y'
    [0xf8, 0x08, 0x10, 0x20, 0x40, 0x80, 0xf8, 0x00], // 0x5a 'Z'
    [0x70, 0x40, 0x40, 0x40, 0x40, 0x40, 0x70, 0x00], // 0x5b '['
    [0x80, 0x80, 0x40, 0x20, 0x10, 0x08, 0x08, 0x00], // 0x5c 'backslash'
    [0x70, 0x10, 0x10, 0x10, 0x10, 0x10, 0x70, 0x00], // 0x5d ']'
    [0x20, 0x50, 0x88, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x5e '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf8, 0x00], // 0x5f '_'
    [0x40, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // 0x60 '`'
    [0x00, 0x00, 0x70, 0x08, 0x78, 0x88, 0x78, 0x00], // 0x61 'a'
    [0x80, 0x80, 0xf0, 0x88, 0x88, 0x88, 0xf0, 0x00], // 0x62 'b'
    [0x00, 0x00, 0x70, 0x80, 0x80, 0x80, 0x70, 0x00], // 0x63 'c'
    [0x08, 0x08, 0x78, 0x88, 0x88, 0x88, 0x78, 0x00], // 0x64 'd'
    [0x00, 0x00, 0x70, 0x88, 0xf8, 0x80, 0x70, 0x00], // 0x65 'e'
    [0x30, 0x40, 0x40, 0xe0, 0x40, 0x40, 0x40, 0x00], // 0x66 'f'
    [0x00, 0x00, 0x78, 0x88, 0x88, 0x78, 0x08, 0x70], // 0x67 'g'
    [0x80, 0x80, 0xf0, 0x88, 0x88, 0x88, 0x88, 0x00], // 0x68 'h'
    [0x20, 0x00, 0x60, 0x20, 0x20, 0x20, 0x70, 0x00], // 0x69 'i'
    [0x10, 0x00, 0x30, 0x10, 0x10, 0x10, 0x90, 0x60], // 0x6a 'j'
    [0x80, 0x80, 0x90, 0xa0, 0xc0, 0xa0, 0x90, 0x00], // 0x6b 'k'
    [0x60, 0x20, 0x20, 0x20, 0x20, 0x20, 0x70, 0x00], // 0x6c 'l'
    [0x00, 0x00, 0xd0, 0xa8, 0xa8, 0xa8, 0x88, 0x00], // 0x6d 'm'
    [0x00, 0x00, 0xf0, 0x88, 0x88, 0x88, 0x88, 0x00], // 0x6e 'n'
    [0x00, 0x00, 0x70, 0x88, 0x88, 0x88, 0x70, 0x00], // 0x6f 'o'
    [0x00, 0x00, 0xf0, 0x88, 0x88, 0xf0, 0x80, 0x80], // 0x70 'p'
    [0x00, 0x00, 0x78, 0x88, 0x88, 0x78, 0x08, 0x08], // 0x71 'q'
    [0x00, 0x00, 0xb0, 0xc0, 0x80, 0x80, 0x80, 0x00], // 0x72 'r'
    [0x00, 0x00, 0x70, 0x80, 0x70, 0x08, 0xf0, 0x00], // 0x73 's'
    [0x40, 0x40, 0xe0, 0x40, 0x40, 0x40, 0x30, 0x00], // 0x74 't'
    [0x00, 0x00, 0x88, 0x88, 0x88, 0x88, 0x78, 0x00], // 0x75 'u'
    [0x00, 0x00, 0x88, 0x88, 0x88, 0x50, 0x20, 0x00], // 0x76 'v'
    [0x00, 0x00, 0x88, 0x88, 0xa8, 0xa8, 0x50, 0x00], // 0x77 'w'
    [0x00, 0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00], // 0x78 'x'
    [0x00, 0x00, 0x88, 0x88, 0x88, 0x78, 0x08, 0x70], // 0x79 'y'
    [0x00, 0x00, 0xf8, 0x10, 0x20, 0x40, 0xf8, 0x00], // 0x7a 'z'
    [0x18, 0x20, 0x20, 0x40, 0x20, 0x20, 0x18, 0x00], // 0x7b '{'
    [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00], // 0x7c '|'
    [0xc0, 0x20, 0x20, 0x10, 0x20, 0x20, 0xc0, 0x00], // 0x7d '}'
    [0x00, 0x00, 0x40, 0xa8, 0x10, 0x00, 0x00, 0x00], // 0x7e '~'
];

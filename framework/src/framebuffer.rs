// SPDX-License-Identifier: GPL-2.0-only

//! Minimal text console over a firmware-provided simple framebuffer.

use core::fmt;

use crate::fdt::{Fdt, FdtError, Node};
use crate::mm::SharedBytes;
use crate::mmio::{MmioError, MmioRegion};

pub const PIXEL_FORMAT_A8R8G8B8: &str = "a8r8g8b8";
pub const BYTES_PER_PIXEL: u32 = 4;
pub const GLYPH_WIDTH: u32 = 8;
pub const GLYPH_HEIGHT: u32 = 8;
pub const BACKGROUND: u32 = 0xff00_0000;
pub const FOREGROUND: u32 = 0xffff_ffff;

/// Bytes moved at a time when whole rows change, a multiple of one pixel.
const COPY_CHUNK: usize = 256;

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
    for node in fdt.subtree(chosen) {
        if is_simple_framebuffer(node) {
            return Ok(node);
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

fn property_str(value: &[u8]) -> Option<&str> {
    let end = value
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(value.len());
    core::str::from_utf8(value.get(..end)?).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub struct Framebuffer {
    info: FramebufferInfo,
    region: MmioRegion,
}

impl Framebuffer {
    pub fn open(info: FramebufferInfo) -> Result<Self, FramebufferError> {
        info.validate()?;
        let region = MmioRegion::memory(info.base, info.len);
        Ok(Self { info, region })
    }

    pub fn info(&self) -> FramebufferInfo {
        self.info
    }

    pub fn present_damage(
        &self,
        source: SharedBytes<'_>,
        damage: DamageRect,
    ) -> Result<(), FramebufferError> {
        self.info.validate()?;
        let stride =
            usize::try_from(self.info.stride).map_err(|_| FramebufferError::InvalidGeometry)?;
        let screen_end_x = damage
            .x
            .checked_add(damage.width)
            .ok_or(FramebufferError::InvalidGeometry)?;
        let screen_end_y = damage
            .y
            .checked_add(damage.height)
            .ok_or(FramebufferError::InvalidGeometry)?;
        if screen_end_x > self.info.width || screen_end_y > self.info.height {
            return Err(FramebufferError::InvalidGeometry);
        }
        let required = stride
            .checked_mul(
                usize::try_from(self.info.height).map_err(|_| FramebufferError::InvalidGeometry)?,
            )
            .ok_or(FramebufferError::InvalidGeometry)?;
        if source.len() < required {
            return Err(FramebufferError::RegionTooSmall);
        }
        let row_len = usize::try_from(damage.width)
            .ok()
            .and_then(|width| width.checked_mul(BYTES_PER_PIXEL as usize))
            .ok_or(FramebufferError::InvalidGeometry)?;
        let x_bytes = usize::try_from(damage.x)
            .ok()
            .and_then(|x| x.checked_mul(BYTES_PER_PIXEL as usize))
            .ok_or(FramebufferError::InvalidGeometry)?;
        let mut row = 0u32;
        while row < damage.height {
            let y = damage
                .y
                .checked_add(row)
                .ok_or(FramebufferError::InvalidGeometry)?;
            let row_offset = usize::try_from(y)
                .ok()
                .and_then(|value| value.checked_mul(stride))
                .ok_or(FramebufferError::InvalidGeometry)?;
            let source_start = row_offset
                .checked_add(x_bytes)
                .ok_or(FramebufferError::InvalidGeometry)?;
            let mut copied = 0usize;
            while copied < row_len {
                let mut chunk = [0u8; 256];
                let take = (row_len - copied).min(chunk.len());
                let chunk = chunk
                    .get_mut(..take)
                    .ok_or(FramebufferError::RegionTooSmall)?;
                let offset = source_start
                    .checked_add(copied)
                    .ok_or(FramebufferError::InvalidGeometry)?;
                if !source.read(offset, chunk) {
                    return Err(FramebufferError::RegionTooSmall);
                }
                self.region
                    .write_bytes(offset, chunk)
                    .map_err(|_| FramebufferError::RegionTooSmall)?;
                copied += take;
            }
            #[cfg(target_os = "none")]
            crate::mm::kernel::flush_memory_range(self.info.base + source_start, row_len);
            row = row.saturating_add(1);
        }
        Ok(())
    }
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
        self.fill_rows(0, self.info.height)?;
        self.col = 0;
        self.row = 0;
        Ok(())
    }

    /// Paints pixel rows from `start` up to `end` with the background color.
    fn fill_rows(&self, start: u32, end: u32) -> Result<(), FramebufferError> {
        let stride = self.row_offset(1)?;
        let mut pattern = [0u8; COPY_CHUNK];
        for pixel in pattern.as_chunks_mut::<4>().0 {
            *pixel = self.background.to_le_bytes();
        }
        for y in start..end {
            let base = self.row_offset(y)?;
            let mut done = 0usize;
            while done < stride {
                let chunk = pattern
                    .get(..COPY_CHUNK.min(stride - done))
                    .ok_or(FramebufferError::InvalidGeometry)?;
                self.region.write_bytes(base + done, chunk)?;
                done += chunk.len();
            }
            self.show(base, stride);
        }
        Ok(())
    }

    /// Writes back the cache for a range, because the display controller reads
    /// memory and not the CPU caches.
    fn show(&self, offset: usize, len: usize) {
        #[cfg(target_os = "none")]
        crate::mm::kernel::flush_memory_range(self.info.base + offset, len);
        #[cfg(not(target_os = "none"))]
        let _ = (offset, len);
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
        self.fill_rows(clear_start, self.info.height)
    }

    fn copy_row(&self, source_y: u32, destination_y: u32) -> Result<(), FramebufferError> {
        let source = self.row_offset(source_y)?;
        let destination = self.row_offset(destination_y)?;
        let stride = self.row_offset(1)?;
        let mut buffer = [0u8; COPY_CHUNK];
        let mut done = 0usize;
        while done < stride {
            let chunk = buffer
                .get_mut(..COPY_CHUNK.min(stride - done))
                .ok_or(FramebufferError::InvalidGeometry)?;
            self.region.read_bytes(source + done, chunk)?;
            self.region.write_bytes(destination + done, chunk)?;
            done += chunk.len();
        }
        self.show(destination, stride);
        Ok(())
    }

    fn draw_glyph(&self, col: u32, row: u32, byte: u8) -> Result<(), FramebufferError> {
        let glyph = crate::font::glyph(byte);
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
            self.show_glyph_row(base_x, y)?;
        }
        Ok(())
    }

    fn show_glyph_row(&self, x: u32, y: u32) -> Result<(), FramebufferError> {
        let bytes = BYTES_PER_PIXEL as usize;
        let width = GLYPH_WIDTH.min(self.info.width.saturating_sub(x));
        let start = self.row_offset(y)? + x as usize * bytes;
        self.show(start, width as usize * bytes);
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

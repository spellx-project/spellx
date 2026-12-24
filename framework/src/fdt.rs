// SPDX-License-Identifier: GPL-2.0-only

use core::fmt;
use core::str;

use crate::irq::Irq;
use crate::mmio::MmioRegion;
use crate::resources::Resources;

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

const HEADER_LEN: usize = 40;

/// Maximum nesting depth accepted while validating or walking a devicetree.
///
/// The live firmware trees and QEMU trees are much shallower; this only bounds
/// iterator state so tree walking does not need allocation or a node table.
pub const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FdtError {
    Truncated,
    InvalidMagic,
    InvalidHeader,
    InvalidOffset,
    InvalidString,
    InvalidUtf8,
    UnexpectedToken,
    UnexpectedEnd,
    MissingRoot,
    MultipleRoots,
    TooDeep,
    MissingEnd,
}

impl fmt::Display for FdtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "truncated devicetree",
            Self::InvalidMagic => "invalid devicetree magic",
            Self::InvalidHeader => "invalid devicetree header",
            Self::InvalidOffset => "invalid devicetree block offset",
            Self::InvalidString => "invalid devicetree string",
            Self::InvalidUtf8 => "invalid UTF-8 in devicetree",
            Self::UnexpectedToken => "unexpected devicetree token",
            Self::UnexpectedEnd => "unexpected devicetree node end",
            Self::MissingRoot => "devicetree has no root node",
            Self::MultipleRoots => "devicetree has multiple root nodes",
            Self::TooDeep => "devicetree nesting is too deep",
            Self::MissingEnd => "devicetree is missing its end token",
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Node<'a> {
    fdt: Fdt<'a>,
    name: &'a str,
    index: usize,
    parent: Option<usize>,
    parent_name: Option<&'a str>,
    token_offset: usize,
    props_start: usize,
    parent_addr_cells: u32,
    parent_size_cells: u32,
    inherited_interrupt_parent: Option<u32>,
    depth: usize,
}

impl<'a> Node<'a> {
    pub fn name(&self) -> &'a str {
        self.name
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn parent_index(&self) -> Option<usize> {
        self.parent
    }

    pub fn parent_name(&self) -> Option<&'a str> {
        self.parent_name
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn phandle(&self) -> Option<u32> {
        self.u32_property("phandle")
            .or_else(|| self.u32_property("linux,phandle"))
    }

    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        let struct_block = self.fdt.struct_block;
        let strings = self.fdt.strings;
        let mut pos = self.props_start;
        while pos.checked_add(4)? <= struct_block.len() {
            let token = be32_at(struct_block, pos)?;
            pos += 4;
            match token {
                FDT_PROP => {
                    if pos.checked_add(8)? > struct_block.len() {
                        return None;
                    }
                    let len = be32_at(struct_block, pos)? as usize;
                    pos += 4;
                    let nameoff = be32_at(struct_block, pos)? as usize;
                    pos += 4;
                    let value_end = pos.checked_add(len)?;
                    if value_end > struct_block.len() {
                        return None;
                    }
                    let prop_name = cstr_at(strings, nameoff)?;
                    let value = struct_block.get(pos..value_end)?;
                    if prop_name == name {
                        return Some(value);
                    }
                    pos = align4(value_end)?;
                    if pos > struct_block.len() {
                        return None;
                    }
                }
                FDT_NOP => {}
                _ => return None,
            }
        }
        None
    }

    pub fn u32_property(&self, name: &str) -> Option<u32> {
        let value = self.property(name)?;
        be32_at(value, 0)
    }

    pub fn compatibles(&self) -> Compatibles<'a> {
        Compatibles {
            bytes: self.property("compatible").unwrap_or(&[]),
        }
    }

    pub fn mmio(&self) -> Option<MmioRegion> {
        let region = self.regions().next()?;
        Some(MmioRegion::device(region.base, region.len))
    }

    pub fn regions(&self) -> Regions<'a> {
        Regions {
            value: self.property("reg").unwrap_or(&[]),
            addr_cells: self.parent_addr_cells,
            size_cells: self.parent_size_cells,
            offset: 0,
        }
    }

    fn interrupt_parent_node(&self) -> Option<Node<'a>> {
        let phandle = self
            .u32_property("interrupt-parent")
            .or(self.inherited_interrupt_parent)?;
        self.fdt.node_by_phandle(phandle)
    }

    fn interrupt_number(&self) -> Option<u32> {
        let interrupts = self.property("interrupts")?;
        let controller = self.interrupt_parent_node()?;
        let cells = controller.u32_property("#interrupt-cells").unwrap_or(1);
        parse_interrupt(interrupts, cells)
    }

    pub fn interrupt_specifier(&self) -> Option<class_irq::InterruptSpecifier> {
        let controller = self.interrupt_parent_node()?;
        let cells = controller.u32_property("#interrupt-cells").unwrap_or(1);
        let cell_count = usize::try_from(cells).ok()?.min(4);
        if cell_count == 0 {
            return None;
        }
        let interrupts = self.property("interrupts")?;
        let byte_len = cell_count.checked_mul(4)?;
        let value = interrupts.get(..byte_len)?;
        let mut parsed = [0u32; 4];
        for (index, chunk) in value.as_chunks::<4>().0.iter().enumerate() {
            let slot = parsed.get_mut(index)?;
            *slot = u32::from_be_bytes(*chunk);
        }
        class_irq::InterruptSpecifier::new(parsed.get(..cell_count)?).ok()
    }

    pub fn irq(&self) -> Option<Irq> {
        crate::irq::from_specifier(self.interrupt_specifier(), self.interrupt_number())
    }

    pub fn resources(&self) -> Resources {
        let mut regions = self.regions();
        let first = regions.next();
        let second = regions.next();
        Resources {
            mmio: first.map(|region| MmioRegion::device(region.base, region.len)),
            mmio2: second.map(|region| MmioRegion::device(region.base, region.len)),
            irq: self.irq(),
            dma: None,
        }
    }
}

pub struct Compatibles<'a> {
    bytes: &'a [u8],
}

impl<'a> Iterator for Compatibles<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        loop {
            if self.bytes.is_empty() {
                return None;
            }
            let (chunk, rest) = match self.bytes.iter().position(|&byte| byte == 0) {
                Some(index) => {
                    let chunk = self.bytes.get(..index)?;
                    let rest = self.bytes.get(index + 1..).unwrap_or(&[]);
                    (chunk, rest)
                }
                None => (self.bytes, &[] as &[u8]),
            };
            self.bytes = rest;
            if chunk.is_empty() {
                continue;
            }
            if let Ok(value) = str::from_utf8(chunk) {
                return Some(value);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reg {
    pub base: usize,
    pub len: usize,
}

pub struct Regions<'a> {
    value: &'a [u8],
    addr_cells: u32,
    size_cells: u32,
    offset: usize,
}

impl Iterator for Regions<'_> {
    type Item = Reg;

    fn next(&mut self) -> Option<Reg> {
        let region = self.parse_next();
        if region.is_none() {
            self.offset = self.value.len();
        }
        region
    }
}

impl Regions<'_> {
    fn parse_next(&mut self) -> Option<Reg> {
        let addr_bytes = usize::try_from(self.addr_cells).ok()?.checked_mul(4)?;
        let size_bytes = usize::try_from(self.size_cells).ok()?.checked_mul(4)?;
        let entry_bytes = addr_bytes.checked_add(size_bytes)?;
        if entry_bytes == 0 {
            return None;
        }
        let next = self.offset.checked_add(entry_bytes)?;
        if next > self.value.len() {
            return None;
        }
        let size_offset = self.offset.checked_add(addr_bytes)?;
        let base = read_cells(self.value, self.offset, self.addr_cells)?;
        let len = read_cells(self.value, size_offset, self.size_cells)?;
        let base = usize::try_from(base).ok()?;
        let len = usize::try_from(len).ok()?;
        self.offset = next;
        Some(Reg { base, len })
    }
}

#[derive(Clone, Copy, Debug)]
struct DepthEntry<'a> {
    name: &'a str,
    index: usize,
    addr_cells: u32,
    size_cells: u32,
    interrupt_parent: Option<u32>,
}

impl<'a> DepthEntry<'a> {
    const EMPTY: Self = Self {
        name: "",
        index: 0,
        addr_cells: 2,
        size_cells: 1,
        interrupt_parent: None,
    };
}

/// Iterates nodes in pre-order directly from the flattened devicetree token
/// stream, keeping only the state for the current ancestor chain.
pub struct Nodes<'a> {
    fdt: Fdt<'a>,
    pos: usize,
    depth: usize,
    node_count: usize,
    stack: [DepthEntry<'a>; MAX_DEPTH],
    finished: bool,
}

impl<'a> Nodes<'a> {
    fn new(fdt: Fdt<'a>, pos: usize) -> Self {
        Self {
            fdt,
            pos,
            depth: 0,
            node_count: 0,
            stack: [DepthEntry::EMPTY; MAX_DEPTH],
            finished: false,
        }
    }

    fn stop(&mut self) -> Option<Node<'a>> {
        self.finished = true;
        None
    }
}

impl<'a> Iterator for Nodes<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        if self.finished {
            return None;
        }
        let data = self.fdt.struct_block;
        loop {
            if self.pos.checked_add(4)? > data.len() {
                return self.stop();
            }
            let token_pos = self.pos;
            let token = be32_at(data, self.pos)?;
            self.pos += 4;
            match token {
                FDT_PROP => {
                    if self.depth == 0 || self.pos.checked_add(8)? > data.len() {
                        return self.stop();
                    }
                    let len = be32_at(data, self.pos)? as usize;
                    self.pos += 4;
                    let nameoff = be32_at(data, self.pos)? as usize;
                    self.pos += 4;
                    let value_end = self.pos.checked_add(len)?;
                    if value_end > data.len() {
                        return self.stop();
                    }
                    let Some(name) = cstr_at(self.fdt.strings, nameoff) else {
                        return self.stop();
                    };
                    let Some(value) = data.get(self.pos..value_end) else {
                        return self.stop();
                    };
                    if let Some(entry) = self.stack.get_mut(self.depth - 1) {
                        match name {
                            "#address-cells" => {
                                if let Some(cells) = be32_at(value, 0) {
                                    entry.addr_cells = cells;
                                }
                            }
                            "#size-cells" => {
                                if let Some(cells) = be32_at(value, 0) {
                                    entry.size_cells = cells;
                                }
                            }
                            "interrupt-parent" => {
                                if let Some(phandle) = be32_at(value, 0) {
                                    entry.interrupt_parent = Some(phandle);
                                }
                            }
                            _ => {}
                        }
                    }
                    let Some(next) = align4(value_end) else {
                        return self.stop();
                    };
                    if next > data.len() {
                        return self.stop();
                    }
                    self.pos = next;
                }
                FDT_NOP => {}
                FDT_BEGIN_NODE => {
                    if self.depth >= MAX_DEPTH {
                        return self.stop();
                    }
                    let name_start = self.pos;
                    let Some(name_end) = data
                        .get(name_start..)?
                        .iter()
                        .position(|&byte| byte == 0)
                        .map(|offset| name_start + offset)
                    else {
                        return self.stop();
                    };
                    let Some(name_bytes) = data.get(name_start..name_end) else {
                        return self.stop();
                    };
                    let Ok(name) = str::from_utf8(name_bytes) else {
                        return self.stop();
                    };
                    let Some(props_start) = align4(name_end + 1) else {
                        return self.stop();
                    };
                    if props_start > data.len() {
                        return self.stop();
                    }
                    let level = self.depth;
                    let (parent, parent_name, parent_addr_cells, parent_size_cells, inherited) =
                        if level > 0 {
                            let Some(entry) = self.stack.get(level - 1) else {
                                return self.stop();
                            };
                            (
                                Some(entry.index),
                                Some(entry.name),
                                entry.addr_cells,
                                entry.size_cells,
                                entry.interrupt_parent,
                            )
                        } else {
                            (None, None, 2, 1, None)
                        };
                    let index = self.node_count;
                    self.node_count += 1;
                    if let Some(entry) = self.stack.get_mut(level) {
                        *entry = DepthEntry {
                            name,
                            index,
                            addr_cells: 2,
                            size_cells: 1,
                            interrupt_parent: inherited,
                        };
                    }
                    self.depth = level + 1;
                    self.pos = props_start;
                    return Some(Node {
                        fdt: self.fdt,
                        name,
                        index,
                        parent,
                        parent_name,
                        token_offset: token_pos,
                        props_start,
                        parent_addr_cells,
                        parent_size_cells,
                        inherited_interrupt_parent: inherited,
                        depth: level,
                    });
                }
                FDT_END_NODE => {
                    if self.depth == 0 {
                        return self.stop();
                    }
                    self.depth -= 1;
                    if self.depth == 0 {
                        return self.stop();
                    }
                }
                FDT_END => return self.stop(),
                _ => return self.stop(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Fdt<'a> {
    struct_block: &'a [u8],
    strings: &'a [u8],
}

impl<'a> Fdt<'a> {
    pub const fn empty() -> Self {
        Self {
            struct_block: &[],
            strings: &[],
        }
    }

    pub fn parse(data: &'a [u8]) -> Result<Self, FdtError> {
        let mut fdt = Self::empty();
        fdt.parse_into(data)?;
        Ok(fdt)
    }

    /// Validates `data` and records its blocks without copying a node table.
    pub fn parse_into(&mut self, data: &'a [u8]) -> Result<(), FdtError> {
        self.struct_block = &[];
        self.strings = &[];
        if data.len() < HEADER_LEN {
            return Err(FdtError::Truncated);
        }
        if be32_at(data, 0) != Some(FDT_MAGIC) {
            return Err(FdtError::InvalidMagic);
        }
        let totalsize = be32_at(data, 4).ok_or(FdtError::Truncated)? as usize;
        if totalsize < HEADER_LEN || totalsize > data.len() {
            return Err(FdtError::InvalidHeader);
        }
        let off_struct = be32_at(data, 8).ok_or(FdtError::Truncated)? as usize;
        let off_strings = be32_at(data, 12).ok_or(FdtError::Truncated)? as usize;
        let size_strings = be32_at(data, 32).ok_or(FdtError::Truncated)? as usize;
        let size_struct = be32_at(data, 36).ok_or(FdtError::Truncated)? as usize;

        if !off_struct.is_multiple_of(4) {
            return Err(FdtError::InvalidOffset);
        }
        let struct_end = off_struct
            .checked_add(size_struct)
            .ok_or(FdtError::InvalidOffset)?;
        if struct_end > totalsize || struct_end > data.len() {
            return Err(FdtError::InvalidOffset);
        }
        let strings_end = off_strings
            .checked_add(size_strings)
            .ok_or(FdtError::InvalidOffset)?;
        if strings_end > totalsize || strings_end > data.len() {
            return Err(FdtError::InvalidOffset);
        }
        let struct_block = data
            .get(off_struct..struct_end)
            .ok_or(FdtError::InvalidOffset)?;
        let strings = data
            .get(off_strings..strings_end)
            .ok_or(FdtError::InvalidOffset)?;

        let mut node_count = 0usize;
        let mut depth = 0usize;
        let mut pos = 0usize;

        loop {
            if pos.checked_add(4).ok_or(FdtError::Truncated)? > struct_block.len() {
                return Err(FdtError::MissingEnd);
            }
            let token = be32_at(struct_block, pos).ok_or(FdtError::Truncated)?;
            pos += 4;

            match token {
                FDT_BEGIN_NODE => {
                    if depth == 0 && node_count > 0 {
                        return Err(FdtError::MultipleRoots);
                    }
                    if depth >= MAX_DEPTH {
                        return Err(FdtError::TooDeep);
                    }
                    let tail = struct_block.get(pos..).ok_or(FdtError::Truncated)?;
                    let name_end = tail
                        .iter()
                        .position(|&byte| byte == 0)
                        .map(|offset| pos + offset)
                        .ok_or(FdtError::InvalidString)?;
                    let name_bytes = struct_block
                        .get(pos..name_end)
                        .ok_or(FdtError::InvalidString)?;
                    str::from_utf8(name_bytes).map_err(|_| FdtError::InvalidUtf8)?;
                    pos = align4(name_end + 1).ok_or(FdtError::Truncated)?;
                    if pos > struct_block.len() {
                        return Err(FdtError::Truncated);
                    }
                    node_count += 1;
                    depth += 1;
                }
                FDT_END_NODE => {
                    if depth == 0 {
                        return Err(FdtError::UnexpectedEnd);
                    }
                    depth -= 1;
                }
                FDT_PROP => {
                    if depth == 0 {
                        return Err(FdtError::UnexpectedToken);
                    }
                    if pos.checked_add(8).ok_or(FdtError::Truncated)? > struct_block.len() {
                        return Err(FdtError::Truncated);
                    }
                    let len = be32_at(struct_block, pos).ok_or(FdtError::Truncated)? as usize;
                    pos += 4;
                    let nameoff = be32_at(struct_block, pos).ok_or(FdtError::Truncated)? as usize;
                    pos += 4;
                    let value_end = pos.checked_add(len).ok_or(FdtError::Truncated)?;
                    if value_end > struct_block.len() {
                        return Err(FdtError::Truncated);
                    }
                    cstr_at(strings, nameoff).ok_or(FdtError::InvalidString)?;
                    pos = align4(value_end).ok_or(FdtError::Truncated)?;
                    if pos > struct_block.len() {
                        return Err(FdtError::Truncated);
                    }
                }
                FDT_NOP => {}
                FDT_END => {
                    if depth != 0 {
                        return Err(FdtError::UnexpectedEnd);
                    }
                    if node_count == 0 {
                        return Err(FdtError::MissingRoot);
                    }
                    break;
                }
                _ => return Err(FdtError::UnexpectedToken),
            }
        }

        self.struct_block = struct_block;
        self.strings = strings;
        Ok(())
    }

    pub fn root(&self) -> Option<Node<'a>> {
        self.nodes().next()
    }

    pub fn nodes(&self) -> Nodes<'a> {
        Nodes::new(*self, 0)
    }

    /// Walks the node at `root` and its descendants without visiting earlier
    /// siblings or ancestors.
    pub fn subtree(&self, root: Node<'a>) -> Nodes<'a> {
        Nodes::new(*self, root.token_offset)
    }

    pub fn node(&self, index: usize) -> Option<Node<'a>> {
        self.nodes().find(|node| node.index() == index)
    }

    pub fn find_by_path(&self, path: &str) -> Option<Node<'a>> {
        let mut segments = [""; MAX_DEPTH];
        let mut count = 0usize;
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            let slot = segments.get_mut(count)?;
            *slot = segment;
            count += 1;
        }
        if count == 0 {
            return self.root();
        }
        let mut path_names = [""; MAX_DEPTH];
        for node in self.nodes() {
            if node.depth() == 0 {
                continue;
            }
            let slot = path_names.get_mut(node.depth())?;
            *slot = node.name();
            if node.depth() != count {
                continue;
            }
            if path_names.get(1..=count)? == segments.get(..count)? {
                return Some(node);
            }
        }
        None
    }

    pub fn node_by_phandle(&self, phandle: u32) -> Option<Node<'a>> {
        self.nodes().find(|node| node.phandle() == Some(phandle))
    }
}

fn read_cells(value: &[u8], offset: usize, cells: u32) -> Option<u64> {
    let cells_usize = usize::try_from(cells).ok()?;
    if cells_usize > 4 {
        return None;
    }
    let bytes = cells_usize.checked_mul(4)?;
    let end = offset.checked_add(bytes)?;
    if end > value.len() {
        return None;
    }
    let mut result = 0u128;
    for cell_index in 0..cells_usize {
        let cell_offset = offset.checked_add(cell_index.checked_mul(4)?)?;
        let cell = be32_at(value, cell_offset)?;
        result = (result << 32) | u128::from(cell);
    }
    u64::try_from(result).ok()
}

fn parse_interrupt(value: &[u8], cells: u32) -> Option<u32> {
    match cells {
        1 => be32_at(value, 0),
        3 => {
            let kind = be32_at(value, 0)?;
            let number = be32_at(value, 4)?;
            let _flags = be32_at(value, 8)?;
            match kind {
                0 => 32u32.checked_add(number),
                1 => 16u32.checked_add(number),
                _ => Some(number),
            }
        }
        _ => None,
    }
}

fn be32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let value = bytes.get(offset..end)?;
    let array: [u8; 4] = value.try_into().ok()?;
    Some(u32::from_be_bytes(array))
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|aligned| aligned & !3)
}

fn cstr_at(strings: &[u8], offset: usize) -> Option<&str> {
    let tail = strings.get(offset..)?;
    let len = tail.iter().position(|&byte| byte == 0)?;
    str::from_utf8(tail.get(..len)?).ok()
}

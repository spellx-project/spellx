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

// The live A30s firmware devicetree has 839 nodes.
pub const MAX_NODES: usize = 1024;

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
    TooManyNodes,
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
            Self::TooManyNodes => "devicetree has too many nodes",
            Self::MissingEnd => "devicetree is missing its end token",
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Node<'a> {
    struct_block: &'a [u8],
    strings: &'a [u8],
    name: &'a str,
    index: usize,
    parent: Option<usize>,
    phandle: Option<u32>,
    props_start: usize,
    props_end: usize,
    addr_cells: u32,
    size_cells: u32,
    parent_addr_cells: u32,
    parent_size_cells: u32,
    mmio_base: Option<usize>,
    mmio_len: Option<usize>,
    irq_number: Option<u32>,
    interrupt_cells: [u32; 4],
    interrupt_cell_count: u8,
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

    pub fn phandle(&self) -> Option<u32> {
        self.phandle
    }

    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        let mut pos = self.props_start;
        let end = self.props_end;
        while pos < end {
            if pos.checked_add(4)? > end {
                return None;
            }
            let token = be32_at(self.struct_block, pos)?;
            pos += 4;
            match token {
                FDT_PROP => {
                    if pos.checked_add(8)? > end {
                        return None;
                    }
                    let len = be32_at(self.struct_block, pos)? as usize;
                    pos += 4;
                    let nameoff = be32_at(self.struct_block, pos)? as usize;
                    pos += 4;
                    let value_end = pos.checked_add(len)?;
                    if value_end > end || value_end > self.struct_block.len() {
                        return None;
                    }
                    let prop_name = cstr_at(self.strings, nameoff)?;
                    let value = &self.struct_block[pos..value_end];
                    if prop_name == name {
                        return Some(value);
                    }
                    pos = align4(value_end)?;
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
        let base = self.mmio_base?;
        let len = self.mmio_len?;
        Some(MmioRegion::device(base, len))
    }

    pub fn regions(&self) -> Regions<'a> {
        Regions {
            value: self.property("reg").unwrap_or(&[]),
            addr_cells: self.parent_addr_cells,
            size_cells: self.parent_size_cells,
            offset: 0,
        }
    }

    pub fn interrupt_specifier(&self) -> Option<class_irq::InterruptSpecifier> {
        class_irq::InterruptSpecifier::new(
            self.interrupt_cells
                .get(..usize::from(self.interrupt_cell_count))?,
        )
        .ok()
    }

    pub fn irq(&self) -> Option<Irq> {
        crate::irq::from_specifier(self.interrupt_specifier(), self.irq_number)
    }

    pub fn resources(&self) -> Resources {
        let mut regions = self.regions();
        let first = regions.next();
        let second = regions.next();
        Resources {
            mmio: first.map(|region| MmioRegion::device(region.base, region.len)),
            mmio2: second.map(|region| MmioRegion::device(region.base, region.len)),
            irq: self.irq(),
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
                Some(index) => (&self.bytes[..index], &self.bytes[index + 1..]),
                None => (self.bytes, &self.bytes[..0]),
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

impl<'a> Iterator for Regions<'a> {
    type Item = Reg;

    fn next(&mut self) -> Option<Reg> {
        let region = self.parse_next();
        if region.is_none() {
            self.offset = self.value.len();
        }
        region
    }
}

impl<'a> Regions<'a> {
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

#[derive(Debug)]
pub struct Fdt<'a> {
    nodes: [Node<'a>; MAX_NODES],
    node_count: usize,
}

const fn empty_node<'a>() -> Node<'a> {
    Node {
        struct_block: &[],
        strings: &[],
        name: "",
        index: 0,
        parent: None,
        phandle: None,
        props_start: 0,
        props_end: 0,
        addr_cells: 2,
        size_cells: 1,
        parent_addr_cells: 2,
        parent_size_cells: 1,
        mmio_base: None,
        mmio_len: None,
        irq_number: None,
        interrupt_cells: [0; 4],
        interrupt_cell_count: 0,
    }
}

impl<'a> Fdt<'a> {
    pub const fn empty() -> Self {
        Self {
            nodes: [empty_node(); MAX_NODES],
            node_count: 0,
        }
    }

    // Host tools and tests use this wrapper; kernel boot paths call
    // parse_into with storage outside the stack.
    #[allow(clippy::large_unopt_stack_frames)]
    pub fn parse(data: &'a [u8]) -> Result<Self, FdtError> {
        let mut fdt = Self::empty();
        fdt.parse_into(data)?;
        Ok(fdt)
    }

    /// Parses `data` directly into this value so the node table is not copied
    /// through several by-value return temporaries on the kernel stack.
    pub fn parse_into(&mut self, data: &'a [u8]) -> Result<(), FdtError> {
        self.node_count = 0;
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
        let struct_block = &data[off_struct..struct_end];
        let strings = &data[off_strings..strings_end];

        let mut node_count = 0usize;
        let mut stack = [0usize; MAX_NODES];
        let mut depth = 0usize;
        let mut pos = 0usize;

        loop {
            if pos.checked_add(4).ok_or(FdtError::Truncated)? > struct_block.len() {
                return Err(FdtError::MissingEnd);
            }
            let token_pos = pos;
            let token = be32_at(struct_block, pos).ok_or(FdtError::Truncated)?;
            pos += 4;

            match token {
                FDT_BEGIN_NODE => {
                    if depth == 0 && node_count > 0 {
                        return Err(FdtError::MultipleRoots);
                    }
                    if node_count >= MAX_NODES {
                        return Err(FdtError::TooManyNodes);
                    }
                    if let Some(parent) = depth.checked_sub(1).map(|slot| stack[slot]) {
                        if self.nodes[parent].props_end == usize::MAX {
                            self.nodes[parent].props_end = token_pos;
                        }
                    }
                    let name_end = struct_block[pos..]
                        .iter()
                        .position(|&byte| byte == 0)
                        .map(|offset| pos + offset)
                        .ok_or(FdtError::InvalidString)?;
                    let name = str::from_utf8(&struct_block[pos..name_end])
                        .map_err(|_| FdtError::InvalidUtf8)?;
                    pos = align4(name_end + 1).ok_or(FdtError::Truncated)?;
                    if pos > struct_block.len() {
                        return Err(FdtError::Truncated);
                    }
                    let parent = depth.checked_sub(1).map(|slot| stack[slot]);
                    let index = node_count;
                    self.nodes[index] = Node {
                        struct_block,
                        strings,
                        name,
                        index,
                        parent,
                        phandle: None,
                        props_start: pos,
                        props_end: usize::MAX,
                        addr_cells: 2,
                        size_cells: 1,
                        parent_addr_cells: 2,
                        parent_size_cells: 1,
                        mmio_base: None,
                        mmio_len: None,
                        irq_number: None,
                        interrupt_cells: [0; 4],
                        interrupt_cell_count: 0,
                    };
                    node_count += 1;
                    stack[depth] = index;
                    depth += 1;
                }
                FDT_END_NODE => {
                    if depth == 0 {
                        return Err(FdtError::UnexpectedEnd);
                    }
                    depth -= 1;
                    let index = stack[depth];
                    if self.nodes[index].props_end == usize::MAX {
                        self.nodes[index].props_end = token_pos;
                    }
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
                    let value = &struct_block[pos..value_end];
                    let name = cstr_at(strings, nameoff).ok_or(FdtError::InvalidString)?;
                    let index = stack[depth - 1];
                    match name {
                        "phandle" | "linux,phandle" => {
                            if let Some(phandle) = be32_at(value, 0) {
                                self.nodes[index].phandle = Some(phandle);
                            }
                        }
                        "#address-cells" => {
                            if let Some(cells) = be32_at(value, 0) {
                                self.nodes[index].addr_cells = cells;
                            }
                        }
                        "#size-cells" => {
                            if let Some(cells) = be32_at(value, 0) {
                                self.nodes[index].size_cells = cells;
                            }
                        }
                        _ => {}
                    }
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

        for index in 0..node_count {
            compute_mmio(&mut self.nodes[..node_count], index);
            compute_irq(&mut self.nodes[..node_count], index);
        }

        self.node_count = node_count;
        Ok(())
    }

    pub fn root(&self) -> Node<'a> {
        self.nodes[0]
    }

    pub fn nodes(&self) -> &[Node<'a>] {
        &self.nodes[..self.node_count]
    }

    pub fn node(&self, index: usize) -> Option<Node<'a>> {
        if index < self.node_count {
            Some(self.nodes[index])
        } else {
            None
        }
    }

    pub fn find_by_path(&self, path: &str) -> Option<Node<'a>> {
        if self.node_count == 0 {
            return None;
        }
        let mut current = 0usize;
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            let mut found = None;
            for (index, node) in self.nodes[..self.node_count].iter().enumerate() {
                if node.parent == Some(current) && node.name == segment {
                    found = Some(index);
                    break;
                }
            }
            current = found?;
        }
        Some(self.nodes[current])
    }

    pub fn node_by_phandle(&self, phandle: u32) -> Option<Node<'a>> {
        find_by_phandle(&self.nodes[..self.node_count], phandle)
    }
}

fn compute_mmio(nodes: &mut [Node<'_>], index: usize) {
    let (addr_cells, size_cells) = match nodes[index].parent {
        Some(parent) => (nodes[parent].addr_cells, nodes[parent].size_cells),
        None => (2, 1),
    };
    nodes[index].parent_addr_cells = addr_cells;
    nodes[index].parent_size_cells = size_cells;
    let first = nodes[index].regions().next();
    if let Some(region) = first {
        nodes[index].mmio_base = Some(region.base);
        nodes[index].mmio_len = Some(region.len);
    }
}

fn compute_irq(nodes: &mut [Node<'_>], index: usize) {
    let interrupts = match nodes[index].property("interrupts") {
        Some(value) => value,
        None => return,
    };
    let mut parent_phandle = None;
    let mut current = Some(index);
    while let Some(node_index) = current {
        if let Some(phandle) = nodes[node_index].u32_property("interrupt-parent") {
            parent_phandle = Some(phandle);
            break;
        }
        current = nodes[node_index].parent;
    }
    let phandle = match parent_phandle {
        Some(phandle) => phandle,
        None => return,
    };
    let controller = match find_by_phandle(&nodes[..index], phandle)
        .or_else(|| find_by_phandle(&nodes[index + 1..], phandle))
    {
        Some(controller) => controller,
        None => return,
    };
    let cells = controller.u32_property("#interrupt-cells").unwrap_or(1);
    if let Some(number) = parse_interrupt(interrupts, cells) {
        nodes[index].irq_number = Some(number);
    }
    let cell_count = usize::try_from(cells).unwrap_or(0).min(4);
    let byte_len = cell_count.saturating_mul(4);
    if let Some(value) = interrupts.get(..byte_len) {
        let mut parsed = [0u32; 4];
        let mut valid = true;
        for (slot, chunk) in parsed.iter_mut().zip(value.as_chunks::<4>().0) {
            if chunk.len() != 4 {
                valid = false;
                break;
            }
            *slot = u32::from_be_bytes(*chunk);
        }
        if valid {
            nodes[index].interrupt_cells = parsed;
            nodes[index].interrupt_cell_count = u8::try_from(cell_count).unwrap_or(0);
        }
    }
}

fn find_by_phandle<'a>(nodes: &[Node<'a>], phandle: u32) -> Option<Node<'a>> {
    nodes
        .iter()
        .copied()
        .find(|node| node.phandle == Some(phandle))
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
        let cell = be32_at(value, offset + cell_index * 4)?;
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
    if end > bytes.len() {
        return None;
    }
    Some(u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]))
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|aligned| aligned & !3)
}

fn cstr_at(strings: &[u8], offset: usize) -> Option<&str> {
    let tail = strings.get(offset..)?;
    let len = tail.iter().position(|&byte| byte == 0)?;
    str::from_utf8(&tail[..len]).ok()
}

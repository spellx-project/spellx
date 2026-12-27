// SPDX-License-Identifier: GPL-2.0-only

//! Partitions and the files on them.

use crate::Terminal;
use runtime::{abi, Ring};

/// Our own, next to those of the kernel.
pub const NOT_A_FILE: i64 = -1000;
const BUFFER: usize = 4096;
const FILE_RIGHTS: u32 = abi::RIGHT_READ | abi::RIGHT_EXECUTE;

pub struct Disk {
    disks: u64,
    ring: Ring,
    /// The kernel writes here what it reads from a disk.
    memory: u64,
    address: u64,
    /// The first folder of the partition in use.
    root: Option<u64>,
}

impl Disk {
    pub fn new(disks: u64) -> Result<Self, i64> {
        let memory = runtime::memory_create(BUFFER)?;
        Ok(Self {
            disks,
            ring: Ring::create(8)?,
            memory,
            address: runtime::memory_map(memory)?,
            root: None,
        })
    }

    pub fn list_partitions(&self, terminal: Terminal) -> Result<(), i64> {
        for index in 0.. {
            let (partition, info) = match runtime::partition_open(self.disks, index) {
                Ok(found) => found,
                Err(abi::ERR_NOT_FOUND) if index != 0 => break,
                Err(abi::ERR_NOT_FOUND) => {
                    terminal.show(b"no partitions\n");
                    break;
                }
                Err(error) => return Err(error),
            };
            let _ = runtime::handle_close(partition);
            terminal.show_number(index);
            terminal.show(b"  ");
            terminal.show(info.name());
            terminal.show(b", disk ");
            terminal.show_number(u64::from(info.disk));
            terminal.show(b", ");
            terminal.show_number(info.blocks.saturating_mul(u64::from(info.block_size)) >> 10);
            terminal.show(b" KiB\n");
        }
        Ok(())
    }

    /// Takes a partition by its name or number.
    pub fn choose(&mut self, wanted: &[u8]) -> Result<(), i64> {
        let number = parse_number(wanted);
        for index in 0.. {
            let (partition, info) = runtime::partition_open(self.disks, index)?;
            if info.name() != wanted && number != Some(index) {
                let _ = runtime::handle_close(partition);
                continue;
            }
            let opened = if self.ring.push_file_system_open(0, partition, FILE_RIGHTS) {
                self.finish()
            } else {
                Err(abi::ERR_NO_SPACE)
            };
            let _ = runtime::handle_close(partition);
            if let Some(old) = self.root.replace(opened?.handles[0]) {
                let _ = runtime::handle_close(old);
            }
            break;
        }
        Ok(())
    }

    pub fn list(&mut self, terminal: Terminal, path: &[u8]) -> Result<(), i64> {
        self.with_file(path, true, |disk, folder| {
            let mut position = 0;
            loop {
                let length = disk.read(|ring, memory| {
                    ring.push_directory_read(0, folder, position, memory, 0, BUFFER as u64)
                })?;
                if length == 0 {
                    return Ok(());
                }
                let mut bytes = [0; BUFFER];
                let mut entries = disk.copy(&mut bytes, length);
                while let Some(entry) = abi::DirectoryEntry::take(&mut entries) {
                    position = entry.next;
                    terminal.show(entry.name);
                    terminal.show(match entry.kind {
                        abi::KIND_DIRECTORY => b"/\n",
                        abi::KIND_SYMBOLIC_LINK => b"@\n",
                        _ => b"\n",
                    });
                }
            }
        })
    }

    pub fn print(&mut self, terminal: Terminal, path: &[u8]) -> Result<(), i64> {
        self.with_file(path, false, |disk, file| {
            let mut position = 0;
            loop {
                let length = disk.read(|ring, memory| {
                    ring.push_file_read(0, file, position, memory, 0, BUFFER as u64)
                })?;
                if length == 0 {
                    return Ok(());
                }
                let mut bytes = [0; BUFFER];
                terminal.show(disk.copy(&mut bytes, length));
                position += length as u64;
            }
        })
    }

    /// Reads a whole file, to start it.
    pub fn load(&mut self, path: &[u8]) -> Result<u64, i64> {
        self.with_file(path, false, |disk, file| {
            if !disk.ring.push_file_load(0, file) {
                return Err(abi::ERR_NO_SPACE);
            }
            Ok(disk.finish()?.handles[0])
        })
    }

    /// Opens the path, which starts at the partition in use, for as long as `work` takes. Only
    /// if `folder` is set, that can be a folder.
    fn with_file<T>(
        &mut self,
        path: &[u8],
        folder: bool,
        work: impl FnOnce(&mut Self, u64) -> Result<T, i64>,
    ) -> Result<T, i64> {
        let root = self.root.ok_or(abi::ERR_NOT_FOUND)?;
        let path = path.strip_prefix(b"/").unwrap_or(path);
        let path = path.strip_suffix(b"/").unwrap_or(path);
        if path.is_empty() {
            return if folder { work(self, root) } else { Err(NOT_A_FILE) };
        }
        if !self.ring.push_open(0, root, path, FILE_RIGHTS) {
            return Err(abi::ERR_NO_SPACE);
        }
        let opened = self.finish()?;
        let file = opened.handles[0];
        let result = if opened.kind == abi::KIND_DIRECTORY && !folder {
            Err(NOT_A_FILE)
        } else {
            work(self, file)
        };
        let _ = runtime::handle_close(file);
        result
    }

    fn read(&mut self, push: impl FnOnce(&mut Ring, u64) -> bool) -> Result<usize, i64> {
        if !push(&mut self.ring, self.memory) {
            return Err(abi::ERR_NO_SPACE);
        }
        Ok((self.finish()?.length as usize).min(BUFFER))
    }

    /// Waits for the only operation in the ring.
    fn finish(&mut self) -> Result<abi::Completion, i64> {
        loop {
            self.ring.enter(1)?;
            if let Some(done) = self.ring.pop_completion() {
                return if done.status == 0 { Ok(done) } else { Err(done.status) };
            }
        }
    }

    fn copy<'a>(&self, bytes: &'a mut [u8; BUFFER], length: usize) -> &'a [u8] {
        for (offset, part) in bytes[..length].chunks_mut(8).enumerate() {
            let number = runtime::read_u64(self.address, offset * 8).to_ne_bytes();
            part.copy_from_slice(&number[..part.len()]);
        }
        &bytes[..length]
    }
}

fn parse_number(text: &[u8]) -> Option<u64> {
    core::str::from_utf8(text).ok()?.parse().ok()
}

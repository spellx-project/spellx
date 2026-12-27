// SPDX-License-Identifier: GPL-2.0-only

//! Files and directories for programs.
//!
//! A ring operation on one becomes a `Work`. Normal tasks do it and not urgent ones, because
//! decompressing and hashing take so long that they have to take turns with programs.

use alloc::sync::Arc;
use alloc::vec::Vec;

use block::BlockError;
use framework::budget::Charge;
use framework::mm::paging::PAGE_SIZE;
use framework::mm::FrameSpan;
use framework::slab::SlabKey;
use framework::task::{Priority, SpawnError};
use framework::user_abi::{
    DirectoryEntry, ERR_DEVICE, ERR_INVALID_ARGUMENT, ERR_NOT_DIRECTORY, ERR_NOT_FOUND,
    ERR_NO_MEMORY, ERR_NO_SPACE, ERR_UNSUPPORTED, KIND_DIRECTORY, KIND_FILE, KIND_OTHER,
    KIND_SYMBOLIC_LINK, MAX_PATH,
};
use storage::cache::Cached;
use storage::erofs::{Entry, Erofs, FsError, Kind, Node};
use storage::hash_tree::{Checked, Root, TreeError, CACHE_SIZE};
use storage::Range;

use crate::transfers;
use crate::userland::{self, Through, MAX_MEMORY_BYTES};
use crate::workers::Workers;

/// Operations of one CPU that go on at the same time.
const TASKS_PER_CPU: usize = 4;
/// What is read at a time into memory of the kernel. A program could change its own memory
/// while the kernel still works with it.
const STEP: usize = 256 * 1024;
/// The bits of a position in a directory that count the entries of a block.
const ENTRY_BITS: u32 = 16;

struct FileSystem {
    image: Image,
    _charge: Charge,
}

enum Image {
    Plain(Erofs<Cached<Range>>),
    Checked(Erofs<Cached<Checked>>),
}

/// A file or a directory. The file system stays open as long as one of these exists.
#[derive(Clone)]
pub struct Opened {
    file_system: Arc<FileSystem>,
    node: Node,
}

impl Opened {
    /// The number for programs.
    pub fn kind(&self) -> u32 {
        number(self.node.kind)
    }

    pub fn size(&self) -> u64 {
        self.node.size
    }

    async fn open_file_system(
        range: Range,
        tree: Option<(Root, u64)>,
        charge: Charge,
    ) -> Result<Self, i64> {
        let (image, node) = match tree {
            None => {
                let erofs = Erofs::open(Cached::new(range)).await.map_err(error_code)?;
                let root = erofs.root().await.map_err(error_code)?;
                (Image::Plain(erofs), root)
            }
            Some((root, position)) => {
                let checked = Checked::open(range, position, root)
                    .await
                    .map_err(tree_error_code)?;
                let erofs = Erofs::open(Cached::new(checked))
                    .await
                    .map_err(error_code)?;
                let root = erofs.root().await.map_err(error_code)?;
                (Image::Checked(erofs), root)
            }
        };
        Ok(Self {
            file_system: Arc::new(FileSystem {
                image,
                _charge: charge,
            }),
            node,
        })
    }

    async fn find(&self, path: &[u8]) -> Result<Self, i64> {
        let node = match &self.file_system.image {
            Image::Plain(erofs) => erofs.find_below(self.node, path).await,
            Image::Checked(erofs) => erofs.find_below(self.node, path).await,
        };
        let node = node.map_err(error_code)?;
        if node.kind == Kind::Other {
            return Err(ERR_UNSUPPORTED);
        }
        Ok(Self {
            file_system: self.file_system.clone(),
            node,
        })
    }

    async fn read(&self, position: u64, output: &mut [u8]) -> Result<usize, i64> {
        let read = match &self.file_system.image {
            Image::Plain(erofs) => erofs.read(&self.node, position, output).await,
            Image::Checked(erofs) => erofs.read(&self.node, position, output).await,
        };
        read.map_err(error_code)
    }

    async fn entries(&self, block: u64) -> Result<Option<Vec<Entry>>, i64> {
        let entries = match &self.file_system.image {
            Image::Plain(erofs) => erofs.entries(&self.node, block).await,
            Image::Checked(erofs) => erofs.entries(&self.node, block).await,
        };
        entries.map_err(error_code)
    }
}

/// A part of a memory object. The memory stays allocated until the operation has ended, even
/// if the program has ended or closed its handle.
pub struct Place {
    pub memory: Arc<FrameSpan>,
    pub offset: usize,
    pub length: usize,
}

/// A path that only goes down. The program pays for it while it waits.
pub struct Path {
    bytes: Vec<u8>,
    _charge: Charge,
}

impl Path {
    /// Refuses the names `.` and `..`, which directories contain. With `..`, a program could
    /// leave the directory that it was given.
    pub fn new(bytes: Vec<u8>, charge: Charge) -> Option<Self> {
        let mut names = bytes
            .split(|byte| *byte == b'/')
            .filter(|name| !name.is_empty())
            .peekable();
        let some = names.peek().is_some() && bytes.len() <= MAX_PATH;
        let good = some && !names.any(is_dots);
        good.then_some(Self {
            bytes,
            _charge: charge,
        })
    }
}

fn is_dots(name: &[u8]) -> bool {
    matches!(name, b"." | b"..")
}

pub enum Action {
    OpenFileSystem {
        range: Range,
        /// What to check the image against, and where its hash tree starts.
        tree: Option<(Root, u64)>,
        rights: u32,
    },
    Open {
        directory: Opened,
        path: Path,
        rights: u32,
    },
    Read {
        file: Opened,
        position: u64,
        place: Place,
    },
    Load {
        file: Opened,
        rights: u32,
    },
    List {
        directory: Opened,
        position: u64,
        place: Place,
    },
}

/// What the program gets.
pub enum Outcome {
    Bytes(usize),
    Opened(Opened, u32),
    Loaded {
        memory: FrameSpan,
        charge: Charge,
        size: usize,
        rights: u32,
    },
}

pub struct Work {
    pub action: Action,
    /// The process and the number of its ring operation that waits for the result.
    pub process: SlabKey,
    pub operation: u64,
    /// For what gets opened.
    pub through: Option<Through>,
}

impl Work {
    async fn run(&self) -> Result<Outcome, i64> {
        match &self.action {
            Action::OpenFileSystem {
                range,
                tree,
                rights,
            } => {
                let cache = tree.map_or(0, |_| CACHE_SIZE);
                let charge = userland::charge(self.process, size_of::<FileSystem>() + cache)?;
                let root = Opened::open_file_system(range.clone(), *tree, charge).await?;
                Ok(Outcome::Opened(root, *rights))
            }
            Action::Open {
                directory,
                path,
                rights,
            } => {
                let found = directory.find(&path.bytes).await?;
                Ok(Outcome::Opened(found, *rights))
            }
            Action::Read {
                file,
                position,
                place,
            } => self.read(file, *position, place).await.map(Outcome::Bytes),
            Action::Load { file, rights } => self.load(file, *rights).await,
            Action::List {
                directory,
                position,
                place,
            } => self
                .list(directory, *position, place)
                .await
                .map(Outcome::Bytes),
        }
    }

    /// The program may end in the middle of something long.
    fn go_on(&self) -> Result<(), i64> {
        if userland::operation_waits(self.process, self.operation) {
            Ok(())
        } else {
            Err(ERR_NOT_FOUND)
        }
    }

    async fn read(&self, file: &Opened, position: u64, place: &Place) -> Result<usize, i64> {
        let available = file.size().saturating_sub(position);
        let length = usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(place.length);
        let mut buffer = zeroed(length.min(STEP))?;
        let mut done = 0;
        while done < length {
            self.go_on()?;
            let position = position + done as u64;
            // Steps that start at multiples decompress each extent only once.
            let step = (STEP - (position % STEP as u64) as usize).min(length - done);
            let part = buffer.get_mut(..step).ok_or(ERR_INVALID_ARGUMENT)?;
            if file.read(position, part).await? != step
                || !place.memory.write_shared(place.offset + done, part)
            {
                return Err(ERR_DEVICE);
            }
            done += step;
        }
        Ok(done)
    }

    async fn load(&self, file: &Opened, rights: u32) -> Result<Outcome, i64> {
        let size = usize::try_from(file.size())
            .ok()
            .filter(|size| *size <= MAX_MEMORY_BYTES)
            .ok_or(ERR_NO_SPACE)?;
        let pages = size.div_ceil(PAGE_SIZE).max(1);
        let charge = userland::charge(self.process, pages * PAGE_SIZE)?;
        let mut memory = FrameSpan::allocate(pages).ok_or(ERR_NO_MEMORY)?;
        let mut done = 0;
        while done < size {
            self.go_on()?;
            let step = STEP.min(size - done);
            // Nobody else knows this memory yet, so the data needs no copy.
            let part = memory
                .as_mut_slice()
                .get_mut(done..done + step)
                .ok_or(ERR_DEVICE)?;
            if file.read(done as u64, part).await? != step {
                return Err(ERR_DEVICE);
            }
            done += step;
        }
        Ok(Outcome::Loaded {
            memory,
            charge,
            size,
            rights,
        })
    }

    async fn list(&self, directory: &Opened, position: u64, place: &Place) -> Result<usize, i64> {
        let mut output = zeroed(place.length.min(STEP))?;
        let mut done = 0;
        let mut block = position >> ENTRY_BITS;
        let mut skip = (position & ((1 << ENTRY_BITS) - 1)) as usize;
        'blocks: while let Some(entries) = directory.entries(block).await? {
            self.go_on()?;
            for (index, entry) in entries.iter().enumerate().skip(skip) {
                if is_dots(&entry.name) {
                    continue;
                }
                let entry = DirectoryEntry {
                    next: (block << ENTRY_BITS) + index as u64 + 1,
                    kind: number(entry.kind),
                    name: &entry.name,
                };
                let written = output.get_mut(done..).and_then(|rest| entry.write(rest));
                match written {
                    Some(size) => done += size,
                    None if done == 0 => return Err(ERR_NO_SPACE),
                    None => break 'blocks,
                }
            }
            skip = 0;
            block += 1;
        }
        let written = output.get(..done).ok_or(ERR_DEVICE)?;
        if !place.memory.write_shared(place.offset, written) {
            return Err(ERR_DEVICE);
        }
        Ok(done)
    }
}

static WORKERS: Workers<Work> = Workers::new(TASKS_PER_CPU);

/// Starts the tasks of every CPU.
pub fn start() -> Result<(), SpawnError> {
    WORKERS.start(Priority::Normal, |work: Work| async move {
        let result = work.run().await;
        userland::finish_file_operation(work.process, work.operation, result, work.through);
    })
}

/// Has `userland::finish_file_operation` called with the result.
pub fn add(work: Work) {
    WORKERS.add(work);
}

/// Whether every task waits for something to do.
#[cfg(feature = "selftest")]
pub fn all_ended() -> bool {
    WORKERS.all_idle()
}

fn zeroed(len: usize) -> Result<Vec<u8>, i64> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| ERR_NO_MEMORY)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

fn number(kind: Kind) -> u32 {
    match kind {
        Kind::File => KIND_FILE,
        Kind::Directory => KIND_DIRECTORY,
        Kind::SymbolicLink => KIND_SYMBOLIC_LINK,
        Kind::Other => KIND_OTHER,
    }
}

fn error_code(error: FsError) -> i64 {
    match error {
        FsError::WrongFormat | FsError::Unsupported => ERR_UNSUPPORTED,
        FsError::Corrupt => ERR_DEVICE,
        FsError::NotFound => ERR_NOT_FOUND,
        FsError::NotDirectory => ERR_NOT_DIRECTORY,
        FsError::OutOfMemory => ERR_NO_MEMORY,
        FsError::Disk(error) => disk_error_code(error),
    }
}

fn tree_error_code(error: TreeError) -> i64 {
    match error {
        TreeError::WrongFormat | TreeError::Unsupported => ERR_UNSUPPORTED,
        TreeError::Damaged => ERR_DEVICE,
        TreeError::Disk(error) => disk_error_code(error),
    }
}

/// An image that points outside its partition is damaged. The program has not asked for that
/// place.
fn disk_error_code(error: BlockError) -> i64 {
    match error {
        BlockError::OutOfRange => ERR_DEVICE,
        error => transfers::error_code(error),
    }
}

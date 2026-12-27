// SPDX-License-Identifier: GPL-2.0-only

//! Native user ABI shared by the kernel and the SpellX userspace runtime.

use core::sync::atomic::{fence, Ordering};

pub const SYSCALL_EXIT: u64 = 0;
pub const SYSCALL_CHANNEL_CREATE: u64 = 1;
pub const SYSCALL_CHANNEL_WRITE: u64 = 2;
pub const SYSCALL_CHANNEL_READ: u64 = 3;
pub const SYSCALL_HANDLE_DUPLICATE: u64 = 4;
pub const SYSCALL_HANDLE_CLOSE: u64 = 5;
pub const SYSCALL_HANDLE_RIGHTS: u64 = 6;
pub const SYSCALL_MEMORY_CREATE: u64 = 7;
pub const SYSCALL_MEMORY_MAP: u64 = 8;
pub const SYSCALL_RING_ENTER: u64 = 9;
pub const SYSCALL_EVENT_CREATE: u64 = 10;
pub const SYSCALL_EVENT_WAIT: u64 = 11;
pub const SYSCALL_EVENT_SIGNAL: u64 = 12;
pub const SYSCALL_SPAWN: u64 = 13;
pub const SYSCALL_PROCESS_WAIT: u64 = 14;
pub const SYSCALL_YIELD: u64 = 15;
pub const SYSCALL_MEMORY_UNMAP: u64 = 16;
pub const SYSCALL_INITRAMFS_OPEN: u64 = 17;
pub const SYSCALL_CLOCK_READ: u64 = 18;
pub const SYSCALL_SLEEP_UNTIL: u64 = 19;
pub const SYSCALL_PARTITION_OPEN: u64 = 20;
pub const SYSCALL_BLOCK_SIZE: u64 = 21;
pub const SYSCALL_KILL: u64 = 22;
pub const SYSCALL_GROUP_CREATE: u64 = 23;
pub const SYSCALL_GROUP_LIMIT: u64 = 24;
pub const SYSCALL_GROUP_USAGE: u64 = 25;
pub const SYSCALL_GROUP_SHARE: u64 = 26;
pub const SYSCALL_HANDLE_LEND: u64 = 27;
pub const SYSCALL_RANDOM_FILL: u64 = 28;
pub const SYSCALL_THREAD_CREATE: u64 = 29;
pub const SYSCALL_THREAD_EXIT: u64 = 30;
pub const SYSCALL_ADDRESS_WAIT: u64 = 31;
pub const SYSCALL_ADDRESS_WAKE: u64 = 32;
pub const SYSCALL_THREAD_PRIORITY: u64 = 33;
pub const SYSCALL_THREAD_RESERVE: u64 = 34;
pub const SYSCALL_THREAD_CPUS: u64 = 35;
pub const SYSCALL_CPU_INFO: u64 = 36;
pub const SYSCALL_CPUS_USE: u64 = 37;
pub const SYSCALL_PROCESS_WATCH: u64 = 38;
pub const SYSCALL_FAULT_READ: u64 = 39;
pub const SYSCALL_FAULT_ANSWER: u64 = 40;
pub const SYSCALL_WATCH_READ: u64 = 41;
pub const SYSCALL_WATCH_WRITE: u64 = 42;
pub const SYSCALL_CHANNEL_CALL: u64 = 43;
pub const SYSCALL_MEMORY_SEAL: u64 = 44;
pub const SYSCALL_MEMORY_INFO: u64 = 45;
pub const SYSCALL_THREAD_CANCEL: u64 = 46;

/// What `group_limit` and `group_usage` speak of: bytes of memory, programs that run, and the
/// time that threads have reserved, in thousandths of a CPU. Only `group_usage` knows the time
/// of the CPUs, in nanoseconds.
pub const RESOURCE_MEMORY: u64 = 0;
pub const RESOURCE_PROGRAMS: u64 = 1;
pub const RESOURCE_CPU_TIME: u64 = 2;
pub const RESOURCE_RESERVED_TIME: u64 = 3;

pub const RIGHT_READ: u32 = 1 << 0;
pub const RIGHT_WRITE: u32 = 1 << 1;
pub const RIGHT_DUPLICATE: u32 = 1 << 2;
pub const RIGHT_TRANSFER: u32 = 1 << 3;
pub const RIGHT_MAP: u32 = 1 << 4;
pub const RIGHT_WAIT: u32 = 1 << 5;
pub const RIGHT_SIGNAL: u32 = 1 << 6;
pub const RIGHT_EXECUTE: u32 = 1 << 7;
pub const RIGHT_KILL: u32 = 1 << 8;
pub const RIGHTS_MASK: u32 = 0x1ff;

pub const ERR_INVALID_ARGUMENT: i64 = -1;
pub const ERR_BAD_HANDLE: i64 = -2;
pub const ERR_ACCESS_DENIED: i64 = -3;
pub const ERR_BAD_POINTER: i64 = -4;
pub const ERR_MESSAGE_TOO_LARGE: i64 = -5;
pub const ERR_PEER_CLOSED: i64 = -6;
pub const ERR_NO_MEMORY: i64 = -7;
pub const ERR_NO_SPACE: i64 = -8;
pub const ERR_UNSUPPORTED: i64 = -9;
pub const ERR_NOT_FOUND: i64 = -10;
pub const ERR_CANCELED: i64 = -11;
pub const ERR_DEVICE: i64 = -12;
pub const ERR_NOT_DIRECTORY: i64 = -13;
/// The loan is over through which the program had a handle.
pub const ERR_REVOKED: i64 = -14;
/// The kernel has not collected enough noise for random numbers yet.
pub const ERR_NOT_READY: i64 = -15;
/// The deadline came first.
pub const ERR_TIMED_OUT: i64 = -16;
/// Somebody can still write to the memory.
pub const ERR_IN_USE: i64 = -17;

pub const MAX_MESSAGE_BYTES: usize = 256;
/// Threads that a program can have at once.
pub const MAX_THREADS: usize = 256;
/// For all calls that wait: for as long as it takes. With 0, they do not wait at all.
pub const NO_DEADLINE: u64 = u64::MAX;
/// The most random bytes for one call.
pub const MAX_RANDOM_BYTES: usize = 256;
pub const MAX_MESSAGE_HANDLES: usize = 4;
pub const MAX_CHANNEL_QUEUE: usize = 8;
/// Channels that may lie in the queues of the ones that a message carries, directly or inside
/// each other, those of the message included.
pub const MAX_CHANNEL_NESTING: usize = 64;
pub const MAX_HANDLE_TABLE: usize = 4096;
pub const MAX_INITIAL_HANDLES: usize = 8;
/// The share of a new group, and the largest one.
pub const DEFAULT_GROUP_SHARE: u32 = 100;
pub const MAX_GROUP_SHARE: u32 = 10_000;
/// How urgent the work of a thread is compared with others in its group.
pub const PRIORITY_LOW: u64 = 0;
pub const PRIORITY_NORMAL: u64 = 1;
pub const PRIORITY_HIGH: u64 = 2;
/// What a thread can reserve: the shortest time and the shortest and longest period, in
/// nanoseconds, and how much of each CPU all of them together, in thousandths.
pub const MIN_RESERVED: u64 = 50_000;
pub const MIN_PERIOD: u64 = 500_000;
pub const MAX_PERIOD: u64 = 1_000_000_000;
pub const MAX_RESERVED: usize = 500;
/// For `thread_cpus`: a bit for each CPU, also for those that do not exist.
pub const ALL_CPUS: u64 = 0xffff_ffff;
/// Groups inside each other.
pub const MAX_GROUP_DEPTH: usize = 8;

pub const EXIT_NORMAL: i64 = 0;
/// Another program has ended it.
pub const EXIT_KILLED: i64 = 253;
pub const EXIT_FAULT: i64 = 254;

pub const USER_STACK_TOP: usize = 0x0010_0000;
pub const USER_STACK_PAGES: usize = 16;
pub const USER_MMAP_BASE: usize = 0x1000_0000;
/// End of the addresses that `memory_map` hands out, which both architectures have.
pub const USER_MMAP_END: usize = 1 << 38;

pub const HANDLE_GENERATION_SHIFT: u32 = 32;

pub const fn initial_handle(slot: u32) -> u64 {
    (1u64 << HANDLE_GENERATION_SHIFT) | slot as u64
}

pub const RING_MAGIC: u32 = 0x5358_5247;
pub const RING_VERSION: u32 = 2;
/// A ring has room for this many operations and for as many results, always a power of two.
pub const RING_MIN_ENTRIES: usize = 8;
pub const RING_MAX_ENTRIES: usize = 256;
pub const RING_SUBMIT_OFFSET: usize = 64;
pub const RING_SUBMIT_ENTRY_SIZE: usize = 48;
pub const RING_COMPLETE_ENTRY_SIZE: usize = 64;
/// Operations that wait, in all rings of a process together.
pub const MAX_RING_WAITING: usize = 1024;

/// The size in bytes of a ring for this many operations.
pub const fn ring_size(entries: usize) -> usize {
    RING_SUBMIT_OFFSET + entries * (RING_SUBMIT_ENTRY_SIZE + RING_COMPLETE_ENTRY_SIZE)
}

pub const RING_OP_CHANNEL_READ: u32 = 1;
pub const RING_OP_CHANNEL_WRITE: u32 = 2;
/// `buffer` holds the deadline and `length` the slack.
pub const RING_OP_WAIT_UNTIL: u32 = 3;
/// `channel` holds the event handle.
pub const RING_OP_EVENT_WAIT: u32 = 4;
/// `channel` holds the process handle. The exit code comes in `length`.
pub const RING_OP_PROCESS_WAIT: u32 = 5;
/// `buffer` holds the `id` of the operation to cancel.
pub const RING_OP_CANCEL: u32 = 6;
/// `channel` holds the block handle, `buffer` the memory handle, `flags` the offset in this
/// memory, `reserved` the position on the disk and `length` the number of bytes.
pub const RING_OP_BLOCK_READ: u32 = 7;
/// Has the same fields as `RING_OP_BLOCK_READ`.
pub const RING_OP_BLOCK_WRITE: u32 = 8;
/// `channel` holds the block handle.
pub const RING_OP_BLOCK_FLUSH: u32 = 9;
/// `channel` holds the block handle and `flags` the rights for the root directory. With a
/// `length` of `IMAGE_ROOT_SIZE`, `buffer` holds the address of an `ImageRoot`, otherwise
/// both are 0.
pub const RING_OP_FILE_SYSTEM_OPEN: u32 = 10;
/// `channel` holds the directory handle, `buffer` and `length` the path and `flags` the
/// rights. The size comes in `length`.
pub const RING_OP_OPEN: u32 = 11;
/// `channel` holds the file handle, `buffer` the memory handle, `flags` the offset in this
/// memory, `reserved` the position in the file and `length` the number of bytes.
pub const RING_OP_FILE_READ: u32 = 12;
/// `channel` holds the file handle. The size comes in `length`.
pub const RING_OP_FILE_LOAD: u32 = 13;
/// Has the same fields as `RING_OP_FILE_READ` with a directory handle. `reserved` is 0 or the
/// `next` of an entry.
pub const RING_OP_DIRECTORY_READ: u32 = 14;

/// The longest path in bytes.
pub const MAX_PATH: usize = 1024;

pub const KIND_FILE: u32 = 1;
pub const KIND_DIRECTORY: u32 = 2;
/// Reading it gives the path that it stands for.
pub const KIND_SYMBOLIC_LINK: u32 = 3;
/// A device, a pipe or a socket, which cannot be opened.
pub const KIND_OTHER: u32 = 4;

pub const IMAGE_ROOT_SIZE: usize = 48;

/// What the kernel needs to check an image that has a hash tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageRoot {
    pub digest: [u8; 32],
    /// How many blocks of data the tree covers.
    pub blocks: u64,
    /// Where the tree starts in the partition, in bytes.
    pub tree: u64,
}

impl ImageRoot {
    pub fn to_bytes(&self) -> [u8; IMAGE_ROOT_SIZE] {
        let mut bytes = [0; IMAGE_ROOT_SIZE];
        if let Some(digest) = bytes.get_mut(..32) {
            digest.copy_from_slice(&self.digest);
        }
        write_u64(&mut bytes, 32, self.blocks);
        write_u64(&mut bytes, 40, self.tree);
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            digest: bytes.get(..32)?.try_into().ok()?,
            blocks: read_u64(bytes, 32)?,
            tree: read_u64(bytes, 40)?,
        })
    }
}

const ENTRY_NAME_OFFSET: usize = 16;

/// What `RING_OP_DIRECTORY_READ` writes for each name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectoryEntry<'a> {
    /// Where reading goes on behind this entry.
    pub next: u64,
    pub kind: u32,
    pub name: &'a [u8],
}

impl<'a> DirectoryEntry<'a> {
    /// The bytes that an entry takes. The next one starts at a multiple of 8.
    pub const fn size(name_length: usize) -> usize {
        (ENTRY_NAME_OFFSET + name_length).next_multiple_of(8)
    }

    /// Writes the entry to the start of `output`. Returns its size, or `None` without room.
    pub fn write(&self, output: &mut [u8]) -> Option<usize> {
        let size = Self::size(self.name.len());
        let output = output.get_mut(..size)?;
        output.fill(0);
        write_u64(output, 0, self.next);
        write_u32(output, 8, self.kind);
        write_u32(output, 12, u32::try_from(self.name.len()).ok()?);
        output
            .get_mut(ENTRY_NAME_OFFSET..ENTRY_NAME_OFFSET + self.name.len())?
            .copy_from_slice(self.name);
        Some(size)
    }

    /// Takes the first entry from `bytes`.
    pub fn take(bytes: &mut &'a [u8]) -> Option<Self> {
        let length = read_u32(bytes, 12)? as usize;
        let end = ENTRY_NAME_OFFSET.checked_add(length)?;
        let entry = Self {
            next: read_u64(bytes, 0)?,
            kind: read_u32(bytes, 8)?,
            name: bytes.get(ENTRY_NAME_OFFSET..end)?,
        };
        *bytes = bytes.get(Self::size(length)..).unwrap_or(&[]);
        Some(entry)
    }
}

pub const PARTITION_INFO_SIZE: usize = 160;
const PARTITION_NAME_OFFSET: usize = 52;
/// Enough for 36 characters of the partition table in UTF-8.
pub const MAX_PARTITION_NAME: usize = PARTITION_INFO_SIZE - PARTITION_NAME_OFFSET;

/// What `partition_open` tells about a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartitionInfo {
    pub blocks: u64,
    pub block_size: u32,
    pub disk: u32,
    /// What the partition is for, a GUID in the order in which the table stores it.
    pub kind: [u8; 16],
    /// The GUID of this partition alone.
    pub id: [u8; 16],
    pub name_length: u32,
    pub name: [u8; MAX_PARTITION_NAME],
}

impl PartitionInfo {
    pub fn name(&self) -> &[u8] {
        self.name.get(..self.name_length as usize).unwrap_or(&[])
    }

    pub fn to_bytes(&self) -> [u8; PARTITION_INFO_SIZE] {
        let mut bytes = [0u8; PARTITION_INFO_SIZE];
        write_u64(&mut bytes, 0, self.blocks);
        write_u32(&mut bytes, 8, self.block_size);
        write_u32(&mut bytes, 12, self.disk);
        write_u32(&mut bytes, 48, self.name_length);
        for (start, part) in [
            (16, self.kind.as_slice()),
            (32, &self.id),
            (PARTITION_NAME_OFFSET, &self.name),
        ] {
            if let Some(slot) = bytes.get_mut(start..start + part.len()) {
                slot.copy_from_slice(part);
            }
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; PARTITION_INFO_SIZE]) -> Option<Self> {
        Some(Self {
            blocks: read_u64(bytes, 0)?,
            block_size: read_u32(bytes, 8)?,
            disk: read_u32(bytes, 12)?,
            kind: bytes.get(16..32)?.try_into().ok()?,
            id: bytes.get(32..48)?.try_into().ok()?,
            name_length: read_u32(bytes, 48)?,
            name: bytes.get(PARTITION_NAME_OFFSET..)?.try_into().ok()?,
        })
    }
}

pub const CHANNEL_CALL_SIZE: usize = 64;

/// What `channel_call` sends and where it puts the answer, like the arguments of `channel_write`
/// and `channel_read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelCall {
    pub bytes: u64,
    pub length: u64,
    pub handles: u64,
    pub count: u64,
    pub answer_bytes: u64,
    pub answer_length: u64,
    pub answer_handles: u64,
    pub answer_count: u64,
}

impl ChannelCall {
    pub fn to_bytes(&self) -> [u8; CHANNEL_CALL_SIZE] {
        let mut bytes = [0u8; CHANNEL_CALL_SIZE];
        let fields = [
            self.bytes,
            self.length,
            self.handles,
            self.count,
            self.answer_bytes,
            self.answer_length,
            self.answer_handles,
            self.answer_count,
        ];
        for (index, value) in fields.into_iter().enumerate() {
            write_u64(&mut bytes, index * 8, value);
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let field = |index: usize| read_u64(bytes, index * 8);
        Some(Self {
            bytes: field(0)?,
            length: field(1)?,
            handles: field(2)?,
            count: field(3)?,
            answer_bytes: field(4)?,
            answer_length: field(5)?,
            answer_handles: field(6)?,
            answer_count: field(7)?,
        })
    }
}

/// What a thread did that the CPU refused. The last one stands for all that has no name here.
pub const FAULT_READ: u32 = 1;
pub const FAULT_WRITE: u32 = 2;
pub const FAULT_EXECUTE: u32 = 3;
pub const FAULT_ALIGNMENT: u32 = 4;
pub const FAULT_INSTRUCTION: u32 = 5;
pub const FAULT_BREAKPOINT: u32 = 6;
pub const FAULT_OTHER: u32 = 7;

/// For `fault_answer`: the program ends as if nobody had watched it, or the thread goes on.
pub const FAULT_END: u64 = 0;
pub const FAULT_CONTINUE: u64 = 1;

pub const REGISTERS_SIZE: usize = 800;
pub const FAULT_SIZE: usize = 16 + REGISTERS_SIZE;

/// All that a thread has in the CPU. What an architecture does not have is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    /// `x0` to `x30` and the stack pointer, or `x0` to `x31`.
    pub general: [u64; 32],
    pub program_counter: u64,
    /// The results of comparisons in the highest four of the lower 32 bits. Only on AArch64.
    pub flags: u64,
    /// `TPIDR_EL0`. On RISC-V, it is one of the general registers.
    pub thread_pointer: u64,
    /// `FPCR` or `fcsr`.
    pub float_control: u32,
    /// `FPSR`.
    pub float_status: u32,
    /// Each with the lower half first. The registers of RISC-V have no upper one.
    pub float: [[u64; 2]; 32],
}

impl Registers {
    const FLOAT_OFFSET: usize = 288;

    pub fn to_bytes(&self) -> [u8; REGISTERS_SIZE] {
        let mut bytes = [0u8; REGISTERS_SIZE];
        let single = [self.program_counter, self.flags, self.thread_pointer];
        for (index, value) in self.general.iter().chain(&single).enumerate() {
            write_u64(&mut bytes, index * 8, *value);
        }
        write_u32(&mut bytes, 280, self.float_control);
        write_u32(&mut bytes, 284, self.float_status);
        for (index, value) in self.float.iter().flatten().enumerate() {
            write_u64(&mut bytes, Self::FLOAT_OFFSET + index * 8, *value);
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; REGISTERS_SIZE]) -> Option<Self> {
        let mut general = [0; 32];
        for (index, slot) in general.iter_mut().enumerate() {
            *slot = read_u64(bytes, index * 8)?;
        }
        let mut float = [[0; 2]; 32];
        for (index, slot) in float.iter_mut().flatten().enumerate() {
            *slot = read_u64(bytes, Self::FLOAT_OFFSET + index * 8)?;
        }
        Some(Self {
            general,
            program_counter: read_u64(bytes, 256)?,
            flags: read_u64(bytes, 264)?,
            thread_pointer: read_u64(bytes, 272)?,
            float_control: read_u32(bytes, 280)?,
            float_status: read_u32(bytes, 284)?,
            float,
        })
    }
}

/// What `fault_read` tells about a thread that has stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub thread: u32,
    /// One of the numbers above, such as `FAULT_READ`.
    pub kind: u32,
    /// The memory that it wanted to use, or the instruction.
    pub address: u64,
    pub registers: Registers,
}

impl Fault {
    pub fn to_bytes(&self) -> [u8; FAULT_SIZE] {
        let mut bytes = [0u8; FAULT_SIZE];
        write_u32(&mut bytes, 0, self.thread);
        write_u32(&mut bytes, 4, self.kind);
        write_u64(&mut bytes, 8, self.address);
        if let Some(slot) = bytes.get_mut(16..) {
            slot.copy_from_slice(&self.registers.to_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; FAULT_SIZE]) -> Option<Self> {
        Some(Self {
            thread: read_u32(bytes, 0)?,
            kind: read_u32(bytes, 4)?,
            address: read_u64(bytes, 8)?,
            registers: Registers::from_bytes(bytes.get(16..)?.try_into().ok()?)?,
        })
    }
}

/// What is at the start of a ring. The counters only grow and wrap around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RingHeader {
    submit_head: u32,
    submit_tail: u32,
    complete_head: u32,
    complete_tail: u32,
    entries: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Submission {
    pub id: u64,
    pub opcode: u32,
    pub flags: u32,
    pub channel: u64,
    pub buffer: u64,
    pub length: u64,
    pub reserved: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub id: u64,
    pub status: i64,
    pub length: u64,
    pub handle_count: u32,
    /// What was opened, one of the `KIND_` numbers.
    pub kind: u32,
    pub handles: [u64; MAX_MESSAGE_HANDLES],
}

impl Completion {
    pub const EMPTY: Self = Self {
        id: 0,
        status: 0,
        length: 0,
        handle_count: 0,
        kind: 0,
        handles: [0; MAX_MESSAGE_HANDLES],
    };
}

fn read_u32(memory: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = memory.get(offset..end)?;
    let value: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_le_bytes(value))
}

fn read_u64(memory: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let bytes = memory.get(offset..end)?;
    let value: [u8; 8] = bytes.try_into().ok()?;
    Some(u64::from_le_bytes(value))
}

fn write_u32(memory: &mut [u8], offset: usize, value: u32) -> bool {
    let Some(end) = offset.checked_add(4) else {
        return false;
    };
    let Some(slot) = memory.get_mut(offset..end) else {
        return false;
    };
    slot.copy_from_slice(&value.to_le_bytes());
    true
}

fn write_u64(memory: &mut [u8], offset: usize, value: u64) -> bool {
    let Some(end) = offset.checked_add(8) else {
        return false;
    };
    let Some(slot) = memory.get_mut(offset..end) else {
        return false;
    };
    slot.copy_from_slice(&value.to_le_bytes());
    true
}

const SUBMIT_HEAD: usize = 8;
const SUBMIT_TAIL: usize = 12;
const COMPLETE_HEAD: usize = 16;
const COMPLETE_TAIL: usize = 20;

/// The memory of a ring, which the other side can change at any time. So everything here
/// reads the header and each entry only once.
pub trait RingMemory {
    fn size(&self) -> usize;
    fn load<const N: usize>(&self, offset: usize) -> Option<[u8; N]>;
    /// Four bytes at a multiple of four arrive in one piece.
    fn store<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> bool;
}

impl RingMemory for [u8] {
    fn size(&self) -> usize {
        self.len()
    }

    fn load<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        self.get(offset..)?.first_chunk().copied()
    }

    fn store<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> bool {
        let place = self.get_mut(offset..).and_then(<[u8]>::first_chunk_mut);
        place.map(|place| *place = bytes).is_some()
    }
}

impl RingHeader {
    /// Returns `None` unless the values describe a ring that can exist and fits.
    fn load(memory: &(impl RingMemory + ?Sized)) -> Option<Self> {
        let bytes: [u8; 28] = memory.load(0)?;
        let header = Self {
            submit_head: read_u32(&bytes, SUBMIT_HEAD)?,
            submit_tail: read_u32(&bytes, SUBMIT_TAIL)?,
            complete_head: read_u32(&bytes, COMPLETE_HEAD)?,
            complete_tail: read_u32(&bytes, COMPLETE_TAIL)?,
            entries: read_u32(&bytes, 24)?,
        };
        // An entry is read only after the counter that covers it.
        fence(Ordering::Acquire);
        let entries = header.entries as usize;
        let valid = read_u32(&bytes, 0)? == RING_MAGIC
            && read_u32(&bytes, 4)? == RING_VERSION
            && entries.is_power_of_two()
            && (RING_MIN_ENTRIES..=RING_MAX_ENTRIES).contains(&entries)
            && ring_size(entries) <= memory.size()
            && header.submitted() <= header.entries
            && header.completed() <= header.entries;
        valid.then_some(header)
    }

    /// Operations that the kernel has not taken yet.
    fn submitted(&self) -> u32 {
        self.submit_tail.wrapping_sub(self.submit_head)
    }

    /// Results that the program has not read yet.
    fn completed(&self) -> u32 {
        self.complete_tail.wrapping_sub(self.complete_head)
    }

    fn submission(&self, count: u32) -> usize {
        RING_SUBMIT_OFFSET + (count % self.entries) as usize * RING_SUBMIT_ENTRY_SIZE
    }

    fn completion(&self, count: u32) -> usize {
        RING_SUBMIT_OFFSET
            + self.entries as usize * RING_SUBMIT_ENTRY_SIZE
            + (count % self.entries) as usize * RING_COMPLETE_ENTRY_SIZE
    }
}

/// Moves a counter forward after the entry before it has been read or written.
fn advance(memory: &mut (impl RingMemory + ?Sized), counter: usize, value: u32) -> bool {
    fence(Ordering::Release);
    memory.store(counter, value.wrapping_add(1).to_le_bytes())
}

/// Makes an empty ring. Returns false if there cannot be one of this size here.
pub fn ring_init(memory: &mut (impl RingMemory + ?Sized), entries: usize) -> bool {
    let mut header = [0; RING_SUBMIT_OFFSET];
    write_u32(&mut header, 0, RING_MAGIC)
        && write_u32(&mut header, 4, RING_VERSION)
        && write_u32(&mut header, 24, entries as u32)
        && memory.store(0, header)
        && RingHeader::load(memory).is_some()
}

/// How many operations a ring has room for, or `None` if it is none.
pub fn ring_entries(memory: &(impl RingMemory + ?Sized)) -> Option<u32> {
    Some(RingHeader::load(memory)?.entries)
}

pub fn ring_push_submission(
    memory: &mut (impl RingMemory + ?Sized),
    submission: Submission,
) -> bool {
    let Some(header) = RingHeader::load(memory) else {
        return false;
    };
    header.submitted() < header.entries
        && memory.store(header.submission(header.submit_tail), submission.to_bytes())
        && advance(memory, SUBMIT_TAIL, header.submit_tail)
}

/// Returns `None` if there is no ring here, and `Some(None)` if nothing waits in it.
pub fn ring_take_submission(memory: &mut (impl RingMemory + ?Sized)) -> Option<Option<Submission>> {
    let header = RingHeader::load(memory)?;
    if header.submitted() == 0 {
        return Some(None);
    }
    let bytes = memory.load(header.submission(header.submit_head))?;
    let submission = Submission::from_bytes(&bytes)?;
    advance(memory, SUBMIT_HEAD, header.submit_head).then_some(Some(submission))
}

pub fn ring_push_completion(
    memory: &mut (impl RingMemory + ?Sized),
    completion: Completion,
) -> bool {
    let Some(header) = RingHeader::load(memory) else {
        return false;
    };
    header.completed() < header.entries
        && memory.store(
            header.completion(header.complete_tail),
            completion.to_bytes(),
        )
        && advance(memory, COMPLETE_TAIL, header.complete_tail)
}

pub fn ring_pop_completion(memory: &mut (impl RingMemory + ?Sized)) -> Option<Completion> {
    let header = RingHeader::load(memory)?;
    if header.completed() == 0 {
        return None;
    }
    let bytes = memory.load(header.completion(header.complete_head))?;
    let completion = Completion::from_bytes(&bytes)?;
    advance(memory, COMPLETE_HEAD, header.complete_head).then_some(completion)
}

/// Results that wait in the ring, or `None` if it is none.
pub fn ring_available_completions(memory: &(impl RingMemory + ?Sized)) -> Option<u32> {
    Some(RingHeader::load(memory)?.completed())
}

/// Room for further results, or `None` if this is no ring.
pub fn ring_free_completions(memory: &(impl RingMemory + ?Sized)) -> Option<u32> {
    let header = RingHeader::load(memory)?;
    Some(header.entries - header.completed())
}

impl Submission {
    fn to_bytes(self) -> [u8; RING_SUBMIT_ENTRY_SIZE] {
        let mut bytes = [0; RING_SUBMIT_ENTRY_SIZE];
        write_u64(&mut bytes, 0, self.id);
        write_u32(&mut bytes, 8, self.opcode);
        write_u32(&mut bytes, 12, self.flags);
        write_u64(&mut bytes, 16, self.channel);
        write_u64(&mut bytes, 24, self.buffer);
        write_u64(&mut bytes, 32, self.length);
        write_u64(&mut bytes, 40, self.reserved);
        bytes
    }

    fn from_bytes(bytes: &[u8; RING_SUBMIT_ENTRY_SIZE]) -> Option<Self> {
        Some(Self {
            id: read_u64(bytes, 0)?,
            opcode: read_u32(bytes, 8)?,
            flags: read_u32(bytes, 12)?,
            channel: read_u64(bytes, 16)?,
            buffer: read_u64(bytes, 24)?,
            length: read_u64(bytes, 32)?,
            reserved: read_u64(bytes, 40)?,
        })
    }
}

impl Completion {
    fn to_bytes(self) -> [u8; RING_COMPLETE_ENTRY_SIZE] {
        let mut bytes = [0; RING_COMPLETE_ENTRY_SIZE];
        write_u64(&mut bytes, 0, self.id);
        write_u64(&mut bytes, 8, self.status as u64);
        write_u64(&mut bytes, 16, self.length);
        write_u32(&mut bytes, 24, self.handle_count);
        write_u32(&mut bytes, 28, self.kind);
        for (index, handle) in self.handles.iter().enumerate() {
            write_u64(&mut bytes, 32 + index * 8, *handle);
        }
        bytes
    }

    fn from_bytes(bytes: &[u8; RING_COMPLETE_ENTRY_SIZE]) -> Option<Self> {
        let mut handles = [0; MAX_MESSAGE_HANDLES];
        for (index, handle) in handles.iter_mut().enumerate() {
            *handle = read_u64(bytes, 32 + index * 8)?;
        }
        Some(Self {
            id: read_u64(bytes, 0)?,
            status: read_u64(bytes, 8)? as i64,
            length: read_u64(bytes, 16)?,
            handle_count: read_u32(bytes, 24)?,
            kind: read_u32(bytes, 28)?,
            handles,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(entries: usize) -> alloc::vec::Vec<u8> {
        let mut memory = alloc::vec![0u8; ring_size(entries)];
        assert!(ring_init(&mut *memory, entries));
        memory
    }

    #[test]
    fn a_call_keeps_the_order_of_its_arguments() {
        let call = ChannelCall {
            bytes: 1,
            length: 2,
            handles: 3,
            count: 4,
            answer_bytes: 5,
            answer_length: 6,
            answer_handles: 7,
            answer_count: 8,
        };
        let bytes = call.to_bytes();
        for index in 0..8 {
            assert_eq!(read_u64(&bytes, index * 8), Some(index as u64 + 1));
        }
        assert_eq!(ChannelCall::from_bytes(&bytes), Some(call));
        assert_eq!(ChannelCall::from_bytes(&bytes[..63]), None);
    }

    #[test]
    fn a_fault_keeps_every_register() {
        let general = core::array::from_fn(|index| index as u64 + 1);
        let fault = Fault {
            thread: 100,
            kind: FAULT_WRITE,
            address: 101,
            registers: Registers {
                general,
                program_counter: 102,
                flags: 103,
                thread_pointer: 104,
                float_control: 105,
                float_status: 106,
                float: core::array::from_fn(|index| [index as u64 + 200, index as u64 + 300]),
            },
        };
        let bytes = fault.to_bytes();
        assert_eq!(Fault::from_bytes(&bytes), Some(fault));
        assert_eq!(read_u64(&bytes, 16 + 256), Some(102));
        assert_eq!(read_u64(&bytes, FAULT_SIZE - 8), Some(331));
    }

    #[test]
    fn a_ring_has_a_size_that_is_allowed_and_fits() {
        for entries in [0, 1, 4, 7, 12, 257, 512, usize::MAX] {
            assert!(!ring_init(&mut *alloc::vec![0; 100_000], entries));
        }
        for entries in [8, 16, 256] {
            let mut memory = ring(entries);
            assert_eq!(ring_entries(&*memory), Some(entries as u32));
            memory.pop();
            assert_eq!(ring_entries(&*memory), None);
        }
    }

    #[test]
    fn a_ring_of_every_size_holds_what_it_says() {
        for entries in [8, 64, 256] {
            let mut memory = ring(entries);
            let submission = |id| Submission {
                id,
                opcode: u32::MAX,
                flags: u32::MAX,
                channel: u64::MAX,
                buffer: u64::MAX,
                length: u64::MAX,
                reserved: u64::MAX,
            };
            let completion = |id| Completion {
                id,
                status: -1,
                length: u64::MAX,
                handle_count: u32::MAX,
                kind: u32::MAX,
                handles: [u64::MAX; MAX_MESSAGE_HANDLES],
            };
            for id in 0..entries as u64 {
                assert!(ring_push_submission(&mut *memory, submission(id)));
                assert!(ring_push_completion(&mut *memory, completion(id)));
            }
            assert!(!ring_push_submission(&mut *memory, submission(0)));
            assert!(!ring_push_completion(&mut *memory, completion(0)));
            assert_eq!(ring_free_completions(&*memory), Some(0));
            for id in 0..entries as u64 {
                let taken = ring_take_submission(&mut *memory);
                assert_eq!(taken, Some(Some(submission(id))));
                assert_eq!(ring_pop_completion(&mut *memory), Some(completion(id)));
            }
            assert_eq!(ring_take_submission(&mut *memory), Some(None));
        }
    }

    #[test]
    fn ring_with_impossible_counters_is_rejected() {
        for (offset, value) in [
            (0, 0),
            (4, 1),
            (8, 1),
            (12, 9),
            (16, 1),
            (20, 9),
            (24, 0),
            (24, 9),
            (24, 16),
        ] {
            let mut memory = ring(8);
            assert!(write_u32(&mut memory, offset, value));
            assert_eq!(ring_take_submission(&mut *memory), None);
            assert!(!ring_push_completion(&mut *memory, Completion::EMPTY));
            assert_eq!(ring_available_completions(&*memory), None);
            assert_eq!(ring_free_completions(&*memory), None);
        }
    }

    #[test]
    fn partition_info_round_trips() {
        let mut name = [0u8; MAX_PARTITION_NAME];
        name[..6].copy_from_slice(b"system");
        let info = PartitionInfo {
            blocks: 1 << 40,
            block_size: 4096,
            disk: 3,
            kind: [7; 16],
            id: core::array::from_fn(|index| index as u8),
            name_length: 6,
            name,
        };
        let bytes = info.to_bytes();
        assert_eq!(PartitionInfo::from_bytes(&bytes), Some(info));
        assert_eq!(&bytes[48..58], b"\x06\0\0\0system");
        assert_eq!(info.name(), b"system");
        let wrong = PartitionInfo {
            name_length: 109,
            ..info
        };
        assert_eq!(wrong.name(), b"");
    }

    #[test]
    fn ring_counters_wrap_around() {
        let mut memory = ring(8);
        for offset in [8, 12, 16, 20] {
            assert!(write_u32(&mut memory, offset, u32::MAX - 2));
        }
        for id in 0..20u64 {
            let submission = Submission {
                id,
                opcode: RING_OP_CHANNEL_READ,
                flags: 0,
                channel: 0,
                buffer: 0,
                length: 0,
                reserved: 0,
            };
            assert!(ring_push_submission(&mut *memory, submission));
            assert_eq!(ring_take_submission(&mut *memory), Some(Some(submission)));
            let completion = Completion {
                id,
                ..Completion::EMPTY
            };
            assert!(ring_push_completion(&mut *memory, completion));
            assert_eq!(ring_pop_completion(&mut *memory), Some(completion));
        }
    }

    #[test]
    fn ring_helpers_round_trip_submissions_and_completions() {
        let mut memory = ring(8);
        let submission = Submission {
            id: 7,
            opcode: RING_OP_CHANNEL_READ,
            flags: 0,
            channel: 0x1_0000_0000,
            buffer: 0x20_0000,
            length: 128,
            reserved: 0,
        };
        assert!(ring_push_submission(&mut *memory, submission));
        assert_eq!(ring_take_submission(&mut *memory), Some(Some(submission)));
        assert_eq!(ring_take_submission(&mut *memory), Some(None));

        let completion = Completion {
            id: 7,
            status: 5,
            length: 3,
            handle_count: 1,
            kind: 0,
            handles: [0x1_0000_0001, 0, 0, 0],
        };
        assert!(ring_push_completion(&mut *memory, completion));
        assert_eq!(ring_available_completions(&*memory), Some(1));
        assert_eq!(ring_free_completions(&*memory), Some(7));
        assert_eq!(ring_pop_completion(&mut *memory), Some(completion));
        assert_eq!(ring_pop_completion(&mut *memory), None);
        assert_eq!(ring_free_completions(&*memory), Some(8));
    }

    #[test]
    fn directory_entries_round_trip() {
        let names: [&[u8]; 4] = [b"a", b"12345678", b"\xff\0x", &[b'n'; 255]];
        let mut bytes = [0xaa; 400];
        let mut length = 0;
        for (index, name) in names.iter().enumerate() {
            let entry = DirectoryEntry {
                next: 7 + index as u64,
                kind: KIND_DIRECTORY,
                name,
            };
            let size = entry.write(&mut bytes[length..]).unwrap();
            assert!(size.is_multiple_of(8) && size >= 16 + name.len());
            length += size;
        }
        let last = DirectoryEntry {
            next: 0,
            kind: KIND_FILE,
            name: b"x",
        };
        assert_eq!(last.write(&mut [0; 23]), None);
        assert_eq!(last.write(&mut [0; 24]), Some(24));

        let mut rest = &bytes[..length];
        for (index, name) in names.iter().enumerate() {
            let entry = DirectoryEntry::take(&mut rest).unwrap();
            assert_eq!((entry.next, entry.kind), (7 + index as u64, KIND_DIRECTORY));
            assert_eq!(entry.name, *name);
        }
        assert!(rest.is_empty());
        assert_eq!(DirectoryEntry::take(&mut rest), None);
        // A length that leaves the memory.
        bytes[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(DirectoryEntry::take(&mut &bytes[..]), None);
    }

    #[test]
    fn image_roots_round_trip() {
        let root = ImageRoot {
            digest: core::array::from_fn(|index| index as u8),
            blocks: 0x0102_0304_0506_0708,
            tree: 4096,
        };
        assert_eq!(ImageRoot::from_bytes(&root.to_bytes()), Some(root));
        assert_eq!(ImageRoot::from_bytes(&root.to_bytes()[1..]), None);
    }
}

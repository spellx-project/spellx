// SPDX-License-Identifier: GPL-2.0-only

//! Native user ABI shared by the kernel and the SpellX userspace runtime.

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

/// What `group_limit` and `group_usage` speak of: bytes of memory, and programs that run.
/// Only `group_usage` knows the time of the CPUs, in nanoseconds.
pub const RESOURCE_MEMORY: u64 = 0;
pub const RESOURCE_PROGRAMS: u64 = 1;
pub const RESOURCE_CPU_TIME: u64 = 2;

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

pub const MAX_MESSAGE_BYTES: usize = 256;
pub const MAX_MESSAGE_HANDLES: usize = 4;
pub const MAX_CHANNEL_QUEUE: usize = 8;
/// Channels that may lie in the queues of the ones that a message carries, directly or inside
/// each other, those of the message included.
pub const MAX_CHANNEL_NESTING: usize = 64;
pub const MAX_HANDLE_TABLE: usize = 64;
pub const MAX_INITIAL_HANDLES: usize = 8;
pub const MAX_PROCESS_HANDLES: usize = 64;
/// The share of a new group, and the largest one.
pub const DEFAULT_GROUP_SHARE: u32 = 100;
pub const MAX_GROUP_SHARE: u32 = 10_000;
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
pub const RING_VERSION: u32 = 1;
pub const RING_HEADER_SIZE: usize = 64;
pub const RING_SUBMIT_CAPACITY: usize = 8;
pub const RING_COMPLETE_CAPACITY: usize = 8;
pub const RING_SUBMIT_ENTRY_SIZE: usize = 48;
pub const RING_COMPLETE_ENTRY_SIZE: usize = 64;
pub const RING_SUBMIT_OFFSET: usize = RING_HEADER_SIZE;
pub const RING_COMPLETE_OFFSET: usize =
    RING_SUBMIT_OFFSET + RING_SUBMIT_CAPACITY * RING_SUBMIT_ENTRY_SIZE;
pub const RING_SIZE: usize =
    RING_COMPLETE_OFFSET + RING_COMPLETE_CAPACITY * RING_COMPLETE_ENTRY_SIZE;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingHeader {
    pub magic: u32,
    pub version: u32,
    pub submit_head: u32,
    pub submit_tail: u32,
    pub complete_head: u32,
    pub complete_tail: u32,
    pub flags: u32,
    pub reserved: u32,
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
    pub reserved: u32,
    pub handles: [u64; MAX_MESSAGE_HANDLES],
}

impl Completion {
    pub const EMPTY: Self = Self {
        id: 0,
        status: 0,
        length: 0,
        handle_count: 0,
        reserved: 0,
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

impl RingHeader {
    pub fn read(memory: &[u8]) -> Option<Self> {
        Some(Self {
            magic: read_u32(memory, 0)?,
            version: read_u32(memory, 4)?,
            submit_head: read_u32(memory, 8)?,
            submit_tail: read_u32(memory, 12)?,
            complete_head: read_u32(memory, 16)?,
            complete_tail: read_u32(memory, 20)?,
            flags: read_u32(memory, 24)?,
            reserved: read_u32(memory, 28)?,
        })
    }

    /// Reports whether the counters describe a ring that can exist. The other side
    /// of a ring can write anything into them.
    pub fn is_valid(&self) -> bool {
        let submitted = self.submit_tail.wrapping_sub(self.submit_head) as usize;
        let completed = self.complete_tail.wrapping_sub(self.complete_head) as usize;
        self.magic == RING_MAGIC
            && self.version == RING_VERSION
            && submitted <= RING_SUBMIT_CAPACITY
            && completed <= RING_COMPLETE_CAPACITY
    }

    pub fn write(&self, memory: &mut [u8]) -> bool {
        write_u32(memory, 0, self.magic)
            && write_u32(memory, 4, self.version)
            && write_u32(memory, 8, self.submit_head)
            && write_u32(memory, 12, self.submit_tail)
            && write_u32(memory, 16, self.complete_head)
            && write_u32(memory, 20, self.complete_tail)
            && write_u32(memory, 24, self.flags)
            && write_u32(memory, 28, self.reserved)
    }
}

pub fn ring_init(memory: &mut [u8]) -> bool {
    if memory.len() < RING_SIZE {
        return false;
    }
    let header = RingHeader {
        magic: RING_MAGIC,
        version: RING_VERSION,
        submit_head: 0,
        submit_tail: 0,
        complete_head: 0,
        complete_tail: 0,
        flags: 0,
        reserved: 0,
    };
    header.write(memory)
}

fn submission_offset(index: u32) -> Option<usize> {
    let slot = (index as usize) % RING_SUBMIT_CAPACITY;
    RING_SUBMIT_OFFSET.checked_add(slot.checked_mul(RING_SUBMIT_ENTRY_SIZE)?)
}

fn completion_offset(index: u32) -> Option<usize> {
    let slot = (index as usize) % RING_COMPLETE_CAPACITY;
    RING_COMPLETE_OFFSET.checked_add(slot.checked_mul(RING_COMPLETE_ENTRY_SIZE)?)
}

pub fn ring_push_submission(memory: &mut [u8], submission: Submission) -> bool {
    let Some(header) = RingHeader::read(memory) else {
        return false;
    };
    if !header.is_valid() {
        return false;
    }
    let pending = header.submit_tail.wrapping_sub(header.submit_head) as usize;
    if pending >= RING_SUBMIT_CAPACITY {
        return false;
    }
    let Some(offset) = submission_offset(header.submit_tail) else {
        return false;
    };
    let ok = write_u64(memory, offset, submission.id)
        && write_u32(memory, offset + 8, submission.opcode)
        && write_u32(memory, offset + 12, submission.flags)
        && write_u64(memory, offset + 16, submission.channel)
        && write_u64(memory, offset + 24, submission.buffer)
        && write_u64(memory, offset + 32, submission.length)
        && write_u64(memory, offset + 40, submission.reserved);
    if !ok {
        return false;
    }
    write_u32(memory, 12, header.submit_tail.wrapping_add(1))
}

pub fn ring_take_submission(memory: &mut [u8]) -> Option<Submission> {
    let header = RingHeader::read(memory)?;
    if !header.is_valid() {
        return None;
    }
    if header.submit_head == header.submit_tail {
        return None;
    }
    let offset = submission_offset(header.submit_head)?;
    let submission = Submission {
        id: read_u64(memory, offset)?,
        opcode: read_u32(memory, offset + 8)?,
        flags: read_u32(memory, offset + 12)?,
        channel: read_u64(memory, offset + 16)?,
        buffer: read_u64(memory, offset + 24)?,
        length: read_u64(memory, offset + 32)?,
        reserved: read_u64(memory, offset + 40)?,
    };
    if !write_u32(memory, 8, header.submit_head.wrapping_add(1)) {
        return None;
    }
    Some(submission)
}

pub fn ring_push_completion(memory: &mut [u8], completion: Completion) -> bool {
    let Some(header) = RingHeader::read(memory) else {
        return false;
    };
    if !header.is_valid() {
        return false;
    }
    let pending = header.complete_tail.wrapping_sub(header.complete_head) as usize;
    if pending >= RING_COMPLETE_CAPACITY {
        return false;
    }
    let Some(offset) = completion_offset(header.complete_tail) else {
        return false;
    };
    let mut ok = write_u64(memory, offset, completion.id)
        && write_u64(memory, offset + 8, completion.status as u64)
        && write_u64(memory, offset + 16, completion.length)
        && write_u32(memory, offset + 24, completion.handle_count)
        && write_u32(memory, offset + 28, completion.reserved);
    let mut index = 0usize;
    while ok && index < MAX_MESSAGE_HANDLES {
        let handle = completion.handles.get(index).copied().unwrap_or(0);
        ok = write_u64(memory, offset + 32 + index.saturating_mul(8), handle);
        index += 1;
    }
    if !ok {
        return false;
    }
    write_u32(memory, 20, header.complete_tail.wrapping_add(1))
}

pub fn ring_pop_completion(memory: &mut [u8]) -> Option<Completion> {
    let header = RingHeader::read(memory)?;
    if !header.is_valid() {
        return None;
    }
    if header.complete_head == header.complete_tail {
        return None;
    }
    let offset = completion_offset(header.complete_head)?;
    let mut handles = [0u64; MAX_MESSAGE_HANDLES];
    let mut index = 0usize;
    while index < MAX_MESSAGE_HANDLES {
        let handle = read_u64(memory, offset + 32 + index.saturating_mul(8))?;
        if let Some(slot) = handles.get_mut(index) {
            *slot = handle;
        }
        index += 1;
    }
    let completion = Completion {
        id: read_u64(memory, offset)?,
        status: read_u64(memory, offset + 8)? as i64,
        length: read_u64(memory, offset + 16)?,
        handle_count: read_u32(memory, offset + 24)?,
        reserved: read_u32(memory, offset + 28)?,
        handles,
    };
    if !write_u32(memory, 16, header.complete_head.wrapping_add(1)) {
        return None;
    }
    Some(completion)
}

pub fn ring_available_completions(memory: &[u8]) -> Option<u32> {
    let header = RingHeader::read(memory)?;
    if !header.is_valid() {
        return None;
    }
    Some(header.complete_tail.wrapping_sub(header.complete_head))
}

/// Returns how many completion slots are free, or None for an invalid ring.
pub fn ring_free_completions(memory: &[u8]) -> Option<u32> {
    let header = RingHeader::read(memory)?;
    if !header.is_valid() {
        return None;
    }
    let pending = header.complete_tail.wrapping_sub(header.complete_head) as usize;
    Some(RING_COMPLETE_CAPACITY.saturating_sub(pending) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_with_impossible_counters_is_rejected() {
        for (offset, value) in [
            (0, 0),
            (4, 2),
            (8, 1),
            (12, RING_SUBMIT_CAPACITY as u32 + 1),
            (16, 1),
            (20, RING_COMPLETE_CAPACITY as u32 + 1),
        ] {
            let mut memory = alloc::vec![0u8; RING_SIZE];
            assert!(ring_init(&mut memory));
            assert!(write_u32(&mut memory, offset, value));
            assert_eq!(ring_take_submission(&mut memory), None);
            assert!(!ring_push_completion(&mut memory, Completion::EMPTY));
            assert_eq!(ring_available_completions(&memory), None);
            assert_eq!(ring_free_completions(&memory), None);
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
        let mut memory = alloc::vec![0u8; RING_SIZE];
        assert!(ring_init(&mut memory));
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
            assert!(ring_push_submission(&mut memory, submission));
            assert_eq!(ring_take_submission(&mut memory), Some(submission));
            let completion = Completion {
                id,
                ..Completion::EMPTY
            };
            assert!(ring_push_completion(&mut memory, completion));
            assert_eq!(ring_pop_completion(&mut memory), Some(completion));
        }
    }

    #[test]
    fn ring_helpers_round_trip_submissions_and_completions() {
        let mut memory = alloc::vec![0u8; RING_SIZE];
        assert!(ring_init(&mut memory));
        let submission = Submission {
            id: 7,
            opcode: RING_OP_CHANNEL_READ,
            flags: 0,
            channel: 0x1_0000_0000,
            buffer: 0x20_0000,
            length: 128,
            reserved: 0,
        };
        assert!(ring_push_submission(&mut memory, submission));
        assert_eq!(ring_take_submission(&mut memory), Some(submission));
        assert_eq!(ring_take_submission(&mut memory), None);

        let completion = Completion {
            id: 7,
            status: 5,
            length: 3,
            handle_count: 1,
            reserved: 0,
            handles: [0x1_0000_0001, 0, 0, 0],
        };
        assert!(ring_push_completion(&mut memory, completion));
        assert_eq!(ring_available_completions(&memory), Some(1));
        assert_eq!(
            ring_free_completions(&memory),
            Some((RING_COMPLETE_CAPACITY - 1) as u32)
        );
        assert_eq!(ring_pop_completion(&mut memory), Some(completion));
        assert_eq!(ring_pop_completion(&mut memory), None);
        assert_eq!(
            ring_free_completions(&memory),
            Some(RING_COMPLETE_CAPACITY as u32)
        );
    }
}

// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;

use framework::boot;
use framework::budget::{Budget, Charge, Resource};
use framework::cpu::{self, MAX_CPUS};
use framework::framebuffer::{DamageRect, Framebuffer};
use framework::handles::{HandleTable, TableError};
use framework::initramfs;
use framework::mm::paging::{Mapping, PageTableError, PAGE_SIZE};
use framework::mm::{FrameSpan, SharedBytes};
use framework::placement::Demand;
use framework::reserve::Reserve;
use framework::share::{self, Clock, Next, RunQueue, Share};
use framework::slab::{Slab, SlabKey};
use framework::spin::SpinLock;
use framework::task::Priority;
use framework::timer::{self, Timer};
use framework::trap::{self, TrapFrame, UserAction, UserEvent};
use framework::user::{self, UserError, UserSpace};
use framework::user_abi::*;
use storage::hash_tree::Root;
use storage::Range;

use crate::alarms::{self, Alarm, AlarmId};
use crate::elf::{self, ElfError};
use crate::files::{self, Opened, Outcome, Work};
use crate::transfers::{self, Action, Place, Transfer};
use crate::{disks, stuck, tasks};

mod addresses;
mod cpus;
mod lending;
mod loans;
mod reserving;
mod watches;
pub use loans::Through;

/// Whoever can both read and write may watch it.
const PROCESS_DEFAULT_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_WAIT | RIGHT_KILL | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const GROUP_ALLOWED_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_KILL | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const THREAD_ALLOWED_RIGHTS: u32 = RIGHT_WAIT | RIGHT_SIGNAL | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const SPACE_ALLOWED_RIGHTS: u32 = RIGHT_MAP | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const CHANNEL_DEFAULT_RIGHTS: u32 = RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const MEMORY_DEFAULT_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER | RIGHT_MAP;
const MEMORY_ALLOWED_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER | RIGHT_MAP | RIGHT_EXECUTE;
const EVENT_DEFAULT_RIGHTS: u32 = RIGHT_WAIT | RIGHT_SIGNAL | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const EVENT_ALLOWED_RIGHTS: u32 = EVENT_DEFAULT_RIGHTS;
const INITRAMFS_ALLOWED_RIGHTS: u32 = RIGHT_READ | RIGHT_DUPLICATE | RIGHT_TRANSFER;
/// With EXECUTE, programs may be started from the file system on a partition.
const BLOCK_ALLOWED_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_EXECUTE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const CPUS_ALLOWED_RIGHTS: u32 = RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const NODE_ALLOWED_RIGHTS: u32 = RIGHT_READ | RIGHT_EXECUTE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
pub const MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_INITRAMFS_PATH: usize = 64;
/// Room for waiting operations of rings grows by this many at a time.
const RING_ROOM: usize = 64;
const DISPLAY_FORMAT_A8R8G8B8: u32 = 1;
const MAX_LOG_PENDING: usize = 8192;
#[cfg(feature = "selftest-light-load")]
const MAX_BACKGROUND_BUSY_CPUS: usize = 1;
#[cfg(not(feature = "selftest-light-load"))]
const MAX_BACKGROUND_BUSY_CPUS: usize = 3;

/// CPUs that a thread may use, with a bit for each.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CpuSet(u32);

impl CpuSet {
    const ALL: Self = Self(u32::MAX);

    fn contains(self, id: usize) -> bool {
        self.0.checked_shr(id as u32).unwrap_or(0) & 1 != 0
    }

    /// Those that programs may use and that are on right now.
    #[cfg(feature = "selftest")]
    fn online() -> Self {
        let online = policy::online_cpus();
        Self(online.into_iter().fold(0, |set, id| set | 1 << id))
    }

    /// Also those that are off.
    fn existing() -> Self {
        Self((0..cpu::count().min(MAX_CPUS)).fold(0, |set, id| set | 1 << id))
    }
}

mod policy {
    use super::*;
    use framework::placement::{self, Candidate, Candidates};

    // Slice length, promotion threshold and migration tie-break weights are
    // kept together so capacity placement can be tuned in one place.
    pub const SLICE_MS: u64 = 4;
    /// Less is not worth an interrupt.
    pub const MIN_SLICE_NS: u64 = 20_000;
    /// So many time slices without sleeping show that a CPU is too slow for a program.
    pub const PROMOTE_AFTER_FULL_SLICES: u32 = 2;
    pub const MIGRATION_LOAD_PENALTY: usize = 1;

    fn is_usable(id: usize) -> bool {
        id < cpu::count() && cpu::is_online(id) && cpus::is_chosen(id)
    }

    pub fn online_cpus() -> Vec<usize> {
        let mut online = Vec::new();
        for id in 0..cpu::count().min(MAX_CPUS) {
            if is_usable(id) {
                online.push(id);
            }
        }
        if online.is_empty() {
            online.push(cpu::current_id());
        }
        online
    }

    pub fn cpu_load(id: usize) -> usize {
        super::cpu_scheduler(id).map_or(usize::MAX, |scheduler| {
            let queued = scheduler.queue.lock().len();
            let running = usize::from(scheduler.current.lock().is_some());
            queued
                .saturating_add(running)
                .saturating_add(MIGRATION_LOAD_PENALTY)
        })
    }

    fn candidate(id: usize) -> Candidate {
        let load = cpu_load(id);
        // The kernel can have work there too.
        let busy = usize::from(!super::is_idle(id));
        Candidate {
            id,
            capacity: cpu::capacity(id),
            cost: cpu::cost(id),
            load: load.saturating_sub(MIGRATION_LOAD_PENALTY).max(busy),
        }
    }

    fn candidates(allowed: CpuSet) -> Candidates {
        core::array::from_fn(|id| {
            let usable = is_usable(id) && allowed.contains(id);
            usable.then(|| candidate(id))
        })
    }

    /// A place for a program that is new or has to leave its CPU. If all that it allows are off,
    /// it is the first one, which never is.
    pub fn choose(demand: u32, allowed: CpuSet) -> usize {
        let turn = super::PLACE_CURSOR.fetch_add(1, Ordering::Relaxed);
        let chosen = placement::choose(&candidates(allowed), demand, turn);
        chosen.unwrap_or_else(cpu::boot)
    }

    pub fn is_enough(cpu: usize, demand: u32) -> bool {
        placement::fits(demand, cpu::capacity(cpu))
    }

    /// Whether `current` is as good as it gets for a program that has it for itself.
    pub fn is_best(current: usize, demand: u32, allowed: CpuSet) -> bool {
        let fits = |id| placement::fits(demand, cpu::capacity(id));
        let mut others =
            (0..cpu::count().min(MAX_CPUS)).filter(|id| allowed.contains(*id) && is_usable(*id));
        fits(current) && others.all(|id| !fits(id) || cpu::cost(id) >= cpu::cost(current))
    }

    /// Where a program goes on that could stay on `current`.
    pub fn improve(current: usize, demand: u32, crowded: bool, allowed: CpuSet) -> usize {
        let better = placement::improve(&candidates(allowed), candidate(current), demand, crowded);
        better.unwrap_or(current)
    }

    /// Whether others wait for a CPU whose program has used up its time slice.
    pub fn is_crowded(current: usize) -> bool {
        cpu_load(current) > MIGRATION_LOAD_PENALTY
            || super::tasks::runnable(current, Priority::Normal)
    }
}

fn allowed_rights(kind: ObjectKind) -> u32 {
    match kind {
        ObjectKind::Process => PROCESS_DEFAULT_RIGHTS,
        ObjectKind::Group => GROUP_ALLOWED_RIGHTS,
        ObjectKind::Thread => THREAD_ALLOWED_RIGHTS,
        ObjectKind::AddressSpace => SPACE_ALLOWED_RIGHTS,
        ObjectKind::Memory => MEMORY_ALLOWED_RIGHTS,
        ObjectKind::Channel => CHANNEL_DEFAULT_RIGHTS,
        ObjectKind::Event => EVENT_ALLOWED_RIGHTS,
        ObjectKind::Initramfs => INITRAMFS_ALLOWED_RIGHTS,
        ObjectKind::Disks | ObjectKind::Block => BLOCK_ALLOWED_RIGHTS,
        ObjectKind::Node => NODE_ALLOWED_RIGHTS,
        ObjectKind::Cpus => CPUS_ALLOWED_RIGHTS,
        ObjectKind::Watch => watches::ALLOWED_RIGHTS,
        // The handle itself has at most the rights of the original.
        ObjectKind::Lent | ObjectKind::Loan => RIGHTS_MASK,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectKind {
    Process,
    Group,
    Thread,
    AddressSpace,
    Memory,
    Channel,
    Event,
    Initramfs,
    /// The partitions of all disks.
    Disks,
    /// Which CPUs are in use.
    Cpus,
    Block,
    /// A file or a directory.
    Node,
    /// Handles the faults of a process.
    Watch,
    /// What was lent.
    Lent,
    /// The right to take it back.
    Loan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObjectKey {
    kind: ObjectKind,
    slot: SlabKey,
}

impl ObjectKey {
    fn new(kind: ObjectKind, slot: SlabKey) -> Self {
        Self { kind, slot }
    }
}

fn encode_handle(index: u32, generation: u32) -> u64 {
    (u64::from(generation) << HANDLE_GENERATION_SHIFT) | u64::from(index)
}

#[derive(Clone, Copy)]
struct HandleEntry {
    object: ObjectKey,
    rights: u32,
}

/// The handles of a process, and what their table takes from the limits of its group.
struct Handles {
    table: HandleTable<HandleEntry>,
    charge: Charge,
}

impl Handles {
    fn new(charge: Charge) -> Self {
        Self {
            table: HandleTable::new(MAX_HANDLE_TABLE),
            charge,
        }
    }

    /// Makes sure that `count` handles can be added.
    fn reserve(&mut self, count: usize) -> Result<(), i64> {
        let charge = &mut self.charge;
        self.table
            .reserve(count, |bytes| pay(charge, bytes))
            .map_err(|error| match error {
                TableError::Full => ERR_NO_SPACE,
                TableError::OutOfMemory => ERR_NO_MEMORY,
            })
    }

    fn insert(&mut self, entry: HandleEntry) -> Result<u64, i64> {
        self.reserve(1)?;
        self.table.insert(entry).ok_or(ERR_NO_SPACE)
    }
}

/// The processes that may wait for an object, oldest first.
///
/// Whoever is going to wait first notes in the state of the process what it waits for, then
/// adds the process here, and then looks at the object once more. Whoever changes the object
/// does so before it wakes the list. So at least one of the two sees the other.
struct Waiters(SpinLock<WaitList>);

struct WaitList {
    keys: Vec<SlabKey>,
    /// A CPU is going through the list. Only this one removes anything.
    waking: bool,
    /// The object has changed since that CPU started.
    again: bool,
}

impl Waiters {
    const fn new() -> Self {
        Self(SpinLock::new(WaitList {
            keys: Vec::new(),
            waking: false,
            again: false,
        }))
    }

    fn add(&self, key: SlabKey) {
        let mut list = self.0.lock();
        if !list.keys.contains(&key) {
            if list.keys.len() == list.keys.capacity() && !list.waking {
                // An object that never changes would otherwise collect every process that has
                // ever waited for it.
                list.keys
                    .retain(|key| get_process(*key).is_some_and(|process| process.end().is_none()));
            }
            list.keys.push(key);
        }
        drop(list);
        sleep_wake_fence();
    }

    /// Calls `wake` for the processes in turn until it returns false because nothing is left
    /// for the others. A process for which `waits` is false afterwards leaves the list.
    fn wake(&self, waits: impl Fn(&ProcessObject) -> bool, wake: impl Fn(&ProcessObject) -> bool) {
        sleep_wake_fence();
        {
            let mut list = self.0.lock();
            if list.waking {
                list.again = true;
                return;
            }
            list.waking = true;
        }
        loop {
            let mut index = 0;
            loop {
                let Some(key) = self.0.lock().keys.get(index).copied() else {
                    break;
                };
                let process = get_process(key);
                let go_on = process.as_ref().is_none_or(|process| wake(process));
                {
                    // Under this lock, or a process that starts to wait again right now would
                    // find itself in the list and then be removed.
                    let mut list = self.0.lock();
                    if process.as_ref().is_some_and(|process| waits(process)) {
                        index += 1;
                    } else {
                        list.keys.remove(index);
                    }
                }
                if !go_on {
                    break;
                }
            }
            let mut list = self.0.lock();
            if !core::mem::take(&mut list.again) {
                list.waking = false;
                return;
            }
        }
    }
}

struct Message {
    bytes: Vec<u8>,
    handles: Vec<HandleEntry>,
    /// Belongs to the sender until somebody reads the message.
    _charge: Charge,
}

impl Message {
    fn from_kernel(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            handles: Vec::new(),
            _charge: Charge::none(),
        }
    }
}

/// About what an object takes in the kernel, with its place in the table and the memory
/// that the heap adds.
const fn object_cost<T>() -> usize {
    size_of::<T>() + 64
}

struct ChannelEndpointObject {
    peer: SpinLock<Option<ObjectKey>>,
    peer_closed: AtomicBool,
    queue: SpinLock<VecDeque<Message>>,
    refs: AtomicU32,
    log_sink: bool,
    display_server: bool,
    terminal: bool,
    dropped: AtomicU32,
    kernel_owned: bool,
    waiters: Waiters,
    _charge: Charge,
}

impl ChannelEndpointObject {
    fn new(charge: Charge) -> Self {
        Self {
            peer: SpinLock::new(None),
            peer_closed: AtomicBool::new(false),
            queue: SpinLock::new(VecDeque::new()),
            refs: AtomicU32::new(1),
            log_sink: false,
            display_server: false,
            terminal: false,
            dropped: AtomicU32::new(0),
            kernel_owned: false,
            waiters: Waiters::new(),
            _charge: charge,
        }
    }

    fn log_sink() -> Self {
        Self {
            log_sink: true,
            kernel_owned: true,
            ..Self::new(Charge::none())
        }
    }

    fn terminal() -> Self {
        Self {
            terminal: true,
            kernel_owned: true,
            ..Self::new(Charge::none())
        }
    }

    fn display_server() -> Self {
        Self {
            display_server: true,
            kernel_owned: true,
            ..Self::new(Charge::none())
        }
    }
}

enum MemoryBacking {
    Static(&'static [u8]),
    /// Shared with the disks that work on it.
    Frames(Arc<FrameSpan>),
}

struct MemoryObject {
    backing: SpinLock<MemoryBacking>,
    refs: AtomicU32,
    /// Processes with results that find no room in the ring here.
    waiters: Waiters,
    /// Who can write to it. Changes only while `backing` is locked, except that somebody less can.
    writers: AtomicU32,
    /// Nobody can write to it any more, see RFC 0025. Changes only while `backing` is locked.
    sealed: AtomicBool,
    /// The kernel has written to it as a ring. Changes only while `backing` is locked.
    is_ring: AtomicBool,
    _charge: Charge,
}

impl MemoryObject {
    fn new(backing: MemoryBacking, charge: Charge) -> Self {
        Self {
            backing: SpinLock::new(backing),
            refs: AtomicU32::new(1),
            waiters: Waiters::new(),
            writers: AtomicU32::new(0),
            sealed: AtomicBool::new(false),
            is_ring: AtomicBool::new(false),
            _charge: charge,
        }
    }

    /// For contents that nobody ever has the right to change.
    fn sealed(backing: MemoryBacking, charge: Charge) -> Self {
        let memory = Self::new(backing, charge);
        memory.sealed.store(true, Ordering::Release);
        memory
    }

    fn is_sealed(&self) -> bool {
        self.sealed.load(Ordering::Acquire)
    }

    fn seal(&self) -> Result<(), i64> {
        let backing = self.backing.lock();
        if self.is_sealed() {
            return Ok(());
        }
        if self.is_ring.load(Ordering::Acquire) {
            return Err(ERR_INVALID_ARGUMENT);
        }
        // Whoever works with the pages in the background keeps them.
        let free = match &*backing {
            MemoryBacking::Static(_) => true,
            MemoryBacking::Frames(span) => Arc::strong_count(span) == 1,
        };
        if !free || self.writers.load(Ordering::Acquire) != 0 {
            return Err(ERR_IN_USE);
        }
        self.sealed.store(true, Ordering::Release);
        Ok(())
    }

    fn size(&self) -> usize {
        match &*self.backing.lock() {
            MemoryBacking::Static(bytes) => bytes.len(),
            MemoryBacking::Frames(span) => span.len(),
        }
    }
}

struct EventObject {
    signaled: AtomicU32,
    refs: AtomicU32,
    waiters: Waiters,
    _charge: Charge,
}

impl EventObject {
    fn new(charge: Charge) -> Self {
        Self {
            signaled: AtomicU32::new(0),
            refs: AtomicU32::new(1),
            waiters: Waiters::new(),
            _charge: charge,
        }
    }
}

struct InitramfsObject {
    bytes: &'static [u8],
    refs: AtomicU32,
}

struct BlockObject {
    range: Range,
    through: Option<Through>,
    refs: AtomicU32,
    _charge: Charge,
}

struct NodeObject {
    opened: Opened,
    through: Option<Through>,
    refs: AtomicU32,
    _charge: Charge,
}

/// There is only one object of this kind, and it exists all the time.
const DISKS: ObjectKey = ObjectKey {
    kind: ObjectKind::Disks,
    slot: SlabKey {
        index: 0,
        generation: 0,
    },
};

/// So is there of this one.
const ALL_CPUS: ObjectKey = ObjectKey {
    kind: ObjectKind::Cpus,
    ..DISKS
};

#[derive(Clone, Copy)]
struct MappedMemory {
    object: ObjectKey,
    /// The lent handle that it was mapped with.
    lent: Option<ObjectKey>,
    va: usize,
    len: usize,
    writable: bool,
}

/// Memory that is not mapped any more. A CPU may still reach it, and it has to stay until all have
/// forgotten the mapping.
struct Unmapped {
    object: ObjectKey,
    writable: bool,
}

impl Unmapped {
    /// No CPU can reach the memory through the mapping any more.
    fn release(self) {
        if self.writable {
            if let Some(memory) = get_memory(self.object.slot) {
                decrement(&memory.writers);
            }
        }
        release_ref(self.object);
    }
}

struct AddressSpaceInner {
    space: UserSpace,
    _owned: Vec<FrameSpan>,
    /// Sorted by address.
    mapped_memories: Vec<MappedMemory>,
    /// Memory of the program, its page tables and the records of its mappings.
    charge: Charge,
    /// Counts the program until its memory is gone.
    _program: Charge,
}

impl AddressSpaceInner {
    /// Finds the lowest free range for `len` bytes and the position of a mapping there
    /// in `mapped_memories`. A page stays free behind every mapping, so that running
    /// over its end faults.
    fn find_range(&self, len: usize) -> Option<(usize, usize)> {
        let mut start = USER_MMAP_BASE;
        for (position, mapping) in self.mapped_memories.iter().enumerate() {
            if start.checked_add(len)?.checked_add(PAGE_SIZE)? <= mapping.va {
                return Some((start, position));
            }
            start = mapping
                .va
                .checked_add(mapping.len)?
                .checked_add(PAGE_SIZE)?;
        }
        (start.checked_add(len)? <= USER_MMAP_END).then_some((start, self.mapped_memories.len()))
    }

    /// Maps a span and pays for its record and for the tables. How many tables it takes is
    /// only known afterwards, so there has to be room for the most that it can be.
    fn map(&mut self, va: usize, span: &FrameSpan, mapping: Mapping) -> Result<(), UserError> {
        let record = size_of::<MappedMemory>();
        let most = UserSpace::table_frames_for(span.len());
        if !pay(&mut self.charge, record + most * PAGE_SIZE) {
            return Err(UserError::OutOfMemory);
        }
        let before = self.space.table_frames();
        let result = self.space.map_span(va, span, mapping);
        let taken = self.space.table_frames() - before;
        self.charge.shrink(most.saturating_sub(taken) * PAGE_SIZE);
        if result.is_err() {
            self.charge.shrink(record);
        }
        result
    }

    fn unmap(&mut self, va: usize) -> Result<Unmapped, i64> {
        let position = self
            .mapped_memories
            .iter()
            .position(|mapping| mapping.va == va)
            .ok_or(ERR_INVALID_ARGUMENT)?;
        let mapping = self.mapped_memories.remove(position);
        self.charge.shrink(size_of::<MappedMemory>());
        self.space
            .unmap_range(mapping.va, mapping.len)
            .map_err(|_| ERR_INVALID_ARGUMENT)?;
        Ok(Unmapped {
            object: mapping.object,
            writable: mapping.writable,
        })
    }
}

struct AddressSpaceObject {
    inner: SpinLock<AddressSpaceInner>,
}

impl Drop for AddressSpaceInner {
    fn drop(&mut self) {
        for MappedMemory {
            object, writable, ..
        } in self.mapped_memories.drain(..)
        {
            Unmapped { object, writable }.release();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadState {
    Runnable,
    Blocked,
    Dead,
}

#[derive(Clone, Copy)]
enum PendingOp {
    ChannelRead {
        channel: ObjectKey,
        data: usize,
        len: usize,
        handles: usize,
        handle_capacity: usize,
        /// The thread has sent a message with the same call.
        sent: bool,
    },
    RingWait {
        ring: ObjectKey,
        min_complete: u64,
    },
    ProcessWait {
        target: ObjectKey,
    },
    EventWait {
        event: ObjectKey,
    },
    Sleep,
    Address {
        key: addresses::Key,
        /// Number of the thread that it waits for, or 0.
        owner: u32,
    },
    /// The answer of whoever watches the program.
    Fault,
}

impl PendingOp {
    /// The object with the list that the process of this thread is in.
    fn object(&self) -> Option<ObjectKey> {
        match self {
            Self::ChannelRead { channel, .. } => Some(*channel),
            Self::ProcessWait { target } => Some(*target),
            Self::EventWait { event } => Some(*event),
            Self::RingWait { ring, .. } => Some(*ring),
            Self::Sleep | Self::Address { .. } | Self::Fault => None,
        }
    }

    /// The second result if it ends with an error.
    fn after_error(&self) -> usize {
        matches!(self, Self::ChannelRead { sent: true, .. }).into()
    }

    /// Whether `thread_cancel` ends it.
    fn can_be_canceled(&self) -> bool {
        !matches!(self, Self::Address { .. } | Self::Fault)
    }
}

#[derive(Clone, Copy)]
struct RingPending {
    /// Older operations of a process have smaller numbers.
    sequence: u64,
    ring: ObjectKey,
    id: u64,
    operation: RingOperation,
    /// The lent handle that it waits with.
    lent: Option<ObjectKey>,
    /// A CPU is trying to complete it.
    busy: bool,
    /// The program has cancelled it in the meantime.
    canceled: bool,
}

#[derive(Clone, Copy)]
enum RingOperation {
    Read {
        channel: ObjectKey,
        pointer: usize,
        length: usize,
    },
    Timer(Alarm),
    Event(ObjectKey),
    Exit(ObjectKey),
    /// A task of the kernel works on it, and `finish_operation` brings the result.
    Transfer,
    /// Finished, but the ring has no room for the result. A message or a signal is taken
    /// already then, so the result must not be lost.
    Finished(Completion),
}

impl RingPending {
    /// Whether the loan is over that it needs to go on.
    fn waits_in_vain(&self) -> bool {
        !matches!(
            self.operation,
            RingOperation::Transfer | RingOperation::Finished(_)
        ) && loans::is_over(self.lent)
    }

    /// The object with the list that this process is in.
    fn object(&self) -> Option<ObjectKey> {
        match self.operation {
            RingOperation::Read { channel, .. } => Some(channel),
            RingOperation::Event(event) => Some(event),
            RingOperation::Exit(target) => Some(target),
            RingOperation::Finished(_) => Some(self.ring),
            RingOperation::Timer(_) | RingOperation::Transfer => None,
        }
    }
}

/// How a process has ended or is going to.
#[derive(Clone, Copy)]
struct End {
    code: i64,
    faulted: bool,
}

struct ProcessStateData {
    /// Its threads end instead of entering the program again.
    ending: Option<End>,
    /// All threads have ended, and nothing of the process is left but this.
    ended: Option<End>,
    watch: Option<SlabKey>,
    /// The operations by their sequence number.
    ring_pending: BTreeMap<u64, RingPending>,
    ring_sequence: u64,
    /// How many operations are paid for.
    ring_room: usize,
    ring_charge: Charge,
}

impl ProcessStateData {
    /// Makes sure that one more operation may wait.
    fn reserve_ring_operation(&mut self) -> Result<(), i64> {
        if self.ring_pending.len() < self.ring_room {
            return Ok(());
        }
        if self.ring_room >= MAX_RING_WAITING {
            return Err(ERR_NO_SPACE);
        }
        let room = RING_ROOM * size_of::<(u64, RingPending)>();
        if !pay(&mut self.ring_charge, room) {
            return Err(ERR_NO_MEMORY);
        }
        self.ring_room += RING_ROOM;
        Ok(())
    }
}

/// Processes that can be ended together, see RFC 0008, and that share limits, see RFC 0009.
struct GroupObject {
    /// Keeps the groups around this one reachable from the outermost.
    parent: Option<Arc<GroupObject>>,
    depth: usize,
    members: SpinLock<GroupMembers>,
    /// What the processes and the groups inside use.
    budget: Arc<Budget>,
    share: Arc<Share>,
    /// What the group itself takes from the one around it.
    _charge: Charge,
    refs: AtomicU32,
}

struct GroupMembers {
    /// Nothing can join any more.
    ended: bool,
    processes: Vec<SlabKey>,
    groups: Vec<Weak<GroupObject>>,
}

impl GroupObject {
    const COST: usize = object_cost::<Self>() + object_cost::<Share>();

    /// Creates a group inside `parent`.
    fn new(parent: Option<Arc<GroupObject>>) -> Result<Arc<Self>, i64> {
        let depth = parent.as_ref().map_or(1, |parent| parent.depth + 1);
        if depth > MAX_GROUP_DEPTH {
            return Err(ERR_NO_SPACE);
        }
        let around = parent.as_ref().map(|parent| &parent.budget);
        let charge = Charge::new(around, Resource::Memory, Self::COST).ok_or(ERR_NO_MEMORY)?;
        let share = parent.as_ref().map(|parent| parent.share.clone());
        let group = Arc::new(Self {
            budget: Arc::new(Budget::new(around.cloned())),
            share: Arc::new(Share::new(share)),
            _charge: charge,
            parent,
            depth,
            members: SpinLock::new(GroupMembers {
                ended: false,
                processes: Vec::new(),
                groups: Vec::new(),
            }),
            refs: AtomicU32::new(1),
        });
        if let Some(parent) = &group.parent {
            let mut members = parent.members.lock();
            if members.ended {
                return Err(ERR_CANCELED);
            }
            members.groups.retain(|group| group.strong_count() != 0);
            members.groups.push(Arc::downgrade(&group));
        }
        Ok(group)
    }

    /// Adds a process that has not started yet.
    fn add(&self, process: SlabKey) -> Result<(), i64> {
        let mut members = self.members.lock();
        if members.ended {
            return Err(ERR_CANCELED);
        }
        members.processes.push(process);
        Ok(())
    }

    fn remove(&self, process: SlabKey) {
        let mut members = self.members.lock();
        if let Some(index) = members.processes.iter().position(|key| *key == process) {
            members.processes.swap_remove(index);
        }
    }
}

/// Takes memory of the kernel for a program, from the limits of its group.
///
/// Everything that a program can make the kernel keep comes through here. It is refused while
/// half of the reserve is left, so that whatever is going on already, and whatever gives memory
/// back, never finds an empty heap.
fn pay(charge: &mut Charge, bytes: usize) -> bool {
    memory_is_left() && charge.grow(bytes)
}

fn memory_is_left() -> bool {
    use framework::mm::frame::{make_free, KERNEL_RESERVE};
    make_free(KERNEL_RESERVE / 2)
}

fn charge_group(group: Option<&GroupObject>, resource: Resource, amount: usize) -> Option<Charge> {
    if resource == Resource::Memory && !memory_is_left() {
        return None;
    }
    Charge::new(group.map(|group| &group.budget), resource, amount)
}

/// For something that belongs to the group and grows.
fn charge_later(group: Option<&GroupObject>) -> Charge {
    Charge::empty(group.map(|group| &group.budget), Resource::Memory)
}

struct ProcessObject {
    pid: u64,
    /// The processes that the kernel starts itself have none.
    group: Option<Arc<GroupObject>>,
    /// Where `PROCESSES` holds this object, as `encode_handle` would write it.
    key: AtomicU64,
    /// Processes that wait for the end of this one.
    waiters: Waiters,
    space: SpinLock<Option<ObjectKey>>,
    /// Those that have not ended, sorted by their numbers. A thread that a CPU has not left yet is here
    /// too, so the memory of the process stays until the list is empty.
    threads: SpinLock<Vec<Arc<ThreadObject>>>,
    /// Whether a thread has ever chosen a priority. Otherwise there is nothing to lend.
    has_priorities: AtomicBool,
    handles: SpinLock<Handles>,
    state: SpinLock<ProcessStateData>,
    refs: AtomicU32,
    pinned: bool,
    resources_cleaned: AtomicBool,
    _charge: Charge,
}

impl ProcessObject {
    /// What a process takes in the kernel. Handles and operations that wait are paid for when
    /// there is no more room for them.
    const COST: usize = object_cost::<Self>();

    fn new(pid: u64, group: Option<Arc<GroupObject>>, pinned: bool, charge: Charge) -> Self {
        let handles = Handles::new(charge_later(group.as_deref()));
        let ring_charge = charge_later(group.as_deref());
        Self {
            pid,
            group,
            key: AtomicU64::new(0),
            waiters: Waiters::new(),
            space: SpinLock::new(None),
            threads: SpinLock::new(Vec::new()),
            has_priorities: AtomicBool::new(false),
            handles: SpinLock::new(handles),
            state: SpinLock::new(ProcessStateData {
                ending: None,
                ended: None,
                watch: None,
                ring_pending: BTreeMap::new(),
                ring_sequence: 0,
                ring_room: 0,
                ring_charge,
            }),
            refs: AtomicU32::new(0),
            pinned,
            resources_cleaned: AtomicBool::new(false),
            _charge: charge,
        }
    }

    /// Takes memory from the limits of its group.
    fn charge(&self, bytes: usize) -> Result<Charge, i64> {
        charge_group(self.group.as_deref(), Resource::Memory, bytes).ok_or(ERR_NO_MEMORY)
    }

    fn share(&self) -> Option<&Arc<Share>> {
        self.group.as_ref().map(|group| &group.share)
    }

    fn key(&self) -> SlabKey {
        load_key(&self.key)
    }

    fn is_ending(&self) -> bool {
        self.state.lock().ending.is_some()
    }

    fn end(&self) -> Option<End> {
        self.state.lock().ended
    }

    /// Whether one of its threads or a ring operation waits for this object.
    fn waits_for(&self, object: ObjectKey) -> bool {
        let in_ring = {
            let state = self.state.lock();
            let mut rings = state.ring_pending.values();
            rings.any(|pending| pending.object() == Some(object))
        };
        in_ring || self.waiting_thread(object).is_some()
    }

    /// The thread that has waited for this object for the longest time.
    fn waiting_thread(&self, object: ObjectKey) -> Option<Arc<ThreadObject>> {
        let threads = self.threads.lock();
        let waiting = threads.iter().filter_map(|thread| {
            let state = thread.state.lock();
            state.waits_for(object).then_some((state.since, thread))
        });
        let longest = waiting.min_by_key(|(since, _)| *since);
        longest.map(|(_, thread)| Arc::clone(thread))
    }

    /// Calls `visit` for every thread. One that is created meanwhile may be left out, and one
    /// may come twice when another one ends.
    fn each_thread(&self, mut visit: impl FnMut(&Arc<ThreadObject>)) {
        // From the end, because the threads behind one that ends move forward.
        let count = self.threads.lock().len();
        for index in (0..count).rev() {
            let thread = self.threads.lock().get(index).cloned();
            if let Some(thread) = thread {
                visit(&thread);
            }
        }
    }
}

struct ThreadStateData {
    state: ThreadState,
    /// The program does not go on with this thread, and its CPU is about to leave it.
    leaving: bool,
    exit_code: i64,
    saved_frame: Option<TrapFrame>,
    pending: Option<PendingOp>,
    /// Since when it waits, in ticks of the counter.
    since: u64,
    /// The lent handle that `pending` waits with.
    lent: Option<ObjectKey>,
    /// The deadline of the wait.
    limit: Option<AlarmId>,
    /// It has come while somebody tried to finish the wait.
    timed_out: bool,
    /// The next wait ends before it has begun.
    canceled: bool,
    queued_on: Option<usize>,
    last_cpu: usize,
    /// What it has chosen. That of the clock can be higher while somebody waits for it.
    priority: share::Priority,
    clock: Clock,
    reservation: Option<reserving::Reservation>,
    /// Where it may run.
    cpus: CpuSet,
    full_slices: u32,
    demand: Demand,
}

impl ThreadStateData {
    /// How fast a CPU has to be for it. A thread that can wait never needs a fast one.
    fn needs(&self) -> u32 {
        match self.clock.priority {
            share::Priority::Low => 0,
            _ => self.demand.amount(),
        }
    }

    /// Where it goes if it cannot stay on its CPU: to its reserved time, or to any other.
    fn new_place(&self) -> usize {
        let reserved = self.reservation.as_ref().map(|it| it.cpu);
        // Only when a CPU could not be switched on, its time has gone with it.
        let reserved = reserved.filter(|cpu| cpus::is_chosen(*cpu));
        reserved.unwrap_or_else(|| policy::choose(self.needs(), self.cpus))
    }

    fn waits_for(&self, object: ObjectKey) -> bool {
        self.state == ThreadState::Blocked
            && self.pending.and_then(|pending| pending.object()) == Some(object)
    }
}

/// Where a new thread begins.
#[derive(Clone, Copy, Default)]
struct ThreadStart {
    entry: usize,
    stack: usize,
    argument: usize,
    thread_pointer: usize,
}

/// What the scheduler runs. See RFC 0015.
struct ThreadObject {
    process: Arc<ProcessObject>,
    /// What programs call it. No other one has the same, and it is never 0.
    number: u32,
    /// Where `THREADS` holds this object, as `encode_handle` would write it.
    key: AtomicU64,
    /// Processes that wait for the end of this thread.
    waiters: Waiters,
    state: SpinLock<ThreadStateData>,
    refs: AtomicU32,
    _charge: Charge,
}

impl ThreadObject {
    /// What a thread takes in the kernel, with its places in lists.
    const COST: usize = object_cost::<Self>() + 64;

    fn new(
        process: Arc<ProcessObject>,
        start: ThreadStart,
        priority: share::Priority,
        charge: Charge,
    ) -> Self {
        // The highest bit is left for programs, see `Mutex` in the runtime.
        let number = NEXT_THREAD.fetch_add(1, Ordering::Relaxed) % 0x7fff_ffff + 1;
        let ThreadStart { entry, stack, .. } = start;
        let mut frame = TrapFrame::user(entry, stack, start.argument, number as usize);
        frame.set_thread_pointer(start.thread_pointer);
        Self {
            process,
            number,
            key: AtomicU64::new(0),
            waiters: Waiters::new(),
            state: SpinLock::new(ThreadStateData {
                state: ThreadState::Runnable,
                leaving: false,
                exit_code: 0,
                saved_frame: Some(frame),
                pending: None,
                since: 0,
                lent: None,
                limit: None,
                timed_out: false,
                canceled: false,
                queued_on: None,
                last_cpu: 0,
                priority,
                clock: Clock::new(priority),
                reservation: None,
                cpus: CpuSet::ALL,
                full_slices: 0,
                demand: Demand::new(),
            }),
            refs: AtomicU32::new(0),
            _charge: charge,
        }
    }

    fn key(&self) -> SlabKey {
        load_key(&self.key)
    }

    /// Puts the thread to sleep. Afterwards the caller adds its process to the list of the
    /// object and then looks at the object once more.
    ///
    /// Fails if the wait is over already. Otherwise `keep_limit` has to follow.
    fn block(
        &self,
        frame: &TrapFrame,
        pending: PendingOp,
        lent: Option<ObjectKey>,
        limit: Option<Alarm>,
    ) -> Result<(), i64> {
        if limit.is_some_and(|limit| limit.reached()) {
            return Err(ERR_TIMED_OUT);
        }
        let mut state = self.state.lock();
        if pending.can_be_canceled() && core::mem::take(&mut state.canceled) {
            return Err(ERR_CANCELED);
        }
        state.limit = limit.map(|limit| limit.id);
        state.timed_out = false;
        state.pending = Some(pending);
        state.since = framework::arch::timer_counter();
        state.lent = lent;
        state.saved_frame = Some(*frame);
        state.state = ThreadState::Blocked;
        Ok(())
    }

    /// Has the wait that has just begun end at its deadline.
    fn keep_limit(&self, limit: Option<Alarm>) {
        let Some(limit) = limit else {
            return;
        };
        alarms::set(limit, self.process.key());
        // If the wait is over by now, nobody else forgets the deadline.
        let current = self.state.lock().limit;
        if current != Some(limit.id) {
            alarms::cancel(limit.id);
        }
    }

    /// The exit code of a thread that has ended.
    fn exit_code(&self) -> Option<i64> {
        let state = self.state.lock();
        (state.state == ThreadState::Dead).then_some(state.exit_code)
    }
}

fn load_key(key: &AtomicU64) -> SlabKey {
    let key = key.load(Ordering::Relaxed);
    SlabKey {
        index: key as u32,
        generation: (key >> 32) as u32,
    }
}

struct CpuScheduler {
    queue: SpinLock<RunQueue<SlabKey>>,
    /// How much of its time is reserved, in thousandths.
    reserved: AtomicUsize,
    /// When the program that runs got the CPU, or 0.
    since: AtomicU64,
    current: SpinLock<Option<Arc<ThreadObject>>>,
    idle: AtomicBool,
    preempt: AtomicBool,
    /// A more urgent program has woken up, and it is its turn.
    give_way: AtomicBool,
    /// Whether normal kernel tasks run before the next program.
    tasks_first: AtomicBool,
    /// When the time slice ends, in ticks of the counter.
    slice_end: AtomicU64,
    /// The program that runs is about to sleep and wakes another one that it waits for.
    hands_over: AtomicBool,
    /// Who gets the rest of the time slice. It is in the queue like the others.
    next: SpinLock<Option<SlabKey>>,
    /// The number of the program, or 0, for `activity`.
    program: AtomicU64,
    /// The system call that the program is in, or `NO_CALL`.
    call: AtomicU64,
}

const NO_CALL: u64 = u64::MAX;

impl CpuScheduler {
    const fn new() -> Self {
        Self {
            queue: SpinLock::new(RunQueue::new()),
            reserved: AtomicUsize::new(0),
            since: AtomicU64::new(0),
            current: SpinLock::new(None),
            idle: AtomicBool::new(true),
            preempt: AtomicBool::new(false),
            give_way: AtomicBool::new(false),
            tasks_first: AtomicBool::new(false),
            slice_end: AtomicU64::new(0),
            hands_over: AtomicBool::new(false),
            next: SpinLock::new(None),
            program: AtomicU64::new(0),
            call: AtomicU64::new(NO_CALL),
        }
    }
}

static PROCESSES: SpinLock<Slab<Arc<ProcessObject>>> = SpinLock::new(Slab::new());
static GROUPS: SpinLock<Slab<Arc<GroupObject>>> = SpinLock::new(Slab::new());
static THREADS: SpinLock<Slab<Arc<ThreadObject>>> = SpinLock::new(Slab::new());
static SPACES: SpinLock<Slab<Arc<AddressSpaceObject>>> = SpinLock::new(Slab::new());
static MEMORIES: SpinLock<Slab<Arc<MemoryObject>>> = SpinLock::new(Slab::new());
static CHANNELS: SpinLock<Slab<Arc<ChannelEndpointObject>>> = SpinLock::new(Slab::new());
static EVENTS: SpinLock<Slab<Arc<EventObject>>> = SpinLock::new(Slab::new());
static INITRAMFS: SpinLock<Slab<Arc<InitramfsObject>>> = SpinLock::new(Slab::new());
static BLOCKS: SpinLock<Slab<Arc<BlockObject>>> = SpinLock::new(Slab::new());
static NODES: SpinLock<Slab<Arc<NodeObject>>> = SpinLock::new(Slab::new());
static LOG_PENDING: SpinLock<Vec<u8>> = SpinLock::new(Vec::new());
static LOG_FLUSH: SpinLock<()> = SpinLock::new(());
/// The end of a program, which may have closed it.
static TERMINAL_ENDPOINT: SpinLock<Option<ObjectKey>> = SpinLock::new(None);
static INPUT_ENDPOINT: SpinLock<Option<ObjectKey>> = SpinLock::new(None);
static TLB_LOCK: SpinLock<()> = SpinLock::new(());
static TLB_SHOOTDOWN_SEQ: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_COUNT: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_LAST_ACKS: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_ACK: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Unmapped memory that a CPU may still reach, with the shootdown that every CPU
/// has to answer before the reference can go.
static TLB_PENDING: SpinLock<Vec<(u64, Unmapped)>> = SpinLock::new(Vec::new());
static DISPLAY: SpinLock<DisplayState> = SpinLock::new(DisplayState {
    framebuffer: None,
    owner_pid: None,
    presents: 0,
});

struct DisplayState {
    framebuffer: Option<Framebuffer>,
    owner_pid: Option<u64>,
    presents: u64,
}

pub struct InputKey {
    pub code: u32,
    pub pressed: bool,
    pub timestamp: u64,
}
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static NEXT_THREAD: AtomicU32 = AtomicU32::new(0);
static FAULT_COUNT: AtomicU32 = AtomicU32::new(0);
static PLACE_CURSOR: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_BUSY: AtomicBool = AtomicBool::new(false);
static BACKGROUND_BUSY_TARGET: [AtomicBool; MAX_CPUS] =
    [const { AtomicBool::new(false) }; MAX_CPUS];
static BACKGROUND_BUSY_CPUS: AtomicUsize = AtomicUsize::new(0);
static PREEMPTION_COUNT: AtomicU64 = AtomicU64::new(0);
/// How often a program had to give way to a more urgent one.
static OVERTAKE_COUNT: AtomicU64 = AtomicU64::new(0);
static PROMOTION_COUNT: AtomicU64 = AtomicU64::new(0);
static MIGRATION_COUNT: AtomicU64 = AtomicU64::new(0);
/// How often a program has left the rest of its time slice to the one that it calls.
static HANDOVER_COUNT: AtomicU64 = AtomicU64::new(0);
static SMALL_PLACEMENT_COUNT: AtomicU64 = AtomicU64::new(0);
static TICKLESS_IDLE_COUNT: AtomicU64 = AtomicU64::new(0);
static CPUS: [CpuScheduler; MAX_CPUS] = [const { CpuScheduler::new() }; MAX_CPUS];

#[derive(Clone, Copy, Debug, Default)]
pub struct SchedulerStats {
    pub preemptions: u64,
    pub promotions: u64,
    pub migrations: u64,
    pub small_placements: u64,
    pub tickless_idle_entries: u64,
}

pub fn scheduler_stats() -> SchedulerStats {
    SchedulerStats {
        preemptions: PREEMPTION_COUNT.load(Ordering::Acquire),
        promotions: PROMOTION_COUNT.load(Ordering::Acquire),
        migrations: MIGRATION_COUNT.load(Ordering::Acquire),
        small_placements: SMALL_PLACEMENT_COUNT.load(Ordering::Acquire),
        tickless_idle_entries: TICKLESS_IDLE_COUNT.load(Ordering::Acquire),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlacementReport {
    pub online: usize,
    pub small_cpus: usize,
    pub high_cpus: usize,
    pub min_capacity: u32,
    pub max_capacity: u32,
    pub placed_small: bool,
    pub promoted: bool,
    /// A program that does less than before has left the fast CPU again.
    pub returned: bool,
    pub pass: bool,
}

fn cpu_scheduler(cpu: usize) -> Option<&'static CpuScheduler> {
    CPUS.get(cpu)
}

fn get_process(key: SlabKey) -> Option<Arc<ProcessObject>> {
    PROCESSES.lock().get(key).cloned()
}

fn get_thread(key: SlabKey) -> Option<Arc<ThreadObject>> {
    THREADS.lock().get(key).cloned()
}

fn get_space(key: SlabKey) -> Option<Arc<AddressSpaceObject>> {
    SPACES.lock().get(key).cloned()
}

fn get_group(key: SlabKey) -> Option<Arc<GroupObject>> {
    GROUPS.lock().get(key).cloned()
}

fn get_memory(key: SlabKey) -> Option<Arc<MemoryObject>> {
    MEMORIES.lock().get(key).cloned()
}

fn get_channel(key: SlabKey) -> Option<Arc<ChannelEndpointObject>> {
    CHANNELS.lock().get(key).cloned()
}

fn get_event(key: SlabKey) -> Option<Arc<EventObject>> {
    EVENTS.lock().get(key).cloned()
}

fn get_initramfs(key: SlabKey) -> Option<Arc<InitramfsObject>> {
    INITRAMFS.lock().get(key).cloned()
}

fn get_block(key: SlabKey) -> Option<Arc<BlockObject>> {
    BLOCKS.lock().get(key).cloned()
}

fn get_node(key: SlabKey) -> Option<Arc<NodeObject>> {
    NODES.lock().get(key).cloned()
}

fn object_exists(key: ObjectKey) -> bool {
    match key.kind {
        ObjectKind::Process => PROCESSES.lock().contains(key.slot),
        ObjectKind::Group => GROUPS.lock().contains(key.slot),
        ObjectKind::Thread => THREADS.lock().contains(key.slot),
        ObjectKind::AddressSpace => SPACES.lock().contains(key.slot),
        ObjectKind::Memory => MEMORIES.lock().contains(key.slot),
        ObjectKind::Channel => CHANNELS.lock().contains(key.slot),
        ObjectKind::Event => EVENTS.lock().contains(key.slot),
        ObjectKind::Initramfs => INITRAMFS.lock().contains(key.slot),
        ObjectKind::Disks | ObjectKind::Cpus => true,
        ObjectKind::Block => BLOCKS.lock().contains(key.slot),
        ObjectKind::Node => NODES.lock().contains(key.slot),
        ObjectKind::Lent | ObjectKind::Loan => loans::exists(key.slot),
        ObjectKind::Watch => watches::exists(key.slot),
    }
}

fn add_ref(key: ObjectKey) {
    match key.kind {
        ObjectKind::Group => {
            if let Some(object) = get_group(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Process => {
            if let Some(object) = get_process(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Memory => {
            if let Some(object) = get_memory(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Channel => {
            if let Some(object) = get_channel(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Event => {
            if let Some(object) = get_event(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Initramfs => {
            if let Some(object) = get_initramfs(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Block => {
            if let Some(object) = get_block(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Node => {
            if let Some(object) = get_node(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Thread => {
            if let Some(object) = get_thread(key.slot) {
                object.refs.fetch_add(1, Ordering::AcqRel);
            }
        }
        ObjectKind::Lent | ObjectKind::Loan => loans::add_ref(key),
        ObjectKind::Watch => watches::add_ref(key.slot),
        ObjectKind::AddressSpace | ObjectKind::Disks | ObjectKind::Cpus => {}
    }
}

/// Counts another use of an object, unless the last one is over and the object is about to go.
fn take_reference(refs: &AtomicU32) -> bool {
    refs.try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
        (value != 0).then_some(value + 1)
    })
    .is_ok()
}

fn decrement(atomic: &AtomicU32) -> Option<u32> {
    atomic
        .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_sub(1)
        })
        .ok()
}

fn release_ref(key: ObjectKey) {
    // A channel can hold handles to channels that hold more of them. A program decides how
    // many, so they must not end inside each other on the stack.
    let mut left = Vec::new();
    release_one(key, &mut left);
    while let Some(key) = left.pop() {
        release_one(key, &mut left);
    }
}

/// Adds the objects to `orphaned` that lose a handle together with this one.
fn release_one(key: ObjectKey, orphaned: &mut Vec<ObjectKey>) {
    match key.kind {
        ObjectKind::Process => {
            if let Some(object) = get_process(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous != 1 {
                    return;
                }
                forget_if_unused(key.slot, &object);
            }
        }
        ObjectKind::Group => {
            if let Some(object) = get_group(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = GROUPS.lock().remove(key.slot);
                    drop(removed);
                }
            }
        }
        ObjectKind::Memory => {
            if let Some(object) = get_memory(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = MEMORIES.lock().remove(key.slot);
                    if let Some(memory) = removed {
                        // Threads can still wait for results in it.
                        memory.waiters.wake(
                            |_| false,
                            |process| {
                                wake_ring_waiters(process);
                                true
                            },
                        );
                    }
                }
            }
        }
        ObjectKind::Event => {
            if let Some(object) = get_event(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = EVENTS.lock().remove(key.slot);
                    if let Some(event) = removed {
                        wake_waiters_of(&event, key);
                    }
                }
            }
        }
        ObjectKind::Channel => release_channel_ref(key.slot, orphaned),
        ObjectKind::Initramfs => {
            if let Some(object) = get_initramfs(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = INITRAMFS.lock().remove(key.slot);
                    drop(removed);
                }
            }
        }
        ObjectKind::Block => {
            if let Some(object) = get_block(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = BLOCKS.lock().remove(key.slot);
                    drop(removed);
                }
            }
        }
        ObjectKind::Node => {
            if let Some(object) = get_node(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous == 1 {
                    let removed = NODES.lock().remove(key.slot);
                    drop(removed);
                }
            }
        }
        ObjectKind::Thread => {
            if let Some(object) = get_thread(key.slot) {
                if decrement(&object.refs) == Some(1) {
                    forget_thread_if_unused(&object);
                }
            }
        }
        ObjectKind::Lent | ObjectKind::Loan => loans::release(key, orphaned),
        ObjectKind::Watch => watches::release(key.slot),
        ObjectKind::AddressSpace | ObjectKind::Disks | ObjectKind::Cpus => {}
    }
}

fn release_channel_ref(slot: SlabKey, orphaned: &mut Vec<ObjectKey>) {
    let Some(endpoint) = get_channel(slot) else {
        return;
    };
    let Some(previous) = decrement(&endpoint.refs) else {
        return;
    };
    if previous != 1 {
        return;
    }
    let Some(removed) = CHANNELS.lock().remove(slot) else {
        return;
    };
    let peer_key = *removed.peer.lock();
    {
        let mut queue = removed.queue.lock();
        // Checked by writers under the queue lock, so no message with handles
        // can land in a queue that has been drained.
        removed.peer_closed.store(true, Ordering::Release);
        while let Some(message) = queue.pop_front() {
            for handle in message.handles {
                orphaned.push(handle.object);
            }
        }
    }
    if let Some(peer) = peer_key {
        if let Some(peer_object) = get_channel(peer.slot) {
            peer_object.peer_closed.store(true, Ordering::Release);
            if peer_object.kernel_owned {
                if let Some(previous) = decrement(&peer_object.refs) {
                    if previous == 1 {
                        let _ = CHANNELS.lock().remove(peer.slot);
                    }
                }
            }
        }
    }
    wake_readers_of(&removed, ObjectKey::new(ObjectKind::Channel, slot));
    drop(removed);
    if let Some(peer) = peer_key {
        wake_channel_readers(peer);
    }
}

/// What a handle allows at this moment.
#[derive(Clone, Copy)]
struct Access {
    /// The object to work with.
    object: ObjectKey,
    rights: u32,
    /// What the handle itself names. This is a loan if it was lent.
    named: ObjectKey,
}

impl Access {
    fn lent(&self) -> Option<ObjectKey> {
        (self.named.kind == ObjectKind::Lent).then_some(self.named)
    }
}

fn lookup_handle(process: &ProcessObject, handle: u64, right: u32) -> Result<Access, i64> {
    let entry = {
        let handles = process.handles.lock();
        handles.table.get(handle).ok_or(ERR_BAD_HANDLE)?
    };
    check_access(entry, right)
}

fn check_access(entry: HandleEntry, right: u32) -> Result<Access, i64> {
    if entry.rights & right != right {
        return Err(ERR_ACCESS_DENIED);
    }
    Ok(Access {
        object: loans::resolve(entry.object)?,
        rights: entry.rights,
        named: entry.object,
    })
}

fn insert_handle_for(
    process: &ProcessObject,
    object: ObjectKey,
    rights: u32,
    add_reference: bool,
) -> Result<u64, i64> {
    if add_reference {
        // Before another thread can find the handle and close it.
        add_ref(object);
    }
    let handle = process
        .handles
        .lock()
        .insert(HandleEntry { object, rights });
    if add_reference && handle.is_err() {
        release_ref(object);
    }
    handle
}

/// Like `lookup_handle`, and the object stays until `release_ref` is called for what the handle
/// names, even if another thread closes the handle.
fn hold_handle(process: &ProcessObject, handle: u64, right: u32) -> Result<Access, i64> {
    let handles = process.handles.lock();
    let entry = handles.table.get(handle).ok_or(ERR_BAD_HANDLE)?;
    add_ref(entry.object);
    drop(handles);
    let access = check_access(entry, right);
    access.inspect_err(|_| release_ref(entry.object))
}

fn encode_handles(handles: &[u64]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(handles.len().saturating_mul(8));
    for handle in handles {
        bytes.extend_from_slice(&handle.to_le_bytes());
    }
    bytes
}

fn decode_handles(bytes: &[u8]) -> Option<Vec<u64>> {
    if !bytes.len().is_multiple_of(8) {
        return None;
    }
    let mut handles = Vec::with_capacity(bytes.len() / 8);
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = offset.checked_add(8)?;
        let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
        handles.push(u64::from_le_bytes(slice));
        offset = end;
    }
    Some(handles)
}

fn process_root(process: &ProcessObject) -> Option<user::UserRoot> {
    let space_key = { *process.space.lock() }?;
    let space = get_space(space_key.slot)?;
    let root = space.inner.lock().space.root();
    Some(root)
}

/// Runs `body` while no other CPU can change or free the address space of `process`.
fn with_space<T>(
    process: &ProcessObject,
    body: impl FnOnce(&user::UserSpace) -> Result<T, user::UserCopyError>,
) -> Result<T, i64> {
    let space_key = { *process.space.lock() }.ok_or(ERR_BAD_HANDLE)?;
    let space = get_space(space_key.slot).ok_or(ERR_BAD_HANDLE)?;
    let inner = space.inner.lock();
    body(&inner.space).map_err(|error| match error {
        user::UserCopyError::TooLarge => ERR_MESSAGE_TOO_LARGE,
        _ => ERR_BAD_POINTER,
    })
}

fn copy_from_process(
    process: &ProcessObject,
    pointer: usize,
    length: usize,
) -> Result<Vec<u8>, i64> {
    with_space(process, |space| space.read(pointer, length))
}

fn copy_to_process(process: &ProcessObject, pointer: usize, bytes: &[u8]) -> Result<(), i64> {
    with_space(process, |space| space.write(pointer, bytes))
}

fn fill_random(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    let [pointer, length, ..] = args;
    let mut bytes = [0; MAX_RANDOM_BYTES];
    let bytes = bytes.get_mut(..length).ok_or(ERR_INVALID_ARGUMENT)?;
    framework::random::fill(bytes).map_err(|_| ERR_NOT_READY)?;
    let result = copy_to_process(process, pointer, bytes);
    framework::random::wipe(bytes);
    result
}

fn process_can_write(process: &ProcessObject, pointer: usize, length: usize) -> bool {
    with_space(process, |space| space.check(pointer, length, true)).is_ok()
}

/// Copies the contents, so that a program cannot change them while the kernel reads
/// them. Returns `None` when there is no memory for the copy.
fn copy_memory(memory: &MemoryObject) -> Option<Vec<u8>> {
    match &*memory.backing.lock() {
        MemoryBacking::Static(bytes) => SharedBytes::from_slice(bytes).to_vec(),
        MemoryBacking::Frames(span) => span.shared().to_vec(),
    }
}

struct SharedRing<'a>(&'a FrameSpan);

impl RingMemory for SharedRing<'_> {
    fn size(&self) -> usize {
        self.0.len()
    }

    fn load<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.0.shared().read(offset, &mut bytes).then_some(bytes)
    }

    fn store<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> bool {
        let (words, _) = bytes.as_chunks::<4>();
        words
            .iter()
            .zip((offset..).step_by(4))
            .all(|(word, offset)| self.0.write_shared(offset, word))
    }
}

/// Runs `body` on the memory of a ring. No other CPU uses it for the kernel meanwhile.
fn with_ring<T>(ring: ObjectKey, body: impl FnOnce(&mut SharedRing) -> Option<T>) -> Option<T> {
    let memory = get_memory(ring.slot)?;
    let backing = memory.backing.lock();
    if memory.is_sealed() {
        return None;
    }
    let MemoryBacking::Frames(span) = &*backing else {
        return None;
    };
    let result = body(&mut SharedRing(span));
    if result.is_some() {
        memory.is_ring.store(true, Ordering::Release);
    }
    result
}

fn ring_available(ring: ObjectKey) -> Option<u32> {
    with_ring(ring, |memory| ring_available_completions(memory))
}

fn ring_free(ring: ObjectKey) -> Option<u32> {
    with_ring(ring, |memory| ring_free_completions(memory))
}

fn ring_push(ring: ObjectKey, completion: Completion) -> bool {
    with_ring(ring, |memory| {
        Some(ring_push_completion(memory, completion))
    })
    .unwrap_or(false)
}

struct KernelShellSink<'a> {
    output: &'a mut Vec<u8>,
}

impl KernelShellSink<'_> {
    fn append(&mut self, bytes: &[u8]) {
        let remaining = MAX_LOG_PENDING.saturating_sub(self.output.len());
        if bytes.len() <= remaining {
            self.output.extend_from_slice(bytes);
        }
    }

    fn select_line(&mut self, prefix: &[u8], command: crate::ipc::shell::Command) {
        let mut line = Vec::new();
        line.extend_from_slice(prefix);
        line.extend_from_slice(command.as_str().as_bytes());
        line.push(b'\n');
        self.append(&line);
    }
}

impl crate::ipc::shell::ConsoleShellServer for KernelShellSink<'_> {
    fn ready(&mut self) {
        self.append(b"shell: ready\n");
    }

    fn select(&mut self, command: crate::ipc::shell::Command) {
        self.select_line(b"shell: select=", command);
    }

    fn run(&mut self, command: crate::ipc::shell::Command) {
        self.select_line(b"shell: run=", command);
    }

    fn input_closed(&mut self) {
        self.append(b"shell: input closed\n");
    }

    fn present(&mut self, stats: crate::ipc::shell::PresentStats) {
        let line = format!(
            "shell: present full={} elapsed_us={} width={} height={}\n",
            stats.full, stats.elapsed_us, stats.width, stats.height
        );
        self.append(line.as_bytes());
    }
}

fn decode_shell_event(bytes: &[u8], pending: &mut Vec<u8>) -> bool {
    let mut sink = KernelShellSink { output: pending };
    crate::ipc::shell::dispatch_console_shell_event(&mut sink, bytes).is_ok()
}

fn move_out_handles(process: &ProcessObject, handle_ids: &[u64]) -> Result<Vec<HandleEntry>, i64> {
    let mut seen = Vec::with_capacity(handle_ids.len());
    for id in handle_ids {
        if seen.contains(id) {
            return Err(ERR_INVALID_ARGUMENT);
        }
        seen.push(*id);
    }
    let mut removed = Vec::with_capacity(handle_ids.len());
    let mut handles = process.handles.lock();
    for id in handle_ids {
        let entry = handles.table.get(*id).ok_or(ERR_BAD_HANDLE)?;
        if entry.rights & RIGHT_TRANSFER != RIGHT_TRANSFER {
            return Err(ERR_ACCESS_DENIED);
        }
        loans::resolve(entry.object)?;
    }
    for id in handle_ids {
        let entry = handles.table.remove(*id).ok_or(ERR_BAD_HANDLE)?;
        removed.push(entry);
    }
    Ok(removed)
}

/// Held while handles to channels are put into a queue.
static CHANNEL_NESTING: SpinLock<()> = SpinLock::new(());

/// Checks that `target` does not lie in the queues of these channels or of those inside. The
/// channels of such a loop would keep each other for ever, although nobody can read them.
fn check_nesting(target: ObjectKey, channels: Vec<ObjectKey>) -> Result<(), i64> {
    let mut left = channels;
    let mut seen = 0;
    while let Some(key) = left.pop() {
        if key == target {
            return Err(ERR_INVALID_ARGUMENT);
        }
        seen += 1;
        if seen > MAX_CHANNEL_NESTING {
            return Err(ERR_NO_SPACE);
        }
        let Some(channel) = get_channel(key.slot) else {
            continue;
        };
        let queue = channel.queue.lock();
        let inside = queue.iter().flat_map(|message| &message.handles);
        left.extend(inside.filter_map(|entry| loans::channel_behind(entry.object)));
    }
    Ok(())
}

fn channel_write_internal(
    process: &ProcessObject,
    channel_handle: u64,
    bytes: Vec<u8>,
    handle_ids: Vec<u64>,
) -> Result<usize, i64> {
    if bytes.len() > MAX_MESSAGE_BYTES || handle_ids.len() > MAX_MESSAGE_HANDLES {
        return Err(ERR_MESSAGE_TOO_LARGE);
    }
    let channel = lookup_handle(process, channel_handle, RIGHT_WRITE)?.object;
    if channel.kind != ObjectKind::Channel {
        return Err(ERR_BAD_HANDLE);
    }
    let endpoint = get_channel(channel.slot).ok_or(ERR_BAD_HANDLE)?;
    let peer_key = (*endpoint.peer.lock()).ok_or(ERR_PEER_CLOSED)?;
    let peer = get_channel(peer_key.slot).ok_or(ERR_PEER_CLOSED)?;
    if peer.peer_closed.load(Ordering::Acquire) {
        return Err(ERR_PEER_CLOSED);
    }
    if peer.log_sink {
        if !handle_ids.is_empty() {
            return Err(ERR_UNSUPPORTED);
        }
        let mut pending = LOG_PENDING.lock();
        if pending.len() >= MAX_LOG_PENDING {
            return Err(ERR_NO_SPACE);
        }
        if !decode_shell_event(&bytes, &mut pending) {
            if pending.len().saturating_add(bytes.len()) > MAX_LOG_PENDING {
                return Err(ERR_NO_SPACE);
            }
            pending.extend_from_slice(&bytes);
        }
        return Ok(bytes.len());
    }
    if peer.terminal {
        if !handle_ids.is_empty() {
            return Err(ERR_UNSUPPORTED);
        }
        return Ok(crate::terminal::write(&bytes));
    }
    if peer.display_server {
        if endpoint.queue.lock().len() >= MAX_CHANNEL_QUEUE {
            return Err(ERR_NO_SPACE);
        }
        let length = bytes.len();
        let removed = move_out_handles(process, &handle_ids)?;
        let result = process_display_request(process.pid, &bytes, &removed);
        for entry in removed {
            release_ref(entry.object);
        }
        let response = result?;
        {
            let mut queue = endpoint.queue.lock();
            if queue.len() >= MAX_CHANNEL_QUEUE {
                return Err(ERR_NO_SPACE);
            }
            queue.push_back(Message::from_kernel(response));
        }
        drop(peer);
        drop(endpoint);
        wake_channel_readers(channel);
        return Ok(length);
    }
    let channels = handle_ids
        .iter()
        .filter_map(|id| process.handles.lock().table.get(*id))
        .filter_map(|entry| loans::channel_behind(entry.object))
        .collect::<Vec<_>>();
    // Two writers could otherwise close a loop together that neither of them sees.
    let _nesting = (!channels.is_empty()).then(|| CHANNEL_NESTING.lock());
    check_nesting(peer_key, channels)?;
    let mut queue = peer.queue.lock();
    if peer.peer_closed.load(Ordering::Acquire) {
        return Err(ERR_PEER_CLOSED);
    }
    if queue.len() >= MAX_CHANNEL_QUEUE {
        return Err(ERR_NO_SPACE);
    }
    let length = bytes.len();
    let handles_size = handle_ids.len() * size_of::<HandleEntry>();
    let charge = process.charge(object_cost::<Message>() + length + handles_size)?;
    let removed = move_out_handles(process, &handle_ids)?;
    queue.push_back(Message {
        bytes,
        handles: removed,
        _charge: charge,
    });
    drop(queue);
    drop(peer);
    drop(endpoint);
    wake_channel_readers(peer_key);
    Ok(length)
}

enum ReadOutcome {
    Complete(SyscallReturn),
    Blocked,
    Error(i64),
}

/// A message that has reached the memory and the handle table of its reader.
struct Delivered {
    length: usize,
    handles: [u64; MAX_MESSAGE_HANDLES],
    handle_count: usize,
}

/// Takes the next message of `channel` for `process`, which can be running on another
/// CPU, or even exiting. Returns `None` when there is none yet. A message that does not
/// fit stays in the channel.
fn deliver_message(
    process: &ProcessObject,
    channel: ObjectKey,
    pointer: usize,
    length: usize,
    handle_capacity: usize,
) -> Option<Result<Delivered, i64>> {
    if !process_can_write(process, pointer, length.min(MAX_MESSAGE_BYTES)) {
        return Some(Err(ERR_BAD_POINTER));
    }
    let Some(endpoint) = get_channel(channel.slot) else {
        return Some(Err(ERR_BAD_HANDLE));
    };
    let mut queue = endpoint.queue.lock();
    let Some(message) = queue.front() else {
        let closed = endpoint.peer_closed.load(Ordering::Acquire);
        return closed.then_some(Err(ERR_PEER_CLOSED));
    };
    if message.bytes.len() > length {
        return Some(Err(ERR_MESSAGE_TOO_LARGE));
    }
    let handles = message.handles.len();
    if handles > handle_capacity {
        return Some(Err(ERR_NO_SPACE));
    }
    if handles != 0 {
        if let Err(error) = process.handles.lock().reserve(handles) {
            return Some(Err(error));
        }
    }
    if let Err(error) = copy_to_process(process, pointer, &message.bytes) {
        return Some(Err(error));
    }
    let message = queue.pop_front()?;
    maybe_queue_loss(&endpoint, &mut queue);
    drop(queue);
    let mut delivered = Delivered {
        length: message.bytes.len(),
        handles: [0; MAX_MESSAGE_HANDLES],
        handle_count: 0,
    };
    for entry in message.handles {
        let handle = process.handles.lock().insert(entry);
        let slot = delivered.handles.get_mut(delivered.handle_count);
        match (handle, slot) {
            (Ok(handle), Some(slot)) => {
                *slot = handle;
                delivered.handle_count += 1;
            }
            // The process has exited, or filled its table since.
            _ => release_ref(entry.object),
        }
    }
    Some(Ok(delivered))
}

fn channel_read_internal(
    process: &ProcessObject,
    channel: ObjectKey,
    data_ptr: usize,
    data_len: usize,
    handles_ptr: usize,
    handle_capacity: usize,
) -> ReadOutcome {
    let handle_capacity = handle_capacity.min(MAX_MESSAGE_HANDLES);
    if !process_can_write(process, handles_ptr, handle_capacity * 8) {
        return ReadOutcome::Error(ERR_BAD_POINTER);
    }
    let delivered = match deliver_message(process, channel, data_ptr, data_len, handle_capacity) {
        Some(Ok(delivered)) => delivered,
        Some(Err(error)) => return ReadOutcome::Error(error),
        None => return ReadOutcome::Blocked,
    };
    let handles = delivered.handles.get(..delivered.handle_count);
    let handles = handles.unwrap_or(&[]);
    if copy_to_process(process, handles_ptr, &encode_handles(handles)).is_err() {
        for handle in handles {
            let removed = process.handles.lock().table.remove(*handle);
            if let Some(entry) = removed {
                release_ref(entry.object);
            }
        }
        return ReadOutcome::Error(ERR_BAD_POINTER);
    }
    ReadOutcome::Complete(SyscallReturn::pair(
        delivered.length as i64,
        delivered.handle_count as u64,
    ))
}

fn ring_read_once(
    process: &ProcessObject,
    channel: ObjectKey,
    pointer: usize,
    length: usize,
    id: u64,
) -> Option<Completion> {
    let delivered = deliver_message(process, channel, pointer, length, MAX_MESSAGE_HANDLES)?;
    Some(match delivered {
        Ok(delivered) => Completion {
            id,
            status: 0,
            length: delivered.length as u64,
            handle_count: delivered.handle_count as u32,
            kind: 0,
            handles: delivered.handles,
        },
        Err(status) => Completion {
            id,
            status,
            ..Completion::EMPTY
        },
    })
}

/// Tries to finish a ring operation. Returns `None` while it has to wait.
fn try_ring_operation(process: &ProcessObject, pending: &RingPending) -> Option<Completion> {
    let done = |result: Result<u64, i64>| Completion {
        id: pending.id,
        status: result.err().unwrap_or(0),
        length: result.unwrap_or(0),
        ..Completion::EMPTY
    };
    if pending.waits_in_vain() {
        return Some(done(Err(ERR_REVOKED)));
    }
    match pending.operation {
        RingOperation::Read {
            channel,
            pointer,
            length,
        } => ring_read_once(process, channel, pointer, length, pending.id),
        RingOperation::Timer(alarm) => alarm.reached().then(|| {
            alarms::cancel(alarm.id);
            done(Ok(0))
        }),
        RingOperation::Event(event) => match get_event(event.slot) {
            Some(event) => take_signal(&event).then(|| done(Ok(0))),
            None => Some(done(Err(ERR_BAD_HANDLE))),
        },
        RingOperation::Exit(target) => match end_of(target) {
            Ok(code) => code.map(|code| done(Ok(code as u64))),
            Err(error) => Some(done(Err(error))),
        },
        RingOperation::Transfer => None,
        RingOperation::Finished(completion) => Some(completion),
    }
}

/// Whether another try would get further, because what the operation waits for has
/// happened since the last one.
fn ring_operation_ready(pending: &RingPending) -> bool {
    sleep_wake_fence();
    if pending.waits_in_vain() {
        return true;
    }
    match pending.operation {
        RingOperation::Read { channel, .. } => channel_ready(channel),
        RingOperation::Timer(alarm) => alarm.reached(),
        RingOperation::Event(event) => {
            get_event(event.slot).is_none_or(|event| event.signaled.load(Ordering::Acquire) > 0)
        }
        RingOperation::Exit(target) => end_of(target).map_or(true, |code| code.is_some()),
        RingOperation::Transfer => false,
        RingOperation::Finished(_) => ring_free(pending.ring).is_some_and(|free| free > 0),
    }
}

/// Puts the process into the list of the object that the operation waits for.
fn wait_in_ring(process: &ProcessObject, pending: &RingPending) {
    loans::wait(process, pending.lent);
    if let Some(object) = pending.object() {
        wait_for_object(process, object);
    }
}

/// Puts the process into the list of the object.
fn wait_for_object(process: &ProcessObject, object: ObjectKey) {
    let key = process.key();
    match object.kind {
        ObjectKind::Channel => {
            if let Some(channel) = get_channel(object.slot) {
                channel.waiters.add(key);
            }
        }
        ObjectKind::Event => {
            if let Some(event) = get_event(object.slot) {
                event.waiters.add(key);
            }
        }
        ObjectKind::Process => {
            if let Some(target) = get_process(object.slot) {
                target.waiters.add(key);
            }
        }
        ObjectKind::Thread => {
            if let Some(target) = get_thread(object.slot) {
                target.waiters.add(key);
            }
        }
        ObjectKind::Memory => {
            if let Some(ring) = get_memory(object.slot) {
                ring.waiters.add(key);
            }
        }
        _ => {}
    }
}

/// Completes the waiting ring operations of `process` that `wanted` selects, as far as
/// that is possible now.
fn complete_ring_operations(process: &ProcessObject, wanted: impl Fn(&RingPending) -> bool) {
    let mut last = 0;
    loop {
        // Only one CPU works on an operation at a time.
        let pending = {
            let mut state = process.state.lock();
            let mut left = state.ring_pending.range_mut(last + 1..);
            let next = left.find(|(_, pending)| !pending.busy && wanted(pending));
            let Some((_, next)) = next else {
                break;
            };
            next.busy = true;
            *next
        };
        let mut completion = try_ring_operation(process, &pending);
        let operation = loop {
            let posted = completion.is_some_and(|completion| ring_push(pending.ring, completion));
            let mut state = process.state.lock();
            if posted {
                state.ring_pending.remove(&pending.sequence);
                break None;
            }
            let Some(entry) = state.ring_pending.get_mut(&pending.sequence) else {
                // The process has exited.
                return;
            };
            if let (None, RingOperation::Finished(arrived)) = (completion, entry.operation) {
                // It has finished in the meantime.
                completion = Some(arrived);
                continue;
            }
            match completion {
                Some(completion) => entry.operation = RingOperation::Finished(completion),
                None if entry.canceled => {
                    if let RingOperation::Timer(alarm) = pending.operation {
                        alarms::cancel(alarm.id);
                    }
                    completion = Some(canceled(pending.id));
                    continue;
                }
                None => {}
            }
            entry.busy = false;
            break Some(*entry);
        };
        if let Some(operation) = &operation {
            if matches!(operation.operation, RingOperation::Finished(_)) {
                wait_in_ring(process, operation);
            }
        }
        // What happened in between was left to this CPU.
        if !operation.is_some_and(|operation| ring_operation_ready(&operation)) {
            last = pending.sequence;
        }
    }
    wake_ring_waiters(process);
}

fn canceled(id: u64) -> Completion {
    Completion {
        id,
        status: ERR_CANCELED,
        ..Completion::EMPTY
    }
}

/// Adds an operation that has to wait, or a result that has to.
fn add_ring_operation(
    process: &ProcessObject,
    ring: ObjectKey,
    id: u64,
    operation: RingOperation,
    lent: Option<ObjectKey>,
) -> RingPending {
    let mut state = process.state.lock();
    state.ring_sequence += 1;
    let pending = RingPending {
        sequence: state.ring_sequence,
        ring,
        id,
        operation,
        lent,
        busy: false,
        canceled: false,
    };
    state.ring_pending.insert(pending.sequence, pending);
    drop(state);
    wait_in_ring(process, &pending);
    pending
}

/// Puts a result into the ring, or keeps it until the ring has room.
fn post_completion(process: &ProcessObject, ring: ObjectKey, completion: Completion) {
    if !ring_push(ring, completion) {
        let finished = RingOperation::Finished(completion);
        let added = add_ring_operation(process, ring, completion.id, finished, None);
        if ring_operation_ready(&added) {
            complete_ring_operations(process, |own| own.sequence == added.sequence);
        }
    }
}

/// Called with the number of bytes or an error when a disk has finished. The process may have
/// ended before.
pub fn finish_transfer(key: SlabKey, sequence: u64, result: Result<u64, i64>) {
    finish_operation(key, sequence, |_| {
        Ok(Completion {
            length: result?,
            ..Completion::EMPTY
        })
    });
}

/// Called when an operation on a file or a directory has ended, like `finish_transfer`.
pub fn finish_file_operation(
    key: SlabKey,
    sequence: u64,
    result: Result<Outcome, i64>,
    through: Option<Through>,
) {
    finish_operation(key, sequence, |process| {
        file_completion(process, result?, through)
    });
}

/// Makes a handle for what was opened.
fn file_completion(
    process: &ProcessObject,
    outcome: Outcome,
    through: Option<Through>,
) -> Result<Completion, i64> {
    let (handle, length, kind) = match outcome {
        Outcome::Bytes(count) => {
            return Ok(Completion {
                length: count as u64,
                ..Completion::EMPTY
            })
        }
        Outcome::Opened(opened, rights) => {
            let (size, kind) = (opened.size(), opened.kind());
            let object = NodeObject {
                opened,
                through,
                refs: AtomicU32::new(1),
                _charge: process.charge(object_cost::<NodeObject>())?,
            };
            let slot = NODES.lock().insert(Arc::new(object)).ok_or(ERR_NO_MEMORY)?;
            let object = ObjectKey::new(ObjectKind::Node, slot);
            let handle = insert_handle_for(process, object, rights, false)
                .inspect_err(|_| release_ref(object))?;
            (handle, size, kind)
        }
        Outcome::Loaded {
            memory,
            mut charge,
            size,
            rights,
        } => {
            if !pay(&mut charge, object_cost::<MemoryObject>()) {
                return Err(ERR_NO_MEMORY);
            }
            let object = MemoryObject::sealed(MemoryBacking::Frames(Arc::new(memory)), charge);
            let slot = MEMORIES.lock().insert(Arc::new(object));
            let object = ObjectKey::new(ObjectKind::Memory, slot.ok_or(ERR_NO_MEMORY)?);
            // Without WRITE, nobody can change what the kernel has read.
            let map = if rights & RIGHT_READ != 0 {
                RIGHT_MAP
            } else {
                0
            };
            let handle = insert_handle_for(process, object, rights | map, false)
                .inspect_err(|_| release_ref(object))?;
            (handle, size as u64, KIND_FILE)
        }
    };
    let mut handles = [0; MAX_MESSAGE_HANDLES];
    handles[0] = handle;
    Ok(Completion {
        length,
        handle_count: 1,
        kind,
        handles,
        ..Completion::EMPTY
    })
}

/// Whether the process still exists and waits for this operation.
pub fn operation_waits(key: SlabKey, sequence: u64) -> bool {
    get_process(key).is_some_and(|process| {
        let state = process.state.lock();
        state.ending.is_none() && state.ring_pending.contains_key(&sequence)
    })
}

/// Takes memory from the limits of a process for something that a task of the kernel makes.
pub fn charge(key: SlabKey, bytes: usize) -> Result<Charge, i64> {
    get_process(key).ok_or(ERR_NOT_FOUND)?.charge(bytes)
}

fn finish_operation(
    key: SlabKey,
    sequence: u64,
    complete: impl FnOnce(&ProcessObject) -> Result<Completion, i64>,
) {
    let Some(process) = get_process(key) else {
        return;
    };
    // A process that ends in the meantime has closed its handles, and no new one gets in.
    let completion = complete(&process).unwrap_or_else(|status| Completion {
        status,
        ..Completion::EMPTY
    });
    {
        let mut state = process.state.lock();
        let Some(entry) = state.ring_pending.get_mut(&sequence) else {
            return;
        };
        entry.operation = RingOperation::Finished(Completion {
            id: entry.id,
            ..completion
        });
    }
    complete_ring_operations(&process, |pending| pending.sequence == sequence);
}

/// Called when a deadline of this process has been reached.
pub fn alarm_reached(key: SlabKey, id: AlarmId) {
    let Some(process) = get_process(key) else {
        return;
    };
    let mut sleeper = false;
    process.each_thread(|thread| {
        let (limit, pending) = {
            let state = thread.state.lock();
            (state.limit, state.pending)
        };
        if limit != Some(id) {
            return;
        }
        sleeper = true;
        let address = match pending {
            Some(PendingOp::Address { key, .. }) => Some(key),
            _ => None,
        };
        if address.is_some_and(|key| !addresses::leave(thread, key)) {
            // Somebody else wakes it.
            return;
        }
        let mut state = thread.state.lock();
        if state.state != ThreadState::Blocked || state.limit != Some(id) {
            return;
        }
        let result = match state.pending {
            // Whoever tries to finish the wait right now looks at this afterwards.
            None => {
                state.timed_out = true;
                return;
            }
            Some(PendingOp::Sleep) => 0,
            Some(_) => ERR_TIMED_OUT,
        };
        let cpu = make_runnable(&mut state, result as usize);
        drop(state);
        if address.is_some() {
            lending::settle(&thread.process);
        }
        enqueue_woken(cpu, thread);
    });
    if !sleeper {
        complete_ring_operations(
            &process,
            |pending| matches!(pending.operation, RingOperation::Timer(alarm) if alarm.id == id),
        );
    }
}

/// Wakes the threads whose rings have enough results, or no longer exist.
fn wake_ring_waiters(process: &ProcessObject) {
    process.each_thread(|thread| {
        let pending = thread.state.lock().pending;
        let Some(PendingOp::RingWait { ring, min_complete }) = pending else {
            return;
        };
        let available = ring_available(ring);
        if available.is_some_and(|available| u64::from(available) < min_complete) {
            return;
        }
        let mut state = thread.state.lock();
        // The thread may have been woken and blocked on something else since.
        if state.waits_for(ring) {
            let result = available.map_or(ERR_BAD_HANDLE, i64::from);
            let cpu = make_runnable(&mut state, result as usize);
            drop(state);
            enqueue_woken(cpu, thread);
        }
    });
}

/// Ends the waits of threads for this object, the longest one first, as long as `take` allows.
fn wake_threads(process: &ProcessObject, object: ObjectKey, result: i64, take: impl Fn() -> bool) {
    while let Some(thread) = process.waiting_thread(object) {
        // The lock is held from the check to the wakeup. Without it, a thread that another CPU
        // wakes in between can already wait for something else.
        let mut state = thread.state.lock();
        if !state.waits_for(object) {
            continue;
        }
        if !take() {
            return;
        }
        let cpu = make_runnable(&mut state, result as usize);
        drop(state);
        enqueue_woken(cpu, &thread);
    }
}

/// Orders "went to sleep, then looked for work" against "published work, then
/// looked for sleepers". Without a full fence on both sides each CPU may miss
/// the other's store.
fn sleep_wake_fence() {
    fence(Ordering::SeqCst);
}

/// Reports whether a read on `channel` would finish now, with a message or with
/// the peer-closed error.
fn channel_ready(channel: ObjectKey) -> bool {
    sleep_wake_fence();
    get_channel(channel.slot).is_none_or(|endpoint| {
        endpoint.peer_closed.load(Ordering::Acquire) || !endpoint.queue.lock().is_empty()
    })
}

/// Takes the blocked read of a thread on `channel`, so that only one waker consumes a message
/// for it.
fn claim_channel_read(
    process: &ProcessObject,
    channel: ObjectKey,
) -> Option<(Arc<ThreadObject>, PendingOp)> {
    loop {
        let thread = process.waiting_thread(channel)?;
        let pending = {
            let mut state = thread.state.lock();
            if state.waits_for(channel) {
                state.pending.take()
            } else {
                None
            }
        };
        if let Some(pending) = pending {
            return Some((thread, pending));
        }
    }
}

/// Finishes the reads of all threads that wait for `channel`, as far as there are messages.
fn finish_channel_reads(process: &ProcessObject, channel: ObjectKey) {
    while let Some((thread, operation)) = claim_channel_read(process, channel) {
        let PendingOp::ChannelRead {
            data,
            len,
            handles,
            handle_capacity,
            ..
        } = operation
        else {
            return;
        };
        let lent = thread.state.lock().lent;
        let outcome = if loans::is_over(lent) {
            ReadOutcome::Error(ERR_REVOKED)
        } else {
            channel_read_internal(process, channel, data, len, handles, handle_capacity)
        };
        let result = match outcome {
            ReadOutcome::Complete(result) => result,
            ReadOutcome::Error(error) => SyscallReturn::pair(error, operation.after_error() as u64),
            ReadOutcome::Blocked => {
                let mut state = thread.state.lock();
                // Another program can have ended this one in the meantime.
                if state.state != ThreadState::Blocked {
                    return;
                }
                state.pending = Some(operation);
                let early = if core::mem::take(&mut state.timed_out) {
                    Some(ERR_TIMED_OUT)
                } else {
                    core::mem::take(&mut state.canceled).then_some(ERR_CANCELED)
                };
                if let Some(error) = early {
                    let cpu = make_runnable(&mut state, error as usize);
                    drop(state);
                    enqueue_woken(cpu, &thread);
                    continue;
                }
                drop(state);
                // A message that arrived while the read was claimed found
                // no waiter, so look again before leaving it asleep.
                if channel_ready(channel) || loans::is_over(lent) {
                    continue;
                }
                return;
            }
        };
        let cpu = {
            let mut state = thread.state.lock();
            if state.state != ThreadState::Blocked {
                return;
            }
            if let Some(frame) = state.saved_frame.as_mut() {
                frame.set_result(result.value as usize, result.extra as usize);
            }
            go_on(&mut state)
        };
        enqueue_woken(cpu, &thread);
    }
}

fn wake_channel_readers(channel: ObjectKey) {
    if let Some(endpoint) = get_channel(channel.slot) {
        wake_readers_of(&endpoint, channel);
    }
}

/// Also works for an endpoint that has just been removed. Its reads end with an error.
fn wake_readers_of(endpoint: &ChannelEndpointObject, channel: ObjectKey) {
    endpoint.waiters.wake(
        |process| process.waits_for(channel),
        |process| {
            finish_channel_reads(process, channel);
            complete_ring_operations(process, |pending| pending.object() == Some(channel));
            channel_ready(channel)
        },
    );
}

/// Takes one signal of the event, if there is any.
fn take_signal(event: &EventObject) -> bool {
    event
        .signaled
        .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_sub(1)
        })
        .is_ok()
}

/// Adds a signal, unless the event is gone.
fn signal_event(event: ObjectKey) {
    if let Some(event_object) = get_event(event.slot) {
        event_object.signaled.fetch_add(1, Ordering::AcqRel);
        wake_waiters_of(&event_object, event);
    }
}

/// Also works for an event that has just been removed. Its waits end with an error.
fn wake_waiters_of(event_object: &EventObject, event: ObjectKey) {
    event_object.waiters.wake(
        |process| process.waits_for(event),
        |process| {
            complete_ring_operations(process, |pending| pending.object() == Some(event));
            let removed = get_event(event.slot).is_none();
            if removed {
                wake_threads(process, event, ERR_BAD_HANDLE, || true);
            } else {
                wake_threads(process, event, 0, || take_signal(event_object));
            }
            removed || event_object.signaled.load(Ordering::Acquire) > 0
        },
    );
}

/// Ends the wait of a blocked thread with this result and returns the CPU that it ran on.
fn make_runnable(state: &mut ThreadStateData, result: usize) -> usize {
    let failed = (result as isize) < 0;
    let pending = state.pending.filter(|_| failed);
    let extra = pending.map_or(0, |pending| pending.after_error());
    if let Some(frame) = state.saved_frame.as_mut() {
        frame.set_result(result, extra);
    }
    go_on(state)
}

/// Lets a blocked thread go on with the registers that it has.
fn go_on(state: &mut ThreadStateData) -> usize {
    state.pending = None;
    state.lent = None;
    state.timed_out = false;
    if let Some(limit) = state.limit.take() {
        alarms::cancel(limit);
    }
    state.state = ThreadState::Runnable;
    state.last_cpu
}

/// What the last two arguments of a call that waits mean.
fn limit(deadline: usize, slack: usize) -> Option<Alarm> {
    let (deadline, slack) = (deadline as u64, slack as u64);
    (deadline != NO_DEADLINE).then(|| Alarm::new(deadline, slack))
}

/// `thread_cancel`
fn cancel_wait(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    let object = lookup_handle(process, args[0] as u64, RIGHT_SIGNAL)?.object;
    if object.kind != ObjectKind::Thread {
        return Err(ERR_BAD_HANDLE);
    }
    let thread = get_thread(object.slot).ok_or(ERR_BAD_HANDLE)?;
    let mut state = thread.state.lock();
    let pending = state.pending.filter(PendingOp::can_be_canceled);
    if state.state != ThreadState::Blocked || pending.is_none() {
        state.canceled = true;
        return Ok(());
    }
    let cpu = make_runnable(&mut state, ERR_CANCELED as usize);
    drop(state);
    enqueue_woken(cpu, &thread);
    Ok(())
}

/// The exit code of a process that has ended.
fn exit_code(process: &ProcessObject) -> Option<i64> {
    process.end().map(|end| end.code)
}

fn ended_well(process: &ProcessObject) -> bool {
    let end = process.end();
    end.is_some_and(|end| end.code == EXIT_NORMAL && !end.faulted)
}

/// The exit code of a process or a thread, if it has ended.
fn end_of(target: ObjectKey) -> Result<Option<i64>, i64> {
    match target.kind {
        ObjectKind::Process => get_process(target.slot).map(|process| exit_code(&process)),
        ObjectKind::Thread => get_thread(target.slot).map(|thread| thread.exit_code()),
        _ => None,
    }
    .ok_or(ERR_BAD_HANDLE)
}

/// Wakes everybody who waits for the end of a process or a thread.
fn wake_after_end(ended: ObjectKey) {
    let wake = |waiters: &Waiters, code: i64| {
        waiters.wake(
            |process| process.waits_for(ended),
            |process| {
                complete_ring_operations(process, |pending| pending.object() == Some(ended));
                wake_threads(process, ended, code, || true);
                true
            },
        );
    };
    match ended.kind {
        ObjectKind::Process => {
            if let Some(process) = get_process(ended.slot) {
                if let Some(end) = process.end() {
                    wake(&process.waiters, end.code);
                }
            }
        }
        ObjectKind::Thread => {
            if let Some(thread) = get_thread(ended.slot) {
                if let Some(code) = thread.exit_code() {
                    wake(&thread.waiters, code);
                }
            }
        }
        _ => {}
    }
}

fn handle_ipi() {
    let sequence = TLB_SHOOTDOWN_SEQ.load(Ordering::Acquire);
    if sequence == 0 {
        return;
    }
    let current = cpu::current_id();
    let Some(slot) = TLB_SHOOTDOWN_ACK.get(current) else {
        return;
    };
    if slot.load(Ordering::Acquire) == sequence {
        return;
    }
    framework::user::flush_local_tlb();
    slot.store(sequence, Ordering::Release);
}

/// Flushes user translations on every CPU and returns the number of the request.
/// A CPU that keeps interrupts masked for long may still owe its answer, so
/// callers check `tlb_answered` before they reuse the unmapped frames.
fn shootdown_user_tlb() -> u64 {
    // Another CPU may hold the lock while it waits for this one, and
    // interrupts are masked here, so answer its request while waiting.
    let guard = loop {
        if let Some(guard) = TLB_LOCK.try_lock() {
            break guard;
        }
        handle_ipi();
        core::hint::spin_loop();
    };
    let sequence = TLB_SHOOTDOWN_SEQ
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let sequence = if sequence == 0 { 1 } else { sequence };
    framework::user::flush_local_tlb();
    let current = cpu::current_id();
    if let Some(slot) = TLB_SHOOTDOWN_ACK.get(current) {
        slot.store(sequence, Ordering::Release);
    }
    // One that comes later has no translations yet, and one that goes loses them.
    let online: Vec<_> = (0..cpu::count().min(MAX_CPUS))
        .filter(|id| cpu::is_online(*id))
        .collect();
    for id in &online {
        if *id != current {
            let _ = framework::ipi::send(*id);
        }
    }
    let frequency = Timer::frequency_hz();
    let timeout = if frequency > 0 {
        framework::timer::duration_to_ticks(frequency, Duration::from_secs(1)).max(1)
    } else {
        50_000_000
    };
    let start = framework::arch::timer_counter();
    let acknowledged = || {
        online
            .iter()
            .filter_map(|id| Some((*id, TLB_SHOOTDOWN_ACK.get(*id)?)))
            .filter(|(id, slot)| slot.load(Ordering::Acquire) == sequence || !cpu::is_online(*id))
            .count()
    };
    let mut acked = acknowledged();
    while acked < online.len() && framework::arch::timer_counter().wrapping_sub(start) < timeout {
        core::hint::spin_loop();
        acked = acknowledged();
    }
    TLB_SHOOTDOWN_COUNT.fetch_add(1, Ordering::AcqRel);
    TLB_SHOOTDOWN_LAST_ACKS.store(acked as u64, Ordering::Release);
    drop(guard);
    sequence
}

/// Reports whether every CPU has flushed since the given shootdown. An answer to
/// a later request also covers the earlier ones.
fn tlb_answered(sequence: u64) -> bool {
    TLB_SHOOTDOWN_ACK
        .iter()
        .enumerate()
        .filter(|(id, _)| cpu::is_online(*id))
        .all(|(_, slot)| slot.load(Ordering::Acquire) >= sequence)
}

/// Gives up memory objects that a program could reach through mappings until now.
fn release_after_shootdown(objects: Vec<Unmapped>) {
    let sequence = shootdown_user_tlb();
    let objects = objects.into_iter().map(|object| (sequence, object));
    TLB_PENDING.lock().extend(objects);
    release_unmapped();
}

/// Drops the references of unmapped memory that no CPU can reach any more.
fn release_unmapped() {
    let released: Vec<_> = {
        let mut pending = TLB_PENDING.lock();
        let (released, waiting) = core::mem::take(&mut *pending)
            .into_iter()
            .partition(|(sequence, _)| tlb_answered(*sequence));
        *pending = waiting;
        released
    };
    for (_, unmapped) in released {
        unmapped.release();
    }
}

pub fn tlb_shootdown_stats() -> (u64, u64) {
    (
        TLB_SHOOTDOWN_COUNT.load(Ordering::Acquire),
        TLB_SHOOTDOWN_LAST_ACKS.load(Ordering::Acquire),
    )
}

fn cleanup_process_resources(key: SlabKey) {
    let Some(process) = get_process(key) else {
        return;
    };
    if process.resources_cleaned.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(group) = &process.group {
        group.remove(key);
    }
    release_display_owner(process.pid);
    release_unmapped();
    let entries = {
        let mut handles = process.handles.lock();
        handles.charge = Charge::none();
        handles.table.close()
    };
    for entry in entries {
        release_ref(entry.object);
    }
    let space = { process.space.lock().take() };
    // A process that could not start has a thread that never ran.
    let threads = core::mem::take(&mut *process.threads.lock());
    for thread in threads {
        let removed = THREADS.lock().remove(thread.key());
        drop(removed);
    }
    if let Some(space_key) = space {
        let removed = SPACES.lock().remove(space_key.slot);
        drop(removed);
    }
}

fn cleanup_dead_processes() {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let dead = get_process(key).is_some_and(|process| process.end().is_some());
        if dead {
            cleanup_process_resources(key);
        }
    }
}

fn reap_pinned() {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let remove =
            get_process(key).is_some_and(|process| process.pinned && process.end().is_some());
        if remove {
            cleanup_process_resources(key);
            let removed = PROCESSES.lock().remove(key);
            drop(removed);
        }
    }
}

fn flush_log_pending() {
    let _flush = LOG_FLUSH.lock();
    loop {
        let bytes = {
            let mut pending = LOG_PENDING.lock();
            core::mem::take(&mut *pending)
        };
        if bytes.is_empty() {
            break;
        }
        // One line at a time: scrolling a framebuffer console takes long enough
        // to keep other CPUs waiting for this one to answer an interrupt.
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            let saved = framework::arch::disable_interrupts();
            framework::console::write(line);
            framework::arch::restore_interrupts(saved);
        }
    }
}

/// Ends a thread that no CPU runs any more, and with the last one its process.
fn finish_thread(thread: &Arc<ThreadObject>) {
    let process = &thread.process;
    let last = {
        let mut threads = process.threads.lock();
        let Some(index) = threads.iter().position(|other| Arc::ptr_eq(other, thread)) else {
            return;
        };
        threads.remove(index);
        threads.is_empty()
    };
    let ending = process.state.lock().ending;
    let reservation = { thread.state.lock().reservation.take() };
    drop(reservation);
    let end = {
        let mut state = thread.state.lock();
        // The end of the program is the end of its threads.
        let code = ending.map_or(state.exit_code, |end| end.code);
        state.exit_code = code;
        state.saved_frame = None;
        state.pending = None;
        state.queued_on = None;
        state.state = ThreadState::Dead;
        ending.unwrap_or(End {
            code,
            faulted: false,
        })
    };
    wake_after_end(ObjectKey::new(ObjectKind::Thread, thread.key()));
    forget_thread_if_unused(thread);
    if last {
        finish_process(process, end);
    }
}

fn finish_process(process: &ProcessObject, end: End) {
    let key = process.key();
    let ring_pending = {
        let mut state = process.state.lock();
        state.ending = Some(end);
        core::mem::take(&mut state.ring_pending)
    };
    for pending in ring_pending.into_values() {
        if let RingOperation::Timer(alarm) = pending.operation {
            alarms::cancel(alarm.id);
        }
    }
    if end.faulted {
        FAULT_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    cleanup_process_resources(key);
    process.state.lock().ended = Some(end);
    wake_after_end(ObjectKey::new(ObjectKind::Process, key));
    forget_if_unused(key, process);
    notify_all_cpus();
}

/// Ends a process. It is marked, and its threads are made to pass `run_thread`, where each of
/// them ends before it would enter the program again.
fn end_process(process: &ProcessObject, end: End) {
    {
        let mut state = process.state.lock();
        if state.ending.is_some() {
            return;
        }
        state.ending = Some(end);
    }
    process.each_thread(wake_ending);
    // The others run, or are about to: `run_thread` first names a thread here and then looks at
    // the mark. A CPU that has left its thread meanwhile only takes one interrupt too many.
    for cpu in 0..cpu::count().min(MAX_CPUS) {
        let Some(scheduler) = cpu_scheduler(cpu) else {
            continue;
        };
        let current = scheduler.current.lock().clone();
        if current.is_some_and(|thread| core::ptr::eq(&*thread.process, process)) {
            scheduler.preempt.store(true, Ordering::Release);
            if cpu != cpu::current_id() {
                let _ = framework::ipi::send(cpu);
            }
        }
    }
}

const KILLED: End = End {
    code: EXIT_KILLED,
    faulted: false,
};

/// Ends the wait of a thread whose process ends.
fn wake_ending(thread: &Arc<ThreadObject>) {
    if !thread.process.is_ending() {
        return;
    }
    let pending = thread.state.lock().pending;
    if let Some(PendingOp::Address { key, .. }) = pending {
        addresses::leave(thread, key);
    }
    let cpu = {
        let mut state = thread.state.lock();
        if state.state != ThreadState::Blocked {
            return;
        }
        make_runnable(&mut state, 0)
    };
    enqueue_on_cpu(cpu, thread);
}

fn kill_group(group: Arc<GroupObject>) {
    let mut groups = vec![group];
    while let Some(group) = groups.pop() {
        let processes = {
            let mut members = group.members.lock();
            members.ended = true;
            groups.extend(members.groups.iter().filter_map(Weak::upgrade));
            members.processes.clone()
        };
        for key in processes {
            if let Some(process) = get_process(key) {
                end_process(&process, KILLED);
            }
        }
    }
}

/// Removes a process that has ended and that nobody has a handle to. Both the end and the
/// loss of the last handle come here, and whichever is second finds that both are true.
fn forget_if_unused(key: SlabKey, process: &ProcessObject) {
    let dead = process.end().is_some();
    if dead && !process.pinned && process.refs.load(Ordering::Acquire) == 0 {
        let removed = PROCESSES.lock().remove(key);
        drop(removed);
    }
}

/// The same for a thread.
fn forget_thread_if_unused(thread: &ThreadObject) {
    if thread.exit_code().is_some() && thread.refs.load(Ordering::Acquire) == 0 {
        let removed = THREADS.lock().remove(thread.key());
        drop(removed);
    }
}

/// Counts events that a sleeping CPU has to look at besides its run queue.
/// `idle_cpu` compares it with the value its caller saw before looking.
static WAKE_EPOCH: AtomicU64 = AtomicU64::new(0);

fn wake_epoch() -> u64 {
    WAKE_EPOCH.load(Ordering::SeqCst)
}

fn notify_all_cpus() {
    WAKE_EPOCH.fetch_add(1, Ordering::SeqCst);
    let current = cpu::current_id();
    for id in 0..cpu::count().min(MAX_CPUS) {
        if id != current && cpu::is_online(id) {
            let _ = framework::ipi::send(id);
        }
    }
}

fn current_thread(cpu: usize) -> Option<Arc<ThreadObject>> {
    cpu_scheduler(cpu).and_then(|scheduler| scheduler.current.lock().clone())
}

/// Puts a thread into the queue of `cpu`, or of another one if that is about to be switched off.
fn enqueue_on_cpu(mut cpu: usize, thread: &ThreadObject) {
    while !try_enqueue(cpu, thread) {
        cpu = thread.state.lock().new_place();
    }
}

/// Fails if nobody would look at the queue any more.
fn try_enqueue(cpu: usize, thread: &ThreadObject) -> bool {
    let Some(index) = cpu_scheduler(cpu) else {
        return true;
    };
    {
        let mut state = thread.state.lock();
        if state.state != ThreadState::Runnable {
            state.queued_on = None;
            return true;
        }
        if state.queued_on == Some(cpu) {
            return true;
        }
        let mut queue = index.queue.lock();
        // A CPU that goes looks at its queue after it has left its last program. Until then the
        // program has to stay, because the CPU still uses its page tables.
        let uses_it = || {
            let current = index.current.lock();
            current
                .as_ref()
                .is_some_and(|current| core::ptr::eq(&**current, thread))
        };
        if !cpus::is_chosen(cpu) && cpu != cpu::current_id() && !uses_it() {
            return false;
        }
        state.queued_on = Some(cpu);
        state.last_cpu = cpu;
        let key = thread.key();
        if !queue.contains(key) {
            queue.push(cpu, key, thread.process.share(), &mut state.clock);
        }
    }
    sleep_wake_fence();
    if index.idle.load(Ordering::Acquire) {
        let _ = framework::ipi::send(cpu);
    }
    true
}

/// Continues a thread that has waited, on the CPU where it ran last. If others already wait
/// there or if it is not the right CPU for it, it goes to one that has nothing to do.
fn enqueue_woken(last: usize, thread: &ThreadObject) {
    let others_wait =
        cpu_scheduler(last).is_some_and(|scheduler| !scheduler.queue.lock().is_empty());
    // A CPU that has not left the thread yet still uses its page tables, and the thread could
    // end somewhere else in the meantime.
    let left = || current_thread(last).is_none_or(|current| !core::ptr::eq(&*current, thread));
    let (home, needs, cpus) = {
        let mut state = thread.state.lock();
        let now = alarms::now_ns();
        if let Some(reserve) = &mut state.clock.reserve {
            reserve.wake(now);
        }
        state.demand.slept(now);
        state.full_slices = 0;
        let home = state.reservation.as_ref().map(|it| it.cpu);
        (home, state.needs(), state.cpus)
    };
    if home.is_none() && (cpus.contains(cpu::current_id())) {
        let here = cpu::current_id();
        if (here == last || !stays_on_its_cpu() && left()) && takes_rest(here, thread, needs) {
            if here != last {
                MIGRATION_COUNT.fetch_add(1, Ordering::AcqRel);
            }
            enqueue_on_cpu(here, thread);
            return;
        }
    }
    // Two programs that wake each other stay together, also on a CPU that is too good for them.
    let too_good = || current_thread(last).is_none() && !policy::is_best(last, needs, cpus);
    let cpu = if let Some(home) = home {
        if home == last || left() {
            home
        } else {
            last
        }
    } else if !cpus.contains(last) && left() {
        // One that it wants may be back.
        policy::choose(needs, cpus)
    } else if !stays_on_its_cpu() && (others_wait && left() || too_good()) {
        policy::improve(last, needs, others_wait, cpus)
    } else {
        last
    };
    if cpu != last {
        MIGRATION_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    enqueue_on_cpu(cpu, thread);
    interrupt_less_urgent(cpu, thread);
}

/// Whether `woken` gets the rest of the time slice on this CPU, see RFC 0024. The program that runs
/// here is about to sleep and has just woken it.
fn takes_rest(here: usize, woken: &ThreadObject, needs: u32) -> bool {
    let Some(scheduler) = cpu_scheduler(here) else {
        return false;
    };
    // Only the first one that it wakes.
    if !scheduler.hands_over.swap(false, Ordering::Relaxed) {
        return false;
    }
    let Some(caller) = current_thread(here) else {
        return false;
    };
    let caller = { caller.state.lock().clock };
    let clock = { woken.state.lock().clock };
    let fits = policy::is_enough(here, needs) && cpus::is_chosen(here);
    if !fits || caller.reserve.is_some() || clock.priority < caller.priority {
        return false;
    }
    HANDOVER_COUNT.fetch_add(1, Ordering::Relaxed);
    *scheduler.next.lock() = Some(woken.key());
    true
}

/// Lets the program that runs on `cpu` give way to `woken`, which waits there, if that one is
/// more urgent.
fn interrupt_less_urgent(cpu: usize, woken: &ThreadObject) {
    let clock = { woken.state.lock().clock };
    if clock.priority == share::Priority::Low {
        return;
    }
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let takes_over = if let Some(current) = current_thread(cpu) {
        let running = { current.state.lock().clock };
        let share = current.process.share();
        share::takes_over(cpu, (woken.process.share(), &clock), (share, &running))
    } else {
        // The normal tasks of the kernel only wait for reserved time.
        clock.reserve.is_some() && tasks::normal_runs(cpu)
    };
    if takes_over {
        OVERTAKE_COUNT.fetch_add(1, Ordering::Relaxed);
        scheduler.give_way.store(true, Ordering::Release);
        if cpu != cpu::current_id() {
            let _ = framework::ipi::send(cpu);
        }
    }
}

#[derive(Clone, Copy)]
struct SyscallReturn {
    value: i64,
    extra: u64,
}

impl SyscallReturn {
    const fn ok(value: i64) -> Self {
        Self { value, extra: 0 }
    }

    const fn pair(value: i64, extra: u64) -> Self {
        Self { value, extra }
    }

    const fn error(code: i64) -> Self {
        Self {
            value: code,
            extra: 0,
        }
    }
}

enum DispatchOutcome {
    Return(SyscallReturn),
    Block,
    Leave,
}

fn user_trap_handler(frame: &mut TrapFrame, event: UserEvent) -> UserAction {
    let cpu = cpu::current_id();
    match event {
        UserEvent::Fault(fault) => {
            if let Some(thread) = current_thread(cpu) {
                if !fault.is_hardware_error() && watches::stop(&thread, frame, fault) {
                    // The mark can have come before the thread was seen to wait.
                    wake_ending(&thread);
                } else {
                    watches::end_after_fault(&thread.process, &fault);
                    thread.state.lock().leaving = true;
                }
            }
            UserAction::Leave
        }
        UserEvent::Interrupt => continue_or_leave(cpu, frame),
        UserEvent::Syscall => match note_call(cpu, frame, dispatch_syscall) {
            DispatchOutcome::Return(result) => {
                frame.set_result(result.value as usize, result.extra as usize);
                continue_or_leave(cpu, frame)
            }
            DispatchOutcome::Block => {
                // The mark can have come before the thread was seen to wait.
                if let Some(thread) = current_thread(cpu) {
                    wake_ending(&thread);
                }
                UserAction::Leave
            }
            DispatchOutcome::Leave => UserAction::Leave,
        },
    }
}

/// Lets the program go on unless its time slice is over or something more urgent waits.
fn continue_or_leave(cpu: usize, frame: &TrapFrame) -> UserAction {
    let slice_over =
        cpu_scheduler(cpu).is_some_and(|scheduler| scheduler.preempt.swap(false, Ordering::AcqRel));
    if slice_over
        || gives_way(cpu)
        || framework::task::ready(cpu, Priority::Urgent)
        || !cpus::is_chosen(cpu)
    {
        reschedule_current(cpu, frame, slice_over);
        UserAction::Leave
    } else {
        UserAction::Resume
    }
}

fn reschedule_current(cpu: usize, frame: &TrapFrame, full_slice: bool) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let current = { scheduler.current.lock().take() };
    let Some(thread) = current else {
        return;
    };
    timer::set_tick_deadline(cpu, None);
    count_time(cpu, &thread);
    if full_slice {
        PREEMPTION_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    let target = {
        let mut state = thread.state.lock();
        if state.state == ThreadState::Dead {
            state.queued_on = None;
            return;
        }
        state.saved_frame = Some(*frame);
        state.state = ThreadState::Runnable;
        state.last_cpu = cpu;
        state.queued_on = None;
        let has_to_leave = !state.cpus.contains(cpu) || !cpus::is_chosen(cpu);
        if state.reservation.is_some() || has_to_leave {
            state.new_place()
        } else if full_slice && !stays_on_its_cpu() {
            state.full_slices = state.full_slices.saturating_add(1);
            if state.full_slices >= policy::PROMOTE_AFTER_FULL_SLICES {
                state.demand.exceeds(cpu::capacity(cpu));
            }
            let crowded = policy::is_crowded(cpu);
            let target = policy::improve(cpu, state.needs(), crowded, state.cpus);
            if cpu::capacity(target) > cpu::capacity(cpu) {
                PROMOTION_COUNT.fetch_add(1, Ordering::AcqRel);
            }
            target
        } else {
            cpu
        }
    };
    if target != cpu {
        MIGRATION_COUNT.fetch_add(1, Ordering::AcqRel);
        // The target may run the program to its end and free these tables
        // before this CPU has left the trap.
        framework::user::switch_to_kernel_page_tables();
    }
    enqueue_on_cpu(target, &thread);
    if target != cpu {
        interrupt_less_urgent(target, &thread);
    }
}

/// Whether programs keep their CPUs, and new ones that of the thread that starts them,
/// because a test compares what they get.
fn stays_on_its_cpu() -> bool {
    #[cfg(feature = "selftest")]
    return KEEP_CPUS.load(Ordering::Relaxed);
    #[cfg(not(feature = "selftest"))]
    false
}

#[cfg(feature = "selftest")]
static KEEP_CPUS: AtomicBool = AtomicBool::new(false);

/// Counts the time since `thread` got this CPU, once.
fn count_time(cpu: usize, thread: &ThreadObject) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let since = scheduler.since.swap(0, Ordering::Relaxed);
    if since != 0 {
        let ticks = framework::arch::timer_counter().saturating_sub(since);
        let time = timer::ticks_to_duration(ticks, Timer::frequency_hz());
        let mut state = thread.state.lock();
        state.clock.advance(thread.process.share(), cpu, time);
        let capacity = cpu::capacity(cpu);
        state.demand.ran(alarms::now_ns(), time, capacity);
    }
}

/// Remembers which system call this CPU is in while it runs.
fn note_call<T>(cpu: usize, frame: &mut TrapFrame, call: fn(usize, &mut TrapFrame) -> T) -> T {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return call(cpu, frame);
    };
    let number = frame.syscall_number() as u64;
    scheduler.call.store(number, Ordering::Relaxed);
    let result = call(cpu, frame);
    scheduler.call.store(NO_CALL, Ordering::Relaxed);
    result
}

/// The number of the program that a CPU runs, or 0, and the system call that it is in. Takes
/// no locks.
pub fn activity(cpu: usize) -> (u64, Option<u64>) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return (0, None);
    };
    let call = scheduler.call.load(Ordering::Relaxed);
    let program = scheduler.program.load(Ordering::Relaxed);
    (program, (call != NO_CALL).then_some(call))
}

pub fn is_idle(cpu: usize) -> bool {
    cpu_scheduler(cpu).is_some_and(|scheduler| scheduler.idle.load(Ordering::Acquire))
}

fn dispatch_syscall(cpu: usize, frame: &mut TrapFrame) -> DispatchOutcome {
    let number = frame.syscall_number() as u64;
    let args = frame.syscall_args();
    let Some(thread) = current_thread(cpu) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let process = &*thread.process;
    if number == SYSCALL_EXIT || number == SYSCALL_THREAD_EXIT {
        // Whatever the number is, the program has asked to end.
        let code = args[0] as i64 & 0xff;
        if number == SYSCALL_EXIT {
            let end = End {
                code,
                faulted: false,
            };
            end_process(process, end);
        }
        let mut state = thread.state.lock();
        state.exit_code = code;
        state.leaving = true;
        return DispatchOutcome::Leave;
    }
    if number == SYSCALL_YIELD {
        if let Some(scheduler) = cpu_scheduler(cpu) {
            let _ = scheduler.current.lock().take();
        }
        timer::set_tick_deadline(cpu, None);
        count_time(cpu, &thread);
        {
            let mut state = thread.state.lock();
            state.saved_frame = Some(*frame);
            state.state = ThreadState::Runnable;
            if let Some(reserve) = &mut state.clock.reserve {
                reserve.give_up();
            }
        }
        enqueue_on_cpu(cpu, &thread);
        return DispatchOutcome::Leave;
    }
    match number {
        SYSCALL_CHANNEL_CREATE => syscall_channel_create(process),
        SYSCALL_CHANNEL_WRITE => syscall_channel_write(process, frame, args),
        SYSCALL_CHANNEL_READ => syscall_channel_read(&thread, frame, args),
        SYSCALL_HANDLE_DUPLICATE => syscall_handle_duplicate(process, args),
        SYSCALL_HANDLE_CLOSE => syscall_handle_close(process, args),
        SYSCALL_HANDLE_LEND => loans::syscall_lend(process, args),
        SYSCALL_HANDLE_RIGHTS => syscall_handle_rights(process, args),
        SYSCALL_MEMORY_CREATE => syscall_memory_create(process, args),
        SYSCALL_MEMORY_MAP => syscall_memory_map(process, args),
        SYSCALL_MEMORY_UNMAP => syscall_memory_unmap(process, args),
        SYSCALL_INITRAMFS_OPEN => syscall_initramfs_open(process, args),
        SYSCALL_RING_ENTER => syscall_ring_enter(&thread, frame, args),
        SYSCALL_EVENT_CREATE => syscall_event_create(process),
        SYSCALL_EVENT_WAIT => syscall_event_wait(&thread, frame, args),
        SYSCALL_EVENT_SIGNAL => syscall_event_signal(process, args),
        SYSCALL_SPAWN => syscall_spawn(process, args),
        SYSCALL_PROCESS_WAIT => syscall_process_wait(&thread, frame, args),
        SYSCALL_CLOCK_READ => {
            DispatchOutcome::Return(SyscallReturn::ok(alarms::now_ns().cast_signed()))
        }
        SYSCALL_RANDOM_FILL => DispatchOutcome::Return(match fill_random(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_SLEEP_UNTIL => syscall_sleep_until(&thread, frame, args),
        SYSCALL_PARTITION_OPEN => syscall_partition_open(process, args),
        SYSCALL_THREAD_CREATE => DispatchOutcome::Return(match create_thread(&thread, args) {
            Ok(handle) => SyscallReturn::ok(handle as i64),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_THREAD_PRIORITY => DispatchOutcome::Return(match set_priority(&thread, args) {
            Ok(former) => SyscallReturn::ok(former),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_THREAD_RESERVE => {
            DispatchOutcome::Return(match reserving::reserve(cpu, &thread, args) {
                Ok(()) => SyscallReturn::ok(0),
                Err(error) => SyscallReturn::error(error),
            })
        }
        SYSCALL_THREAD_CPUS => DispatchOutcome::Return(
            set_cpus(cpu, &thread, args).unwrap_or_else(SyscallReturn::error),
        ),
        SYSCALL_CPUS_USE => {
            DispatchOutcome::Return(use_cpus(process, args).unwrap_or_else(SyscallReturn::error))
        }
        SYSCALL_CPU_INFO => {
            DispatchOutcome::Return(cpu_info(args).unwrap_or_else(SyscallReturn::error))
        }
        SYSCALL_PROCESS_WATCH => DispatchOutcome::Return(match watches::create(process, args) {
            Ok(handle) => SyscallReturn::ok(handle as i64),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_FAULT_READ => DispatchOutcome::Return(match watches::read_fault(process, args) {
            Ok(number) => SyscallReturn::ok(number),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_FAULT_ANSWER => DispatchOutcome::Return(match watches::answer(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_WATCH_READ => DispatchOutcome::Return(match watches::read_memory(process, args) {
            Ok(length) => SyscallReturn::ok(length),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_WATCH_WRITE => {
            DispatchOutcome::Return(match watches::write_memory(process, args) {
                Ok(length) => SyscallReturn::ok(length),
                Err(error) => SyscallReturn::error(error),
            })
        }
        SYSCALL_CHANNEL_CALL => syscall_channel_call(cpu, &thread, frame, args),
        SYSCALL_MEMORY_SEAL => DispatchOutcome::Return(match seal_memory(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_MEMORY_INFO => {
            DispatchOutcome::Return(memory_info(process, args).unwrap_or_else(SyscallReturn::error))
        }
        SYSCALL_THREAD_CANCEL => DispatchOutcome::Return(match cancel_wait(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_ADDRESS_WAIT => addresses::syscall_wait(&thread, frame, args),
        SYSCALL_ADDRESS_WAKE => DispatchOutcome::Return(match addresses::wake(process, args) {
            Ok(count) => SyscallReturn::ok(count),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_KILL => syscall_kill(process, args),
        SYSCALL_GROUP_CREATE => syscall_group_create(process),
        SYSCALL_GROUP_LIMIT => DispatchOutcome::Return(match limit_group(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_GROUP_USAGE => DispatchOutcome::Return(match group_usage(process, args) {
            Ok(used) => SyscallReturn::ok(used),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_GROUP_SHARE => DispatchOutcome::Return(match set_group_share(process, args) {
            Ok(()) => SyscallReturn::ok(0),
            Err(error) => SyscallReturn::error(error),
        }),
        SYSCALL_BLOCK_SIZE => syscall_block_size(process, args),
        _ => DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
    }
}

fn syscall_channel_create(process: &ProcessObject) -> DispatchOutcome {
    let cost = object_cost::<ChannelEndpointObject>();
    let (first_charge, second_charge) = match (process.charge(cost), process.charge(cost)) {
        (Ok(first), Ok(second)) => (first, second),
        (Err(error), _) | (_, Err(error)) => {
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    let first = Arc::new(ChannelEndpointObject::new(first_charge));
    let Some(first_key) = CHANNELS.lock().insert(first) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let second = Arc::new(ChannelEndpointObject::new(second_charge));
    let Some(second_key) = CHANNELS.lock().insert(second) else {
        let removed = CHANNELS.lock().remove(first_key);
        drop(removed);
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let first_object = ObjectKey::new(ObjectKind::Channel, first_key);
    let second_object = ObjectKey::new(ObjectKind::Channel, second_key);
    if let Some(endpoint) = get_channel(first_key) {
        *endpoint.peer.lock() = Some(second_object);
    }
    if let Some(endpoint) = get_channel(second_key) {
        *endpoint.peer.lock() = Some(first_object);
    }
    let first_handle = match insert_handle_for(process, first_object, CHANNEL_DEFAULT_RIGHTS, false)
    {
        Ok(handle) => handle,
        Err(error) => {
            let _ = CHANNELS.lock().remove(first_key);
            let _ = CHANNELS.lock().remove(second_key);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    let second_handle =
        match insert_handle_for(process, second_object, CHANNEL_DEFAULT_RIGHTS, false) {
            Ok(handle) => handle,
            Err(error) => {
                let removed = process.handles.lock().table.remove(first_handle);
                let _ = removed;
                let _ = CHANNELS.lock().remove(first_key);
                let _ = CHANNELS.lock().remove(second_key);
                return DispatchOutcome::Return(SyscallReturn::error(error));
            }
        };
    DispatchOutcome::Return(SyscallReturn::pair(first_handle as i64, second_handle))
}

fn syscall_channel_write(
    process: &ProcessObject,
    _frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let [channel, message @ .., _] = args;
    DispatchOutcome::Return(match send(process, channel, message) {
        Ok(length) => SyscallReturn::ok(length as i64),
        Err(error) => SyscallReturn::error(error),
    })
}

/// Sends the message that these arguments of `channel_write` describe.
fn send(process: &ProcessObject, channel: usize, message: [usize; 4]) -> Result<usize, i64> {
    let [data, length, handles, count] = message;
    if length > MAX_MESSAGE_BYTES || count > MAX_MESSAGE_HANDLES {
        return Err(ERR_MESSAGE_TOO_LARGE);
    }
    let bytes = copy_from_process(process, data, length)?;
    let handle_ids = if count == 0 {
        Vec::new()
    } else {
        let bytes = copy_from_process(process, handles, count * 8)?;
        decode_handles(&bytes).ok_or(ERR_INVALID_ARGUMENT)?
    };
    channel_write_internal(process, channel as u64, bytes, handle_ids)
}

fn syscall_channel_call(
    cpu: usize,
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let process = &*thread.process;
    let [handle, call, deadline, slack, ..] = args;
    let sent = || {
        let call = copy_from_process(process, call, CHANNEL_CALL_SIZE)?;
        let call = ChannelCall::from_bytes(&call).ok_or(ERR_BAD_POINTER)?;
        let channel = lookup_handle(process, handle as u64, RIGHT_READ | RIGHT_WRITE)?;
        if channel.object.kind != ObjectKind::Channel {
            return Err(ERR_BAD_HANDLE);
        }
        let answer = [
            call.answer_bytes as usize,
            call.answer_length as usize,
            call.answer_handles as usize,
            call.answer_count as usize,
        ];
        let [data, length, handles, count] = answer;
        // Once the message is sent, it is too late for these errors.
        if !process_can_write(process, data, length.min(MAX_MESSAGE_BYTES))
            || !process_can_write(process, handles, count.min(MAX_MESSAGE_HANDLES) * 8)
        {
            return Err(ERR_BAD_POINTER);
        }
        let message = [call.bytes, call.length, call.handles, call.count];
        let scheduler = cpu_scheduler(cpu);
        if let Some(scheduler) = scheduler.filter(|_| !channel_ready(channel.object)) {
            scheduler.hands_over.store(true, Ordering::Relaxed);
        }
        let sent = send(process, handle, message.map(|value| value as usize));
        if let Some(scheduler) = scheduler {
            scheduler.hands_over.store(false, Ordering::Relaxed);
        }
        sent.map(|_| (channel, answer))
    };
    match sent() {
        Ok((channel, answer)) => {
            let limit = limit(deadline, slack);
            read_or_wait(thread, frame, &channel, answer, limit, true)
        }
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

fn syscall_channel_read(
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let [handle, buffer @ .., deadline] = args;
    let channel = match lookup_handle(&thread.process, handle as u64, RIGHT_READ) {
        Ok(channel) if channel.object.kind == ObjectKind::Channel => channel,
        Ok(_) => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    read_or_wait(thread, frame, &channel, buffer, limit(deadline, 0), false)
}

/// `buffer` are the arguments of `channel_read` after the channel. After an error, the second
/// result says whether the call has `sent` a message.
fn read_or_wait(
    thread: &ThreadObject,
    frame: &TrapFrame,
    channel: &Access,
    buffer: [usize; 4],
    limit: Option<Alarm>,
    sent: bool,
) -> DispatchOutcome {
    let process = &*thread.process;
    let (channel, lent) = (channel.object, channel.lent());
    let [data, len, handles, handle_capacity] = buffer;
    match channel_read_internal(process, channel, data, len, handles, handle_capacity) {
        ReadOutcome::Complete(result) => DispatchOutcome::Return(result),
        ReadOutcome::Error(error) => {
            DispatchOutcome::Return(SyscallReturn::pair(error, sent.into()))
        }
        ReadOutcome::Blocked => {
            let pending = PendingOp::ChannelRead {
                channel,
                data,
                len,
                handles,
                handle_capacity,
                sent,
            };
            if let Err(error) = thread.block(frame, pending, lent, limit) {
                return DispatchOutcome::Return(SyscallReturn::pair(error, sent.into()));
            }
            wait_for_object(process, channel);
            // A writer on another CPU may have run between the empty read and
            // the state change, when there was nobody to wake yet.
            if channel_ready(channel) {
                // Through the list, where only one CPU works at a time. Another one that
                // looks while a read is claimed would find nobody who waits.
                wake_channel_readers(channel);
            }
            thread.keep_limit(limit);
            wait_with(process, lent);
            DispatchOutcome::Block
        }
    }
}

/// Called by a process that has just begun to wait, for the case that it does so with a lent
/// handle.
fn wait_with(process: &ProcessObject, lent: Option<ObjectKey>) {
    loans::wait(process, lent);
    if loans::is_over(lent) {
        loans::end_waits(process);
    }
}

fn syscall_handle_duplicate(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let requested = u32::try_from(args[1]).unwrap_or(u32::MAX);
    let entry = match hold_handle(process, handle, RIGHT_DUPLICATE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let allowed = allowed_rights(entry.object.kind);
    let result = if requested == 0 || requested & !allowed != 0 || requested & !entry.rights != 0 {
        Err(ERR_ACCESS_DENIED)
    } else {
        insert_handle_for(process, entry.named, requested, false)
    };
    match result {
        // It took over the reference.
        Ok(handle) => DispatchOutcome::Return(SyscallReturn::ok(handle as i64)),
        Err(error) => {
            release_ref(entry.named);
            DispatchOutcome::Return(SyscallReturn::error(error))
        }
    }
}

fn syscall_handle_close(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let entry = {
        let mut handles = process.handles.lock();
        handles.table.remove(handle)
    };
    let Some(entry) = entry else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    release_ref(entry.object);
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_handle_rights(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    match lookup_handle(process, handle, 0) {
        Ok(entry) => DispatchOutcome::Return(SyscallReturn::ok(i64::from(entry.rights))),
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

fn syscall_memory_create(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let size = args[0];
    if size == 0 || size > MAX_MEMORY_BYTES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let pages = size.div_ceil(PAGE_SIZE);
    let charge = match process.charge(object_cost::<MemoryObject>() + pages * PAGE_SIZE) {
        Ok(charge) => charge,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(span) = FrameSpan::allocate(pages) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = MemoryObject::new(MemoryBacking::Frames(Arc::new(span)), charge);
    let Some(slot) = MEMORIES.lock().insert(Arc::new(object)) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = ObjectKey::new(ObjectKind::Memory, slot);
    match insert_handle_for(process, object, MEMORY_DEFAULT_RIGHTS, false) {
        Ok(handle) => DispatchOutcome::Return(SyscallReturn::ok(handle as i64)),
        Err(error) => {
            let removed = MEMORIES.lock().remove(slot);
            drop(removed);
            DispatchOutcome::Return(SyscallReturn::error(error))
        }
    }
}

fn syscall_memory_map(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    // Another thread may close the handle, and memory that is mapped must not go away.
    let entry = match hold_handle(process, args[0] as u64, RIGHT_MAP) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let result = map_memory(process, &entry);
    release_ref(entry.named);
    DispatchOutcome::Return(match result {
        Ok(address) => SyscallReturn::ok(address as i64),
        Err(error) => SyscallReturn::error(error),
    })
}

/// Maps the memory and returns its address.
fn map_memory(process: &ProcessObject, entry: &Access) -> Result<usize, i64> {
    if entry.object.kind != ObjectKind::Memory {
        return Err(ERR_INVALID_ARGUMENT);
    }
    let lent = entry.lent();
    if entry.rights & RIGHT_READ == 0 {
        return Err(ERR_ACCESS_DENIED);
    }
    let memory = entry.object;
    let Some(memory_object) = get_memory(memory.slot) else {
        return Err(ERR_BAD_HANDLE);
    };
    let backing = memory_object.backing.lock();
    let MemoryBacking::Frames(span) = &*backing else {
        return Err(ERR_INVALID_ARGUMENT);
    };
    let writable = entry.rights & RIGHT_WRITE != 0 && !memory_object.is_sealed();
    let mapping = if writable {
        Mapping::UserReadWrite
    } else {
        Mapping::UserReadOnly
    };
    let Some(space_key) = *process.space.lock() else {
        return Err(ERR_BAD_HANDLE);
    };
    let Some(space) = get_space(space_key.slot) else {
        return Err(ERR_BAD_HANDLE);
    };
    let va = {
        let mut inner = space.inner.lock();
        let len = span.len();
        let Some((va, position)) = inner.find_range(len) else {
            return Err(ERR_NO_SPACE);
        };
        // Before anybody can find the record: the end of a loan drops this use again. It may
        // also have dropped the last one already.
        if !take_reference(&memory_object.refs) {
            return Err(ERR_REVOKED);
        }
        if let Err(error) = inner.map(va, span, mapping) {
            decrement(&memory_object.refs);
            let code = match error {
                UserError::OutOfMemory | UserError::PageTable(PageTableError::OutOfMemory) => {
                    ERR_NO_MEMORY
                }
                UserError::PageTable(_) => ERR_NO_SPACE,
                _ => ERR_INVALID_ARGUMENT,
            };
            return Err(code);
        }
        let record = MappedMemory {
            object: memory,
            lent,
            va,
            len,
            writable,
        };
        if writable {
            memory_object.writers.fetch_add(1, Ordering::AcqRel);
        }
        inner.mapped_memories.insert(position, record);
        va
    };
    drop(backing);
    loans::map(lent);
    if loans::is_over(lent) {
        // Whoever ended the loan may not have seen this mapping. It may also have taken it.
        let unmapped = space.inner.lock().unmap(va);
        if let Ok(object) = unmapped {
            release_after_shootdown(vec![object]);
        }
        return Err(ERR_REVOKED);
    }
    Ok(va)
}

fn find_memory_object(
    process: &ProcessObject,
    handle: usize,
    right: u32,
) -> Result<Arc<MemoryObject>, i64> {
    let object = lookup_handle(process, handle as u64, right)?.object;
    if object.kind != ObjectKind::Memory {
        return Err(ERR_BAD_HANDLE);
    }
    get_memory(object.slot).ok_or(ERR_BAD_HANDLE)
}

/// `memory_seal`
fn seal_memory(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    find_memory_object(process, args[0], RIGHT_WRITE)?.seal()
}

/// `memory_info`
fn memory_info(process: &ProcessObject, args: [usize; 6]) -> Result<SyscallReturn, i64> {
    let memory = find_memory_object(process, args[0], RIGHT_READ)?;
    let size = memory.size() as i64;
    Ok(SyscallReturn::pair(size, memory.is_sealed().into()))
}

fn syscall_memory_unmap(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let address = args[0];
    if address == 0 || !address.is_multiple_of(PAGE_SIZE) {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let Some(space_key) = *process.space.lock() else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let Some(space) = get_space(space_key.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let unmapped = space.inner.lock().unmap(address);
    let object = match unmapped {
        Ok(object) => object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    release_after_shootdown(vec![object]);
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_initramfs_open(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let path_ptr = args[1];
    let path_len = args[2];
    if path_len == 0 || path_len > MAX_INITRAMFS_PATH {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let entry = match lookup_handle(process, handle, RIGHT_READ) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if entry.object.kind != ObjectKind::Initramfs {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let path_bytes = match copy_from_process(process, path_ptr, path_len) {
        Ok(bytes) => bytes,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Ok(path) = core::str::from_utf8(&path_bytes) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    let Some(object) = get_initramfs(entry.object.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let archive = match initramfs::parse(object.bytes) {
        Ok(archive) => archive,
        Err(_) => return DispatchOutcome::Return(SyscallReturn::error(ERR_UNSUPPORTED)),
    };
    let Some(file) = archive.lookup(path) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NOT_FOUND));
    };
    let charge = match process.charge(object_cost::<MemoryObject>()) {
        Ok(charge) => charge,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let object = MemoryObject::sealed(MemoryBacking::Static(file.data), charge);
    let Some(slot) = MEMORIES.lock().insert(Arc::new(object)) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let memory = ObjectKey::new(ObjectKind::Memory, slot);
    match insert_handle_for(process, memory, RIGHT_READ | RIGHT_EXECUTE, false) {
        Ok(memory_handle) => DispatchOutcome::Return(SyscallReturn::ok(memory_handle as i64)),
        Err(error) => {
            let removed = MEMORIES.lock().remove(slot);
            drop(removed);
            DispatchOutcome::Return(SyscallReturn::error(error))
        }
    }
}

fn syscall_partition_open(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = open_partition(process, args[0] as u64, args[1], args[2]);
    DispatchOutcome::Return(match handle {
        Ok(handle) => SyscallReturn::ok(handle as i64),
        Err(error) => SyscallReturn::error(error),
    })
}

/// The new handle has the rights of the one for all disks, as far as the partition allows.
fn open_partition(
    process: &ProcessObject,
    disks: u64,
    index: usize,
    info: usize,
) -> Result<u64, i64> {
    let entry = lookup_handle(process, disks, 0)?;
    if entry.object.kind != ObjectKind::Disks {
        return Err(ERR_INVALID_ARGUMENT);
    }
    let (disk, partition) = disks::partition(index).ok_or(ERR_NOT_FOUND)?;
    let mut name = [0; MAX_PARTITION_NAME];
    let length = partition.name.len().min(name.len());
    if let (Some(slot), Some(bytes)) = (
        name.get_mut(..length),
        partition.name.as_bytes().get(..length),
    ) {
        slot.copy_from_slice(bytes);
    }
    let description = PartitionInfo {
        blocks: partition.range.blocks(),
        block_size: partition.range.block_size(),
        disk: disk as u32,
        kind: partition.kind.0,
        id: partition.id.0,
        name_length: length as u32,
        name,
    };
    copy_to_process(process, info, &description.to_bytes())?;
    let mut rights = entry.rights;
    if !partition.range.is_writable() {
        rights &= !RIGHT_WRITE;
    }
    let object = BlockObject {
        range: partition.range,
        through: Through::new(entry.named),
        refs: AtomicU32::new(1),
        _charge: process.charge(object_cost::<BlockObject>())?,
    };
    let slot = BLOCKS.lock().insert(Arc::new(object));
    let object = ObjectKey::new(ObjectKind::Block, slot.ok_or(ERR_NO_MEMORY)?);
    insert_handle_for(process, object, rights, false).inspect_err(|_| release_ref(object))
}

fn syscall_block_size(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    DispatchOutcome::Return(match find_block(process, args[0] as u64, 0) {
        Ok(range) => {
            SyscallReturn::pair(range.blocks().cast_signed(), u64::from(range.block_size()))
        }
        Err(error) => SyscallReturn::error(error),
    })
}

fn find_block(process: &ProcessObject, handle: u64, right: u32) -> Result<Range, i64> {
    let object = lookup_handle(process, handle, right)?.object;
    if object.kind != ObjectKind::Block {
        return Err(ERR_BAD_HANDLE);
    }
    let block = get_block(object.slot).ok_or(ERR_BAD_HANDLE)?;
    Ok(block.range.clone())
}

fn syscall_event_create(process: &ProcessObject) -> DispatchOutcome {
    let charge = match process.charge(object_cost::<EventObject>()) {
        Ok(charge) => charge,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(slot) = EVENTS.lock().insert(Arc::new(EventObject::new(charge))) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = ObjectKey::new(ObjectKind::Event, slot);
    match insert_handle_for(process, object, EVENT_DEFAULT_RIGHTS, false) {
        Ok(handle) => DispatchOutcome::Return(SyscallReturn::ok(handle as i64)),
        Err(error) => {
            let removed = EVENTS.lock().remove(slot);
            drop(removed);
            DispatchOutcome::Return(SyscallReturn::error(error))
        }
    }
}

/// A handle for a process can carry WAIT too, and its slot can be that of an event of somebody
/// else.
fn lookup_event(process: &ProcessObject, handle: u64, right: u32) -> Result<Access, i64> {
    let access = lookup_handle(process, handle, right)?;
    (access.object.kind == ObjectKind::Event)
        .then_some(access)
        .ok_or(ERR_BAD_HANDLE)
}

fn syscall_event_signal(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let event = match lookup_event(process, handle, RIGHT_SIGNAL) {
        Ok(access) => access.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(event_object) = get_event(event.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    event_object.signaled.fetch_add(1, Ordering::AcqRel);
    wake_waiters_of(&event_object, event);
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_event_wait(
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let process = &*thread.process;
    let handle = args[0] as u64;
    let (event, lent) = match lookup_event(process, handle, RIGHT_WAIT) {
        Ok(access) => (access.object, access.lent()),
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(event_object) = get_event(event.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    if take_signal(&event_object) {
        return DispatchOutcome::Return(SyscallReturn::ok(0));
    }
    let limit = limit(args[1], args[2]);
    if let Err(error) = thread.block(frame, PendingOp::EventWait { event }, lent, limit) {
        return DispatchOutcome::Return(SyscallReturn::error(error));
    }
    event_object.waiters.add(process.key());
    if event_object.signaled.load(Ordering::Acquire) > 0 || get_event(event.slot).is_none() {
        wake_waiters_of(&event_object, event);
    }
    thread.keep_limit(limit);
    wait_with(process, lent);
    DispatchOutcome::Block
}

/// Goes on with the operations of a ring after its program may have made room in it. The
/// ring can be shared, so they can belong to several processes.
fn retry_ring_operations(ring: ObjectKey) {
    if let Some(memory) = get_memory(ring.slot) {
        memory.waiters.wake(
            |process| process.waits_for(ring),
            |process| {
                complete_ring_operations(process, |pending| pending.object() == Some(ring));
                ring_free(ring).is_some_and(|free| free > 0)
            },
        );
    }
}

fn syscall_sleep_until(
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let limit = Some(Alarm::new(args[0] as u64, args[1] as u64));
    match thread.block(frame, PendingOp::Sleep, None, limit) {
        Ok(()) => {
            thread.keep_limit(limit);
            DispatchOutcome::Block
        }
        // This is what it was waiting for.
        Err(ERR_TIMED_OUT) => DispatchOutcome::Return(SyscallReturn::ok(0)),
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

fn syscall_ring_enter(
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let process = &*thread.process;
    let ring_handle = args[0] as u64;
    let ring = match lookup_handle(process, ring_handle, RIGHT_WRITE) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let entries = if ring.kind == ObjectKind::Memory {
        with_ring(ring, |memory| ring_entries(memory))
    } else {
        None
    };
    let Some(entries) = entries else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    // No more results than this fit into the ring at once.
    let min_complete = (args[1] as u64).min(u64::from(entries));
    retry_ring_operations(ring);
    // One pass over the ring, so that a program on another CPU that keeps
    // submitting cannot hold this one in the kernel.
    for _ in 0..entries {
        let Some(free) = ring_free(ring) else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        };
        if free == 0 {
            break;
        }
        match with_ring(ring, |memory| ring_take_submission(memory)) {
            Some(Some(submission)) => {
                submit_ring_operation(process.key(), process, ring, &submission);
            }
            Some(None) => break,
            None => return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
        }
    }
    let available = ring_available(ring).unwrap_or(0);
    let has_pending = process
        .state
        .lock()
        .ring_pending
        .values()
        .any(|pending| pending.ring == ring);
    if min_complete > u64::from(available) && has_pending {
        let limit = limit(args[2], args[3]);
        let pending = PendingOp::RingWait { ring, min_complete };
        if let Err(error) = thread.block(frame, pending, None, limit) {
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
        wait_for_object(process, ring);
        wake_ring_waiters(process);
        thread.keep_limit(limit);
        return DispatchOutcome::Block;
    }
    DispatchOutcome::Return(SyscallReturn::ok(i64::from(available)))
}

/// Starts one operation of a ring. Its result, an error included, goes into the ring.
fn submit_ring_operation(
    key: SlabKey,
    process: &ProcessObject,
    ring: ObjectKey,
    submission: &Submission,
) {
    let mut transfer = None;
    let mut lent = None;
    let mut file_action = None;
    let operation = match submission.opcode {
        RING_OP_CHANNEL_WRITE => {
            let written = ring_write(process, submission);
            let completion = Completion {
                id: submission.id,
                status: written.err().unwrap_or(0),
                length: written.unwrap_or(0) as u64,
                ..Completion::EMPTY
            };
            return post_completion(process, ring, completion);
        }
        RING_OP_CANCEL => {
            let status = cancel_ring_operation(process, ring, submission.buffer);
            let completion = Completion {
                id: submission.id,
                status: status.err().unwrap_or(0),
                ..Completion::EMPTY
            };
            return post_completion(process, ring, completion);
        }
        RING_OP_BLOCK_READ | RING_OP_BLOCK_WRITE | RING_OP_BLOCK_FLUSH => {
            match prepare_transfer(process, submission) {
                Ok((range, action)) => {
                    transfer = Some((range, action));
                    Ok(RingOperation::Transfer)
                }
                Err(error) => Err(error),
            }
        }
        RING_OP_FILE_SYSTEM_OPEN..=RING_OP_DIRECTORY_READ => {
            prepare_file_action(process, submission).map(|(action, through)| {
                file_action = Some((action, through));
                RingOperation::Transfer
            })
        }
        _ => ring_operation(process, submission).map(|(operation, through)| {
            lent = through;
            operation
        }),
    };
    let operation = operation.and_then(|operation| {
        process.state.lock().reserve_ring_operation()?;
        Ok(operation)
    });
    let operation = match operation {
        Ok(operation) => operation,
        Err(status) => {
            let completion = Completion {
                id: submission.id,
                status,
                ..Completion::EMPTY
            };
            return post_completion(process, ring, completion);
        }
    };
    let pending = add_ring_operation(process, ring, submission.id, operation, lent);
    if let RingOperation::Timer(alarm) = operation {
        alarms::set(alarm, key);
    }
    if let Some((range, action)) = transfer {
        transfers::add(Transfer {
            range,
            action,
            process: key,
            operation: pending.sequence,
        });
        return;
    }
    if let Some((action, through)) = file_action {
        files::add(Work {
            action,
            process: key,
            operation: pending.sequence,
            through,
        });
        return;
    }
    complete_ring_operations(process, |own| own.sequence == pending.sequence);
}

/// Checks everything that can be known before the disk works on it.
fn prepare_transfer(
    process: &ProcessObject,
    submission: &Submission,
) -> Result<(Range, Action), i64> {
    let (block_right, memory_right) = match submission.opcode {
        RING_OP_BLOCK_READ => (RIGHT_READ, RIGHT_WRITE),
        RING_OP_BLOCK_WRITE => (RIGHT_WRITE, RIGHT_READ),
        _ => {
            let range = find_block(process, submission.channel, RIGHT_WRITE)?;
            return Ok((range, Action::Flush));
        }
    };
    let range = find_block(process, submission.channel, block_right)?;
    let memory = find_memory(process, submission.buffer, memory_right)?;
    let block_size = u64::from(range.block_size());
    let (position, length) = (submission.reserved, submission.length);
    let offset = submission.flags as usize;
    let whole = [position, length, offset as u64]
        .iter()
        .all(|value| value.is_multiple_of(block_size));
    let fits = |offset: u64, space: u64| {
        let end = offset.checked_add(length);
        end.is_some_and(|end| end <= space)
    };
    if !whole
        || length == 0
        || !fits(position, range.len())
        || !fits(offset as u64, memory.len() as u64)
    {
        return Err(ERR_INVALID_ARGUMENT);
    }
    let place = Place {
        start: position / block_size,
        blocks: length / block_size,
        memory,
        offset,
    };
    Ok(if submission.opcode == RING_OP_BLOCK_READ {
        (range, Action::Read(place))
    } else {
        (range, Action::Write(place))
    })
}

/// The frames of a memory object, for a task of the kernel that uses them later.
fn find_memory(process: &ProcessObject, handle: u64, right: u32) -> Result<Arc<FrameSpan>, i64> {
    let object = lookup_handle(process, handle, right)?.object;
    if object.kind != ObjectKind::Memory {
        return Err(ERR_BAD_HANDLE);
    }
    let memory = get_memory(object.slot).ok_or(ERR_BAD_HANDLE)?;
    let backing = memory.backing.lock();
    if right & RIGHT_WRITE != 0 && memory.is_sealed() {
        return Err(ERR_ACCESS_DENIED);
    }
    match &*backing {
        MemoryBacking::Frames(span) => Ok(span.clone()),
        MemoryBacking::Static(_) => Err(ERR_INVALID_ARGUMENT),
    }
}

/// Finds a file or a directory, and the rights of the handle.
fn find_node(process: &ProcessObject, handle: u64, right: u32) -> Result<(Opened, u32), i64> {
    let entry = lookup_handle(process, handle, right)?;
    if entry.object.kind != ObjectKind::Node {
        return Err(ERR_BAD_HANDLE);
    }
    let node = get_node(entry.object.slot).ok_or(ERR_BAD_HANDLE)?;
    Ok((node.opened.clone(), entry.rights))
}

/// Checks everything that can be known before the disk is read. What gets opened depends on
/// the same loan as the handle that was used for it.
fn prepare_file_action(
    process: &ProcessObject,
    submission: &Submission,
) -> Result<(files::Action, Option<Through>), i64> {
    let named = lookup_handle(process, submission.channel, 0)?.named;
    Ok((file_action(process, submission)?, Through::new(named)))
}

fn file_action(process: &ProcessObject, submission: &Submission) -> Result<files::Action, i64> {
    let handle = submission.channel;
    // A new handle can do at most what the one can that it comes from.
    let new_rights = |own: u32| {
        let rights = submission.flags;
        if rights & !NODE_ALLOWED_RIGHTS != 0 {
            Err(ERR_INVALID_ARGUMENT)
        } else if rights & !own != 0 {
            Err(ERR_ACCESS_DENIED)
        } else {
            Ok(rights)
        }
    };
    let copy = |length| copy_from_process(process, submission.buffer as usize, length);
    let length = usize::try_from(submission.length).unwrap_or(usize::MAX);
    let of_kind = |opened: Opened, directory: bool| match (opened.kind(), directory) {
        (KIND_DIRECTORY, true) => Ok(opened),
        (KIND_DIRECTORY, false) => Err(ERR_INVALID_ARGUMENT),
        (_, true) => Err(ERR_NOT_DIRECTORY),
        (_, false) => Ok(opened),
    };
    let place = || {
        let memory = find_memory(process, submission.buffer, RIGHT_WRITE)?;
        let offset = submission.flags as usize;
        let end = offset.checked_add(length);
        if length == 0 || end.is_none_or(|end| end > memory.len()) {
            return Err(ERR_INVALID_ARGUMENT);
        }
        Ok(files::Place {
            memory,
            offset,
            length,
        })
    };
    Ok(match submission.opcode {
        RING_OP_FILE_SYSTEM_OPEN => {
            let range = find_block(process, handle, RIGHT_READ)?;
            let rights = new_rights(lookup_handle(process, handle, 0)?.rights)?;
            let tree = match length {
                0 => None,
                IMAGE_ROOT_SIZE => {
                    let root = ImageRoot::from_bytes(&copy(length)?);
                    let root = root.ok_or(ERR_INVALID_ARGUMENT)?;
                    let expected = Root {
                        digest: root.digest,
                        blocks: root.blocks,
                    };
                    Some((expected, root.tree))
                }
                _ => return Err(ERR_INVALID_ARGUMENT),
            };
            files::Action::OpenFileSystem {
                range,
                tree,
                rights,
            }
        }
        RING_OP_OPEN => {
            let (directory, own) = find_node(process, handle, RIGHT_READ)?;
            let directory = of_kind(directory, true)?;
            let rights = new_rights(own)?;
            if length > MAX_PATH {
                return Err(ERR_INVALID_ARGUMENT);
            }
            let charge = process.charge(length)?;
            let path = files::Path::new(copy(length)?, charge).ok_or(ERR_INVALID_ARGUMENT)?;
            files::Action::Open {
                directory,
                path,
                rights,
            }
        }
        RING_OP_FILE_READ => files::Action::Read {
            file: of_kind(find_node(process, handle, RIGHT_READ)?.0, false)?,
            position: submission.reserved,
            place: place()?,
        },
        RING_OP_FILE_LOAD => {
            let (file, rights) = find_node(process, handle, 0)?;
            if rights & (RIGHT_READ | RIGHT_EXECUTE) == 0 {
                return Err(ERR_ACCESS_DENIED);
            }
            if file.kind() != KIND_FILE {
                return Err(ERR_INVALID_ARGUMENT);
            }
            files::Action::Load { file, rights }
        }
        _ => files::Action::List {
            directory: of_kind(find_node(process, handle, RIGHT_READ)?.0, true)?,
            position: submission.reserved,
            place: place()?,
        },
    })
}

/// Checks the arguments of an operation that may have to wait.
/// Returns the lent handle that it waits with too.
fn ring_operation(
    process: &ProcessObject,
    submission: &Submission,
) -> Result<(RingOperation, Option<ObjectKey>), i64> {
    let mut lent = None;
    let mut object = |right, kind| {
        let access = lookup_handle(process, submission.channel, right)?;
        lent = access.lent();
        (access.object.kind == kind)
            .then_some(access.object)
            .ok_or(ERR_BAD_HANDLE)
    };
    let operation = match submission.opcode {
        RING_OP_CHANNEL_READ => RingOperation::Read {
            channel: object(RIGHT_READ, ObjectKind::Channel)?,
            pointer: usize::try_from(submission.buffer).unwrap_or(usize::MAX),
            length: usize::try_from(submission.length).unwrap_or(usize::MAX),
        },
        RING_OP_WAIT_UNTIL => {
            RingOperation::Timer(Alarm::new(submission.buffer, submission.length))
        }
        RING_OP_EVENT_WAIT => RingOperation::Event(object(RIGHT_WAIT, ObjectKind::Event)?),
        RING_OP_PROCESS_WAIT => {
            let thread = object(RIGHT_WAIT, ObjectKind::Thread);
            let target = thread.or_else(|_| object(RIGHT_WAIT, ObjectKind::Process))?;
            if target == ObjectKey::new(ObjectKind::Process, process.key()) {
                return Err(ERR_INVALID_ARGUMENT);
            }
            RingOperation::Exit(target)
        }
        _ => return Err(ERR_UNSUPPORTED),
    };
    Ok((operation, lent))
}

fn ring_write(process: &ProcessObject, submission: &Submission) -> Result<usize, i64> {
    let length = submission.length as usize;
    let handle_count = submission.flags as usize;
    if length > MAX_MESSAGE_BYTES || handle_count > MAX_MESSAGE_HANDLES {
        return Err(ERR_MESSAGE_TOO_LARGE);
    }
    let bytes = copy_from_process(process, submission.buffer as usize, length)?;
    let handles = copy_from_process(process, submission.reserved as usize, handle_count * 8)?;
    let handles = decode_handles(&handles).ok_or(ERR_INVALID_ARGUMENT)?;
    channel_write_internal(process, submission.channel, bytes, handles)
}

/// Ends an operation of the ring that still waits. It completes with `ERR_CANCELED`, or
/// with its result when that arrives at the same moment.
fn cancel_ring_operation(process: &ProcessObject, ring: ObjectKey, id: u64) -> Result<(), i64> {
    let sequence = {
        let mut state = process.state.lock();
        let pending = state.ring_pending.values_mut().find(|pending| {
            pending.ring == ring
                && pending.id == id
                && !pending.canceled
                && !matches!(pending.operation, RingOperation::Finished(_))
        });
        let pending = pending.ok_or(ERR_NOT_FOUND)?;
        if matches!(pending.operation, RingOperation::Transfer) {
            // The disk may use the memory until it has finished.
            return Err(ERR_UNSUPPORTED);
        }
        pending.canceled = true;
        if pending.busy {
            // The CPU that works on it sees the mark.
            return Ok(());
        }
        if let RingOperation::Timer(alarm) = pending.operation {
            alarms::cancel(alarm.id);
        }
        pending.operation = RingOperation::Finished(canceled(id));
        pending.sequence
    };
    complete_ring_operations(process, |pending| pending.sequence == sequence);
    Ok(())
}

fn syscall_kill(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let target = match lookup_handle(process, args[0] as u64, RIGHT_KILL) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    match target.kind {
        ObjectKind::Process => {
            if let Some(target_process) = get_process(target.slot) {
                end_process(&target_process, KILLED);
            }
        }
        ObjectKind::Group => {
            if let Some(group) = get_group(target.slot) {
                kill_group(group);
            }
        }
        ObjectKind::Loan => loans::kill(target.slot),
        _ => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
    }
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_group_create(process: &ProcessObject) -> DispatchOutcome {
    let group = match GroupObject::new(process.group.clone()) {
        Ok(group) => group,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(slot) = GROUPS.lock().insert(group) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = ObjectKey::new(ObjectKind::Group, slot);
    match insert_handle_for(process, object, GROUP_ALLOWED_RIGHTS, false) {
        Ok(handle) => DispatchOutcome::Return(SyscallReturn::ok(handle as i64)),
        Err(error) => {
            release_ref(object);
            DispatchOutcome::Return(SyscallReturn::error(error))
        }
    }
}

fn find_group(process: &ProcessObject, handle: u64, rights: u32) -> Result<Arc<GroupObject>, i64> {
    let object = lookup_handle(process, handle, rights)?.object;
    if object.kind != ObjectKind::Group {
        return Err(ERR_BAD_HANDLE);
    }
    get_group(object.slot).ok_or(ERR_BAD_HANDLE)
}

fn find_resource(number: usize) -> Result<Resource, i64> {
    match number as u64 {
        RESOURCE_MEMORY => Ok(Resource::Memory),
        RESOURCE_PROGRAMS => Ok(Resource::Programs),
        RESOURCE_RESERVED_TIME => Ok(Resource::ReservedTime),
        _ => Err(ERR_INVALID_ARGUMENT),
    }
}

/// Needs the right to end the group, because a limit can stop it just as well.
fn limit_group(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    let group = find_group(process, args[0] as u64, RIGHT_KILL)?;
    group.budget.set_limit(find_resource(args[1])?, args[2]);
    Ok(())
}

/// Needs the same right as a limit.
fn set_group_share(process: &ProcessObject, args: [usize; 6]) -> Result<(), i64> {
    let group = find_group(process, args[0] as u64, RIGHT_KILL)?;
    if group.share.set_weight(args[1]) {
        Ok(())
    } else {
        Err(ERR_INVALID_ARGUMENT)
    }
}

fn group_usage(process: &ProcessObject, args: [usize; 6]) -> Result<i64, i64> {
    let group = find_group(process, args[0] as u64, RIGHT_READ)?;
    if args[1] as u64 == RESOURCE_CPU_TIME {
        return Ok(i64::try_from(group.share.used().as_nanos()).unwrap_or(i64::MAX));
    }
    Ok(group.budget.used(find_resource(args[1])?) as i64)
}

fn syscall_process_wait(
    thread: &ThreadObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let process = &*thread.process;
    let handle = args[0] as u64;
    let (target, lent) = match lookup_handle(process, handle, RIGHT_WAIT) {
        Ok(access) => (access.object, access.lent()),
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let own = match target.kind {
        ObjectKind::Process => target.slot == process.key(),
        ObjectKind::Thread => target.slot == thread.key(),
        _ => true,
    };
    match end_of(target) {
        Ok(Some(code)) => return DispatchOutcome::Return(SyscallReturn::ok(code)),
        Err(error) if !own => return DispatchOutcome::Return(SyscallReturn::error(error)),
        _ => {}
    }
    if own {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let limit = limit(args[1], args[2]);
    if let Err(error) = thread.block(frame, PendingOp::ProcessWait { target }, lent, limit) {
        return DispatchOutcome::Return(SyscallReturn::error(error));
    }
    wait_for_object(process, target);
    match end_of(target) {
        Ok(None) => {}
        Ok(Some(code)) => wake_threads(process, target, code, || true),
        Err(error) => wake_threads(process, target, error, || true),
    }
    thread.keep_limit(limit);
    wait_with(process, lent);
    DispatchOutcome::Block
}

/// Starts another thread in a program. It gets registers of its own and nothing else.
fn create_thread(creator: &ThreadObject, args: [usize; 6]) -> Result<u64, i64> {
    let [entry, stack, argument, thread_pointer, ..] = args;
    let start = ThreadStart {
        entry,
        stack,
        argument,
        thread_pointer,
    };
    let process = Arc::clone(&creator.process);
    let (priority, cpus) = {
        let state = creator.state.lock();
        (state.priority, state.cpus)
    };
    let thread = add_thread(&process, start, priority)?;
    thread.state.lock().cpus = cpus;
    let object = ObjectKey::new(ObjectKind::Thread, thread.key());
    let handle = insert_handle_for(&process, object, THREAD_ALLOWED_RIGHTS, true);
    if handle.is_err() {
        remove_thread(&thread);
    } else {
        start_created_thread(&thread, stays_on_its_cpu().then(cpu::current_id));
    }
    handle
}

/// Chooses the CPUs for the calling thread. Returns what was allowed before, and all CPUs.
fn set_cpus(cpu: usize, thread: &ThreadObject, args: [usize; 6]) -> Result<SyscallReturn, i64> {
    let cpus = CpuSet(args[0] as u32);
    if cpus.0 & CpuSet::existing().0 == 0 {
        return Err(ERR_INVALID_ARGUMENT);
    }
    reserving::move_to(cpu, thread, cpus)?;
    let former = core::mem::replace(&mut thread.state.lock().cpus, cpus);
    if !cpus.contains(cpu) {
        leave_soon(cpu);
    }
    let former = i64::from(former.0);
    Ok(SyscallReturn::pair(former, u64::from(cpus::in_use().0)))
}

fn use_cpus(process: &ProcessObject, args: [usize; 6]) -> Result<SyscallReturn, i64> {
    let entry = lookup_handle(process, args[0] as u64, RIGHT_WRITE)?;
    if entry.object.kind != ObjectKind::Cpus {
        return Err(ERR_BAD_HANDLE);
    }
    let (former, now) = cpus::choose(CpuSet(args[1] as u32))?;
    Ok(SyscallReturn::pair(i64::from(former.0), u64::from(now.0)))
}

/// Has the running program choose a CPU again before it goes on.
fn leave_soon(cpu: usize) {
    if let Some(scheduler) = cpu_scheduler(cpu) {
        scheduler.give_way.store(true, Ordering::Release);
    }
}

fn cpu_info(args: [usize; 6]) -> Result<SyscallReturn, i64> {
    let [id, ..] = args;
    if id >= cpu::count() {
        return Err(ERR_NOT_FOUND);
    }
    let capacity = i64::from(cpu::capacity(id));
    Ok(SyscallReturn::pair(capacity, u64::from(cpu::cluster(id))))
}

/// Sets how urgent the calling thread is and returns what it was before.
fn set_priority(thread: &ThreadObject, args: [usize; 6]) -> Result<i64, i64> {
    let priority = share::Priority::from_number(args[0] as u64).ok_or(ERR_INVALID_ARGUMENT)?;
    thread.process.has_priorities.store(true, Ordering::Release);
    let mut state = thread.state.lock();
    let former = core::mem::replace(&mut state.priority, priority);
    if priority == share::Priority::Low {
        // It does not need a fast CPU any more.
        state.demand = Demand::new();
        state.full_slices = 0;
    }
    drop(state);
    lending::settle(&thread.process);
    Ok(former.number().cast_signed())
}

/// Adds a thread that does not run yet.
fn add_thread(
    process: &Arc<ProcessObject>,
    start: ThreadStart,
    priority: share::Priority,
) -> Result<Arc<ThreadObject>, i64> {
    let charge = process.charge(ThreadObject::COST)?;
    let thread = ThreadObject::new(Arc::clone(process), start, priority, charge);
    let thread = Arc::new(thread);
    let slot = THREADS.lock().insert(Arc::clone(&thread));
    let slot = slot.ok_or(ERR_NO_MEMORY)?;
    let key = encode_handle(slot.index, slot.generation);
    thread.key.store(key, Ordering::Relaxed);
    let added = {
        let mut threads = process.threads.lock();
        let room = threads.len() < MAX_THREADS;
        if room {
            let place = threads.partition_point(|other| other.number < thread.number);
            threads.insert(place, Arc::clone(&thread));
        }
        room
    };
    if !added {
        remove_thread(&thread);
        return Err(ERR_NO_SPACE);
    }
    Ok(thread)
}

/// Takes back a thread that has not run yet.
fn remove_thread(thread: &Arc<ThreadObject>) {
    let mut threads = thread.process.threads.lock();
    threads.retain(|other| !Arc::ptr_eq(other, thread));
    drop(threads);
    let removed = THREADS.lock().remove(thread.key());
    drop(removed);
}

fn load_user_space(
    image: &[u8],
    group: Option<&GroupObject>,
) -> Result<(AddressSpaceObject, usize, usize), i64> {
    let program = charge_group(group, Resource::Programs, 1).ok_or(ERR_NO_SPACE)?;
    let mut charge = charge_group(group, Resource::Memory, 0).ok_or(ERR_NO_MEMORY)?;
    let loaded =
        elf::load_image(image, |bytes| pay(&mut charge, bytes)).map_err(|error| match error {
            ElfError::OutOfMemory
            | ElfError::User(
                UserError::OutOfMemory | UserError::PageTable(PageTableError::OutOfMemory),
            ) => ERR_NO_MEMORY,
            ElfError::User(UserError::PageTable(_)) => ERR_NO_SPACE,
            _ => ERR_INVALID_ARGUMENT,
        })?;
    if !pay(&mut charge, loaded.space.table_frames() * PAGE_SIZE) {
        return Err(ERR_NO_MEMORY);
    }
    Ok((
        AddressSpaceObject {
            inner: SpinLock::new(AddressSpaceInner {
                space: loaded.space,
                _owned: loaded.frames,
                mapped_memories: Vec::new(),
                charge,
                _program: program,
            }),
        },
        loaded.entry,
        loaded.stack,
    ))
}

fn create_process_suspended(
    image: &[u8],
    arg: u64,
    group: Option<Arc<GroupObject>>,
    pinned: bool,
) -> Result<(ObjectKey, Arc<ProcessObject>), i64> {
    let (address_space, entry, stack) = load_user_space(image, group.as_deref())?;
    let charge = charge_group(group.as_deref(), Resource::Memory, ProcessObject::COST)
        .ok_or(ERR_NO_MEMORY)?;
    let Some(space_slot) = SPACES.lock().insert(Arc::new(address_space)) else {
        return Err(ERR_NO_MEMORY);
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
    let process = Arc::new(ProcessObject::new(pid, group, pinned, charge));
    *process.space.lock() = Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot));
    let Some(slot) = PROCESSES.lock().insert(Arc::clone(&process)) else {
        let removed = SPACES.lock().remove(space_slot);
        drop(removed);
        return Err(ERR_NO_MEMORY);
    };
    let key = encode_handle(slot.index, slot.generation);
    process.key.store(key, Ordering::Relaxed);
    let start = ThreadStart {
        entry,
        stack,
        argument: arg as usize,
        thread_pointer: 0,
    };
    if let Err(error) = add_thread(&process, start, share::Priority::Normal) {
        cleanup_process_resources(slot);
        let removed = PROCESSES.lock().remove(slot);
        drop(removed);
        return Err(error);
    }
    Ok((ObjectKey::new(ObjectKind::Process, slot), process))
}

fn create_process_from_image(
    image: &[u8],
    initial_handles: Vec<HandleEntry>,
    arg: u64,
    pinned: bool,
) -> Result<(ObjectKey, u64), i64> {
    create_process_in(None, image, initial_handles, arg, pinned)
}

/// Creates a process that knows its group but has not joined it yet.
fn create_process_in(
    group: Option<Arc<GroupObject>>,
    image: &[u8],
    initial_handles: Vec<HandleEntry>,
    arg: u64,
    pinned: bool,
) -> Result<(ObjectKey, u64), i64> {
    let (process_key, process) = create_process_suspended(image, arg, group, pinned)?;
    let slot = process_key.slot;
    {
        // Before the first one is in, because on an error all of them stay with the caller.
        let mut handles = process.handles.lock();
        let mut added = handles.reserve(initial_handles.len());
        for entry in initial_handles {
            added = added.and_then(|()| handles.insert(entry).map(|_| ()));
        }
        drop(handles);
        if let Err(error) = added {
            cleanup_process_resources(slot);
            let removed = PROCESSES.lock().remove(slot);
            drop(removed);
            return Err(error);
        }
    }
    Ok((process_key, process.pid))
}

fn start_created_process(process: &ProcessObject, placement: Option<usize>) {
    let first = process.threads.lock().first().cloned();
    if let Some(thread) = first {
        start_created_thread(&thread, placement);
    }
}

fn start_created_thread(thread: &ThreadObject, placement: Option<usize>) {
    let (needs, cpus) = {
        let state = thread.state.lock();
        (state.needs(), state.cpus)
    };
    let cpu = placement
        .filter(|id| cpus.contains(*id))
        .unwrap_or_else(|| policy::choose(needs, cpus));
    let min_capacity = policy::online_cpus()
        .into_iter()
        .map(|id| cpu::capacity(id).max(1))
        .min()
        .unwrap_or(0);
    if cpu::capacity(cpu).max(1) == min_capacity {
        SMALL_PLACEMENT_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    enqueue_on_cpu(cpu, thread);
}

fn spawn_kernel_process(
    image: &[u8],
    handles: Vec<HandleEntry>,
    arg: u64,
    with_log: bool,
) -> Result<SlabKey, i64> {
    let (space_key, _pid) = create_process_from_image(image, handles, arg, true)?;
    let key = space_key.slot;
    let Some(process) = get_process(key) else {
        return Err(ERR_BAD_HANDLE);
    };
    if with_log {
        if let Err(error) = create_log_channel(&process) {
            cleanup_process_resources(key);
            let removed = PROCESSES.lock().remove(key);
            drop(removed);
            return Err(error);
        }
    }
    start_created_process(&process, None);
    Ok(key)
}

fn create_log_channel(process: &ProcessObject) -> Result<u64, i64> {
    let Some(sink_slot) = CHANNELS
        .lock()
        .insert(Arc::new(ChannelEndpointObject::log_sink()))
    else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(user_slot) = CHANNELS
        .lock()
        .insert(Arc::new(ChannelEndpointObject::new(Charge::none())))
    else {
        let removed = CHANNELS.lock().remove(sink_slot);
        drop(removed);
        return Err(ERR_NO_MEMORY);
    };
    let sink_key = ObjectKey::new(ObjectKind::Channel, sink_slot);
    let user_key = ObjectKey::new(ObjectKind::Channel, user_slot);
    if let Some(sink) = get_channel(sink_slot) {
        *sink.peer.lock() = Some(user_key);
    }
    if let Some(user) = get_channel(user_slot) {
        *user.peer.lock() = Some(sink_key);
    }
    let rights = RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
    match insert_handle_for(process, user_key, rights, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let _ = CHANNELS.lock().remove(sink_slot);
            let _ = CHANNELS.lock().remove(user_slot);
            Err(error)
        }
    }
}

fn create_initramfs_handle(process: &ProcessObject, bytes: &'static [u8]) -> Result<u64, i64> {
    let Some(slot) = INITRAMFS.lock().insert(Arc::new(InitramfsObject {
        bytes,
        refs: AtomicU32::new(1),
    })) else {
        return Err(ERR_NO_MEMORY);
    };
    let object = ObjectKey::new(ObjectKind::Initramfs, slot);
    match insert_handle_for(process, object, INITRAMFS_ALLOWED_RIGHTS, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let removed = INITRAMFS.lock().remove(slot);
            drop(removed);
            Err(error)
        }
    }
}

/// Makes a channel with `server` at the end of the kernel. Returns the handle and the end of the
/// program.
fn create_server_channel(
    process: &ProcessObject,
    server: ChannelEndpointObject,
) -> Result<(u64, ObjectKey), i64> {
    let Some(client_slot) = CHANNELS
        .lock()
        .insert(Arc::new(ChannelEndpointObject::new(Charge::none())))
    else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(server_slot) = CHANNELS.lock().insert(Arc::new(server)) else {
        let removed = CHANNELS.lock().remove(client_slot);
        drop(removed);
        return Err(ERR_NO_MEMORY);
    };
    let client_key = ObjectKey::new(ObjectKind::Channel, client_slot);
    let server_key = ObjectKey::new(ObjectKind::Channel, server_slot);
    if let Some(client) = get_channel(client_slot) {
        *client.peer.lock() = Some(server_key);
    }
    if let Some(server) = get_channel(server_slot) {
        *server.peer.lock() = Some(client_key);
    }
    let rights = RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
    match insert_handle_for(process, client_key, rights, false) {
        Ok(handle) => Ok((handle, client_key)),
        Err(error) => {
            let _ = CHANNELS.lock().remove(client_slot);
            let _ = CHANNELS.lock().remove(server_slot);
            Err(error)
        }
    }
}

fn create_terminal_channel(process: &ProcessObject) -> Result<(), i64> {
    let (_, key) = create_server_channel(process, ChannelEndpointObject::terminal())?;
    *TERMINAL_ENDPOINT.lock() = Some(key);
    Ok(())
}

/// Gives the bytes from the serial port to whoever reads the terminal. What finds no room is
/// lost.
#[cfg_attr(feature = "selftest", allow(dead_code))]
pub fn push_typed(mut bytes: &[u8]) {
    let Some(key) = *TERMINAL_ENDPOINT.lock() else {
        return;
    };
    let Some(endpoint) = get_channel(key.slot) else {
        return;
    };
    let mut queue = endpoint.queue.lock();
    while !bytes.is_empty() {
        let last = queue.back_mut();
        let Some(message) = last.filter(|last| last.bytes.len() < MAX_MESSAGE_BYTES) else {
            if queue.len() >= MAX_CHANNEL_QUEUE {
                break;
            }
            queue.push_back(Message::from_kernel(Vec::new()));
            continue;
        };
        let room = MAX_MESSAGE_BYTES - message.bytes.len();
        let (now, later) = bytes.split_at(room.min(bytes.len()));
        message.bytes.extend_from_slice(now);
        bytes = later;
    }
    drop(queue);
    drop(endpoint);
    wake_channel_readers(key);
}

fn create_input_channel(process: &ProcessObject) -> Result<u64, i64> {
    let Some(slot) = CHANNELS
        .lock()
        .insert(Arc::new(ChannelEndpointObject::new(Charge::none())))
    else {
        return Err(ERR_NO_MEMORY);
    };
    let key = ObjectKey::new(ObjectKind::Channel, slot);
    let rights = RIGHT_READ | RIGHT_DUPLICATE | RIGHT_TRANSFER;
    let handle = match insert_handle_for(process, key, rights, false) {
        Ok(handle) => handle,
        Err(error) => {
            let removed = CHANNELS.lock().remove(slot);
            drop(removed);
            return Err(error);
        }
    };
    let previous = INPUT_ENDPOINT.lock().replace(key);
    if let Some(previous) = previous {
        release_ref(previous);
    }
    Ok(handle)
}

/// Ends what comes from people, which ends the programs that wait for it.
pub fn close_input_channel() {
    let ends = [*INPUT_ENDPOINT.lock(), *TERMINAL_ENDPOINT.lock()];
    for key in ends.into_iter().flatten() {
        if let Some(endpoint) = get_channel(key.slot) {
            endpoint.peer_closed.store(true, Ordering::Release);
        }
        wake_channel_readers(key);
    }
}

fn maybe_queue_loss(endpoint: &ChannelEndpointObject, queue: &mut VecDeque<Message>) {
    let dropped = endpoint.dropped.load(Ordering::Acquire);
    if dropped == 0 || queue.len() >= MAX_CHANNEL_QUEUE {
        return;
    }
    if endpoint
        .dropped
        .compare_exchange(dropped, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let event = crate::ipc::input::InputEvent::Lost(crate::ipc::input::Lost { dropped });
    let mut buffer = [0u8; MAX_MESSAGE_BYTES];
    match event.encode(&mut buffer) {
        Ok(length) => {
            if let Some(bytes) = buffer.get(..length) {
                queue.push_front(Message::from_kernel(bytes.to_vec()));
            } else {
                endpoint.dropped.fetch_add(dropped, Ordering::AcqRel);
            }
        }
        Err(_) => {
            endpoint.dropped.fetch_add(dropped, Ordering::AcqRel);
        }
    }
}

fn push_input_message(endpoint_key: ObjectKey, bytes: Vec<u8>) -> bool {
    let Some(endpoint) = get_channel(endpoint_key.slot) else {
        return false;
    };
    let pushed = {
        let mut queue = endpoint.queue.lock();
        if queue.len() >= MAX_CHANNEL_QUEUE {
            endpoint.dropped.fetch_add(1, Ordering::AcqRel);
            false
        } else {
            queue.push_back(Message::from_kernel(bytes));
            true
        }
    };
    drop(endpoint);
    if pushed {
        wake_channel_readers(endpoint_key);
    }
    pushed
}

pub fn inject_key_event(key: &InputKey) -> bool {
    let Some(endpoint) = *INPUT_ENDPOINT.lock() else {
        return false;
    };
    let event = crate::ipc::input::InputEvent::Key(crate::ipc::input::KeyEvent {
        code: key.code,
        state: if key.pressed {
            crate::ipc::input::KeyState::Pressed
        } else {
            crate::ipc::input::KeyState::Released
        },
        timestamp: key.timestamp,
    });
    let mut buffer = [0u8; MAX_MESSAGE_BYTES];
    let Ok(length) = event.encode(&mut buffer) else {
        return false;
    };
    let Some(bytes) = buffer.get(..length) else {
        return false;
    };
    push_input_message(endpoint, bytes.to_vec())
}

pub fn install_display(framebuffer: Framebuffer) {
    let mut state = DISPLAY.lock();
    state.framebuffer = Some(framebuffer);
    state.owner_pid = None;
    state.presents = 0;
}

pub fn release_display_owner(pid: u64) {
    let cleared = {
        let mut state = DISPLAY.lock();
        if state.owner_pid == Some(pid) {
            state.owner_pid = None;
            true
        } else {
            false
        }
    };
    if cleared {
        framework::info!("display", "owner released pid={pid}");
    }
}

fn elapsed_us(start: u64) -> u32 {
    let frequency = Timer::frequency_hz();
    if frequency == 0 {
        return 0;
    }
    let ticks = framework::arch::timer_counter().wrapping_sub(start);
    let micros = (u128::from(ticks) * 1_000_000) / u128::from(frequency);
    u32::try_from(micros).unwrap_or(u32::MAX)
}

fn present_source(
    pid: u64,
    source: SharedBytes<'_>,
    damage: DamageRect,
) -> Result<crate::ipc::display::PresentResult, crate::ipc::display::Error> {
    let start = framework::arch::timer_counter();
    let mut state = DISPLAY.lock();
    if state.framebuffer.is_none() {
        return Err(crate::ipc::display::Error::Unsupported);
    }
    match state.owner_pid {
        Some(owner) if owner != pid => return Err(crate::ipc::display::Error::AccessDenied),
        Some(_) => {}
        None => state.owner_pid = Some(pid),
    }
    let Some(framebuffer) = state.framebuffer.as_ref() else {
        return Err(crate::ipc::display::Error::Unsupported);
    };
    let info = framebuffer.info();
    framebuffer
        .present_damage(source, damage)
        .map_err(|_| crate::ipc::display::Error::InvalidArgument)?;
    state.presents = state.presents.saturating_add(1);
    let elapsed = elapsed_us(start);
    let full = damage.x == 0
        && damage.y == 0
        && damage.width == info.width
        && damage.height == info.height;
    let area = if full { "full" } else { "damage" };
    drop(state);
    framework::debug!(
        "display",
        "present area={area} width={} height={} us={elapsed} pid={pid}",
        damage.width,
        damage.height
    );
    Ok(crate::ipc::display::PresentResult {
        elapsed_us: elapsed,
    })
}

struct KernelDisplayServer<'a> {
    pid: u64,
    handles: &'a [HandleEntry],
}

impl crate::ipc::display::DisplayServer for KernelDisplayServer<'_> {
    fn get_mode(&mut self) -> Result<crate::ipc::display::Mode, crate::ipc::display::Error> {
        let state = DISPLAY.lock();
        let Some(framebuffer) = state.framebuffer.as_ref() else {
            return Err(crate::ipc::display::Error::Unsupported);
        };
        let info = framebuffer.info();
        Ok(crate::ipc::display::Mode {
            width: info.width,
            height: info.height,
            stride: info.stride,
            format: DISPLAY_FORMAT_A8R8G8B8,
            flags: 0,
        })
    }

    fn present(
        &mut self,
        buffer: crate::ipc::display::MemoryReadHandle,
        damage: crate::ipc::display::Damage,
    ) -> Result<crate::ipc::display::PresentResult, crate::ipc::display::Error> {
        let Some(entry) = self.handles.get(buffer.index as usize) else {
            return Err(crate::ipc::display::Error::BadHandle);
        };
        let Ok(memory) = loans::resolve(entry.object) else {
            return Err(crate::ipc::display::Error::BadHandle);
        };
        if memory.kind != ObjectKind::Memory || entry.rights & RIGHT_READ == 0 {
            return Err(crate::ipc::display::Error::AccessDenied);
        }
        let Some(memory) = get_memory(memory.slot) else {
            return Err(crate::ipc::display::Error::BadHandle);
        };
        let backing = memory.backing.lock();
        let MemoryBacking::Frames(span) = &*backing else {
            return Err(crate::ipc::display::Error::InvalidArgument);
        };
        present_source(
            self.pid,
            span.shared(),
            DamageRect {
                x: damage.x,
                y: damage.y,
                width: damage.width,
                height: damage.height,
            },
        )
    }
}

fn process_display_request(
    pid: u64,
    bytes: &[u8],
    handles: &[HandleEntry],
) -> Result<Vec<u8>, i64> {
    let mut server = KernelDisplayServer { pid, handles };
    let response = match crate::ipc::display::dispatch_display(&mut server, bytes, handles.len()) {
        Ok(response) => response,
        Err(_) => return Err(ERR_INVALID_ARGUMENT),
    };
    let mut output = [0u8; MAX_MESSAGE_BYTES];
    let length = match response.encode(&mut output) {
        Ok(length) => length,
        Err(_) => return Err(ERR_NO_SPACE),
    };
    output
        .get(..length)
        .map(|slice| slice.to_vec())
        .ok_or(ERR_NO_SPACE)
}

/// The group for a new process. Fails early if it has ended, while the caller still has the
/// handles that it wants to pass on.
fn spawn_group(process: &ProcessObject, handle: u64) -> Result<Option<Arc<GroupObject>>, i64> {
    let group = if handle == 0 {
        process.group.clone()
    } else {
        let entry = lookup_handle(process, handle, RIGHT_WRITE)?;
        if entry.object.kind != ObjectKind::Group {
            return Err(ERR_BAD_HANDLE);
        }
        Some(get_group(entry.object.slot).ok_or(ERR_BAD_HANDLE)?)
    };
    match group {
        Some(group) if group.members.lock().ended => Err(ERR_CANCELED),
        group => Ok(group),
    }
}

fn syscall_spawn(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let image_handle = args[0] as u64;
    let handles_ptr = args[1];
    let handle_count = args[2];
    let arg = args[3] as u64;
    if handle_count > MAX_INITIAL_HANDLES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
    }
    let group = match spawn_group(process, args[4] as u64) {
        Ok(group) => group,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let image_entry = match lookup_handle(process, image_handle, RIGHT_EXECUTE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if image_entry.object.kind != ObjectKind::Memory {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let Some(memory) = get_memory(image_entry.object.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let Some(image) = copy_memory(&memory) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let handle_ids = if handle_count == 0 {
        Vec::new()
    } else {
        let handle_bytes =
            match copy_from_process(process, handles_ptr, handle_count.saturating_mul(8)) {
                Ok(bytes) => bytes,
                Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
            };
        match decode_handles(&handle_bytes) {
            Some(ids) if ids.len() == handle_count => ids,
            _ => return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
        }
    };
    let mut initial_entries = Vec::with_capacity(handle_ids.len());
    for id in &handle_ids {
        if *id == image_handle {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
        if handle_ids
            .iter()
            .take_while(|other| *other != id)
            .any(|other| other == id)
        {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
        // The references belong to the new process, and the handles go when it is complete.
        match hold_handle(process, *id, RIGHT_TRANSFER) {
            Ok(access) => initial_entries.push(HandleEntry {
                object: access.named,
                rights: access.rights,
            }),
            Err(error) => {
                release_all(&initial_entries);
                return DispatchOutcome::Return(SyscallReturn::error(error));
            }
        }
    }
    let held = initial_entries.clone();
    let created = create_process_in(group.clone(), &image, initial_entries, arg, false);
    let (child, pid) = match created {
        Ok(child) => child,
        Err(error) => {
            release_all(&held);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    let given = {
        let mut handles = process.handles.lock();
        let ids = || handle_ids.iter().chain([&image_handle]);
        // Another thread may have closed or given away one of them.
        if ids().all(|id| handles.table.get(*id).is_some()) {
            Ok(ids()
                .filter_map(|id| handles.table.remove(*id))
                .collect::<Vec<_>>())
        } else {
            Err(ERR_BAD_HANDLE)
        }
    };
    let joined = given
        .map(|given| release_all(&given))
        .and_then(|()| group.map_or(Ok(()), |group| group.add(child.slot)));
    let process_handle = match joined
        .and_then(|()| insert_handle_for(process, child, PROCESS_DEFAULT_RIGHTS, true))
    {
        Ok(handle) => handle,
        Err(error) => {
            cleanup_process_resources(child.slot);
            let removed = PROCESSES.lock().remove(child.slot);
            drop(removed);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    if let Some(child_process) = get_process(child.slot) {
        let placement = stays_on_its_cpu().then(cpu::current_id);
        start_created_process(&child_process, placement);
    }
    DispatchOutcome::Return(SyscallReturn::pair(process_handle as i64, pid))
}

fn release_all(entries: &[HandleEntry]) {
    for entry in entries {
        release_ref(entry.object);
    }
}

fn pop_runnable(cpu: usize) -> Option<Arc<ThreadObject>> {
    let scheduler = cpu_scheduler(cpu)?;
    loop {
        let next = { scheduler.queue.lock().pop(cpu, alarms::now_ns())? };
        if let Some(thread) = claim(cpu, next) {
            return Some(thread);
        }
    }
}

/// The program that the last one has left the rest of its time slice to.
fn pop_next(cpu: usize, scheduler: &CpuScheduler) -> Option<Arc<ThreadObject>> {
    let key = scheduler.next.lock().take()?;
    if framework::arch::timer_counter() >= scheduler.slice_end.load(Ordering::Relaxed) {
        return None;
    }
    let next = { scheduler.queue.lock().take(cpu, key)? };
    claim(cpu, next)
}

/// Takes over a thread that was in the queue of this CPU, if it still wants to run here.
fn claim(cpu: usize, next: Next<SlabKey>) -> Option<Arc<ThreadObject>> {
    let thread = get_thread(next.key)?;
    let mut state = thread.state.lock();
    if state.state != ThreadState::Runnable || state.queued_on != Some(cpu) {
        return None;
    }
    state.queued_on = None;
    state.last_cpu = cpu;
    state.clock.reserve = next.reserve;
    drop(state);
    Some(thread)
}

/// Runs the most urgent work of this CPU for at most one time slice. Returns false
/// when there is none.
fn run_next(cpu: usize) -> bool {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return false;
    };
    // Whoever is waiting takes part in the choice below.
    scheduler.give_way.store(false, Ordering::Release);
    if tasks::runnable(cpu, Priority::Urgent) {
        tasks::run(cpu, Priority::Urgent);
        return true;
    }
    let reserved = { scheduler.queue.lock().has_reserved(alarms::now_ns()) };
    if let Some(next) = pop_next(cpu, scheduler).filter(|_| !reserved) {
        run_thread(cpu, &next, true);
        return true;
    }
    let tasks_first = !reserved && scheduler.tasks_first.fetch_xor(true, Ordering::Relaxed);
    if tasks_first && run_normal_tasks(cpu, scheduler) {
        return true;
    }
    if let Some(next) = pop_runnable(cpu) {
        run_thread(cpu, &next, false);
        return true;
    }
    run_normal_tasks(cpu, scheduler)
}

fn run_normal_tasks(cpu: usize, scheduler: &CpuScheduler) -> bool {
    if !tasks::runnable(cpu, Priority::Normal) {
        return false;
    }
    start_slice(cpu, scheduler, None, false);
    tasks::run(cpu, Priority::Normal);
    timer::set_tick_deadline(cpu, None);
    true
}

/// Whether programs may use a CPU, or whether it is about to be switched off.
pub fn is_wanted(cpu: usize) -> bool {
    cpus::is_chosen(cpu)
}

/// Whether the work of this CPU should give way to an urgent task or to the next in line.
pub fn must_reschedule(cpu: usize) -> bool {
    framework::task::ready(cpu, Priority::Urgent) || slice_expired(cpu) || gives_way(cpu)
}

/// Whether a more urgent program waits for this CPU.
fn gives_way(cpu: usize) -> bool {
    cpu_scheduler(cpu).is_some_and(|scheduler| scheduler.give_way.load(Ordering::Acquire))
}

/// Whether the running work has used up its time slice.
fn slice_expired(cpu: usize) -> bool {
    cpu_scheduler(cpu).is_some_and(|scheduler| scheduler.preempt.load(Ordering::Acquire))
}

/// The time slice of a program with the reserve `own` ends when it has used that up. If it
/// `continues` the one of another program, it ends when that would have ended.
fn start_slice(cpu: usize, scheduler: &CpuScheduler, own: Option<Reserve>, continues: bool) {
    scheduler.idle.store(false, Ordering::Release);
    scheduler.preempt.store(false, Ordering::Release);
    let frequency = Timer::frequency_hz();
    if frequency > 0 {
        let now = alarms::now_ns();
        let own = own.map(|reserve| reserve.until_change(now));
        let change = { scheduler.queue.lock().until_change(now) };
        let until = own.into_iter().chain(change).min().unwrap_or(u64::MAX);
        let slice = Duration::from_millis(policy::SLICE_MS)
            .min(Duration::from_nanos(until.max(policy::MIN_SLICE_NS)));
        let ticks = timer::duration_to_ticks(frequency, slice).max(1);
        let mut deadline = framework::arch::timer_counter().saturating_add(ticks);
        if continues {
            deadline = deadline.min(scheduler.slice_end.load(Ordering::Relaxed));
        }
        scheduler.slice_end.store(deadline, Ordering::Relaxed);
        timer::set_tick_deadline(cpu, Some(deadline));
    }
    #[cfg(feature = "selftest")]
    if LONG_START.load(Ordering::Relaxed) == cpu {
        LONG_START.store(usize::MAX, Ordering::Relaxed);
        Timer::busy_wait(Duration::from_millis(2 * policy::SLICE_MS));
    }
}

/// The next time slice on this CPU ends before its work has started. A test sets it. A
/// host that stops a virtual CPU at the wrong moment has the same effect.
pub static LONG_START: AtomicUsize = AtomicUsize::new(usize::MAX);

fn run_thread(cpu: usize, thread: &Arc<ThreadObject>, continues: bool) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let process = &*thread.process;
    let reserve = {
        let state = thread.state.lock();
        state.clock.reserve
    };
    *scheduler.current.lock() = Some(Arc::clone(thread));
    start_slice(cpu, scheduler, reserve, continues);
    // An interrupt from here on is taken in the program, which then gives up the CPU. One
    // that came before would be noticed only at the next interrupt, and when it was the
    // end of the time slice, there would be none.
    let _ = framework::arch::disable_interrupts();
    let leave = || {
        framework::arch::enable_interrupts();
        timer::set_tick_deadline(cpu, None);
        let _ = scheduler.current.lock().take();
    };
    let root = process_root(process).filter(|_| !process.is_ending());
    let Some(root) = root else {
        leave();
        finish_thread(thread);
        return;
    };
    if must_reschedule(cpu) || !cpus::is_chosen(cpu) {
        leave();
        enqueue_on_cpu(cpu, thread);
        return;
    }
    let Some(frame) = thread.state.lock().saved_frame.take() else {
        leave();
        return;
    };
    #[cfg(feature = "selftest")]
    note_cpu(cpu, thread);
    scheduler.program.store(process.pid, Ordering::Relaxed);
    let now = framework::arch::timer_counter();
    scheduler.since.store(now, Ordering::Relaxed);
    let _ = user::enter_user(root, &frame);
    count_time(cpu, thread);
    scheduler.program.store(0, Ordering::Relaxed);
    #[cfg(feature = "selftest")]
    if let Some(cpus) =
        PROTECTION_CHECKS.get(usize::from(framework::mm::kernel::cpu_protections_active()))
    {
        cpus.fetch_or(1 << cpu, Ordering::AcqRel);
    }
    timer::set_tick_deadline(cpu, None);
    let _ = scheduler.current.lock().take();
    if thread.state.lock().leaving {
        finish_thread(thread);
    }
}

/// Sleeps until the next interrupt unless work arrived since the caller read
/// `epoch`. Interrupts stay masked from the check to the wait, so one that
/// arrives in between ends the wait instead of being lost.
fn idle_cpu(cpu: usize, epoch: u64, deadline: Option<u64>) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let _ = framework::arch::disable_interrupts();
    timer::set_tick_deadline(cpu, deadline);
    scheduler.idle.store(true, Ordering::Release);
    sleep_wake_fence();
    let tasks_waiting =
        tasks::runnable(cpu, Priority::Urgent) || tasks::runnable(cpu, Priority::Normal);
    if !tasks_waiting && scheduler.queue.lock().is_empty() && wake_epoch() == epoch {
        if deadline.is_none() && !Timer::cpu_programmed(cpu) {
            TICKLESS_IDLE_COUNT.fetch_add(1, Ordering::AcqRel);
        }
        framework::arch::wait_for_interrupt();
    }
    scheduler.idle.store(false, Ordering::Release);
    framework::arch::enable_interrupts();
}

fn wait_for_process_key(cpu: usize, key: SlabKey) -> bool {
    loop {
        let epoch = wake_epoch();
        if let Some(process) = get_process(key) {
            if process.end().is_some() {
                flush_log_pending();
                return true;
            }
        } else {
            return false;
        }
        if run_next(cpu) {
            continue;
        }
        cleanup_dead_processes();
        flush_log_pending();
        if let Some(process) = get_process(key) {
            if process.end().is_some() {
                flush_log_pending();
                return true;
            }
        }
        idle_cpu(cpu, epoch, None);
    }
}

/// Runs this CPU like any other until `done` returns true or `limit` has passed.
pub fn run_until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let cpu = cpu::current_id();
    let frequency = Timer::frequency_hz();
    let start = framework::arch::timer_counter();
    let limit = timer::duration_to_ticks(frequency, limit);
    let poll = timer::duration_to_ticks(frequency, Duration::from_millis(1));
    loop {
        let epoch = wake_epoch();
        if done() {
            return true;
        }
        let now = framework::arch::timer_counter();
        if now.wrapping_sub(start) > limit {
            return false;
        }
        if !run_next(cpu) {
            idle_cpu(cpu, epoch, Some(now.saturating_add(poll)));
        }
    }
}

fn run_on(cpu: usize) -> ! {
    loop {
        let epoch = wake_epoch();
        if !cpus::is_chosen(cpu) {
            if let Some(scheduler) = cpu_scheduler(cpu) {
                cpus::leave(cpu, scheduler);
                continue;
            }
        }
        if run_next(cpu) {
            continue;
        }
        cleanup_dead_processes();
        if BACKGROUND_BUSY.load(Ordering::Acquire)
            && BACKGROUND_BUSY_TARGET
                .get(cpu)
                .is_some_and(|target| target.load(Ordering::Acquire))
        {
            let _ = cpu_scheduler(cpu).map(|scheduler| {
                scheduler.idle.store(false, Ordering::Release);
            });
            BACKGROUND_BUSY_CPUS.fetch_add(1, Ordering::AcqRel);
            let mut accumulator = (cpu as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            while BACKGROUND_BUSY.load(Ordering::Acquire) {
                for _ in 0..4096 {
                    accumulator = accumulator
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1);
                }
                core::hint::black_box(accumulator);
                if tasks::runnable(cpu, Priority::Urgent)
                    || !cpu_scheduler(cpu)
                        .is_some_and(|scheduler| scheduler.queue.lock().is_empty())
                {
                    break;
                }
            }
            BACKGROUND_BUSY_CPUS.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        idle_cpu(cpu, epoch, None);
    }
}

/// Runs every time that a CPU other than the first one is switched on.
pub fn secondary_loop(cpu: usize) -> ! {
    if !tasks::has_threads(cpu) {
        start_tasks();
    }
    cpus::arrived(cpu);
    run_on(cpu)
}

/// What the first CPU does after init has ended. Programs that init has started go on, and
/// so do the interrupts that come to this CPU.
#[cfg(not(any(feature = "galaxy-a30s", feature = "auto-reboot")))]
pub fn run_programs() -> ! {
    run_on(cpu::current_id())
}

/// Creates the task threads of this CPU. Without them the CPU still runs programs.
pub fn start_tasks() {
    if !tasks::init_cpu() {
        framework::error!("tasks", "no memory for the kernel threads");
    }
    let cpu = cpu::current_id();
    if framework::task::spawn(cpu, Priority::Urgent, alarms::serve()).is_err() {
        framework::error!("tasks", "programs have no timers on cpu {cpu}");
    }
    if cpu == cpu::boot() && framework::task::spawn(cpu, Priority::Normal, cpus::serve()).is_err() {
        framework::error!("tasks", "a CPU that is switched off stays off");
    }
    // Nothing is lost without them but the report about a CPU that is stuck.
    let _ = framework::task::spawn(cpu, Priority::Urgent, stuck::answer(cpu));
    #[cfg(not(feature = "selftest"))]
    if cpu < 2 {
        timer::watch();
    }
}

pub fn set_background_busy(busy: bool) -> usize {
    BACKGROUND_BUSY.store(busy, Ordering::Release);
    if busy {
        let mut targeted = 0usize;
        WAKE_EPOCH.fetch_add(1, Ordering::SeqCst);
        for id in 0..cpu::count().min(MAX_CPUS) {
            let selected = id != cpu::current_id()
                && cpu::is_online(id)
                && targeted < MAX_BACKGROUND_BUSY_CPUS;
            if let Some(target) = BACKGROUND_BUSY_TARGET.get(id) {
                target.store(selected, Ordering::Release);
            }
            if selected {
                targeted = targeted.saturating_add(1);
                let _ = framework::ipi::send(id);
            }
        }
        let deadline = framework::arch::timer_counter().saturating_add(timer::duration_to_ticks(
            Timer::frequency_hz(),
            Duration::from_millis(100),
        ));
        while BACKGROUND_BUSY_CPUS.load(Ordering::Acquire) < targeted {
            if framework::arch::timer_counter() >= deadline {
                break;
            }
            core::hint::spin_loop();
        }
        BACKGROUND_BUSY_CPUS.load(Ordering::Acquire)
    } else {
        while BACKGROUND_BUSY_CPUS.load(Ordering::Acquire) > 0 {
            core::hint::spin_loop();
        }
        for target in &BACKGROUND_BUSY_TARGET {
            target.store(false, Ordering::Release);
        }
        0
    }
}

pub fn on_tick(cpu: usize) {
    if let Some(scheduler) = cpu_scheduler(cpu) {
        scheduler.preempt.store(true, Ordering::Release);
    }
}

pub fn init_trap_handler() {
    trap::set_user_trap_handler(user_trap_handler);
    timer::set_tick_hook(on_tick);
    framework::ipi::set_handler(handle_ipi);
}

pub fn warm_up() {
    // More than any test runs at the same time.
    const PROGRAMS: usize = 128;
    const THREADS_IN_USE: usize = 512;
    const CHANNELS_IN_USE: usize = 3200;
    const OTHER_OBJECTS: usize = 1024;
    for id in 0..cpu::count().min(MAX_CPUS) {
        if let Some(scheduler) = cpu_scheduler(id) {
            scheduler.queue.lock().reserve(THREADS_IN_USE);
        }
    }
    let process_keys = (0..PROGRAMS)
        .filter_map(|_| {
            PROCESSES
                .lock()
                .insert(Arc::new(ProcessObject::new(0, None, false, Charge::none())))
        })
        .collect::<Vec<_>>();
    let nobody = Arc::new(ProcessObject::new(0, None, false, Charge::none()));
    let thread_keys = (0..THREADS_IN_USE)
        .filter_map(|_| {
            let thread = ThreadObject::new(
                Arc::clone(&nobody),
                ThreadStart::default(),
                share::Priority::Normal,
                Charge::none(),
            );
            THREADS.lock().insert(Arc::new(thread))
        })
        .collect::<Vec<_>>();
    let space_keys = (0..PROGRAMS)
        .filter_map(|_| {
            let space = UserSpace::new().ok()?;
            SPACES.lock().insert(Arc::new(AddressSpaceObject {
                inner: SpinLock::new(AddressSpaceInner {
                    space,
                    _owned: Vec::new(),
                    mapped_memories: Vec::new(),
                    charge: Charge::none(),
                    _program: Charge::none(),
                }),
            }))
        })
        .collect::<Vec<_>>();
    let memory_keys = (0..OTHER_OBJECTS)
        .filter_map(|_| {
            MEMORIES.lock().insert(Arc::new(MemoryObject::new(
                MemoryBacking::Static(&[]),
                Charge::none(),
            )))
        })
        .collect::<Vec<_>>();
    let channel_keys = (0..CHANNELS_IN_USE)
        .filter_map(|_| {
            CHANNELS
                .lock()
                .insert(Arc::new(ChannelEndpointObject::new(Charge::none())))
        })
        .collect::<Vec<_>>();
    let event_keys = (0..OTHER_OBJECTS)
        .filter_map(|_| {
            EVENTS
                .lock()
                .insert(Arc::new(EventObject::new(Charge::none())))
        })
        .collect::<Vec<_>>();
    loans::warm_up(OTHER_OBJECTS);
    watches::warm_up(PROGRAMS);
    addresses::warm_up(32);
    let initramfs_keys = (0..4)
        .filter_map(|_| {
            INITRAMFS.lock().insert(Arc::new(InitramfsObject {
                bytes: &[],
                refs: AtomicU32::new(1),
            }))
        })
        .collect::<Vec<_>>();
    let group_keys = (0..OTHER_OBJECTS)
        .filter_map(|_| GROUPS.lock().insert(GroupObject::new(None).ok()?))
        .collect::<Vec<_>>();
    let block_keys = (0..4)
        .filter_map(|_| {
            let (_, partition) = disks::partition(0)?;
            BLOCKS.lock().insert(Arc::new(BlockObject {
                through: None,
                range: partition.range,
                refs: AtomicU32::new(1),
                _charge: Charge::none(),
            }))
        })
        .collect::<Vec<_>>();
    for key in process_keys {
        let removed = PROCESSES.lock().remove(key);
        drop(removed);
    }
    for key in thread_keys {
        let removed = THREADS.lock().remove(key);
        drop(removed);
    }
    for key in space_keys {
        let removed = SPACES.lock().remove(key);
        drop(removed);
    }
    for key in memory_keys {
        let removed = MEMORIES.lock().remove(key);
        drop(removed);
    }
    for key in channel_keys {
        let _ = CHANNELS.lock().remove(key);
    }
    for key in event_keys {
        let _ = EVENTS.lock().remove(key);
    }
    for key in initramfs_keys {
        let _ = INITRAMFS.lock().remove(key);
    }
    for key in group_keys {
        let removed = GROUPS.lock().remove(key);
        drop(removed);
    }
    for key in block_keys {
        let removed = BLOCKS.lock().remove(key);
        drop(removed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitLoadError {
    Missing,
    Archive(initramfs::InitramfsError),
    Elf(ElfError),
    Process(i64),
}

impl fmt::Display for InitLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("no init found"),
            Self::Archive(error) => write!(f, "malformed initramfs: {error}"),
            Self::Elf(error) => write!(f, "invalid init ELF: {error}"),
            Self::Process(code) => write!(f, "process setup failed: {code}"),
        }
    }
}

fn init_image_from_archive(bytes: &'static [u8]) -> Result<&'static [u8], InitLoadError> {
    let archive = initramfs::parse(bytes).map_err(InitLoadError::Archive)?;
    archive
        .lookup("/init")
        .map(|entry| entry.data)
        .ok_or(InitLoadError::Missing)
}

fn start_init_image(
    image: &'static [u8],
    archive_bytes: &'static [u8],
    arg: u64,
) -> Result<SlabKey, InitLoadError> {
    let (process_key, process) =
        create_process_suspended(image, arg, None, true).map_err(InitLoadError::Process)?;
    let slot = process_key.slot;
    let setup = (|| -> Result<(), i64> {
        create_log_channel(&process)?;
        create_initramfs_handle(&process, archive_bytes)?;
        create_server_channel(&process, ChannelEndpointObject::display_server())?;
        create_input_channel(&process)?;
        insert_handle_for(&process, DISKS, BLOCK_ALLOWED_RIGHTS, false)?;
        insert_handle_for(&process, ALL_CPUS, CPUS_ALLOWED_RIGHTS, false)?;
        if crate::terminal::is_listening() {
            create_terminal_channel(&process)?;
        }
        Ok(())
    })();
    if let Err(error) = setup {
        cleanup_process_resources(slot);
        let removed = PROCESSES.lock().remove(slot);
        drop(removed);
        return Err(InitLoadError::Process(error));
    }
    start_created_process(&process, None);
    Ok(slot)
}

fn start_init_bytes(bytes: &'static [u8], arg: u64) -> Result<SlabKey, InitLoadError> {
    let image = init_image_from_bytes(bytes)?;
    start_init_image(image, bytes, arg)
}

#[cfg_attr(feature = "selftest", allow(dead_code))]
pub fn start_init_from_boot(
    context: &boot::BootContext,
    arg: u64,
) -> Result<SlabKey, InitLoadError> {
    let bytes = boot::initramfs_bytes(context).ok_or(InitLoadError::Missing)?;
    start_init_bytes(bytes, arg)
}

pub fn start_init_embedded(arg: u64) -> Result<SlabKey, InitLoadError> {
    start_init_bytes(crate::user_images::INITRAMFS_IMAGE, arg)
}

pub fn init_image_from_bytes(bytes: &'static [u8]) -> Result<&'static [u8], InitLoadError> {
    let image = init_image_from_archive(bytes)?;
    load_init_elf(image).map_err(InitLoadError::Elf)?;
    Ok(image)
}

pub fn load_init_elf(image: &[u8]) -> Result<(), ElfError> {
    crate::elf::load_image(image, |_| true).map(|_| ())
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

pub fn run_init_scenario(init_image: &'static [u8], _child_image: &'static [u8]) -> bool {
    let init_key = match start_init_image(init_image, crate::user_images::INITRAMFS_IMAGE, 7) {
        Ok(key) => key,
        Err(_) => return false,
    };
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, init_key);
    let result = get_process(init_key).is_some_and(|process| ended_well(&process));
    reap_pinned();
    result
}

pub fn serve_init(
    cpu: usize,
    init_key: SlabKey,
    deadline: u64,
    mut poll_key: impl FnMut() -> Option<InputKey>,
    mut pet: impl FnMut(),
) -> bool {
    let frequency = Timer::frequency_hz();
    let poll_ticks = if frequency > 0 {
        framework::timer::duration_to_ticks(frequency, Duration::from_millis(10)).max(1)
    } else {
        500_000
    };
    let mut next_poll = framework::arch::timer_counter();
    let mut closing = false;
    loop {
        let epoch = wake_epoch();
        let dead = get_process(init_key).is_none_or(|process| process.end().is_some());
        if dead {
            break;
        }
        if run_next(cpu) {
            flush_log_pending();
            continue;
        }
        cleanup_dead_processes();
        flush_log_pending();
        if get_process(init_key).is_none_or(|process| process.end().is_some()) {
            break;
        }
        let now = framework::arch::timer_counter();
        if now >= next_poll {
            if !closing {
                if let Some(key) = poll_key() {
                    let _ = inject_key_event(&key);
                }
            }
            pet();
            next_poll = now.saturating_add(poll_ticks);
        }
        if !closing && now >= deadline {
            close_input_channel();
            closing = true;
        }
        let next_deadline = if closing {
            now.saturating_add(poll_ticks)
        } else {
            deadline.min(now.saturating_add(poll_ticks))
        }
        .min(next_poll);
        idle_cpu(cpu, epoch, Some(next_deadline));
    }
    flush_log_pending();
    let ok = get_process(init_key).is_some_and(|process| ended_well(&process));
    reap_pinned();
    ok
}

pub fn run_init_restart_scenario() -> bool {
    let init_key = match start_init_embedded(1) {
        Ok(key) => key,
        Err(_) => return false,
    };
    let boot = cpu::current_id();
    let frequency = Timer::frequency_hz();
    let ticks = if frequency > 0 {
        framework::timer::duration_to_ticks(frequency, Duration::from_millis(1000)).max(1)
    } else {
        16_000_000
    };
    let deadline = framework::arch::timer_counter().saturating_add(ticks);
    let ok = serve_init(boot, init_key, deadline, || None, || {});
    let log = framework::console::early_log();
    ok && contains_bytes(log, b"shell: crash test")
        && contains_bytes(log, b"init: shell restart")
        && contains_bytes(log, b"display: owner released")
}

pub struct DisplaySelftest {
    pub full_us: u32,
    pub damage_us: u32,
    pub rejected: bool,
    pub reclaimed: bool,
    pub pass: bool,
}

pub fn selftest_display() -> DisplaySelftest {
    let mut result = DisplaySelftest {
        full_us: 0,
        damage_us: 0,
        rejected: false,
        reclaimed: false,
        pass: false,
    };
    let Some(info) = DISPLAY
        .lock()
        .framebuffer
        .as_ref()
        .map(|framebuffer| framebuffer.info())
    else {
        return result;
    };
    let stride = info.stride as usize;
    let height = info.height as usize;
    let Some(size) = stride.checked_mul(height) else {
        return result;
    };
    let pages = size.div_ceil(PAGE_SIZE);
    let Some(mut span) = FrameSpan::allocate(pages) else {
        return result;
    };
    if let Some(byte) = span.as_mut_slice().get_mut(0) {
        *byte = 0x11;
    }
    release_display_owner(100);
    release_display_owner(101);
    let full_damage = DamageRect {
        x: 0,
        y: 0,
        width: info.width,
        height: info.height,
    };
    let full = present_source(100, span.shared(), full_damage);
    let rejected = matches!(
        present_source(101, span.shared(), full_damage),
        Err(crate::ipc::display::Error::AccessDenied)
    );
    release_display_owner(100);
    let small_damage = DamageRect {
        x: 0,
        y: 0,
        width: info.width.min(32),
        height: info.height.min(32),
    };
    let damage = present_source(101, span.shared(), small_damage);
    release_display_owner(101);
    result.rejected = rejected;
    let full_ok = full.is_ok();
    let damage_ok = damage.is_ok();
    if let Ok(present) = full {
        result.full_us = present.elapsed_us;
    }
    if let Ok(present) = damage {
        result.damage_us = present.elapsed_us;
    }
    result.reclaimed = rejected && damage_ok;
    result.pass = rejected && full_ok && damage_ok && result.full_us > 0 && result.damage_us > 0;
    result
}

pub struct InputSelftest {
    pub dropped: u32,
    pub keys: u32,
    pub lost_events: u32,
    pub scope: bool,
    pub pass: bool,
}

fn make_input_endpoint() -> Option<(SlabKey, ObjectKey)> {
    let slot = CHANNELS
        .lock()
        .insert(Arc::new(ChannelEndpointObject::new(Charge::none())))?;
    Some((slot, ObjectKey::new(ObjectKind::Channel, slot)))
}

pub fn selftest_input_queue() -> InputSelftest {
    let mut result = InputSelftest {
        dropped: 0,
        keys: 0,
        lost_events: 0,
        scope: false,
        pass: false,
    };
    let Some((slot, endpoint_key)) = make_input_endpoint() else {
        return result;
    };
    for index in 0..10u32 {
        let event = crate::ipc::input::InputEvent::Key(crate::ipc::input::KeyEvent {
            code: 1,
            state: crate::ipc::input::KeyState::Pressed,
            timestamp: u64::from(index),
        });
        let mut buffer = [0u8; MAX_MESSAGE_BYTES];
        if let Ok(length) = event.encode(&mut buffer) {
            if let Some(bytes) = buffer.get(..length) {
                let _ = push_input_message(endpoint_key, bytes.to_vec());
            }
        }
    }
    if let Some(endpoint) = get_channel(slot) {
        for _ in 0..32 {
            let message = {
                let mut queue = endpoint.queue.lock();
                let message = queue.pop_front();
                if message.is_some() {
                    maybe_queue_loss(&endpoint, &mut queue);
                }
                message
            };
            let Some(message) = message else {
                break;
            };
            match crate::ipc::input::InputEvent::decode(&message.bytes) {
                Ok(crate::ipc::input::InputEvent::Key(_)) => result.keys += 1,
                Ok(crate::ipc::input::InputEvent::Lost(lost)) => {
                    result.lost_events += 1;
                    result.dropped = result.dropped.saturating_add(lost.dropped);
                }
                Err(_) => {}
            }
        }
    }
    let removed = CHANNELS.lock().remove(slot);
    drop(removed);
    let fake = ProcessObject::new(0, None, false, Charge::none());
    let handle = initial_handle(0);
    result.scope = matches!(lookup_handle(&fake, handle, 0), Err(ERR_BAD_HANDLE));
    result.pass =
        result.keys == 8 && result.lost_events == 1 && result.dropped == 2 && result.scope;
    result
}

pub struct InitLoaderSelftest {
    pub missing: bool,
    pub malformed: bool,
    pub write_execute: bool,
    pub pass: bool,
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    if let Some(slot) = bytes.get_mut(offset..offset.saturating_add(2)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    if let Some(slot) = bytes.get_mut(offset..offset.saturating_add(4)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    if let Some(slot) = bytes.get_mut(offset..offset.saturating_add(8)) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(target_arch = "aarch64")]
const TEST_ELF_MACHINE: u16 = 183;
#[cfg(target_arch = "riscv64")]
const TEST_ELF_MACHINE: u16 = 243;

fn test_elf(write_execute: bool) -> Vec<u8> {
    let mut elf = alloc::vec![0u8; 64 + 56];
    if let Some(header) = elf.get_mut(..64) {
        if let Some(ident) = header.get_mut(..7) {
            ident.copy_from_slice(b"\x7fELF\x02\x01\x01");
        }
    }
    put_u16(&mut elf, 16, 2);
    put_u16(&mut elf, 18, TEST_ELF_MACHINE);
    put_u32(&mut elf, 20, 1);
    put_u64(&mut elf, 24, 0x10000);
    put_u64(&mut elf, 32, 64);
    put_u16(&mut elf, 52, 64);
    put_u16(&mut elf, 54, 56);
    put_u16(&mut elf, 56, 1);
    put_u32(&mut elf, 64, 1);
    put_u32(&mut elf, 64 + 4, if write_execute { 7 } else { 5 });
    put_u64(&mut elf, 64 + 8, 0);
    put_u64(&mut elf, 64 + 16, 0x10000);
    put_u64(&mut elf, 64 + 24, 0x10000);
    put_u64(&mut elf, 64 + 32, 0);
    put_u64(&mut elf, 64 + 40, 0x1000);
    put_u64(&mut elf, 64 + 48, 0x1000);
    elf
}

fn append_test_cpio(out: &mut Vec<u8>, name: &str, data: &[u8], inode: u32) {
    out.extend_from_slice(b"070701");
    for value in [
        inode,
        0o100755,
        0,
        0,
        1,
        0,
        u32::try_from(data.len()).unwrap_or(0),
        0,
        0,
        0,
        0,
        u32::try_from(name.len().saturating_add(1)).unwrap_or(0),
        0,
    ] {
        let text = format!("{value:08x}");
        out.extend_from_slice(text.as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

pub fn selftest_init_loader() -> InitLoaderSelftest {
    let mut archive = Vec::new();
    append_test_cpio(&mut archive, "shell", b"shell", 1);
    append_test_cpio(&mut archive, "TRAILER!!!", &[], 2);
    let missing = initramfs::parse(&archive).is_ok_and(|archive| archive.lookup("/init").is_none());

    let mut truncated = archive.clone();
    truncated.truncate(10);
    let malformed = initramfs::parse(&truncated).is_err();

    let mut bad_init = Vec::new();
    append_test_cpio(&mut bad_init, "init", b"not an elf", 1);
    append_test_cpio(&mut bad_init, "TRAILER!!!", &[], 2);
    let malformed_elf = initramfs::parse(&bad_init)
        .ok()
        .and_then(|archive| archive.lookup("/init").map(|entry| entry.data))
        .is_some_and(|data| {
            matches!(
                elf::load_image(data, |_| true),
                Err(ElfError::InvalidHeader)
            )
        });

    let wx_elf = test_elf(true);
    let write_execute = matches!(
        elf::load_image(&wx_elf, |_| true),
        Err(ElfError::WriteExecuteSegment)
    );
    InitLoaderSelftest {
        missing,
        malformed: malformed && malformed_elf,
        write_execute,
        pass: missing && malformed && malformed_elf && write_execute,
    }
}

pub struct UnmapReport {
    pub online: usize,
    pub acks: u64,
    pub shootdowns: u64,
    pub pass: bool,
}

pub fn run_unmap_shared_scenario(child_image: &'static [u8]) -> UnmapReport {
    let mut report = UnmapReport {
        online: policy::online_cpus().len(),
        acks: 0,
        shootdowns: 0,
        pass: false,
    };
    let Some(span) = FrameSpan::allocate(1) else {
        return report;
    };
    let memory = MemoryObject::new(MemoryBacking::Frames(Arc::new(span)), Charge::none());
    memory.refs.store(2, Ordering::Relaxed);
    let Some(slot) = MEMORIES.lock().insert(Arc::new(memory)) else {
        return report;
    };
    let object = ObjectKey::new(ObjectKind::Memory, slot);
    let entry = HandleEntry {
        object,
        rights: RIGHT_READ | RIGHT_WRITE | RIGHT_MAP,
    };
    let before = tlb_shootdown_stats();
    let online = policy::online_cpus();
    let cpu_a = online.first().copied().unwrap_or(cpu::current_id());
    let cpu_b = online.get(1).copied().unwrap_or(cpu_a);
    let first = create_process_from_image(child_image, alloc::vec![entry], 6, true);
    let second = create_process_from_image(child_image, alloc::vec![entry], 7, true);
    let inserted = usize::from(first.is_ok()) + usize::from(second.is_ok());
    let (key_a, key_b) = match (first, second) {
        (Ok((first, _)), Ok((second, _))) => (first.slot, second.slot),
        (first, second) => {
            for key in [
                first.ok().map(|(key, _)| key.slot),
                second.ok().map(|(key, _)| key.slot),
            ]
            .into_iter()
            .flatten()
            {
                cleanup_process_resources(key);
                let removed = PROCESSES.lock().remove(key);
                drop(removed);
            }
            for _ in inserted..2 {
                release_ref(object);
            }
            return report;
        }
    };
    if let Some(process) = get_process(key_a) {
        start_created_process(&process, Some(cpu_a));
    }
    if let Some(process) = get_process(key_b) {
        start_created_process(&process, Some(cpu_b));
    }
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, key_a);
    let _ = wait_for_process_key(boot, key_b);
    let first_ok = get_process(key_a).is_some_and(|process| ended_well(&process));
    let second_ok = get_process(key_b).is_some_and(|process| ended_well(&process));
    reap_pinned();
    let after = tlb_shootdown_stats();
    report.acks = after.1;
    report.shootdowns = after.0;
    report.pass = first_ok && second_ok && after.0 > before.0 && after.1 == report.online as u64;
    report
}

/// Bounces messages between two CPUs, where a wake that races with a blocking
/// read would leave both processes asleep.
pub fn run_ping_scenario(child_image: &'static [u8]) -> bool {
    let online = policy::online_cpus();
    let cpu_a = online.first().copied().unwrap_or(cpu::current_id());
    let cpu_b = online.get(1).copied().unwrap_or(cpu_a);
    time_ping(child_image, cpu_a, cpu_b).is_some()
}

/// Runs two programs that send each other messages and returns how long it took.
/// Returns `None` when a program failed.
pub fn time_ping(child_image: &'static [u8], cpu_a: usize, cpu_b: usize) -> Option<u64> {
    time_pair(child_image, [(8, cpu_a), (9, cpu_b)])
}

/// The same with one call for a message and the answer to it.
pub fn time_calls(child_image: &'static [u8], cpu_a: usize, cpu_b: usize) -> Option<u64> {
    time_pair(child_image, [(119, cpu_a), (120, cpu_b)])
}

/// Runs a program that exits while another one on a second CPU keeps answering its ring
/// reads with messages that carry handles. No handle may stay behind.
/// An object that never changes must not collect the processes that have waited for it.
pub fn selftest_waiters() -> bool {
    let waiters = Waiters::new();
    for generation in 1..1000 {
        waiters.add(SlabKey {
            index: u32::MAX,
            generation,
        });
    }
    let kept = waiters.0.lock().keys.len();
    waiters.wake(|_| true, |_| true);
    let left = waiters.0.lock().keys.len();
    kept < 10 && left == 0
}

pub fn run_exit_during_reads_scenario(child_image: &'static [u8]) -> bool {
    let events = EVENTS.lock().len();
    let boot = cpu::current_id();
    let other = cpu::count() - 1;
    let passed = (0..100).all(|round| {
        let cpus = if round % 2 == 0 {
            [boot, other]
        } else {
            [other, boot]
        };
        time_pair(child_image, [(16, cpus[0]), (17, cpus[1])]).is_some()
    });
    passed && EVENTS.lock().len() == events
}

/// Programs on every CPU that use the disks at the same time, some of which end while a disk
/// still writes to their memory. Nothing of them may stay behind.
#[cfg(feature = "selftest")]
pub fn run_disk_scenario(child_image: &'static [u8]) -> bool {
    let before = (MEMORIES.lock().len(), BLOCKS.lock().len());
    let free = framework::mm::frame::GLOBAL.stats().free;
    let pass = run_on_disks(child_image, 21..29, Some(29), None);
    pass && (MEMORIES.lock().len(), BLOCKS.lock().len()) == before
        && run_until(Duration::from_secs(10), transfers::all_ended)
        // The heap may have grown, but by less than the memory of a single program.
        && framework::mm::frame::GLOBAL.stats().free + 128 > free
}

/// Programs that write to the disk in a way that has to survive a power cut. The script that
/// started QEMU checks this afterwards.
#[cfg(feature = "selftest")]
pub fn run_journal_scenario(child_image: &'static [u8]) -> bool {
    run_on_disks(child_image, 30..38, None, None)
}

/// Programs that use the files of the images that `scripts/selftest-lib.sh` makes. One of these
/// has a hash tree with this root.
#[cfg(feature = "selftest")]
pub fn run_file_scenario(child_image: &'static [u8], root: Root) -> bool {
    let objects = || {
        let nodes = NODES.lock().len();
        (MEMORIES.lock().len(), BLOCKS.lock().len(), nodes)
    };
    let before = objects();
    let free = framework::mm::frame::GLOBAL.stats().free;
    let pass = run_on_disks(child_image, 56..64, Some(64), Some(&image_root(root)));
    let ended = || transfers::all_ended() && files::all_ended();
    let ended = run_until(Duration::from_secs(10), ended);
    pass && ended && objects() == before && framework::mm::frame::GLOBAL.stats().free + 512 > free
}

/// For images whose blocks have 4 KiB and whose tree follows them.
#[cfg(feature = "selftest")]
fn image_root(root: Root) -> [u8; IMAGE_ROOT_SIZE] {
    let root = ImageRoot {
        digest: root.digest,
        blocks: root.blocks,
        tree: root.blocks * 4096,
    };
    root.to_bytes()
}

#[cfg(feature = "selftest")]
fn program_image(image: &'static [u8]) -> Option<HandleEntry> {
    let object = MemoryObject::new(MemoryBacking::Static(image), Charge::none());
    let slot = MEMORIES.lock().insert(Arc::new(object))?;
    Some(HandleEntry {
        object: ObjectKey::new(ObjectKind::Memory, slot),
        rights: MEMORY_ALLOWED_RIGHTS,
    })
}

#[cfg(feature = "selftest")]
fn memory_with(data: &[u8]) -> Option<HandleEntry> {
    let span = FrameSpan::allocate(data.len().div_ceil(PAGE_SIZE))?;
    span.write_shared(0, data);
    let object = MemoryObject::new(MemoryBacking::Frames(Arc::new(span)), Charge::none());
    let slot = MEMORIES.lock().insert(Arc::new(object))?;
    Some(HandleEntry {
        object: ObjectKey::new(ObjectKind::Memory, slot),
        rights: RIGHT_READ | RIGHT_MAP,
    })
}

/// Runs a program with the next of these arguments on every CPU, and one with the argument
/// `exiting`, which ends early. They all get the handle for the disks, and one for a memory
/// object with `data`.
#[cfg(feature = "selftest")]
fn run_on_disks(
    child_image: &'static [u8],
    arguments: core::ops::Range<u64>,
    exiting: Option<u64>,
    data: Option<&[u8]>,
) -> bool {
    let mut keys = Vec::new();
    let mut pass = true;
    for (target, argument) in (0..cpu::count()).zip(arguments) {
        for argument in core::iter::once(argument).chain(exiting) {
            let handle = HandleEntry {
                object: DISKS,
                rights: BLOCK_ALLOWED_RIGHTS,
            };
            let mut handles = alloc::vec![handle];
            if let Some(data) = data {
                let Some(handle) = memory_with(data) else {
                    return false;
                };
                handles.push(handle);
            }
            match create_process_from_image(child_image, handles, argument, true) {
                Ok((key, _)) => {
                    if let Some(process) = get_process(key.slot) {
                        start_created_process(&process, Some(target));
                    }
                    keys.push(key.slot);
                }
                Err(_) => pass = false,
            }
        }
    }
    for key in keys {
        let _ = wait_for_process_key(cpu::current_id(), key);
        let code = get_process(key).and_then(|process| exit_code(&process));
        if code != Some(EXIT_NORMAL) {
            crate::print_args(format_args!(
                "selftest: program on a disk ended with {code:?}\n"
            ));
            pass = false;
        }
    }
    reap_pinned();
    pass
}

/// Two programs on every CPU that sleep all the time, and one that waits in a ring for the
/// end of another.
pub fn run_timer_scenario(child_image: &'static [u8]) -> bool {
    let boot = cpu::current_id();
    let sleepers: Vec<_> = (0..2 * cpu::count())
        .map(|index| spawn_pinned_on_cpu(child_image, 18, index % cpu::count()))
        .collect();
    let mut keys = Vec::new();
    let mut pass = true;
    for sleeper in sleepers {
        match sleeper {
            Ok(key) => keys.push(key),
            Err(_) => pass = false,
        }
    }
    if let Ok(target) = spawn_pinned_on_cpu(child_image, 20, boot) {
        let object = ObjectKey::new(ObjectKind::Process, target);
        add_ref(object);
        let entry = HandleEntry {
            object,
            rights: RIGHT_WAIT,
        };
        match create_process_from_image(child_image, alloc::vec![entry], 19, true) {
            Ok((watcher, _)) => {
                if let Some(process) = get_process(watcher.slot) {
                    start_created_process(&process, Some(cpu::count() - 1));
                }
                keys.push(watcher.slot);
            }
            Err(_) => {
                release_ref(object);
                pass = false;
            }
        }
        let _ = wait_for_process_key(boot, target);
    } else {
        pass = false;
    }
    for key in keys {
        let _ = wait_for_process_key(boot, key);
        pass &= get_process(key).is_some_and(|process| exit_code(&process) == Some(EXIT_NORMAL));
    }
    reap_pinned();
    pass
}

/// Runs the child program twice, with these arguments and on these CPUs. Each of the two
/// gets one end of a channel. Returns how long it took, or `None` when one failed.
fn time_pair(child_image: &'static [u8], programs: [(u64, usize); 2]) -> Option<u64> {
    let owner = ProcessObject::new(0, None, false, Charge::none());
    if !matches!(
        syscall_channel_create(&owner),
        DispatchOutcome::Return(result) if result.value > 0
    ) {
        return None;
    }
    let ends = owner.handles.lock().table.close();
    let mut keys = Vec::new();
    let mut start = 0;
    for (end, (arg, target)) in ends.into_iter().zip(programs) {
        let Ok((key, _)) = create_process_from_image(child_image, alloc::vec![end], arg, true)
        else {
            release_ref(end.object);
            continue;
        };
        keys.push((key.slot, target));
    }
    for (key, target) in &keys {
        if let Some(process) = get_process(*key) {
            start = framework::arch::timer_counter();
            start_created_process(&process, Some(*target));
        }
    }
    let boot = cpu::current_id();
    let mut pass = keys.len() == 2;
    for (key, _) in keys {
        let _ = wait_for_process_key(boot, key);
        pass &= get_process(key).is_some_and(|process| ended_well(&process));
    }
    let elapsed = framework::arch::timer_counter().wrapping_sub(start);
    reap_pinned();
    pass.then_some(elapsed)
}

/// Runs a program that calls the kernel with bad and random arguments.
pub fn run_abuse_scenario(child_image: &'static [u8]) -> bool {
    // Not to write, because nobody knows where.
    let disks = HandleEntry {
        object: DISKS,
        rights: BLOCK_ALLOWED_RIGHTS & !RIGHT_WRITE,
    };
    let Ok(slot) = spawn_kernel_process(child_image, alloc::vec![disks], 12, true) else {
        return false;
    };
    let _ = wait_for_process_key(cpu::current_id(), slot);
    let pass = get_process(slot).is_some_and(|process| ended_well(&process));
    flush_log_pending();
    reap_pinned();
    pass
}

/// Takes most of a large memory, so that a program can take the rest, and marks both ends
/// of each block. Two blocks with the same frames would overwrite each other's marks.
#[cfg(feature = "selftest")]
fn take_large_memory() -> Vec<FrameSpan> {
    const LEFT: usize = (512 << 20) / PAGE_SIZE;
    const BLOCK: usize = (64 << 20) / PAGE_SIZE;
    let mut blocks = Vec::new();
    while framework::mm::frame::GLOBAL.stats().free > LEFT + BLOCK {
        let Some(block) = FrameSpan::allocate(BLOCK) else {
            break;
        };
        let mark = (blocks.len() as u64).to_ne_bytes();
        block.write_shared(0, &mark);
        block.write_shared(block.len() - mark.len(), &mark);
        blocks.push(block);
    }
    blocks
}

/// Programs that run on after the last handle to them was closed. Nobody asks for their
/// exit code, so nothing of them may stay.
#[cfg(feature = "selftest")]
pub fn run_forgotten_scenario(child_image: &'static [u8]) -> bool {
    let mut keys = Vec::new();
    for _ in 0..8 {
        let Ok((child, _)) = create_process_from_image(child_image, Vec::new(), 14, false) else {
            return false;
        };
        add_ref(child);
        if let Some(process) = get_process(child.slot) {
            start_created_process(&process, None);
        }
        // Some end before this and some after.
        release_ref(child);
        keys.push(child.slot);
    }
    run_until(Duration::from_secs(5), || {
        keys.iter().all(|key| get_process(*key).is_none())
    })
}

/// A program that ends others, alone and in groups. All that they have started has to be gone
/// afterwards, although nobody has a handle to it.
#[cfg(feature = "selftest")]
pub fn run_kill_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 38)
}

/// A program that puts channels into each other, as deep as it can and in loops.
#[cfg(feature = "selftest")]
pub fn run_nesting_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 46)
}

/// A program that gives groups different shares of the CPUs and compares what they get.
#[cfg(feature = "selftest")]
pub fn run_shares_scenario(child_image: &'static [u8]) -> (i64, bool) {
    KEEP_CPUS.store(true, Ordering::Relaxed);
    let result = run_with_image(child_image, 52);
    KEEP_CPUS.store(false, Ordering::Relaxed);
    result
}

/// A program whose threads have different priorities. Returns too how often one had to give way
/// to another.
#[cfg(feature = "selftest")]
pub fn run_priorities_scenario(child_image: &'static [u8]) -> (i64, u64, bool) {
    let before = OVERTAKE_COUNT.load(Ordering::Relaxed);
    KEEP_CPUS.store(true, Ordering::Relaxed);
    let (code, pass) = run_with_image(child_image, 107);
    KEEP_CPUS.store(false, Ordering::Relaxed);
    let overtaken = OVERTAKE_COUNT.load(Ordering::Relaxed) - before;
    (code, overtaken, pass && overtaken != 0)
}

/// Threads that reserve time while others compute.
#[cfg(feature = "selftest")]
pub fn run_reserving_scenario(child_image: &'static [u8]) -> (i64, bool) {
    KEEP_CPUS.store(true, Ordering::Relaxed);
    let (code, pass) = run_with_image(child_image, 108);
    KEEP_CPUS.store(false, Ordering::Relaxed);
    let reserved = |cpu: &CpuScheduler| cpu.reserved.load(Ordering::Relaxed);
    (code, pass && CPUS.iter().all(|cpu| reserved(cpu) == 0))
}

/// How often a thread was on a CPU that it had not allowed.
#[cfg(feature = "selftest")]
static ON_WRONG_CPU: AtomicU64 = AtomicU64::new(0);
/// CPUs with a thread that had allowed only this one.
#[cfg(feature = "selftest")]
static HAD_BOUND: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "selftest")]
fn note_cpu(cpu: usize, thread: &ThreadObject) {
    let cpus = { thread.state.lock().cpus };
    if !cpus.contains(cpu) && cpus.0 & CpuSet::online().0 != 0 {
        ON_WRONG_CPU.fetch_add(1, Ordering::Relaxed);
    }
    if cpus == CpuSet(1 << cpu) {
        HAD_BOUND.fetch_or(cpus.0, Ordering::Relaxed);
    }
}

/// Programs with threads, disks and files while CPUs come and go.
#[cfg(feature = "selftest")]
pub fn run_switching_scenario(
    child_image: &'static [u8],
    root: Option<Root>,
) -> cpus::selftest::Report {
    let work = || {
        run_threads_scenario(child_image).1
            && run_random_scenario(child_image).1
            && run_disk_scenario(child_image)
            && root.is_none_or(|root| run_file_scenario(child_image, root))
    };
    // The interrupts of all disks have to arrive there.
    cpus::selftest::run(work, || run_disk_scenario(child_image))
}

/// A program that switches CPUs off and on.
#[cfg(feature = "selftest")]
pub fn run_cpu_choice_scenario(child_image: &'static [u8]) -> (i64, bool) {
    let cpus = HandleEntry {
        object: ALL_CPUS,
        rights: CPUS_ALLOWED_RIGHTS,
    };
    let (code, pass) = run_with_handles(child_image, 112, &[cpus]);
    let back = run_until(Duration::from_secs(5), || {
        cpus::selftest::is_carried_out(CpuSet::existing())
    });
    (code, pass && back)
}

/// Threads that choose their CPUs. Nobody may ever run anywhere else.
#[cfg(feature = "selftest")]
pub fn run_binding_scenario(child_image: &'static [u8]) -> (i64, bool) {
    HAD_BOUND.store(0, Ordering::Relaxed);
    let (code, pass) = run_with_image(child_image, 110);
    let everywhere = HAD_BOUND.load(Ordering::Relaxed) == CpuSet::online().0;
    let never_wrong = ON_WRONG_CPU.load(Ordering::Relaxed) == 0;
    (code, pass && everywhere && never_wrong)
}

/// A program that lends handles of every kind and takes them back.
#[cfg(feature = "selftest")]
pub fn run_lending_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 66)
}

/// Programs with several threads.
#[cfg(feature = "selftest")]
pub fn run_threads_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 100)
}

/// Programs that call each other. Also returns how often one has left its time to the other.
#[cfg(feature = "selftest")]
pub fn run_calling_scenario(child_image: &'static [u8]) -> (i64, u64, bool) {
    let before = HANDOVER_COUNT.load(Ordering::Relaxed);
    let (code, pass) = run_with_image(child_image, 118);
    let handovers = HANDOVER_COUNT.load(Ordering::Relaxed) - before;
    (code, handovers, pass && handovers > 100)
}

/// Programs that seal memory and try to change it afterwards.
#[cfg(feature = "selftest")]
pub fn run_sealing_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 123)
}

/// A program with waits that end at a deadline or are cancelled.
#[cfg(feature = "selftest")]
pub fn run_waiting_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 127)
}

/// A program that handles the faults of others.
#[cfg(feature = "selftest")]
pub fn run_watching_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 113)
}

/// Programs that ask for random numbers at the same time.
#[cfg(feature = "selftest")]
pub fn run_random_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 72)
}

/// A program that has as many handles and waiting operations as it can.
#[cfg(feature = "selftest")]
pub fn run_collector_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 54)
}

/// A program that limits groups and starts others in them that want more.
#[cfg(feature = "selftest")]
pub fn run_limits_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 47)
}

/// Programs that do random things to each other until they are ended.
#[cfg(feature = "selftest")]
pub fn run_crowds_scenario(child_image: &'static [u8]) -> (i64, bool) {
    run_with_image(child_image, 50)
}

/// Runs a program that gets its own image, and checks that the kernel has as many objects
/// afterwards as before. Returns the exit code too.
#[cfg(feature = "selftest")]
fn run_with_image(child_image: &'static [u8], argument: u64) -> (i64, bool) {
    run_with_handles(child_image, argument, &[])
}

/// The program gets these handles after the one for its own image.
#[cfg(feature = "selftest")]
fn run_with_handles(
    child_image: &'static [u8],
    argument: u64,
    more: &[HandleEntry],
) -> (i64, bool) {
    let count = || {
        (
            PROCESSES.lock().len(),
            THREADS.lock().len(),
            GROUPS.lock().len(),
            CHANNELS.lock().len(),
            EVENTS.lock().len(),
            loans::count(),
            watches::count(),
        )
    };
    let before = count();
    let Some(image) = MEMORIES.lock().insert(Arc::new(MemoryObject::new(
        MemoryBacking::Static(child_image),
        Charge::none(),
    ))) else {
        return (-1, false);
    };
    let entry = HandleEntry {
        object: ObjectKey::new(ObjectKind::Memory, image),
        rights: MEMORY_ALLOWED_RIGHTS,
    };
    let handles = core::iter::once(entry)
        .chain(more.iter().copied())
        .collect();
    let Ok(key) = spawn_kernel_process(child_image, handles, argument, true) else {
        return (-1, false);
    };
    let _ = wait_for_process_key(cpu::current_id(), key);
    let code = get_process(key).and_then(|process| exit_code(&process));
    reap_pinned();
    let gone = run_until(Duration::from_secs(5), || count() == before);
    (code.unwrap_or(-1), gone && code == Some(EXIT_NORMAL))
}

#[cfg(feature = "selftest")]
#[derive(Default)]
pub struct FailureReport {
    /// How many times something has failed.
    pub failures: u64,
    /// How many of them no program has noticed.
    pub unnoticed: u64,
    pub pass: bool,
}

/// Runs a program that uses everything once, again and again, and each time another place in
/// the kernel finds no memory. The program has to get an error that it can deal with, and the
/// kernel must have as much memory afterwards as before.
#[cfg(feature = "selftest")]
pub fn run_failure_scenario(child_image: &'static [u8], root: Root) -> FailureReport {
    const MOST: u64 = 2000;
    let root = image_root(root);
    let mut report = FailureReport::default();
    let run = |after: Option<u64>| {
        let handles = alloc::vec![
            HandleEntry {
                object: DISKS,
                rights: BLOCK_ALLOWED_RIGHTS,
            },
            memory_with(&root)?,
            program_image(child_image)?,
        ];
        let objects: Vec<_> = handles.iter().map(|handle| handle.object).collect();
        if let Some(after) = after {
            framework::faults::arm(after);
        }
        Some(
            match create_process_from_image(child_image, handles, 65, true) {
                Ok((key, _)) => {
                    if let Some(process) = get_process(key.slot) {
                        start_created_process(&process, None);
                    }
                    let _ = wait_for_process_key(cpu::current_id(), key.slot);
                    let code = get_process(key.slot).and_then(|process| exit_code(&process));
                    reap_pinned();
                    Ok(code)
                }
                Err(error) => {
                    // They still belong to whoever wanted the program.
                    objects.into_iter().for_each(release_ref);
                    Err(error)
                }
            },
        )
    };
    let memory = || {
        framework::mm::heap::release_cached();
        let objects = framework::mm::heap::objects();
        (objects, framework::mm::frame::GLOBAL.stats().free)
    };
    let settle = |wanted: &dyn Fn() -> bool| {
        run_until(Duration::from_secs(5), || {
            transfers::all_ended() && files::all_ended() && wanted()
        })
    };
    // The kernel keeps room in lists that have grown once.
    for _ in 0..2 {
        if !matches!(run(None), Some(Ok(Some(EXIT_NORMAL)))) || !settle(&|| true) {
            return report;
        }
    }
    let mut before = memory();
    for after in 0..MOST {
        let result = run(Some(after));
        let failed = framework::faults::disarm();
        let good = match result {
            Some(Ok(Some(EXIT_NORMAL))) => {
                report.unnoticed += u64::from(failed);
                true
            }
            Some(Ok(Some(1)) | Err(ERR_NO_MEMORY)) => failed,
            _ => false,
        };
        // Another CPU may only now have freed what was left from an earlier test. A leak makes it
        // less memory, never more.
        let kept = || {
            let now = memory();
            now.0 <= before.0 && now.1 >= before.1
        };
        if !good || !settle(&kept) {
            crate::print_args(format_args!(
                "selftest: failure {after} ended with {result:?}, memory {before:?} {:?}\n",
                memory()
            ));
            return report;
        }
        if !failed {
            report.pass = true;
            return report;
        }
        before = memory();
        report.failures += 1;
    }
    report
}

/// Runs a program that takes all memory the kernel is willing to give.
#[cfg(feature = "selftest")]
pub fn run_exhaust_scenario(child_image: &'static [u8]) -> bool {
    let blocks = take_large_memory();
    let pass = run_exhaust_program(child_image);
    blocks.iter().enumerate().all(|(index, block)| {
        let mark = (index as u64).to_ne_bytes();
        let mut found = [[0; 8]; 2];
        let [first, last] = &mut found;
        block.shared().read(0, first)
            && block.shared().read(block.len() - mark.len(), last)
            && found == [mark; 2]
    }) && pass
}

#[cfg(feature = "selftest")]
fn run_exhaust_program(child_image: &'static [u8]) -> bool {
    let Ok(slot) = spawn_kernel_process(child_image, Vec::new(), 13, true) else {
        return false;
    };
    let _ = wait_for_process_key(cpu::current_id(), slot);
    let pass = get_process(slot).is_some_and(|process| ended_well(&process));
    flush_log_pending();
    reap_pinned();
    pass
}

/// CPUs that came back from user mode without and with their memory protections.
#[cfg(feature = "selftest")]
static PROTECTION_CHECKS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// Returns how many CPUs ran a user program and how many of them lost a memory
/// protection on the way back into the kernel.
#[cfg(feature = "selftest")]
pub fn protection_checks() -> (u32, u32) {
    let [missing, active] = [0, 1].map(|index| {
        PROTECTION_CHECKS
            .get(index)
            .map_or(0, |cpus| cpus.load(Ordering::Acquire))
    });
    ((missing | active).count_ones(), missing.count_ones())
}

/// Loads a program whose headers were damaged, first one byte at a time and then several
/// fields at random. Every load has to fail or succeed cleanly and give its memory back.
///
/// Another CPU can still be freeing what an earlier test used, which changes the amount
/// of free memory once. A leak changes it in every attempt.
pub fn run_damaged_program_scenario(image: &'static [u8]) -> bool {
    (0..3).any(|_| load_damaged_programs(image))
}

fn load_damaged_programs(image: &'static [u8]) -> bool {
    const HEADERS: usize = 64 + 4 * 56;
    let free = framework::mm::frame::GLOBAL.stats().free;
    let mut damaged = image.to_vec();
    let mut rejected = 0usize;
    for index in 0..HEADERS.min(image.len()) {
        for value in [0x00u8, 0x01, 0x7f, 0xff] {
            let Some(original) = image.get(index).copied() else {
                return false;
            };
            if let Some(byte) = damaged.get_mut(index) {
                *byte = value;
            }
            rejected += usize::from(elf::load_image(&damaged, |_| true).is_err());
            if let Some(byte) = damaged.get_mut(index) {
                *byte = original;
            }
        }
    }
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..3000 {
        let Some(headers) = image.get(..HEADERS) else {
            return false;
        };
        for _ in 0..=random() % 3 {
            // Whole fields, with numbers near the limits and near the size of the file.
            let unit = if random() % 2 == 0 {
                1
            } else {
                PAGE_SIZE as u64
            };
            let near = random() % 9 * unit;
            let value = match random() % 5 {
                0 => near,
                1 => u64::MAX - near,
                2 => (image.len() as u64).saturating_sub(near),
                3 => framework::user_abi::USER_STACK_TOP as u64 - near,
                _ => random(),
            };
            let size = 1usize << (random() % 4);
            let at = (random() % HEADERS as u64) as usize & !(size - 1);
            for (byte, new) in damaged
                .iter_mut()
                .skip(at)
                .zip(value.to_le_bytes())
                .take(size)
            {
                *byte = new;
            }
        }
        // A budget as a group has it, so that a large number does not take all memory.
        let mut left = 4 << 20;
        let loaded = elf::load_image(&damaged, |bytes| {
            left = usize::saturating_sub(left, bytes);
            left > 0
        });
        rejected += usize::from(loaded.is_err());
        drop(loaded);
        if let Some(start) = damaged.get_mut(..HEADERS) {
            start.copy_from_slice(headers);
        }
    }
    let short_rejected = [0, 15, 63, 64, 100, HEADERS].iter().all(|len| {
        image
            .get(..*len)
            .is_some_and(|short| elf::load_image(short, |_| true).is_err())
    });
    drop(damaged);
    rejected > 0
        && short_rejected
        && elf::load_image(image, |_| true).is_ok()
        && framework::mm::frame::GLOBAL.stats().free == free
}

pub fn run_selftest_child(child_image: &[u8]) -> bool {
    let child_slot = match spawn_kernel_process(child_image, Vec::new(), 2, true) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, child_slot);
    let result = get_process(child_slot).is_some_and(|process| ended_well(&process));
    reap_pinned();
    result
}

pub fn run_fault_child(child_image: &'static [u8]) -> bool {
    let faults_before = FAULT_COUNT.load(Ordering::Acquire);
    let child_slot = match spawn_kernel_process(child_image, Vec::new(), 1, false) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, child_slot);
    let result = get_process(child_slot).is_some_and(|process| {
        let end = process.end();
        end.is_some_and(|end| end.code == EXIT_FAULT && end.faulted)
    }) && FAULT_COUNT.load(Ordering::Acquire) > faults_before;
    reap_pinned();
    result
}

fn spawn_pinned_on_cpu(image: &'static [u8], arg: u64, target_cpu: usize) -> Result<SlabKey, i64> {
    let (process, _pid) = create_process_from_image(image, Vec::new(), arg, true)?;
    let Some(created) = get_process(process.slot) else {
        return Err(ERR_BAD_HANDLE);
    };
    start_created_process(&created, Some(target_cpu));
    Ok(process.slot)
}

/// Runs a program on `cpu` and returns how long it took, or `None` if it failed.
pub fn time_program(child_image: &'static [u8], arg: u64, cpu: usize) -> Option<u64> {
    let start = framework::arch::timer_counter();
    let key = spawn_pinned_on_cpu(child_image, arg, cpu).ok()?;
    let _ = wait_for_process_key(cpu::current_id(), key);
    let elapsed = framework::arch::timer_counter().wrapping_sub(start);
    let ok = get_process(key).is_some_and(|process| ended_well(&process));
    reap_pinned();
    ok.then_some(elapsed)
}

pub fn run_preempt_scenario(child_image: &'static [u8]) -> bool {
    run_sharing_pair(child_image, 3, 3)
}

/// A program whose first time slice ends before it starts is still interrupted later.
pub fn run_late_start_scenario(child_image: &'static [u8]) -> bool {
    let target = cpu::count() - 1;
    let before = PREEMPTION_COUNT.load(Ordering::Acquire);
    LONG_START.store(target, Ordering::Relaxed);
    let ran = time_program(child_image, 3, target).is_some();
    ran && PREEMPTION_COUNT.load(Ordering::Acquire) > before
}

pub struct BalanceReport {
    pub programs: usize,
    /// Until every program had a CPU of its own.
    pub spread_ms: Option<u128>,
    pub pass: bool,
}

/// Starts as many programs as there are CPUs, all on one CPU. They have to spread.
pub fn run_balance_scenario(child_image: &'static [u8]) -> BalanceReport {
    const ENDLESS: u64 = 39;
    const LIMIT: Duration = Duration::from_secs(5);
    let programs = policy::online_cpus().len();
    let own = cpu::current_id();
    let started: Vec<SlabKey> = (0..programs)
        .filter_map(|_| spawn_pinned_on_cpu(child_image, ENDLESS, own).ok())
        .collect();
    let running = || {
        (0..cpu::count().min(MAX_CPUS))
            .filter(|cpu| {
                let current = current_thread(*cpu);
                current.is_some_and(|thread| started.contains(&thread.process.key()))
                    || started.iter().any(|key| {
                        let process = get_process(*key);
                        let first = process.and_then(|it| it.threads.lock().first().cloned());
                        let queue = cpu_scheduler(*cpu).map(|scheduler| scheduler.queue.lock());
                        first
                            .zip(queue)
                            .is_some_and(|(thread, queue)| queue.contains(thread.key()))
                    })
            })
            .count()
    };
    let start = framework::arch::timer_counter();
    let spread = run_until(LIMIT, || running() == programs);
    let ticks = framework::arch::timer_counter().wrapping_sub(start);
    let spread_ms =
        spread.then(|| timer::ticks_to_duration(ticks, Timer::frequency_hz()).as_millis());
    for key in &started {
        if let Some(process) = get_process(*key) {
            end_process(&process, KILLED);
        }
    }
    let ended = run_until(LIMIT, || {
        started
            .iter()
            .all(|key| get_process(*key).is_none_or(|process| process.end().is_some()))
    });
    reap_pinned();
    BalanceReport {
        programs,
        spread_ms,
        pass: started.len() == programs && spread && ended,
    }
}

/// Two processes on one CPU that keep different values in every floating-point
/// register while they enter the kernel and preempt each other.
pub fn run_register_scenario(child_image: &'static [u8]) -> bool {
    run_sharing_pair(child_image, 10, 11)
}

fn run_sharing_pair(child_image: &'static [u8], first_arg: u64, second_arg: u64) -> bool {
    let target_cpu = cpu::current_id();
    let preemptions_before = PREEMPTION_COUNT.load(Ordering::Acquire);
    let Ok(first) = spawn_pinned_on_cpu(child_image, first_arg, target_cpu) else {
        return false;
    };
    let Ok(second) = spawn_pinned_on_cpu(child_image, second_arg, target_cpu) else {
        reap_pinned();
        return false;
    };
    let _ = wait_for_process_key(target_cpu, first);
    let _ = wait_for_process_key(target_cpu, second);
    let first_ok = get_process(first).is_some_and(|process| ended_well(&process));
    let second_ok = get_process(second).is_some_and(|process| ended_well(&process));
    let preempted = PREEMPTION_COUNT.load(Ordering::Acquire) > preemptions_before;
    flush_log_pending();
    reap_pinned();
    first_ok && second_ok && preempted
}

pub fn run_placement_scenario(child_image: &'static [u8]) -> PlacementReport {
    let online = policy::online_cpus();
    let min_capacity = online
        .iter()
        .map(|id| cpu::capacity(*id).max(1))
        .min()
        .unwrap_or(0);
    let max_capacity = online
        .iter()
        .map(|id| cpu::capacity(*id).max(1))
        .max()
        .unwrap_or(0);
    let small_cpus = online
        .iter()
        .filter(|id| cpu::capacity(**id).max(1) == min_capacity)
        .count();
    let high_cpus = online
        .iter()
        .filter(|id| cpu::capacity(**id).max(1) == max_capacity)
        .count();
    let mut report = PlacementReport {
        online: online.len(),
        small_cpus,
        high_cpus,
        min_capacity,
        max_capacity,
        placed_small: false,
        promoted: false,
        returned: false,
        pass: false,
    };
    let small_before = SMALL_PLACEMENT_COUNT.load(Ordering::Acquire);
    let promotions_before = PROMOTION_COUNT.load(Ordering::Acquire);
    let Ok((process, _pid)) = create_process_from_image(child_image, Vec::new(), 3, true) else {
        return report;
    };
    let Some(created) = get_process(process.slot) else {
        return report;
    };
    // The end of the last program has woken all CPUs, and it takes them a moment to sleep again.
    let small = |id: &&usize| cpu::capacity(**id).max(1) == min_capacity;
    run_until(Duration::from_secs(5), || {
        let mut free = online.iter().filter(small).filter(|id| is_idle(**id));
        free.next().is_some()
    });
    start_created_process(&created, None);
    report.placed_small = SMALL_PLACEMENT_COUNT.load(Ordering::Acquire) > small_before;
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, process.slot);
    let finished = get_process(process.slot).is_some_and(|process| ended_well(&process));
    report.promoted = PROMOTION_COUNT.load(Ordering::Acquire) > promotions_before;
    flush_log_pending();
    reap_pinned();
    report.returned = calms_down(child_image, min_capacity, max_capacity);
    report.pass = finished
        && report.placed_small
        && report.returned
        && (max_capacity <= min_capacity || report.promoted);
    report
}

/// Runs a program that computes much at first and little later. It has to end on a small CPU
/// after it was on a fast one.
fn calms_down(child_image: &'static [u8], min_capacity: u32, max_capacity: u32) -> bool {
    let promotions = PROMOTION_COUNT.load(Ordering::Acquire);
    let Ok((process, _pid)) = create_process_from_image(child_image, Vec::new(), 111, true) else {
        return false;
    };
    let Some(created) = get_process(process.slot) else {
        return false;
    };
    let thread = created.threads.lock().first().cloned();
    start_created_process(&created, None);
    let _ = wait_for_process_key(cpu::current_id(), process.slot);
    let finished = get_process(process.slot).is_some_and(|process| ended_well(&process));
    reap_pinned();
    let went_up = PROMOTION_COUNT.load(Ordering::Acquire) > promotions;
    let last = thread.map(|thread| thread.state.lock().last_cpu);
    let on_small = last.is_some_and(|last| cpu::capacity(last).max(1) == min_capacity);
    finished && on_small && (went_up || max_capacity <= min_capacity)
}

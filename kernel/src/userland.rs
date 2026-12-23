// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;

use framework::cpu::{self, MAX_CPUS};
use framework::mm::paging::{Mapping, PAGE_SIZE};
use framework::mm::FrameSpan;
use framework::slab::{Slab, SlabKey};
use framework::spin::SpinLock;
use framework::timer::{self, Timer};
use framework::trap::{self, TrapFrame, UserAction, UserEvent};
use framework::user::{self, UserSpace};
use framework::user_abi::*;

use crate::elf::{self, ElfError};

const PROCESS_DEFAULT_RIGHTS: u32 = RIGHT_WAIT | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const THREAD_ALLOWED_RIGHTS: u32 = RIGHT_WAIT | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const SPACE_ALLOWED_RIGHTS: u32 = RIGHT_MAP | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const CHANNEL_DEFAULT_RIGHTS: u32 = RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const MEMORY_DEFAULT_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER | RIGHT_MAP;
const MEMORY_ALLOWED_RIGHTS: u32 =
    RIGHT_READ | RIGHT_WRITE | RIGHT_DUPLICATE | RIGHT_TRANSFER | RIGHT_MAP | RIGHT_EXECUTE;
const EVENT_DEFAULT_RIGHTS: u32 = RIGHT_WAIT | RIGHT_SIGNAL | RIGHT_DUPLICATE | RIGHT_TRANSFER;
const EVENT_ALLOWED_RIGHTS: u32 = EVENT_DEFAULT_RIGHTS;
const MAX_MEMORY_BYTES: usize = 1024 * 1024;
const MAX_LOG_PENDING: usize = 8192;
const LOG_WRITE_ATTEMPTS: usize = 64;
#[cfg(feature = "selftest-light-load")]
const MAX_BACKGROUND_BUSY_CPUS: usize = 1;
#[cfg(not(feature = "selftest-light-load"))]
const MAX_BACKGROUND_BUSY_CPUS: usize = 3;

mod policy {
    use super::*;

    // Slice length, promotion threshold and migration tie-break weights are
    // kept together so capacity placement can be tuned in one place.
    pub const SLICE_MS: u64 = 4;
    pub const PROMOTE_AFTER_FULL_SLICES: u32 = 2;
    pub const MIGRATION_LOAD_PENALTY: usize = 1;

    pub fn online_cpus() -> Vec<usize> {
        let mut online = Vec::new();
        for id in 0..cpu::count().min(MAX_CPUS) {
            if cpu::is_online(id) {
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

    pub fn choose_new_cpu() -> usize {
        let online = online_cpus();
        let mut best_capacity = u32::MAX;
        for id in &online {
            best_capacity = best_capacity.min(cpu::capacity(*id).max(1));
        }
        let mut candidates = Vec::new();
        let mut best_load = usize::MAX;
        for id in &online {
            if cpu::capacity(*id).max(1) != best_capacity {
                continue;
            }
            let load = cpu_load(*id);
            if load < best_load {
                best_load = load;
                candidates.clear();
            }
            if load == best_load {
                candidates.push(*id);
            }
        }
        if candidates.is_empty() {
            return online.first().copied().unwrap_or(0);
        }
        let cursor = super::PLACE_CURSOR.fetch_add(1, Ordering::Relaxed);
        candidates
            .get(cursor % candidates.len())
            .copied()
            .unwrap_or(0)
    }

    pub fn choose_promotion(current: usize) -> Option<usize> {
        let online = online_cpus();
        let current_capacity = cpu::capacity(current).max(1);
        let mut highest = current_capacity;
        for id in &online {
            highest = highest.max(cpu::capacity(*id).max(1));
        }
        if highest <= current_capacity {
            return None;
        }
        let mut best_load = usize::MAX;
        let mut target = None;
        for id in online {
            if cpu::capacity(id).max(1) != highest || id == current {
                continue;
            }
            let load = cpu_load(id);
            if load < best_load {
                best_load = load;
                target = Some(id);
            }
        }
        target
    }
}

fn allowed_rights(kind: ObjectKind) -> u32 {
    match kind {
        ObjectKind::Process => PROCESS_DEFAULT_RIGHTS,
        ObjectKind::Thread => THREAD_ALLOWED_RIGHTS,
        ObjectKind::AddressSpace => SPACE_ALLOWED_RIGHTS,
        ObjectKind::Memory => MEMORY_ALLOWED_RIGHTS,
        ObjectKind::Channel => CHANNEL_DEFAULT_RIGHTS,
        ObjectKind::Event => EVENT_ALLOWED_RIGHTS,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectKind {
    Process,
    Thread,
    AddressSpace,
    Memory,
    Channel,
    Event,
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

fn decode_handle(handle: u64) -> Option<(usize, u32)> {
    let index = u32::try_from(handle & 0xffff_ffff).ok()?;
    let generation = u32::try_from(handle >> HANDLE_GENERATION_SHIFT).ok()?;
    if generation == 0 {
        return None;
    }
    Some((usize::try_from(index).ok()?, generation))
}

#[derive(Clone, Copy)]
struct HandleEntry {
    object: ObjectKey,
    rights: u32,
}

struct HandleSlot {
    generation: u32,
    entry: Option<HandleEntry>,
}

struct HandleTable {
    slots: Vec<HandleSlot>,
    free: Vec<u32>,
}

impl HandleTable {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    fn free_slots(&self) -> usize {
        self.free
            .len()
            .saturating_add(MAX_HANDLE_TABLE.saturating_sub(self.slots.len()))
    }

    fn insert(&mut self, entry: HandleEntry) -> Option<u64> {
        if let Some(index) = self.free.pop() {
            let slot = self.slots.get_mut(index as usize)?;
            let generation = next_generation(slot.generation);
            slot.generation = generation;
            slot.entry = Some(entry);
            return Some(encode_handle(index, generation));
        }
        if self.slots.len() >= MAX_HANDLE_TABLE {
            return None;
        }
        let index = u32::try_from(self.slots.len()).ok()?;
        self.slots.push(HandleSlot {
            generation: 1,
            entry: Some(entry),
        });
        Some(encode_handle(index, 1))
    }

    fn lookup(&self, handle: u64) -> Option<HandleEntry> {
        let (index, generation) = decode_handle(handle)?;
        let slot = self.slots.get(index)?;
        if slot.generation != generation {
            return None;
        }
        slot.entry
    }

    fn remove(&mut self, handle: u64) -> Option<HandleEntry> {
        let (index, generation) = decode_handle(handle)?;
        let slot = self.slots.get_mut(index)?;
        if slot.generation != generation {
            return None;
        }
        let entry = slot.entry.take()?;
        slot.generation = next_generation(slot.generation);
        self.free.push(u32::try_from(index).ok()?);
        Some(entry)
    }

    fn take_all(&mut self) -> Vec<HandleEntry> {
        let mut entries = Vec::new();
        let mut index = 0usize;
        while index < self.slots.len() {
            if let Some(slot) = self.slots.get_mut(index) {
                if let Some(entry) = slot.entry.take() {
                    entries.push(entry);
                    slot.generation = next_generation(slot.generation);
                    if let Ok(index) = u32::try_from(index) {
                        self.free.push(index);
                    }
                }
            }
            index += 1;
        }
        entries
    }
}

fn next_generation(generation: u32) -> u32 {
    let next = generation.wrapping_add(1);
    if next == 0 {
        1
    } else {
        next
    }
}

#[derive(Clone)]
struct Message {
    bytes: Vec<u8>,
    handles: Vec<HandleEntry>,
}

struct ChannelEndpointObject {
    peer: SpinLock<Option<ObjectKey>>,
    peer_closed: AtomicBool,
    queue: SpinLock<VecDeque<Message>>,
    refs: AtomicU32,
    log_sink: bool,
    kernel_owned: bool,
}

enum MemoryBacking {
    Static(&'static [u8]),
    Frames(FrameSpan),
}

struct MemoryObject {
    backing: SpinLock<MemoryBacking>,
    refs: AtomicU32,
}

struct EventObject {
    signaled: AtomicU32,
    refs: AtomicU32,
}

struct AddressSpaceInner {
    space: UserSpace,
    _owned: Vec<FrameSpan>,
    mapped_memories: Vec<ObjectKey>,
    next_map_va: usize,
}

struct AddressSpaceObject {
    inner: SpinLock<AddressSpaceInner>,
}

impl Drop for AddressSpaceInner {
    fn drop(&mut self) {
        for memory in self.mapped_memories.drain(..) {
            release_ref(memory);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessState {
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
}

#[derive(Clone, Copy)]
struct RingPending {
    ring: ObjectKey,
    channel: ObjectKey,
    data: usize,
    len: usize,
    id: u64,
}

struct ProcessStateData {
    state: ProcessState,
    exit_code: i64,
    faulted: bool,
    saved_frame: Option<TrapFrame>,
    pending: Option<PendingOp>,
    ring_pending: Vec<RingPending>,
    queued_on: Option<usize>,
    last_cpu: usize,
    full_slices: u32,
    promoted: bool,
}

struct ProcessObject {
    pid: u64,
    space: SpinLock<Option<ObjectKey>>,
    thread: SpinLock<Option<ObjectKey>>,
    handles: SpinLock<HandleTable>,
    state: SpinLock<ProcessStateData>,
    refs: AtomicU32,
    pinned: bool,
    resources_cleaned: AtomicBool,
}

impl ProcessObject {
    fn new(pid: u64, pinned: bool) -> Self {
        Self {
            pid,
            space: SpinLock::new(None),
            thread: SpinLock::new(None),
            handles: SpinLock::new(HandleTable::new()),
            state: SpinLock::new(ProcessStateData {
                state: ProcessState::Runnable,
                exit_code: 0,
                faulted: false,
                saved_frame: None,
                pending: None,
                ring_pending: Vec::new(),
                queued_on: None,
                last_cpu: 0,
                full_slices: 0,
                promoted: false,
            }),
            refs: AtomicU32::new(0),
            pinned,
            resources_cleaned: AtomicBool::new(false),
        }
    }
}

struct CpuScheduler {
    queue: SpinLock<VecDeque<SlabKey>>,
    current: SpinLock<Option<SlabKey>>,
    idle: AtomicBool,
    preempt: AtomicBool,
}

impl CpuScheduler {
    const fn new() -> Self {
        Self {
            queue: SpinLock::new(VecDeque::new()),
            current: SpinLock::new(None),
            idle: AtomicBool::new(true),
            preempt: AtomicBool::new(false),
        }
    }
}

static PROCESSES: SpinLock<Slab<Arc<ProcessObject>>> = SpinLock::new(Slab::new());
static THREADS: SpinLock<Slab<()>> = SpinLock::new(Slab::new());
static SPACES: SpinLock<Slab<Arc<AddressSpaceObject>>> = SpinLock::new(Slab::new());
static MEMORIES: SpinLock<Slab<Arc<MemoryObject>>> = SpinLock::new(Slab::new());
static CHANNELS: SpinLock<Slab<Arc<ChannelEndpointObject>>> = SpinLock::new(Slab::new());
static EVENTS: SpinLock<Slab<Arc<EventObject>>> = SpinLock::new(Slab::new());
static LOG_PENDING: SpinLock<Vec<u8>> = SpinLock::new(Vec::new());
static LOG_FLUSH: SpinLock<()> = SpinLock::new(());
#[cfg(feature = "console-shell")]
static KEY_SOURCE: SpinLock<Option<ObjectKey>> = SpinLock::new(None);
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static FAULT_COUNT: AtomicU32 = AtomicU32::new(0);
static PLACE_CURSOR: AtomicUsize = AtomicUsize::new(0);
static BACKGROUND_BUSY: AtomicBool = AtomicBool::new(false);
static BACKGROUND_BUSY_TARGET: [AtomicBool; MAX_CPUS] =
    [const { AtomicBool::new(false) }; MAX_CPUS];
static BACKGROUND_BUSY_CPUS: AtomicUsize = AtomicUsize::new(0);
static PREEMPTION_COUNT: AtomicU64 = AtomicU64::new(0);
static PROMOTION_COUNT: AtomicU64 = AtomicU64::new(0);
static MIGRATION_COUNT: AtomicU64 = AtomicU64::new(0);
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
    pub pass: bool,
}

fn cpu_scheduler(cpu: usize) -> Option<&'static CpuScheduler> {
    CPUS.get(cpu)
}

fn get_process(key: SlabKey) -> Option<Arc<ProcessObject>> {
    PROCESSES.lock().get(key).cloned()
}

fn get_space(key: SlabKey) -> Option<Arc<AddressSpaceObject>> {
    SPACES.lock().get(key).cloned()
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

fn object_exists(key: ObjectKey) -> bool {
    match key.kind {
        ObjectKind::Process => PROCESSES.lock().contains(key.slot),
        ObjectKind::Thread => THREADS.lock().contains(key.slot),
        ObjectKind::AddressSpace => SPACES.lock().contains(key.slot),
        ObjectKind::Memory => MEMORIES.lock().contains(key.slot),
        ObjectKind::Channel => CHANNELS.lock().contains(key.slot),
        ObjectKind::Event => EVENTS.lock().contains(key.slot),
    }
}

fn add_ref(key: ObjectKey) {
    match key.kind {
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
        ObjectKind::Thread | ObjectKind::AddressSpace => {}
    }
}

fn decrement(atomic: &AtomicU32) -> Option<u32> {
    atomic
        .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_sub(1)
        })
        .ok()
}

fn release_ref(key: ObjectKey) {
    match key.kind {
        ObjectKind::Process => {
            if let Some(object) = get_process(key.slot) {
                let Some(previous) = decrement(&object.refs) else {
                    return;
                };
                if previous != 1 {
                    return;
                }
                let dead = object.state.lock().state == ProcessState::Dead;
                if dead && !object.pinned && object.refs.load(Ordering::Acquire) == 0 {
                    let _ = PROCESSES.lock().remove(key.slot);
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
                    drop(removed);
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
                    drop(removed);
                }
            }
        }
        ObjectKind::Channel => release_channel_ref(key.slot),
        ObjectKind::Thread | ObjectKind::AddressSpace => {}
    }
}

fn release_channel_ref(slot: SlabKey) {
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
    let mut orphaned = Vec::new();
    {
        let mut queue = removed.queue.lock();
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
    drop(removed);
    for object in orphaned {
        release_ref(object);
    }
    if let Some(peer) = peer_key {
        wake_channel_readers(peer);
    }
}

fn lookup_handle(process: &ProcessObject, handle: u64, right: u32) -> Result<HandleEntry, i64> {
    let entry = {
        let handles = process.handles.lock();
        handles.lookup(handle).ok_or(ERR_BAD_HANDLE)?
    };
    if entry.rights & right != right {
        return Err(ERR_ACCESS_DENIED);
    }
    if !object_exists(entry.object) {
        return Err(ERR_BAD_HANDLE);
    }
    Ok(entry)
}

fn insert_handle_for(
    process: &ProcessObject,
    object: ObjectKey,
    rights: u32,
    add_reference: bool,
) -> Result<u64, i64> {
    let handle = {
        let mut handles = process.handles.lock();
        handles
            .insert(HandleEntry { object, rights })
            .ok_or(ERR_NO_SPACE)?
    };
    if add_reference {
        add_ref(object);
    }
    Ok(handle)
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

fn process_root(process: &ProcessObject) -> Option<usize> {
    let space_key = { *process.space.lock() }?;
    let space = get_space(space_key.slot)?;
    let root = space.inner.lock().space.root_physical();
    Some(root)
}

fn copy_from_process(
    process: &ProcessObject,
    pointer: usize,
    length: usize,
) -> Result<Vec<u8>, i64> {
    let root = process_root(process).ok_or(ERR_BAD_HANDLE)?;
    user::copy_from_user(root, pointer, length).map_err(|error| match error {
        user::UserCopyError::TooLarge => ERR_MESSAGE_TOO_LARGE,
        _ => ERR_BAD_POINTER,
    })
}

fn validate_process_range(
    process: &ProcessObject,
    pointer: usize,
    length: usize,
    writable: bool,
) -> Result<(), i64> {
    let root = process_root(process).ok_or(ERR_BAD_HANDLE)?;
    user::validate_user_range(root, pointer, length, writable).map_err(|error| match error {
        user::UserCopyError::TooLarge => ERR_MESSAGE_TOO_LARGE,
        _ => ERR_BAD_POINTER,
    })
}

fn memory_backing_bytes(memory: &MemoryObject) -> Option<(Vec<u8>, bool)> {
    let backing = memory.backing.lock();
    match &*backing {
        MemoryBacking::Static(bytes) => Some((bytes.to_vec(), false)),
        MemoryBacking::Frames(span) => Some((span.as_slice().to_vec(), true)),
    }
}

fn memory_frame_range(memory: &MemoryObject) -> Option<(usize, usize)> {
    let backing = memory.backing.lock();
    match &*backing {
        MemoryBacking::Static(_) => None,
        MemoryBacking::Frames(span) => Some((span.base(), span.len())),
    }
}

fn with_ring<T>(ring: ObjectKey, body: impl FnOnce(&mut [u8]) -> Option<T>) -> Option<T> {
    let memory = get_memory(ring.slot)?;
    let mut backing = memory.backing.lock();
    match &mut *backing {
        MemoryBacking::Frames(span) => {
            let bytes = span.as_mut_slice();
            if bytes.len() < RING_SIZE {
                None
            } else {
                body(bytes)
            }
        }
        MemoryBacking::Static(_) => None,
    }
}

fn ring_available(ring: ObjectKey) -> Option<u32> {
    with_ring(ring, |bytes| ring_available_completions(bytes))
}

fn ring_free(ring: ObjectKey) -> Option<u32> {
    with_ring(ring, |bytes| ring_free_completions(bytes))
}

fn ring_push(ring: ObjectKey, completion: Completion) -> bool {
    with_ring(ring, |bytes| Some(ring_push_completion(bytes, completion))).unwrap_or(false)
}

fn ring_valid(ring: ObjectKey) -> bool {
    with_ring(ring, |bytes| ring_available_completions(bytes).map(|_| ())).is_some()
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
        if pending.len().saturating_add(bytes.len()) > MAX_LOG_PENDING {
            return Err(ERR_NO_SPACE);
        }
        pending.extend_from_slice(&bytes);
        return Ok(bytes.len());
    }
    let mut seen = Vec::with_capacity(handle_ids.len());
    for id in &handle_ids {
        if seen.contains(id) {
            return Err(ERR_INVALID_ARGUMENT);
        }
        seen.push(*id);
    }
    let mut queue = peer.queue.lock();
    if queue.len() >= MAX_CHANNEL_QUEUE {
        return Err(ERR_NO_SPACE);
    }
    let mut removed = Vec::with_capacity(handle_ids.len());
    {
        let mut handles = process.handles.lock();
        for id in &handle_ids {
            let entry = handles.lookup(*id).ok_or(ERR_BAD_HANDLE)?;
            if entry.rights & RIGHT_TRANSFER != RIGHT_TRANSFER {
                return Err(ERR_ACCESS_DENIED);
            }
            if !object_exists(entry.object) {
                return Err(ERR_BAD_HANDLE);
            }
        }
        for id in &handle_ids {
            let entry = handles.remove(*id).ok_or(ERR_BAD_HANDLE)?;
            removed.push(entry);
        }
    }
    let length = bytes.len();
    queue.push_back(Message {
        bytes,
        handles: removed,
    });
    drop(queue);
    drop(endpoint);
    wake_channel_readers(peer_key);
    Ok(length)
}

enum ReadOutcome {
    Complete(SyscallReturn),
    Blocked,
    Error(i64),
}

fn channel_read_internal(
    process: &ProcessObject,
    channel: ObjectKey,
    data_ptr: usize,
    data_len: usize,
    handles_ptr: usize,
    handle_capacity: usize,
) -> ReadOutcome {
    if data_len > MAX_MESSAGE_BYTES {
        let check = MAX_MESSAGE_BYTES;
        if validate_process_range(process, data_ptr, check, true).is_err() {
            return ReadOutcome::Error(ERR_BAD_POINTER);
        }
    } else if validate_process_range(process, data_ptr, data_len, true).is_err() {
        return ReadOutcome::Error(ERR_BAD_POINTER);
    }
    let copy_handles = handle_capacity.min(MAX_MESSAGE_HANDLES);
    if validate_process_range(process, handles_ptr, copy_handles.saturating_mul(8), true).is_err() {
        return ReadOutcome::Error(ERR_BAD_POINTER);
    }
    let Some(endpoint) = get_channel(channel.slot) else {
        return ReadOutcome::Error(ERR_BAD_HANDLE);
    };
    let root = match process_root(process) {
        Some(root) => root,
        None => return ReadOutcome::Error(ERR_BAD_HANDLE),
    };
    let mut queue = endpoint.queue.lock();
    let Some(message) = queue.front().cloned() else {
        let closed = endpoint.peer_closed.load(Ordering::Acquire);
        return if closed {
            ReadOutcome::Error(ERR_PEER_CLOSED)
        } else {
            ReadOutcome::Blocked
        };
    };
    if message.bytes.len() > data_len {
        return ReadOutcome::Error(ERR_MESSAGE_TOO_LARGE);
    }
    if message.handles.len() > handle_capacity {
        return ReadOutcome::Error(ERR_NO_SPACE);
    }
    if user::copy_to_user(root, data_ptr, &message.bytes).is_err() {
        return ReadOutcome::Error(ERR_BAD_POINTER);
    }
    let free_slots = process.handles.lock().free_slots();
    if free_slots < message.handles.len() {
        return ReadOutcome::Error(ERR_NO_SPACE);
    }
    let Some(message) = queue.pop_front() else {
        return ReadOutcome::Error(ERR_BAD_HANDLE);
    };
    let mut handle_ids = [0u64; MAX_MESSAGE_HANDLES];
    let mut handle_count = 0usize;
    {
        let mut handles = process.handles.lock();
        for entry in message.handles {
            let Some(handle) = handles.insert(entry) else {
                break;
            };
            if let Some(slot) = handle_ids.get_mut(handle_count) {
                *slot = handle;
                handle_count += 1;
            }
        }
    }
    if handle_count > 0 {
        let encoded = encode_handles(handle_ids.get(..handle_count).unwrap_or(&[]));
        if user::copy_to_user(root, handles_ptr, &encoded).is_err() {
            let mut handles = process.handles.lock();
            for handle in handle_ids.iter().take(handle_count) {
                if let Some(entry) = handles.remove(*handle) {
                    release_ref(entry.object);
                }
            }
            return ReadOutcome::Error(ERR_BAD_POINTER);
        }
    }
    ReadOutcome::Complete(SyscallReturn::pair(
        message.bytes.len() as i64,
        handle_count as u64,
    ))
}

fn ring_read_once(
    process: &ProcessObject,
    ring: ObjectKey,
    channel: ObjectKey,
    data_ptr: usize,
    data_len: usize,
    id: u64,
) -> Option<Completion> {
    if data_len > MAX_MESSAGE_BYTES {
        if validate_process_range(process, data_ptr, MAX_MESSAGE_BYTES, true).is_err() {
            return Some(Completion {
                id,
                status: ERR_BAD_POINTER,
                ..Completion::EMPTY
            });
        }
    } else if validate_process_range(process, data_ptr, data_len, true).is_err() {
        return Some(Completion {
            id,
            status: ERR_BAD_POINTER,
            ..Completion::EMPTY
        });
    }
    let Some(endpoint) = get_channel(channel.slot) else {
        return Some(Completion {
            id,
            status: ERR_BAD_HANDLE,
            ..Completion::EMPTY
        });
    };
    let root = match process_root(process) {
        Some(root) => root,
        None => {
            return Some(Completion {
                id,
                status: ERR_BAD_HANDLE,
                ..Completion::EMPTY
            })
        }
    };
    let mut queue = endpoint.queue.lock();
    let Some(message) = queue.front().cloned() else {
        let closed = endpoint.peer_closed.load(Ordering::Acquire);
        return if closed {
            Some(Completion {
                id,
                status: ERR_PEER_CLOSED,
                ..Completion::EMPTY
            })
        } else {
            None
        };
    };
    if message.bytes.len() > data_len {
        return Some(Completion {
            id,
            status: ERR_MESSAGE_TOO_LARGE,
            ..Completion::EMPTY
        });
    }
    let free_slots = process.handles.lock().free_slots();
    if free_slots < message.handles.len() {
        return Some(Completion {
            id,
            status: ERR_NO_SPACE,
            ..Completion::EMPTY
        });
    }
    if user::copy_to_user(root, data_ptr, &message.bytes).is_err() {
        return Some(Completion {
            id,
            status: ERR_BAD_POINTER,
            ..Completion::EMPTY
        });
    }
    let Some(message) = queue.pop_front() else {
        return Some(Completion {
            id,
            status: ERR_BAD_HANDLE,
            ..Completion::EMPTY
        });
    };
    let mut handle_ids = [0u64; MAX_MESSAGE_HANDLES];
    let mut handle_count = 0usize;
    {
        let mut handles = process.handles.lock();
        for entry in message.handles {
            let Some(handle) = handles.insert(entry) else {
                break;
            };
            if let Some(slot) = handle_ids.get_mut(handle_count) {
                *slot = handle;
                handle_count += 1;
            }
        }
    }
    let _ = ring;
    Some(Completion {
        id,
        status: 0,
        length: message.bytes.len() as u64,
        handle_count: handle_count as u32,
        reserved: 0,
        handles: handle_ids,
    })
}

fn push_ring_completion(ring: ObjectKey, completion: Completion) -> bool {
    ring_push(ring, completion)
}

fn complete_pending_ring_ops(
    process_key: SlabKey,
    process: &ProcessObject,
    channel: Option<ObjectKey>,
) {
    loop {
        let pending = {
            let mut state = process.state.lock();
            let Some(index) = state.ring_pending.iter().position(|op| {
                channel.is_none_or(|target| {
                    op.channel.kind == target.kind && op.channel.slot == target.slot
                })
            }) else {
                break;
            };
            state.ring_pending.remove(index)
        };
        let outcome = ring_read_once(
            process,
            pending.ring,
            pending.channel,
            pending.data,
            pending.len,
            pending.id,
        );
        let Some(completion) = outcome else {
            let mut state = process.state.lock();
            state.ring_pending.push(pending);
            break;
        };
        let mut pushed = false;
        for _ in 0..LOG_WRITE_ATTEMPTS {
            if push_ring_completion(pending.ring, completion) {
                pushed = true;
                break;
            }
            let state = process.state.lock();
            if state.state == ProcessState::Dead {
                break;
            }
            drop(state);
            core::hint::spin_loop();
        }
        if !pushed {
            let mut state = process.state.lock();
            if state.state != ProcessState::Dead {
                state.ring_pending.push(pending);
            }
            break;
        }
        let _ = process_key;
    }
    wake_ring_waiters_process(process);
}

fn wake_ring_waiters_process(process: &ProcessObject) {
    let pending = {
        let state = process.state.lock();
        match state.pending {
            Some(PendingOp::RingWait { ring, min_complete }) => Some((ring, min_complete)),
            _ => None,
        }
    };
    let Some((ring, min_complete)) = pending else {
        return;
    };
    let available = ring_available(ring).unwrap_or(0);
    if u64::from(available) >= min_complete {
        let mut state = process.state.lock();
        if state.state != ProcessState::Blocked {
            return;
        }
        if let Some(frame) = state.saved_frame.as_mut() {
            frame.set_result(available as usize, 0);
        }
        state.pending = None;
        state.state = ProcessState::Runnable;
        let cpu = state.last_cpu;
        drop(state);
        let Some(key) = find_process_key(process) else {
            return;
        };
        enqueue_on_cpu(cpu, key, process);
    }
}

fn find_process_key(target: &ProcessObject) -> Option<SlabKey> {
    let target_pointer = target as *const ProcessObject;
    let keys = PROCESSES.lock().keys();
    for key in keys {
        if let Some(candidate) = get_process(key) {
            if core::ptr::eq(Arc::as_ptr(&candidate), target_pointer) {
                return Some(key);
            }
        }
    }
    None
}

fn wake_channel_readers(channel: ObjectKey) {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let Some(process) = get_process(key) else {
            continue;
        };
        let direct = {
            let state = process.state.lock();
            match state.pending {
                Some(PendingOp::ChannelRead {
                    channel: pending_channel,
                    data,
                    len,
                    handles,
                    handle_capacity,
                }) if state.state == ProcessState::Blocked
                    && pending_channel.kind == channel.kind
                    && pending_channel.slot == channel.slot =>
                {
                    Some((pending_channel, data, len, handles, handle_capacity))
                }
                _ => None,
            }
        };
        if let Some((pending_channel, data, len, handles, handle_capacity)) = direct {
            let result = match channel_read_internal(
                &process,
                pending_channel,
                data,
                len,
                handles,
                handle_capacity,
            ) {
                ReadOutcome::Complete(result) => Some(result),
                ReadOutcome::Error(error) => Some(SyscallReturn::error(error)),
                ReadOutcome::Blocked => None,
            };
            if let Some(result) = result {
                let mut state = process.state.lock();
                if state.state == ProcessState::Blocked {
                    if let Some(frame) = state.saved_frame.as_mut() {
                        frame.set_result(result.value as usize, result.extra as usize);
                    }
                    state.pending = None;
                    state.state = ProcessState::Runnable;
                    let cpu = state.last_cpu;
                    drop(state);
                    enqueue_on_cpu(cpu, key, &process);
                }
            }
        }
        complete_pending_ring_ops(key, &process, Some(channel));
    }
}

fn wake_event_waiters(event: ObjectKey) {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let Some(process) = get_process(key) else {
            continue;
        };
        let waiting = {
            let state = process.state.lock();
            state.state == ProcessState::Blocked
                && matches!(
                    state.pending,
                    Some(PendingOp::EventWait { event: pending_event })
                        if pending_event.kind == event.kind && pending_event.slot == event.slot
                )
        };
        if !waiting {
            continue;
        }
        let Some(event_object) = get_event(event.slot) else {
            continue;
        };
        let claimed = event_object
            .signaled
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_sub(1)
            })
            .is_ok();
        if !claimed {
            continue;
        }
        let mut state = process.state.lock();
        if state.state != ProcessState::Blocked {
            event_object
                .signaled
                .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    value.checked_add(1)
                })
                .ok();
            continue;
        }
        if let Some(frame) = state.saved_frame.as_mut() {
            frame.set_result(0, 0);
        }
        state.pending = None;
        state.state = ProcessState::Runnable;
        let cpu = state.last_cpu;
        drop(state);
        enqueue_on_cpu(cpu, key, &process);
    }
}

fn wake_process_waiters(dead_key: SlabKey, exit_code: i64) {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let Some(process) = get_process(key) else {
            continue;
        };
        let waiting = {
            let state = process.state.lock();
            state.state == ProcessState::Blocked
                && matches!(
                    state.pending,
                    Some(PendingOp::ProcessWait { target })
                        if target.kind == ObjectKind::Process && target.slot == dead_key
                )
        };
        if !waiting {
            continue;
        }
        let mut state = process.state.lock();
        if state.state != ProcessState::Blocked {
            continue;
        }
        if let Some(frame) = state.saved_frame.as_mut() {
            frame.set_result(exit_code as usize, 0);
        }
        state.pending = None;
        state.state = ProcessState::Runnable;
        let cpu = state.last_cpu;
        drop(state);
        enqueue_on_cpu(cpu, key, &process);
    }
}

fn cleanup_process_resources(key: SlabKey) {
    let Some(process) = get_process(key) else {
        return;
    };
    if process.resources_cleaned.swap(true, Ordering::AcqRel) {
        return;
    }
    let entries = {
        let mut handles = process.handles.lock();
        handles.take_all()
    };
    for entry in entries {
        release_ref(entry.object);
    }
    let space = { process.space.lock().take() };
    let thread = { process.thread.lock().take() };
    if let Some(thread_key) = thread {
        let _ = THREADS.lock().remove(thread_key.slot);
    }
    if let Some(space_key) = space {
        let removed = SPACES.lock().remove(space_key.slot);
        drop(removed);
    }
}

fn cleanup_dead_processes() {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let dead = get_process(key)
            .is_some_and(|process| process.state.lock().state == ProcessState::Dead);
        if dead {
            cleanup_process_resources(key);
        }
    }
}

fn reap_pinned() {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let remove = get_process(key).is_some_and(|process| {
            process.pinned && process.state.lock().state == ProcessState::Dead
        });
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
        let saved = framework::arch::disable_interrupts();
        framework::console::write(&bytes);
        framework::arch::restore_interrupts(saved);
    }
}

fn mark_process_dead(key: SlabKey, code: i64, faulted: bool) {
    let Some(process) = get_process(key) else {
        return;
    };
    {
        let mut state = process.state.lock();
        if state.state == ProcessState::Dead {
            return;
        }
        state.exit_code = code;
        state.faulted = faulted;
        state.saved_frame = None;
        state.pending = None;
        state.ring_pending.clear();
        state.queued_on = None;
    }
    if faulted {
        FAULT_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    framework::user::switch_to_kernel_page_tables();
    cleanup_process_resources(key);
    {
        let mut state = process.state.lock();
        state.state = ProcessState::Dead;
    }
    wake_process_waiters(key, code);
    notify_all_cpus();
}

fn notify_all_cpus() {
    let current = cpu::current_id();
    for id in 0..cpu::count().min(MAX_CPUS) {
        if id != current && cpu::is_online(id) {
            let _ = framework::ipi::send(id);
        }
    }
}

fn current_process_key(cpu: usize) -> Option<SlabKey> {
    cpu_scheduler(cpu).and_then(|scheduler| *scheduler.current.lock())
}

fn enqueue_on_cpu(cpu: usize, key: SlabKey, process: &ProcessObject) {
    let Some(index) = cpu_scheduler(cpu) else {
        return;
    };
    {
        let mut state = process.state.lock();
        if state.state != ProcessState::Runnable {
            state.queued_on = None;
            return;
        }
        if let Some(queued) = state.queued_on {
            if queued != cpu {
                state.queued_on = None;
            } else {
                return;
            }
        }
        state.queued_on = Some(cpu);
        state.last_cpu = cpu;
    }
    if index.queue.lock().iter().all(|queued| *queued != key) {
        index.queue.lock().push_back(key);
    }
    if index.idle.load(Ordering::Acquire) {
        let _ = framework::ipi::send(cpu);
    }
}

fn place_runnable(cpu: usize, key: SlabKey, process: &ProcessObject) {
    enqueue_on_cpu(cpu, key, process);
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
        UserEvent::Fault => {
            if let Some(key) = current_process_key(cpu) {
                mark_process_dead(key, EXIT_FAULT, true);
            }
            UserAction::Leave
        }
        UserEvent::Interrupt => {
            if cpu_scheduler(cpu)
                .is_some_and(|scheduler| scheduler.preempt.swap(false, Ordering::AcqRel))
            {
                reschedule_current(cpu, frame, true);
                UserAction::Leave
            } else {
                UserAction::Resume
            }
        }
        UserEvent::Syscall => match dispatch_syscall(cpu, frame) {
            DispatchOutcome::Return(result) => {
                frame.set_result(result.value as usize, result.extra as usize);
                if cpu_scheduler(cpu)
                    .is_some_and(|scheduler| scheduler.preempt.swap(false, Ordering::AcqRel))
                {
                    reschedule_current(cpu, frame, true);
                    UserAction::Leave
                } else {
                    UserAction::Resume
                }
            }
            DispatchOutcome::Block | DispatchOutcome::Leave => UserAction::Leave,
        },
    }
}

fn reschedule_current(cpu: usize, frame: &TrapFrame, full_slice: bool) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let key = { scheduler.current.lock().take() };
    let Some(key) = key else {
        return;
    };
    timer::set_tick_deadline(cpu, None);
    let Some(process) = get_process(key) else {
        return;
    };
    if full_slice {
        PREEMPTION_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    let target = {
        let mut state = process.state.lock();
        if state.state == ProcessState::Dead {
            state.queued_on = None;
            return;
        }
        state.saved_frame = Some(*frame);
        state.state = ProcessState::Runnable;
        state.last_cpu = cpu;
        state.queued_on = None;
        if full_slice {
            state.full_slices = state.full_slices.saturating_add(1);
            if !state.promoted && state.full_slices >= policy::PROMOTE_AFTER_FULL_SLICES {
                if let Some(target) = policy::choose_promotion(cpu) {
                    state.promoted = true;
                    PROMOTION_COUNT.fetch_add(1, Ordering::AcqRel);
                    target
                } else {
                    cpu
                }
            } else {
                cpu
            }
        } else {
            cpu
        }
    };
    if target != cpu {
        MIGRATION_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    enqueue_on_cpu(target, key, &process);
}

fn dispatch_syscall(cpu: usize, frame: &mut TrapFrame) -> DispatchOutcome {
    let number = frame.syscall_number() as u64;
    let args = frame.syscall_args();
    let Some(process_key) = current_process_key(cpu) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let Some(process) = get_process(process_key) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    if number == SYSCALL_EXIT {
        let code = args[0] as i64;
        if !(0..=255).contains(&code) && code != EXIT_FAULT {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
        if let Some(scheduler) = cpu_scheduler(cpu) {
            let _ = scheduler.current.lock().take();
        }
        mark_process_dead(process_key, code, false);
        return DispatchOutcome::Leave;
    }
    if number == SYSCALL_YIELD {
        if let Some(scheduler) = cpu_scheduler(cpu) {
            let _ = scheduler.current.lock().take();
        }
        timer::set_tick_deadline(cpu, None);
        {
            let mut state = process.state.lock();
            state.saved_frame = Some(*frame);
            state.state = ProcessState::Runnable;
        }
        enqueue_on_cpu(cpu, process_key, &process);
        return DispatchOutcome::Leave;
    }
    match number {
        SYSCALL_CHANNEL_CREATE => syscall_channel_create(&process),
        SYSCALL_CHANNEL_WRITE => syscall_channel_write(&process, frame, args),
        SYSCALL_CHANNEL_READ => syscall_channel_read(&process, frame, args),
        SYSCALL_HANDLE_DUPLICATE => syscall_handle_duplicate(&process, args),
        SYSCALL_HANDLE_CLOSE => syscall_handle_close(&process, args),
        SYSCALL_HANDLE_RIGHTS => syscall_handle_rights(&process, args),
        SYSCALL_MEMORY_CREATE => syscall_memory_create(&process, args),
        SYSCALL_MEMORY_MAP => syscall_memory_map(&process, args),
        SYSCALL_RING_ENTER => syscall_ring_enter(&process, frame, args),
        SYSCALL_EVENT_CREATE => syscall_event_create(&process),
        SYSCALL_EVENT_WAIT => syscall_event_wait(&process, frame, args),
        SYSCALL_EVENT_SIGNAL => syscall_event_signal(&process, args),
        SYSCALL_SPAWN => syscall_spawn(&process, args),
        SYSCALL_PROCESS_WAIT => syscall_process_wait(&process, frame, args),
        _ => DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
    }
}

fn syscall_channel_create(process: &ProcessObject) -> DispatchOutcome {
    let first_key = match CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: false,
        kernel_owned: false,
    })) {
        Some(key) => key,
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY)),
    };
    let second_key = match CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: false,
        kernel_owned: false,
    })) {
        Some(key) => key,
        None => {
            let removed = CHANNELS.lock().remove(first_key);
            drop(removed);
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
        }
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
                let removed = process.handles.lock().remove(first_handle);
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
    let data_len = args[2];
    let handle_count = args[4];
    if data_len > MAX_MESSAGE_BYTES || handle_count > MAX_MESSAGE_HANDLES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_MESSAGE_TOO_LARGE));
    }
    let bytes = match copy_from_process(process, args[1], data_len) {
        Ok(bytes) => bytes,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let handle_ids = if handle_count == 0 {
        Vec::new()
    } else {
        let handle_bytes = match copy_from_process(process, args[3], handle_count.saturating_mul(8))
        {
            Ok(bytes) => bytes,
            Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
        };
        match decode_handles(&handle_bytes) {
            Some(ids) if ids.len() == handle_count => ids,
            _ => return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
        }
    };
    match channel_write_internal(process, args[0] as u64, bytes, handle_ids) {
        Ok(length) => DispatchOutcome::Return(SyscallReturn::ok(length as i64)),
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

fn syscall_channel_read(
    process: &ProcessObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let channel_handle = args[0] as u64;
    let channel = match lookup_handle(process, channel_handle, RIGHT_READ) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if channel.kind != ObjectKind::Channel {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    }
    match channel_read_internal(process, channel, args[1], args[2], args[3], args[4]) {
        ReadOutcome::Complete(result) => DispatchOutcome::Return(result),
        ReadOutcome::Error(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
        ReadOutcome::Blocked => {
            let mut state = process.state.lock();
            state.pending = Some(PendingOp::ChannelRead {
                channel,
                data: args[1],
                len: args[2],
                handles: args[3],
                handle_capacity: args[4],
            });
            state.saved_frame = Some(*frame);
            state.state = ProcessState::Blocked;
            DispatchOutcome::Block
        }
    }
}

fn syscall_handle_duplicate(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let requested = u32::try_from(args[1]).unwrap_or(u32::MAX);
    let entry = match lookup_handle(process, handle, RIGHT_DUPLICATE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let allowed = allowed_rights(entry.object.kind);
    if requested == 0 || requested & !allowed != 0 || requested & !entry.rights != 0 {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_ACCESS_DENIED));
    }
    match insert_handle_for(process, entry.object, requested, true) {
        Ok(handle) => DispatchOutcome::Return(SyscallReturn::ok(handle as i64)),
        Err(error) => DispatchOutcome::Return(SyscallReturn::error(error)),
    }
}

fn syscall_handle_close(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let entry = {
        let mut handles = process.handles.lock();
        handles.remove(handle)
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
    let Some(span) = FrameSpan::allocate(pages) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let Some(slot) = MEMORIES.lock().insert(Arc::new(MemoryObject {
        backing: SpinLock::new(MemoryBacking::Frames(span)),
        refs: AtomicU32::new(1),
    })) else {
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
    let handle = args[0] as u64;
    let memory = match lookup_handle(process, handle, RIGHT_MAP) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if memory.kind != ObjectKind::Memory {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let Some(memory_object) = get_memory(memory.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let Some((base, len)) = memory_frame_range(&memory_object) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    let Some(space_key) = *process.space.lock() else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let Some(space) = get_space(space_key.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let va = {
        let mut inner = space.inner.lock();
        let Some(va) = inner
            .next_map_va
            .checked_add(PAGE_SIZE - 1)
            .map(|value| value & !(PAGE_SIZE - 1))
        else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        };
        if va == 0 {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        }
        if let Err(error) = inner.space.map_range(va, base, len, Mapping::UserReadWrite) {
            let code = match error {
                framework::user::UserError::PageTable(_) => ERR_NO_SPACE,
                _ => ERR_INVALID_ARGUMENT,
            };
            return DispatchOutcome::Return(SyscallReturn::error(code));
        }
        let Some(next) = va.checked_add(len) else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        };
        inner.next_map_va = next;
        inner.mapped_memories.push(memory);
        va
    };
    add_ref(memory);
    DispatchOutcome::Return(SyscallReturn::ok(va as i64))
}

fn syscall_event_create(process: &ProcessObject) -> DispatchOutcome {
    let Some(slot) = EVENTS.lock().insert(Arc::new(EventObject {
        signaled: AtomicU32::new(0),
        refs: AtomicU32::new(1),
    })) else {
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

fn syscall_event_signal(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    let handle = args[0] as u64;
    let event = match lookup_handle(process, handle, RIGHT_SIGNAL) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(event_object) = get_event(event.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    event_object.signaled.fetch_add(1, Ordering::AcqRel);
    wake_event_waiters(event);
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_event_wait(
    process: &ProcessObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let event = match lookup_handle(process, handle, RIGHT_WAIT) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(event_object) = get_event(event.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    if event_object
        .signaled
        .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_sub(1)
        })
        .is_ok()
    {
        return DispatchOutcome::Return(SyscallReturn::ok(0));
    }
    let mut state = process.state.lock();
    state.pending = Some(PendingOp::EventWait { event });
    state.saved_frame = Some(*frame);
    state.state = ProcessState::Blocked;
    DispatchOutcome::Block
}

fn retry_ring_pending_for_ring(ring: ObjectKey) {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let Some(process) = get_process(key) else {
            continue;
        };
        complete_pending_ring_ops(key, &process, None);
        let _ = ring;
    }
    wake_ring_waiters_all();
}

fn wake_ring_waiters_all() {
    let keys = PROCESSES.lock().keys();
    for key in keys {
        let Some(process) = get_process(key) else {
            continue;
        };
        wake_ring_waiters_process(&process);
    }
}

fn syscall_ring_enter(
    process: &ProcessObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let ring_handle = args[0] as u64;
    let min_complete = args[1] as u64;
    let ring = match lookup_handle(process, ring_handle, RIGHT_WRITE) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if ring.kind != ObjectKind::Memory || !ring_valid(ring) {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    retry_ring_pending_for_ring(ring);
    loop {
        let Some(free) = ring_free(ring) else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        };
        if free == 0 {
            break;
        }
        let submission = with_ring(ring, |bytes| {
            let header = RingHeader::read(bytes)?;
            if header.magic != RING_MAGIC || header.version != RING_VERSION {
                return None;
            }
            if header.submit_head == header.submit_tail {
                return Some(None);
            }
            ring_take_submission(bytes).map(Some)
        });
        let submission = match submission {
            Some(Some(submission)) => submission,
            Some(None) => break,
            None => return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
        };
        if submission.opcode == RING_OP_CHANNEL_WRITE {
            let length = submission.length as usize;
            let handle_count = submission.flags as usize;
            let completion = if length > MAX_MESSAGE_BYTES || handle_count > MAX_MESSAGE_HANDLES {
                Completion {
                    id: submission.id,
                    status: ERR_MESSAGE_TOO_LARGE,
                    ..Completion::EMPTY
                }
            } else {
                let bytes = match copy_from_process(process, submission.buffer as usize, length) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        if !push_ring_completion(
                            ring,
                            Completion {
                                id: submission.id,
                                status: error,
                                ..Completion::EMPTY
                            },
                        ) {
                            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
                        }
                        continue;
                    }
                };
                let handle_ids = if handle_count == 0 {
                    Ok(Vec::new())
                } else {
                    copy_from_process(
                        process,
                        submission.reserved as usize,
                        handle_count.saturating_mul(8),
                    )
                    .and_then(|raw| decode_handles(&raw).ok_or(ERR_INVALID_ARGUMENT))
                };
                match handle_ids {
                    Err(error) => Completion {
                        id: submission.id,
                        status: error,
                        ..Completion::EMPTY
                    },
                    Ok(handle_ids) => {
                        match channel_write_internal(process, submission.channel, bytes, handle_ids)
                        {
                            Ok(written) => Completion {
                                id: submission.id,
                                status: 0,
                                length: written as u64,
                                ..Completion::EMPTY
                            },
                            Err(error) => Completion {
                                id: submission.id,
                                status: error,
                                ..Completion::EMPTY
                            },
                        }
                    }
                }
            };
            if !push_ring_completion(ring, completion) {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
            }
            continue;
        }
        if submission.opcode != RING_OP_CHANNEL_READ {
            let completion = Completion {
                id: submission.id,
                status: ERR_UNSUPPORTED,
                ..Completion::EMPTY
            };
            if !push_ring_completion(ring, completion) {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
            }
            continue;
        }
        let channel_handle = submission.channel;
        let channel = match lookup_handle(process, channel_handle, RIGHT_READ) {
            Ok(entry) if entry.object.kind == ObjectKind::Channel => entry.object,
            Ok(_) => {
                let _ = push_ring_completion(
                    ring,
                    Completion {
                        id: submission.id,
                        status: ERR_BAD_HANDLE,
                        ..Completion::EMPTY
                    },
                );
                continue;
            }
            Err(error) => {
                let _ = push_ring_completion(
                    ring,
                    Completion {
                        id: submission.id,
                        status: error,
                        ..Completion::EMPTY
                    },
                );
                continue;
            }
        };
        let buffer = usize::try_from(submission.buffer).unwrap_or(usize::MAX);
        let buffer_len = usize::try_from(submission.length).unwrap_or(usize::MAX);
        match ring_read_once(process, ring, channel, buffer, buffer_len, submission.id) {
            Some(completion) => {
                if !push_ring_completion(ring, completion) {
                    return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
                }
            }
            None => {
                let mut state = process.state.lock();
                state.ring_pending.push(RingPending {
                    ring,
                    channel,
                    data: buffer,
                    len: buffer_len,
                    id: submission.id,
                });
            }
        }
    }
    let available = ring_available(ring).unwrap_or(0);
    let has_pending = process
        .state
        .lock()
        .ring_pending
        .iter()
        .any(|pending| pending.ring.kind == ring.kind && pending.ring.slot == ring.slot);
    if min_complete > u64::from(available) && has_pending {
        let mut state = process.state.lock();
        state.pending = Some(PendingOp::RingWait { ring, min_complete });
        state.saved_frame = Some(*frame);
        state.state = ProcessState::Blocked;
        return DispatchOutcome::Block;
    }
    DispatchOutcome::Return(SyscallReturn::ok(i64::from(available)))
}

fn syscall_process_wait(
    process: &ProcessObject,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let target = match lookup_handle(process, handle, RIGHT_WAIT) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if target.kind != ObjectKind::Process {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let Some(target_process) = get_process(target.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    {
        let target_state = target_process.state.lock();
        if target_state.state == ProcessState::Dead {
            return DispatchOutcome::Return(SyscallReturn::ok(target_state.exit_code));
        }
    }
    if process.pid == target_process.pid {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let mut state = process.state.lock();
    state.pending = Some(PendingOp::ProcessWait { target });
    state.saved_frame = Some(*frame);
    state.state = ProcessState::Blocked;
    DispatchOutcome::Block
}

fn load_user_space(image: &[u8]) -> Result<(AddressSpaceObject, usize, usize), i64> {
    let loaded = elf::load_image(image).map_err(|error| match error {
        ElfError::OutOfMemory => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::OutOfMemory) => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::PageTable(_)) => ERR_NO_SPACE,
        _ => ERR_INVALID_ARGUMENT,
    })?;
    Ok((
        AddressSpaceObject {
            inner: SpinLock::new(AddressSpaceInner {
                space: loaded.space,
                _owned: loaded.frames,
                mapped_memories: Vec::new(),
                next_map_va: USER_MMAP_BASE,
            }),
        },
        loaded.entry,
        loaded.stack,
    ))
}

fn create_process_from_image(
    image: &[u8],
    initial_handles: Vec<HandleEntry>,
    arg: u64,
    pinned: bool,
) -> Result<(ObjectKey, u64), i64> {
    let (address_space, entry, stack) = load_user_space(image)?;
    let Some(space_slot) = SPACES.lock().insert(Arc::new(address_space)) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(thread_slot) = THREADS.lock().insert(()) else {
        let removed = SPACES.lock().remove(space_slot);
        drop(removed);
        return Err(ERR_NO_MEMORY);
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
    let process = Arc::new(ProcessObject::new(pid, pinned));
    {
        *process.space.lock() = Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot));
        *process.thread.lock() = Some(ObjectKey::new(ObjectKind::Thread, thread_slot));
        let mut handles = process.handles.lock();
        for entry in initial_handles {
            if handles.insert(entry).is_none() {
                let _ = THREADS.lock().remove(thread_slot);
                let _ = SPACES.lock().remove(space_slot);
                return Err(ERR_NO_SPACE);
            }
        }
        let mut state = process.state.lock();
        state.saved_frame = Some(TrapFrame::user(entry, stack, arg as usize, 0));
        state.state = ProcessState::Runnable;
    }
    let Some(slot) = PROCESSES.lock().insert(Arc::clone(&process)) else {
        let _ = THREADS.lock().remove(thread_slot);
        let _ = SPACES.lock().remove(space_slot);
        return Err(ERR_NO_MEMORY);
    };
    Ok((ObjectKey::new(ObjectKind::Process, slot), pid))
}

fn start_created_process(slot: SlabKey, process: &ProcessObject, placement: Option<usize>) {
    let cpu = placement.unwrap_or_else(policy::choose_new_cpu);
    let min_capacity = policy::online_cpus()
        .into_iter()
        .map(|id| cpu::capacity(id).max(1))
        .min()
        .unwrap_or(0);
    if cpu::capacity(cpu).max(1) == min_capacity {
        SMALL_PLACEMENT_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    place_runnable(cpu, slot, process);
}

fn spawn_kernel_process(image: &[u8], arg: u64, with_log: bool) -> Result<SlabKey, i64> {
    let (space_key, pid) = create_process_from_image(image, Vec::new(), arg, true)?;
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
    start_created_process(key, &process, None);
    let _ = pid;
    Ok(key)
}

fn create_log_channel(process: &ProcessObject) -> Result<u64, i64> {
    let Some(sink_slot) = CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: true,
        kernel_owned: true,
    })) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(user_slot) = CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: false,
        kernel_owned: false,
    })) else {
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
    match insert_handle_for(process, user_key, RIGHT_WRITE, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let _ = CHANNELS.lock().remove(sink_slot);
            let _ = CHANNELS.lock().remove(user_slot);
            Err(error)
        }
    }
}

#[cfg(feature = "console-shell")]
fn create_key_channel(process: &ProcessObject) -> Result<u64, i64> {
    let Some(source_slot) = CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: false,
        kernel_owned: true,
    })) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(user_slot) = CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
        peer: SpinLock::new(None),
        peer_closed: AtomicBool::new(false),
        queue: SpinLock::new(VecDeque::new()),
        refs: AtomicU32::new(1),
        log_sink: false,
        kernel_owned: false,
    })) else {
        let removed = CHANNELS.lock().remove(source_slot);
        drop(removed);
        return Err(ERR_NO_MEMORY);
    };
    let source_key = ObjectKey::new(ObjectKind::Channel, source_slot);
    let user_key = ObjectKey::new(ObjectKind::Channel, user_slot);
    if let Some(source) = get_channel(source_slot) {
        *source.peer.lock() = Some(user_key);
    }
    if let Some(user) = get_channel(user_slot) {
        *user.peer.lock() = Some(source_key);
    }
    let handle = match insert_handle_for(process, user_key, RIGHT_READ, false) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = CHANNELS.lock().remove(source_slot);
            let _ = CHANNELS.lock().remove(user_slot);
            return Err(error);
        }
    };
    let previous = KEY_SOURCE.lock().replace(source_key);
    if let Some(previous) = previous {
        release_channel_ref(previous.slot);
    }
    Ok(handle)
}

#[cfg(feature = "console-shell")]
pub fn inject_key(byte: u8) -> bool {
    let source_key = match *KEY_SOURCE.lock() {
        Some(key) => key,
        None => return false,
    };
    let Some(source) = get_channel(source_key.slot) else {
        *KEY_SOURCE.lock() = None;
        return false;
    };
    let Some(peer_key) = *source.peer.lock() else {
        return false;
    };
    let Some(peer) = get_channel(peer_key.slot) else {
        return false;
    };
    if peer.peer_closed.load(Ordering::Acquire) {
        return false;
    }
    let pushed = {
        let mut queue = peer.queue.lock();
        if queue.len() >= MAX_CHANNEL_QUEUE {
            false
        } else {
            queue.push_back(Message {
                bytes: alloc::vec![byte],
                handles: Vec::new(),
            });
            true
        }
    };
    drop(source);
    if pushed {
        wake_channel_readers(peer_key);
    }
    pushed
}

#[cfg(feature = "console-shell")]
pub fn close_key_channel() {
    let source = KEY_SOURCE.lock().take();
    if let Some(source) = source {
        release_channel_ref(source.slot);
    }
}

#[cfg(feature = "console-shell")]
pub fn spawn_shell_process(image: &'static [u8]) -> Result<SlabKey, i64> {
    let (process_key, _pid) = create_process_from_image(image, Vec::new(), 0, true)?;
    let key = process_key.slot;
    let Some(process) = get_process(key) else {
        return Err(ERR_BAD_HANDLE);
    };
    if let Err(error) = create_log_channel(&process) {
        cleanup_process_resources(key);
        let removed = PROCESSES.lock().remove(key);
        drop(removed);
        return Err(error);
    }
    if let Err(error) = create_key_channel(&process) {
        cleanup_process_resources(key);
        let removed = PROCESSES.lock().remove(key);
        drop(removed);
        return Err(error);
    }
    start_created_process(key, &process, None);
    Ok(key)
}

#[cfg(feature = "console-shell")]
pub fn serve_shell(
    cpu: usize,
    key: SlabKey,
    deadline: u64,
    mut poll_key: impl FnMut() -> Option<u8>,
) -> bool {
    let mut closing = false;
    loop {
        let dead =
            get_process(key).is_none_or(|process| process.state.lock().state == ProcessState::Dead);
        if dead {
            break;
        }
        if let Some(next) = pop_runnable(cpu) {
            run_process(cpu, next);
            flush_log_pending();
            continue;
        }
        cleanup_dead_processes();
        flush_log_pending();
        if get_process(key).is_none_or(|process| process.state.lock().state == ProcessState::Dead) {
            break;
        }
        if !closing {
            if let Some(byte) = poll_key() {
                let _ = inject_key(byte);
                continue;
            }
            if framework::arch::timer_counter() >= deadline {
                close_key_channel();
                closing = true;
                continue;
            }
        }
        let now = framework::arch::timer_counter();
        let poll_ticks =
            timer::duration_to_ticks(Timer::frequency_hz(), Duration::from_millis(10)).max(1);
        let next_deadline = if closing {
            now.saturating_add(poll_ticks)
        } else {
            deadline.min(now.saturating_add(poll_ticks))
        };
        timer::set_tick_deadline(cpu, Some(next_deadline));
        framework::arch::enable_interrupts();
        framework::arch::wait_for_interrupt();
        timer::set_tick_deadline(cpu, None);
    }
    flush_log_pending();
    close_key_channel();
    let ok = get_process(key).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
    reap_pinned();
    ok
}

fn create_memory_object(
    process: &ProcessObject,
    bytes: &'static [u8],
    rights: u32,
) -> Result<u64, i64> {
    let Some(slot) = MEMORIES.lock().insert(Arc::new(MemoryObject {
        backing: SpinLock::new(MemoryBacking::Static(bytes)),
        refs: AtomicU32::new(1),
    })) else {
        return Err(ERR_NO_MEMORY);
    };
    let object = ObjectKey::new(ObjectKind::Memory, slot);
    match insert_handle_for(process, object, rights, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let removed = MEMORIES.lock().remove(slot);
            drop(removed);
            Err(error)
        }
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
    let image_entry = match lookup_handle(process, image_handle, RIGHT_EXECUTE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if image_entry.object.kind != ObjectKind::Memory {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let image = match get_memory(image_entry.object.slot)
        .and_then(|memory| memory_backing_bytes(&memory))
    {
        Some((bytes, _)) => bytes,
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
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
        match lookup_handle(process, *id, RIGHT_TRANSFER) {
            Ok(entry) => initial_entries.push(entry),
            Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
        }
    }
    let (child, pid) = match create_process_from_image(&image, initial_entries, arg, false) {
        Ok(child) => child,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    {
        let mut handles = process.handles.lock();
        for id in &handle_ids {
            let _ = handles.remove(*id);
        }
        let _ = handles.remove(image_handle);
    }
    release_ref(image_entry.object);
    let process_handle = match insert_handle_for(process, child, PROCESS_DEFAULT_RIGHTS, true) {
        Ok(handle) => handle,
        Err(error) => {
            cleanup_process_resources(child.slot);
            let removed = PROCESSES.lock().remove(child.slot);
            drop(removed);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    if let Some(child_process) = get_process(child.slot) {
        start_created_process(child.slot, &child_process, None);
    }
    DispatchOutcome::Return(SyscallReturn::pair(process_handle as i64, pid))
}

fn pop_runnable(cpu: usize) -> Option<SlabKey> {
    let scheduler = cpu_scheduler(cpu)?;
    loop {
        let key = { scheduler.queue.lock().pop_front()? };
        let Some(process) = get_process(key) else {
            continue;
        };
        let mut state = process.state.lock();
        if state.state != ProcessState::Runnable || state.queued_on != Some(cpu) {
            continue;
        }
        state.queued_on = None;
        state.last_cpu = cpu;
        drop(state);
        return Some(key);
    }
}

fn run_process(cpu: usize, key: SlabKey) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    let Some(process) = get_process(key) else {
        return;
    };
    let (root, frame) = {
        let mut state = process.state.lock();
        if state.state != ProcessState::Runnable {
            return;
        }
        let Some(frame) = state.saved_frame.take() else {
            state.state = ProcessState::Blocked;
            return;
        };
        let root = match process_root(&process) {
            Some(root) => root,
            None => {
                state.saved_frame = Some(frame);
                state.state = ProcessState::Dead;
                return;
            }
        };
        (root, frame)
    };
    *scheduler.current.lock() = Some(key);
    scheduler.idle.store(false, Ordering::Release);
    scheduler.preempt.store(false, Ordering::Release);
    let frequency = Timer::frequency_hz();
    if frequency > 0 {
        let ticks =
            timer::duration_to_ticks(frequency, Duration::from_millis(policy::SLICE_MS)).max(1);
        let deadline = framework::arch::timer_counter().saturating_add(ticks);
        timer::set_tick_deadline(cpu, Some(deadline));
    }
    framework::arch::enable_interrupts();
    let _ = user::enter_user(root, &frame);
    timer::set_tick_deadline(cpu, None);
    let _ = scheduler.current.lock().take();
    let _ = process;
}

fn idle_cpu(cpu: usize) {
    let Some(scheduler) = cpu_scheduler(cpu) else {
        return;
    };
    timer::set_tick_deadline(cpu, None);
    scheduler.idle.store(true, Ordering::Release);
    if !scheduler.queue.lock().is_empty() {
        scheduler.idle.store(false, Ordering::Release);
        return;
    }
    if !Timer::cpu_programmed(cpu) {
        TICKLESS_IDLE_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    framework::arch::enable_interrupts();
    framework::arch::wait_for_interrupt();
    scheduler.idle.store(false, Ordering::Release);
}

fn wait_for_process_key(cpu: usize, key: SlabKey) -> bool {
    loop {
        if let Some(process) = get_process(key) {
            let state = process.state.lock();
            if state.state == ProcessState::Dead {
                drop(state);
                flush_log_pending();
                return true;
            }
        } else {
            return false;
        }
        if let Some(next) = pop_runnable(cpu) {
            run_process(cpu, next);
            continue;
        }
        cleanup_dead_processes();
        flush_log_pending();
        if let Some(process) = get_process(key) {
            if process.state.lock().state == ProcessState::Dead {
                flush_log_pending();
                return true;
            }
        }
        idle_cpu(cpu);
    }
}

fn secondary_loop_inner(cpu: usize) {
    loop {
        if let Some(next) = pop_runnable(cpu) {
            run_process(cpu, next);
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
                if !cpu_scheduler(cpu).is_some_and(|scheduler| scheduler.queue.lock().is_empty()) {
                    break;
                }
            }
            BACKGROUND_BUSY_CPUS.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        idle_cpu(cpu);
    }
}

pub fn secondary_loop(cpu: usize) -> ! {
    secondary_loop_inner(cpu);
    loop {
        framework::arch::wait_for_interrupt();
    }
}

pub fn set_background_busy(busy: bool) -> usize {
    BACKGROUND_BUSY.store(busy, Ordering::Release);
    if busy {
        let mut targeted = 0usize;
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
}

pub fn warm_up() {
    for id in 0..cpu::count().min(MAX_CPUS) {
        if let Some(scheduler) = cpu_scheduler(id) {
            let mut queue = scheduler.queue.lock();
            for _ in 0..8 {
                queue.push_back(SlabKey {
                    index: u32::MAX,
                    generation: 0,
                });
            }
            for _ in 0..8 {
                let _ = queue.pop_front();
            }
        }
    }
    let process_keys = (0..4)
        .filter_map(|_| {
            PROCESSES
                .lock()
                .insert(Arc::new(ProcessObject::new(0, false)))
        })
        .collect::<Vec<_>>();
    let thread_keys = (0..4)
        .filter_map(|_| THREADS.lock().insert(()))
        .collect::<Vec<_>>();
    let space_keys = (0..4)
        .filter_map(|_| {
            let space = UserSpace::new().ok()?;
            SPACES.lock().insert(Arc::new(AddressSpaceObject {
                inner: SpinLock::new(AddressSpaceInner {
                    space,
                    _owned: Vec::new(),
                    mapped_memories: Vec::new(),
                    next_map_va: USER_MMAP_BASE,
                }),
            }))
        })
        .collect::<Vec<_>>();
    let memory_keys = (0..4)
        .filter_map(|_| {
            MEMORIES.lock().insert(Arc::new(MemoryObject {
                backing: SpinLock::new(MemoryBacking::Static(&[])),
                refs: AtomicU32::new(1),
            }))
        })
        .collect::<Vec<_>>();
    let channel_keys = (0..4)
        .filter_map(|_| {
            CHANNELS.lock().insert(Arc::new(ChannelEndpointObject {
                peer: SpinLock::new(None),
                peer_closed: AtomicBool::new(false),
                queue: SpinLock::new(VecDeque::new()),
                refs: AtomicU32::new(1),
                log_sink: false,
                kernel_owned: false,
            }))
        })
        .collect::<Vec<_>>();
    let event_keys = (0..4)
        .filter_map(|_| {
            EVENTS.lock().insert(Arc::new(EventObject {
                signaled: AtomicU32::new(0),
                refs: AtomicU32::new(1),
            }))
        })
        .collect::<Vec<_>>();
    for key in process_keys {
        let removed = PROCESSES.lock().remove(key);
        drop(removed);
    }
    for key in thread_keys {
        let _ = THREADS.lock().remove(key);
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
}

pub fn run_init_scenario(init_image: &'static [u8], child_image: &'static [u8]) -> bool {
    let (address_space, entry, stack) = match load_user_space(init_image) {
        Ok(loaded) => loaded,
        Err(_) => return false,
    };
    let Some(space_slot) = SPACES.lock().insert(Arc::new(address_space)) else {
        return false;
    };
    let Some(thread_slot) = THREADS.lock().insert(()) else {
        let removed = SPACES.lock().remove(space_slot);
        drop(removed);
        return false;
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
    let process = Arc::new(ProcessObject::new(pid, true));
    *process.space.lock() = Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot));
    *process.thread.lock() = Some(ObjectKey::new(ObjectKind::Thread, thread_slot));
    {
        let mut state = process.state.lock();
        state.saved_frame = Some(TrapFrame::user(entry, stack, 0, 0));
    }
    let Some(init_key) = PROCESSES.lock().insert(Arc::clone(&process)) else {
        let _ = THREADS.lock().remove(thread_slot);
        let removed = SPACES.lock().remove(space_slot);
        drop(removed);
        return false;
    };
    if create_log_channel(&process).is_err() {
        cleanup_process_resources(init_key);
        let removed = PROCESSES.lock().remove(init_key);
        drop(removed);
        return false;
    }
    if create_memory_object(&process, child_image, RIGHT_READ | RIGHT_EXECUTE).is_err() {
        cleanup_process_resources(init_key);
        let removed = PROCESSES.lock().remove(init_key);
        drop(removed);
        return false;
    }
    let cpu = policy::choose_new_cpu();
    place_runnable(cpu, init_key, &process);
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, init_key);
    let result = get_process(init_key).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
    reap_pinned();
    result
}

pub fn run_selftest_child(child_image: &'static [u8]) -> bool {
    let child_slot = match spawn_kernel_process(child_image, 2, true) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, child_slot);
    let result = get_process(child_slot).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
    reap_pinned();
    result
}

pub fn run_fault_child(child_image: &'static [u8]) -> bool {
    let child_slot = match spawn_kernel_process(child_image, 1, false) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let faults_before = FAULT_COUNT.load(Ordering::Acquire);
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, child_slot);
    let result = get_process(child_slot).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_FAULT && state.faulted
    }) && FAULT_COUNT.load(Ordering::Acquire) > faults_before;
    reap_pinned();
    result
}

fn spawn_pinned_on_cpu(image: &'static [u8], arg: u64, target_cpu: usize) -> Result<SlabKey, i64> {
    let (process, _pid) = create_process_from_image(image, Vec::new(), arg, true)?;
    let Some(created) = get_process(process.slot) else {
        return Err(ERR_BAD_HANDLE);
    };
    start_created_process(process.slot, &created, Some(target_cpu));
    Ok(process.slot)
}

pub fn run_preempt_scenario(child_image: &'static [u8]) -> bool {
    let target_cpu = cpu::current_id();
    let preemptions_before = PREEMPTION_COUNT.load(Ordering::Acquire);
    let Ok(first) = spawn_pinned_on_cpu(child_image, 3, target_cpu) else {
        return false;
    };
    let Ok(second) = spawn_pinned_on_cpu(child_image, 3, target_cpu) else {
        reap_pinned();
        return false;
    };
    let _ = wait_for_process_key(target_cpu, first);
    let _ = wait_for_process_key(target_cpu, second);
    let first_ok = get_process(first).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
    let second_ok = get_process(second).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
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
    start_created_process(process.slot, &created, None);
    report.placed_small = SMALL_PLACEMENT_COUNT.load(Ordering::Acquire) > small_before;
    let boot = cpu::current_id();
    let _ = wait_for_process_key(boot, process.slot);
    let finished = get_process(process.slot).is_some_and(|process| {
        let state = process.state.lock();
        state.state == ProcessState::Dead && state.exit_code == EXIT_NORMAL && !state.faulted
    });
    report.promoted = PROMOTION_COUNT.load(Ordering::Acquire) > promotions_before;
    flush_log_pending();
    reap_pinned();
    report.pass =
        finished && report.placed_small && (max_capacity <= min_capacity || report.promoted);
    report
}

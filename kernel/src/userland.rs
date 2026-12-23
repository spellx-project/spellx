// SPDX-License-Identifier: GPL-2.0-only

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use framework::mm::paging::{Mapping, PAGE_SIZE};
use framework::mm::FrameSpan;
use framework::slab::{Slab, SlabKey};
use framework::spin::SpinLock;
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
    peer: Option<ObjectKey>,
    peer_closed: bool,
    queue: VecDeque<Message>,
    refs: u32,
    log_sink: bool,
    kernel_owned: bool,
}

enum MemoryBacking {
    Static(&'static [u8]),
    Frames(FrameSpan),
}

struct MemoryObject {
    backing: MemoryBacking,
    refs: u32,
}

impl MemoryObject {
    fn bytes(&self) -> &[u8] {
        match &self.backing {
            MemoryBacking::Static(bytes) => bytes,
            MemoryBacking::Frames(span) => span.as_slice(),
        }
    }

    fn has_frames(&self) -> bool {
        matches!(self.backing, MemoryBacking::Frames(_))
    }

    fn frame_base_and_len(&self) -> Option<(usize, usize)> {
        match &self.backing {
            MemoryBacking::Static(_) => None,
            MemoryBacking::Frames(span) => Some((span.base(), span.len())),
        }
    }

    fn span_mut(&mut self) -> Option<&mut FrameSpan> {
        match &mut self.backing {
            MemoryBacking::Static(_) => None,
            MemoryBacking::Frames(span) => Some(span),
        }
    }
}

struct EventObject {
    signaled: u32,
    refs: u32,
}

struct ThreadObject;

struct AddressSpaceObject {
    space: UserSpace,
    owned: Vec<FrameSpan>,
    mapped_memories: Vec<ObjectKey>,
    next_map_va: usize,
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
    RingRead {
        ring: ObjectKey,
        channel: ObjectKey,
        data: usize,
        len: usize,
        id: u64,
    },
    ProcessWait {
        target: ObjectKey,
    },
    EventWait {
        event: ObjectKey,
    },
}

struct ProcessObject {
    pid: u64,
    space: Option<ObjectKey>,
    thread: Option<ObjectKey>,
    handles: HandleTable,
    state: ProcessState,
    exit_code: i64,
    faulted: bool,
    saved_frame: Option<TrapFrame>,
    pending: Option<PendingOp>,
    refs: u32,
    pinned: bool,
}

struct KernelState {
    processes: Slab<ProcessObject>,
    threads: Slab<ThreadObject>,
    spaces: Slab<AddressSpaceObject>,
    memories: Slab<MemoryObject>,
    channels: Slab<ChannelEndpointObject>,
    events: Slab<EventObject>,
    current: Option<SlabKey>,
    schedule_cursor: u32,
    next_pid: u64,
    log_pending: Vec<u8>,
    faults: u32,
}

impl KernelState {
    const fn new() -> Self {
        Self {
            processes: Slab::new(),
            threads: Slab::new(),
            spaces: Slab::new(),
            memories: Slab::new(),
            channels: Slab::new(),
            events: Slab::new(),
            current: None,
            schedule_cursor: 0,
            next_pid: 1,
            log_pending: Vec::new(),
            faults: 0,
        }
    }
}

static STATE: SpinLock<KernelState> = SpinLock::new(KernelState::new());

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

fn object_exists(state: &KernelState, key: ObjectKey) -> bool {
    match key.kind {
        ObjectKind::Process => state.processes.contains(key.slot),
        ObjectKind::Thread => state.threads.contains(key.slot),
        ObjectKind::AddressSpace => state.spaces.contains(key.slot),
        ObjectKind::Memory => state.memories.contains(key.slot),
        ObjectKind::Channel => state.channels.contains(key.slot),
        ObjectKind::Event => state.events.contains(key.slot),
    }
}

fn add_ref(state: &mut KernelState, key: ObjectKey) {
    match key.kind {
        ObjectKind::Process => {
            if let Some(object) = state.processes.get_mut(key.slot) {
                object.refs = object.refs.saturating_add(1);
            }
        }
        ObjectKind::Memory => {
            if let Some(object) = state.memories.get_mut(key.slot) {
                object.refs = object.refs.saturating_add(1);
            }
        }
        ObjectKind::Channel => {
            if let Some(object) = state.channels.get_mut(key.slot) {
                object.refs = object.refs.saturating_add(1);
            }
        }
        ObjectKind::Event => {
            if let Some(object) = state.events.get_mut(key.slot) {
                object.refs = object.refs.saturating_add(1);
            }
        }
        ObjectKind::Thread | ObjectKind::AddressSpace => {}
    }
}

fn release_ref(state: &mut KernelState, key: ObjectKey) {
    match key.kind {
        ObjectKind::Process => {
            let mut remove = false;
            if let Some(object) = state.processes.get_mut(key.slot) {
                object.refs = object.refs.saturating_sub(1);
                if object.refs == 0 && object.state == ProcessState::Dead && !object.pinned {
                    remove = true;
                }
            }
            if remove {
                let _ = state.processes.remove(key.slot);
            }
        }
        ObjectKind::Memory => {
            let mut remove = false;
            if let Some(object) = state.memories.get_mut(key.slot) {
                object.refs = object.refs.saturating_sub(1);
                remove = object.refs == 0;
            }
            if remove {
                let _ = state.memories.remove(key.slot);
            }
        }
        ObjectKind::Event => {
            let mut remove = false;
            if let Some(object) = state.events.get_mut(key.slot) {
                object.refs = object.refs.saturating_sub(1);
                remove = object.refs == 0;
            }
            if remove {
                let _ = state.events.remove(key.slot);
            }
        }
        ObjectKind::Channel => release_channel_ref(state, key.slot),
        ObjectKind::Thread => {
            let mut remove = false;
            if let Some(object) = state.threads.get_mut(key.slot) {
                let _ = object;
                remove = true;
            }
            if remove {
                let _ = state.threads.remove(key.slot);
            }
        }
        ObjectKind::AddressSpace => remove_address_space(state, key),
    }
}

fn release_channel_ref(state: &mut KernelState, slot: SlabKey) {
    let remove = match state.channels.get_mut(slot) {
        Some(endpoint) => {
            if endpoint.refs > 1 {
                endpoint.refs -= 1;
                false
            } else {
                true
            }
        }
        None => false,
    };
    if !remove {
        return;
    }
    let Some(endpoint) = state.channels.remove(slot) else {
        return;
    };
    let peer_key = endpoint.peer;
    let mut orphaned = Vec::new();
    for message in endpoint.queue {
        for handle in message.handles {
            orphaned.push(handle.object);
        }
    }
    if let Some(peer) = peer_key {
        let mut remove_peer = false;
        if let Some(object) = state.channels.get_mut(peer.slot) {
            object.peer_closed = true;
            object.peer = None;
            if object.kernel_owned {
                object.refs = object.refs.saturating_sub(1);
                if object.refs == 0 {
                    remove_peer = true;
                }
            }
        }
        if remove_peer {
            let _ = state.channels.remove(peer.slot);
        }
    }
    for object in orphaned {
        release_ref(state, object);
    }
}

fn remove_address_space(state: &mut KernelState, key: ObjectKey) {
    let Some(space) = state.spaces.remove(key.slot) else {
        return;
    };
    let AddressSpaceObject {
        space: user_space,
        owned: owned_frames,
        mapped_memories,
        next_map_va: _,
    } = space;
    drop(owned_frames);
    drop(user_space);
    for memory in mapped_memories {
        release_ref(state, memory);
    }
}

fn lookup_handle(
    state: &KernelState,
    process: SlabKey,
    handle: u64,
    right: u32,
) -> Result<HandleEntry, i64> {
    let entry = state
        .processes
        .get(process)
        .and_then(|object| object.handles.lookup(handle))
        .ok_or(ERR_BAD_HANDLE)?;
    if entry.rights & right != right {
        return Err(ERR_ACCESS_DENIED);
    }
    if !object_exists(state, entry.object) {
        return Err(ERR_BAD_HANDLE);
    }
    Ok(entry)
}

fn current_root(state: &KernelState, process: SlabKey) -> Option<usize> {
    let space = state.processes.get(process)?.space?;
    Some(state.spaces.get(space.slot)?.space.root_physical())
}

fn current_process_key(state: &KernelState) -> Option<SlabKey> {
    state.current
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

fn mark_current_dead(state: &mut KernelState, exit_code: i64, faulted: bool) -> bool {
    let Some(key) = state.current else {
        return false;
    };
    if let Some(process) = state.processes.get_mut(key) {
        process.state = ProcessState::Dead;
        process.exit_code = exit_code;
        process.faulted = faulted;
        process.saved_frame = None;
        process.pending = None;
        return true;
    }
    false
}

fn user_trap_handler(frame: &mut TrapFrame, event: UserEvent) -> UserAction {
    match event {
        UserEvent::Fault => {
            let mut state = STATE.lock();
            if mark_current_dead(&mut state, EXIT_FAULT, true) {
                state.faults = state.faults.saturating_add(1);
            }
            UserAction::Leave
        }
        UserEvent::Syscall => match dispatch_syscall(frame) {
            DispatchOutcome::Return(result) => {
                frame.set_result(result.value as usize, result.extra as usize);
                UserAction::Resume
            }
            DispatchOutcome::Block | DispatchOutcome::Leave => UserAction::Leave,
        },
    }
}

pub fn init_trap_handler() {
    trap::set_user_trap_handler(user_trap_handler);
}

fn dispatch_syscall(frame: &mut TrapFrame) -> DispatchOutcome {
    let number = frame.syscall_number() as u64;
    let args = frame.syscall_args();
    let mut state = STATE.lock();
    let Some(process_key) = current_process_key(&state) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    if number == SYSCALL_EXIT {
        let code = args[0] as i64;
        if !(0..=255).contains(&code) && code != EXIT_FAULT {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
        mark_current_dead(&mut state, code, false);
        return DispatchOutcome::Leave;
    }
    if number == SYSCALL_YIELD {
        if let Some(process) = state.processes.get_mut(process_key) {
            process.saved_frame = Some(*frame);
            process.state = ProcessState::Runnable;
        }
        return DispatchOutcome::Leave;
    }
    match number {
        SYSCALL_CHANNEL_CREATE => syscall_channel_create(&mut state, process_key),
        SYSCALL_CHANNEL_WRITE => syscall_channel_write(&mut state, process_key, args),
        SYSCALL_CHANNEL_READ => syscall_channel_read(&mut state, process_key, frame, args),
        SYSCALL_HANDLE_DUPLICATE => syscall_handle_duplicate(&mut state, process_key, args),
        SYSCALL_HANDLE_CLOSE => syscall_handle_close(&mut state, process_key, args),
        SYSCALL_HANDLE_RIGHTS => syscall_handle_rights(&state, process_key, args),
        SYSCALL_MEMORY_CREATE => syscall_memory_create(&mut state, process_key, args),
        SYSCALL_MEMORY_MAP => syscall_memory_map(&mut state, process_key, args),
        SYSCALL_RING_ENTER => syscall_ring_enter(&mut state, process_key, frame, args),
        SYSCALL_EVENT_CREATE => syscall_event_create(&mut state, process_key),
        SYSCALL_EVENT_WAIT => syscall_event_wait(&mut state, process_key, frame, args),
        SYSCALL_EVENT_SIGNAL => syscall_event_signal(&mut state, process_key, args),
        SYSCALL_SPAWN => syscall_spawn(&mut state, process_key, args),
        SYSCALL_PROCESS_WAIT => syscall_process_wait(&mut state, process_key, frame, args),
        _ => DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT)),
    }
}

fn insert_handle_for(
    state: &mut KernelState,
    process: SlabKey,
    object: ObjectKey,
    rights: u32,
    add_reference: bool,
) -> Result<u64, i64> {
    let handle = {
        let process = state.processes.get_mut(process).ok_or(ERR_BAD_HANDLE)?;
        process
            .handles
            .insert(HandleEntry { object, rights })
            .ok_or(ERR_NO_SPACE)?
    };
    if add_reference {
        add_ref(state, object);
    }
    Ok(handle)
}

fn syscall_channel_create(state: &mut KernelState, process: SlabKey) -> DispatchOutcome {
    let first = state.channels.insert(ChannelEndpointObject {
        peer: None,
        peer_closed: false,
        queue: VecDeque::new(),
        refs: 1,
        log_sink: false,
        kernel_owned: false,
    });
    let Some(first_key) = first else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let second = state.channels.insert(ChannelEndpointObject {
        peer: None,
        peer_closed: false,
        queue: VecDeque::new(),
        refs: 1,
        log_sink: false,
        kernel_owned: false,
    });
    let Some(second_key) = second else {
        let _ = state.channels.remove(first_key);
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    if let Some(endpoint) = state.channels.get_mut(first_key) {
        endpoint.peer = Some(ObjectKey::new(ObjectKind::Channel, second_key));
    }
    if let Some(endpoint) = state.channels.get_mut(second_key) {
        endpoint.peer = Some(ObjectKey::new(ObjectKind::Channel, first_key));
    }
    let first_object = ObjectKey::new(ObjectKind::Channel, first_key);
    let second_object = ObjectKey::new(ObjectKind::Channel, second_key);
    let first_handle =
        match insert_handle_for(state, process, first_object, CHANNEL_DEFAULT_RIGHTS, false) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = state.channels.remove(first_key);
                let _ = state.channels.remove(second_key);
                return DispatchOutcome::Return(SyscallReturn::error(error));
            }
        };
    let second_handle =
        match insert_handle_for(state, process, second_object, CHANNEL_DEFAULT_RIGHTS, false) {
            Ok(handle) => handle,
            Err(error) => {
                if let Some(closed) = state
                    .processes
                    .get_mut(process)
                    .and_then(|p| p.handles.remove(first_handle))
                {
                    let _ = closed;
                }
                let _ = state.channels.remove(first_key);
                let _ = state.channels.remove(second_key);
                return DispatchOutcome::Return(SyscallReturn::error(error));
            }
        };
    DispatchOutcome::Return(SyscallReturn::pair(first_handle as i64, second_handle))
}

fn syscall_channel_write(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let channel_handle = args[0] as u64;
    let data_ptr = args[1];
    let data_len = args[2];
    let handles_ptr = args[3];
    let handle_count = args[4];
    if data_len > MAX_MESSAGE_BYTES || handle_count > MAX_MESSAGE_HANDLES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_MESSAGE_TOO_LARGE));
    }
    let Some(root) = current_root(state, process) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let bytes = match user::copy_from_user(root, data_ptr, data_len) {
        Ok(bytes) => bytes,
        Err(user::UserCopyError::TooLarge) => {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_MESSAGE_TOO_LARGE));
        }
        Err(_) => {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
        }
    };
    let handle_bytes = match user::copy_from_user(root, handles_ptr, handle_count.saturating_mul(8))
    {
        Ok(bytes) => bytes,
        Err(user::UserCopyError::TooLarge) => {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_MESSAGE_TOO_LARGE));
        }
        Err(_) => {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
        }
    };
    let Some(handle_ids) = decode_handles(&handle_bytes) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    if handle_ids.len() != handle_count {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let channel = match lookup_handle(state, process, channel_handle, RIGHT_WRITE) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let peer_key = match state.channels.get(channel.slot) {
        Some(endpoint) => endpoint.peer,
        None => None,
    };
    let Some(peer_key) = peer_key else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_PEER_CLOSED));
    };
    let (is_log_sink, is_closed) = match state.channels.get(peer_key.slot) {
        Some(peer) => (peer.log_sink, peer.peer_closed),
        None => (false, true),
    };
    if is_closed {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_PEER_CLOSED));
    }
    if is_log_sink {
        if !handle_ids.is_empty() {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_UNSUPPORTED));
        }
        if state.log_pending.len().saturating_add(bytes.len()) > MAX_LOG_PENDING {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        }
        state.log_pending.extend_from_slice(&bytes);
        return DispatchOutcome::Return(SyscallReturn::ok(data_len as i64));
    }
    if let Some(peer) = state.channels.get(peer_key.slot) {
        if peer.queue.len() >= MAX_CHANNEL_QUEUE {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        }
    } else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_PEER_CLOSED));
    }

    let mut entries = Vec::with_capacity(handle_ids.len());
    let mut saw_duplicate = false;
    let mut index = 0usize;
    while index < handle_ids.len() {
        let Some(handle) = handle_ids.get(index).copied() else {
            break;
        };
        let entry = match lookup_handle(state, process, handle, RIGHT_TRANSFER) {
            Ok(entry) => entry,
            Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
        };
        let mut earlier = 0usize;
        while earlier < handle_ids.len() {
            if earlier < index && handle_ids.get(earlier) == Some(&handle) {
                saw_duplicate = true;
            }
            earlier += 1;
        }
        entries.push(entry);
        index += 1;
    }
    if saw_duplicate {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let mut removed = Vec::with_capacity(entries.len());
    for entry in &entries {
        let handle = handle_ids.get(removed.len()).copied().unwrap_or(u64::MAX);
        let Some(process_object) = state.processes.get_mut(process) else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
        };
        match process_object.handles.remove(handle) {
            Some(removed_entry) => removed.push(removed_entry),
            None => {
                let _ = entry;
                return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
            }
        }
    }
    let message = Message {
        bytes,
        handles: removed,
    };
    if let Some(peer) = state.channels.get_mut(peer_key.slot) {
        peer.queue.push_back(message);
    }
    DispatchOutcome::Return(SyscallReturn::ok(data_len as i64))
}

fn syscall_handle_duplicate(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let requested = u32::try_from(args[1]).unwrap_or(u32::MAX);
    let entry = match lookup_handle(state, process, handle, RIGHT_DUPLICATE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let allowed = allowed_rights(entry.object.kind);
    if requested == 0 || requested & !allowed != 0 || requested & !entry.rights != 0 {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_ACCESS_DENIED));
    }
    let new_handle = match insert_handle_for(state, process, entry.object, requested, true) {
        Ok(handle) => handle,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    DispatchOutcome::Return(SyscallReturn::ok(new_handle as i64))
}

fn syscall_handle_close(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let entry = {
        let Some(process_object) = state.processes.get_mut(process) else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
        };
        match process_object.handles.remove(handle) {
            Some(entry) => entry,
            None => {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
            }
        }
    };
    release_ref(state, entry.object);
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_handle_rights(
    state: &KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let entry = match lookup_handle(state, process, handle, 0) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    DispatchOutcome::Return(SyscallReturn::ok(i64::from(entry.rights)))
}

fn syscall_memory_create(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let size = args[0];
    if size == 0 || size > MAX_MEMORY_BYTES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let pages = size.div_ceil(PAGE_SIZE);
    let Some(span) = FrameSpan::allocate(pages) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let Some(slot) = state.memories.insert(MemoryObject {
        backing: MemoryBacking::Frames(span),
        refs: 1,
    }) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = ObjectKey::new(ObjectKind::Memory, slot);
    let handle = match insert_handle_for(state, process, object, MEMORY_DEFAULT_RIGHTS, false) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = state.memories.remove(slot);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    DispatchOutcome::Return(SyscallReturn::ok(handle as i64))
}

fn syscall_memory_map(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let memory = match lookup_handle(state, process, handle, RIGHT_MAP) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some((base, len)) = state
        .memories
        .get(memory.slot)
        .and_then(MemoryObject::frame_base_and_len)
    else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    let space_key = match state.processes.get(process).and_then(|p| p.space) {
        Some(space) => space,
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
    };
    let va = match state.spaces.get(space_key.slot) {
        Some(space) => space
            .next_map_va
            .checked_add(PAGE_SIZE - 1)
            .map(|value| value & !(PAGE_SIZE - 1))
            .unwrap_or(0),
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
    };
    if va == 0 {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
    }
    let Some(space) = state.spaces.get_mut(space_key.slot) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    if let Err(error) = space.space.map_range(va, base, len, Mapping::UserReadWrite) {
        let code = match error {
            framework::user::UserError::PageTable(_) => ERR_NO_SPACE,
            _ => ERR_INVALID_ARGUMENT,
        };
        return DispatchOutcome::Return(SyscallReturn::error(code));
    }
    if let Some(next) = va.checked_add(len) {
        space.next_map_va = next;
    }
    space.mapped_memories.push(memory);
    add_ref(state, memory);
    DispatchOutcome::Return(SyscallReturn::ok(va as i64))
}

fn syscall_event_create(state: &mut KernelState, process: SlabKey) -> DispatchOutcome {
    let Some(slot) = state.events.insert(EventObject {
        signaled: 0,
        refs: 1,
    }) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_MEMORY));
    };
    let object = ObjectKey::new(ObjectKind::Event, slot);
    let handle = match insert_handle_for(state, process, object, EVENT_DEFAULT_RIGHTS, false) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = state.events.remove(slot);
            return DispatchOutcome::Return(SyscallReturn::error(error));
        }
    };
    DispatchOutcome::Return(SyscallReturn::ok(handle as i64))
}

fn syscall_event_signal(
    state: &mut KernelState,
    process: SlabKey,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let event = match lookup_handle(state, process, handle, RIGHT_SIGNAL) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if let Some(object) = state.events.get_mut(event.slot) {
        object.signaled = object.signaled.saturating_add(1);
    } else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    }
    DispatchOutcome::Return(SyscallReturn::ok(0))
}

fn syscall_event_wait(
    state: &mut KernelState,
    process: SlabKey,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let event = match lookup_handle(state, process, handle, RIGHT_WAIT) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if let Some(object) = state.events.get_mut(event.slot) {
        if object.signaled > 0 {
            object.signaled -= 1;
            return DispatchOutcome::Return(SyscallReturn::ok(0));
        }
    } else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    }
    if let Some(object) = state.processes.get_mut(process) {
        object.pending = Some(PendingOp::EventWait { event });
        object.saved_frame = Some(*frame);
        object.state = ProcessState::Blocked;
        DispatchOutcome::Block
    } else {
        DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE))
    }
}

fn syscall_channel_read(
    state: &mut KernelState,
    process: SlabKey,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let channel_handle = args[0] as u64;
    let data_ptr = args[1];
    let data_len = args[2];
    let handles_ptr = args[3];
    let handle_capacity = args[4];
    let channel = match lookup_handle(state, process, channel_handle, RIGHT_READ) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    let Some(root) = current_root(state, process) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let copy_len = data_len.min(MAX_MESSAGE_BYTES);
    if user::validate_user_range(root, data_ptr, copy_len, true).is_err() {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
    }
    let copy_handles = handle_capacity.min(MAX_MESSAGE_HANDLES);
    if user::validate_user_range(root, handles_ptr, copy_handles.saturating_mul(8), true).is_err() {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
    }
    let front = state
        .channels
        .get(channel.slot)
        .and_then(|endpoint| endpoint.queue.front().cloned());
    if let Some(message) = front {
        if message.bytes.len() > data_len || message.handles.len() > handle_capacity {
            let code = if message.bytes.len() > data_len {
                ERR_MESSAGE_TOO_LARGE
            } else {
                ERR_NO_SPACE
            };
            return DispatchOutcome::Return(SyscallReturn::error(code));
        }
        let free_slots = state
            .processes
            .get(process)
            .map(|p| p.handles.free_slots())
            .unwrap_or(0);
        if free_slots < message.handles.len() {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
        }
        if user::copy_to_user(root, data_ptr, &message.bytes).is_err() {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
        }
        let Some(message) = state
            .channels
            .get_mut(channel.slot)
            .and_then(|endpoint| endpoint.queue.pop_front())
        else {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
        };
        let mut handles = Vec::with_capacity(message.handles.len());
        for entry in message.handles {
            let Some(process_object) = state.processes.get_mut(process) else {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
            };
            let Some(handle) = process_object.handles.insert(entry) else {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
            };
            handles.push(handle);
        }
        if !handles.is_empty() {
            let encoded = encode_handles(&handles);
            if user::copy_to_user(root, handles_ptr, &encoded).is_err() {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER));
            }
        }
        return DispatchOutcome::Return(SyscallReturn::pair(
            message.bytes.len() as i64,
            handles.len() as u64,
        ));
    }
    let closed = state
        .channels
        .get(channel.slot)
        .map(|endpoint| endpoint.peer_closed)
        .unwrap_or(true);
    if closed {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_PEER_CLOSED));
    }
    if let Some(object) = state.processes.get_mut(process) {
        object.pending = Some(PendingOp::ChannelRead {
            channel,
            data: data_ptr,
            len: data_len,
            handles: handles_ptr,
            handle_capacity,
        });
        object.saved_frame = Some(*frame);
        object.state = ProcessState::Blocked;
        DispatchOutcome::Block
    } else {
        DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE))
    }
}

fn ring_available(state: &KernelState, memory: ObjectKey) -> Option<u32> {
    let object = state.memories.get(memory.slot)?;
    if !object.has_frames() {
        return None;
    }
    let bytes = object.bytes();
    if bytes.len() < RING_SIZE {
        return None;
    }
    ring_available_completions(bytes)
}

fn ring_push(state: &mut KernelState, memory: ObjectKey, completion: Completion) -> bool {
    let Some(object) = state.memories.get_mut(memory.slot) else {
        return false;
    };
    let Some(span) = object.span_mut() else {
        return false;
    };
    let bytes = span.as_mut_slice();
    if bytes.len() < RING_SIZE {
        return false;
    }
    ring_push_completion(bytes, completion)
}

fn syscall_ring_enter(
    state: &mut KernelState,
    process: SlabKey,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let ring_handle = args[0] as u64;
    let _min_complete = args[1];
    let ring = match lookup_handle(state, process, ring_handle, RIGHT_WRITE) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if ring_available(state, ring).is_none() {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let Some(root) = current_root(state, process) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    loop {
        let submission = {
            let Some(object) = state.memories.get_mut(ring.slot) else {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
            };
            let Some(span) = object.span_mut() else {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
            };
            ring_take_submission(span.as_mut_slice())
        };
        let Some(submission) = submission else {
            break;
        };
        if submission.opcode != RING_OP_CHANNEL_READ {
            let completion = Completion {
                id: submission.id,
                status: ERR_UNSUPPORTED,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            continue;
        }
        let channel_handle = submission.channel;
        let channel = match lookup_handle(state, process, channel_handle, RIGHT_READ) {
            Ok(entry) => entry.object,
            Err(error) => {
                let completion = Completion {
                    id: submission.id,
                    status: error,
                    ..Completion::EMPTY
                };
                let _ = ring_push(state, ring, completion);
                continue;
            }
        };
        let buffer = usize::try_from(submission.buffer).unwrap_or(usize::MAX);
        let buffer_len = usize::try_from(submission.length).unwrap_or(usize::MAX);
        let check_len = buffer_len.min(MAX_MESSAGE_BYTES);
        if user::validate_user_range(root, buffer, check_len, true).is_err() {
            let completion = Completion {
                id: submission.id,
                status: ERR_BAD_POINTER,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            continue;
        }
        let front = state
            .channels
            .get(channel.slot)
            .and_then(|endpoint| endpoint.queue.front().cloned());
        if let Some(message) = front {
            if message.bytes.len() > buffer_len {
                let completion = Completion {
                    id: submission.id,
                    status: ERR_MESSAGE_TOO_LARGE,
                    ..Completion::EMPTY
                };
                let _ = ring_push(state, ring, completion);
                continue;
            }
            let free_slots = state
                .processes
                .get(process)
                .map(|p| p.handles.free_slots())
                .unwrap_or(0);
            if free_slots < message.handles.len() {
                let completion = Completion {
                    id: submission.id,
                    status: ERR_NO_SPACE,
                    ..Completion::EMPTY
                };
                let _ = ring_push(state, ring, completion);
                continue;
            }
            if user::copy_to_user(root, buffer, &message.bytes).is_err() {
                let completion = Completion {
                    id: submission.id,
                    status: ERR_BAD_POINTER,
                    ..Completion::EMPTY
                };
                let _ = ring_push(state, ring, completion);
                continue;
            }
            let Some(message) = state
                .channels
                .get_mut(channel.slot)
                .and_then(|endpoint| endpoint.queue.pop_front())
            else {
                continue;
            };
            let mut handle_ids = [0u64; MAX_MESSAGE_HANDLES];
            let mut handle_count = 0usize;
            for entry in message.handles {
                let Some(process_object) = state.processes.get_mut(process) else {
                    break;
                };
                if let Some(handle) = process_object.handles.insert(entry) {
                    if let Some(slot) = handle_ids.get_mut(handle_count) {
                        *slot = handle;
                        handle_count += 1;
                    }
                }
            }
            let completion = Completion {
                id: submission.id,
                status: 0,
                length: message.bytes.len() as u64,
                handle_count: handle_count as u32,
                reserved: 0,
                handles: handle_ids,
            };
            let pushed = ring_push(state, ring, completion);
            if !pushed {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
            }
            continue;
        }
        let closed = state
            .channels
            .get(channel.slot)
            .map(|endpoint| endpoint.peer_closed)
            .unwrap_or(true);
        if closed {
            let completion = Completion {
                id: submission.id,
                status: ERR_PEER_CLOSED,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            continue;
        }
        if let Some(object) = state.processes.get_mut(process) {
            object.pending = Some(PendingOp::RingRead {
                ring,
                channel,
                data: buffer,
                len: buffer_len,
                id: submission.id,
            });
            object.saved_frame = Some(*frame);
            object.state = ProcessState::Blocked;
            return DispatchOutcome::Block;
        }
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    }
    let available = ring_available(state, ring).unwrap_or(0);
    DispatchOutcome::Return(SyscallReturn::ok(i64::from(available)))
}

fn syscall_process_wait(
    state: &mut KernelState,
    process: SlabKey,
    frame: &TrapFrame,
    args: [usize; 6],
) -> DispatchOutcome {
    let handle = args[0] as u64;
    let target = match lookup_handle(state, process, handle, RIGHT_WAIT) {
        Ok(entry) => entry.object,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if target.kind != ObjectKind::Process {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let target_process = match state.processes.get(target.slot) {
        Some(target) => target,
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
    };
    if target_process.state == ProcessState::Dead {
        return DispatchOutcome::Return(SyscallReturn::ok(target_process.exit_code));
    }
    if let Some(current_pid) = state.processes.get(process).map(|p| p.pid) {
        if current_pid == target_process.pid {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
    }
    if let Some(object) = state.processes.get_mut(process) {
        object.pending = Some(PendingOp::ProcessWait { target });
        object.saved_frame = Some(*frame);
        object.state = ProcessState::Blocked;
        DispatchOutcome::Block
    } else {
        DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE))
    }
}

fn create_process_from_image(
    state: &mut KernelState,
    image: &[u8],
    initial_handles: Vec<HandleEntry>,
    arg: u64,
    pinned: bool,
) -> Result<ObjectKey, i64> {
    let loaded = elf::load_image(image).map_err(|error| match error {
        ElfError::OutOfMemory => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::OutOfMemory) => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::PageTable(_)) => ERR_NO_SPACE,
        _ => ERR_INVALID_ARGUMENT,
    })?;
    let address_space = AddressSpaceObject {
        space: loaded.space,
        owned: loaded.frames,
        mapped_memories: Vec::new(),
        next_map_va: USER_MMAP_BASE,
    };
    let Some(space_slot) = state.spaces.insert(address_space) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(thread_slot) = state.threads.insert(ThreadObject) else {
        let _ = state.spaces.remove(space_slot);
        return Err(ERR_NO_MEMORY);
    };
    let pid = state.next_pid;
    state.next_pid = state.next_pid.saturating_add(1);
    let mut handles = HandleTable::new();
    for entry in initial_handles {
        if handles.insert(entry).is_none() {
            let _ = state.threads.remove(thread_slot);
            let _ = state.spaces.remove(space_slot);
            return Err(ERR_NO_SPACE);
        }
    }
    let frame = TrapFrame::user(loaded.entry, loaded.stack, arg as usize, 0);
    let process = ProcessObject {
        pid,
        space: Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot)),
        thread: Some(ObjectKey::new(ObjectKind::Thread, thread_slot)),
        handles,
        state: ProcessState::Runnable,
        exit_code: 0,
        faulted: false,
        saved_frame: Some(frame),
        pending: None,
        refs: 0,
        pinned,
    };
    let Some(process_slot) = state.processes.insert(process) else {
        let _ = state.threads.remove(thread_slot);
        let _ = state.spaces.remove(space_slot);
        return Err(ERR_NO_MEMORY);
    };
    Ok(ObjectKey::new(ObjectKind::Process, process_slot))
}

fn syscall_spawn(state: &mut KernelState, process: SlabKey, args: [usize; 6]) -> DispatchOutcome {
    let image_handle = args[0] as u64;
    let handles_ptr = args[1];
    let handle_count = args[2];
    let arg = args[3] as u64;
    if handle_count > MAX_INITIAL_HANDLES {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_NO_SPACE));
    }
    let image_entry = match lookup_handle(state, process, image_handle, RIGHT_EXECUTE) {
        Ok(entry) => entry,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if image_entry.object.kind != ObjectKind::Memory {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let image = match state.memories.get(image_entry.object.slot) {
        Some(memory) => memory.bytes().to_vec(),
        None => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE)),
    };
    let Some(root) = current_root(state, process) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let handle_bytes = if handle_count == 0 {
        Vec::new()
    } else {
        match user::copy_from_user(root, handles_ptr, handle_count.saturating_mul(8)) {
            Ok(bytes) => bytes,
            Err(_) => return DispatchOutcome::Return(SyscallReturn::error(ERR_BAD_POINTER)),
        }
    };
    let Some(handle_ids) = decode_handles(&handle_bytes) else {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    };
    if handle_ids.len() != handle_count {
        return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
    }
    let mut initial_entries = Vec::with_capacity(handle_ids.len());
    let mut index = 0usize;
    while index < handle_ids.len() {
        let Some(handle) = handle_ids.get(index).copied() else {
            break;
        };
        if handle == image_handle {
            return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
        }
        let entry = match lookup_handle(state, process, handle, RIGHT_TRANSFER) {
            Ok(entry) => entry,
            Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
        };
        let mut earlier = 0usize;
        while earlier < handle_ids.len() {
            if earlier < index && handle_ids.get(earlier) == Some(&handle) {
                return DispatchOutcome::Return(SyscallReturn::error(ERR_INVALID_ARGUMENT));
            }
            earlier += 1;
        }
        initial_entries.push(entry);
        index += 1;
    }
    let child = match create_process_from_image(state, &image, initial_entries, arg, false) {
        Ok(child) => child,
        Err(error) => return DispatchOutcome::Return(SyscallReturn::error(error)),
    };
    if let Some(process_object) = state.processes.get_mut(process) {
        for handle_id in &handle_ids {
            let _ = process_object.handles.remove(*handle_id);
        }
        let _ = process_object.handles.remove(image_handle);
    }
    release_ref(state, image_entry.object);
    let process_handle =
        match insert_handle_for(state, process, child, PROCESS_DEFAULT_RIGHTS, true) {
            Ok(handle) => handle,
            Err(error) => {
                cleanup_process_resources(state, child.slot);
                let _ = state.processes.remove(child.slot);
                return DispatchOutcome::Return(SyscallReturn::error(error));
            }
        };
    let pid = state
        .processes
        .get(child.slot)
        .map(|object| object.pid)
        .unwrap_or(0);
    DispatchOutcome::Return(SyscallReturn::pair(process_handle as i64, pid))
}

fn complete_channel_read(
    state: &mut KernelState,
    process: SlabKey,
    channel: ObjectKey,
    data_ptr: usize,
    data_len: usize,
    handles_ptr: usize,
    handle_capacity: usize,
) -> Option<SyscallReturn> {
    let root = current_root(state, process)?;
    let front = state
        .channels
        .get(channel.slot)
        .and_then(|endpoint| endpoint.queue.front().cloned());
    let Some(message) = front else {
        let closed = state
            .channels
            .get(channel.slot)
            .map(|endpoint| endpoint.peer_closed)
            .unwrap_or(true);
        if closed {
            return Some(SyscallReturn::error(ERR_PEER_CLOSED));
        }
        return None;
    };
    if message.bytes.len() > data_len || message.handles.len() > handle_capacity {
        return Some(SyscallReturn::error(if message.bytes.len() > data_len {
            ERR_MESSAGE_TOO_LARGE
        } else {
            ERR_NO_SPACE
        }));
    }
    if user::validate_user_range(root, data_ptr, message.bytes.len(), true).is_err() {
        return Some(SyscallReturn::error(ERR_BAD_POINTER));
    }
    if user::validate_user_range(
        root,
        handles_ptr,
        message.handles.len().saturating_mul(8),
        true,
    )
    .is_err()
    {
        return Some(SyscallReturn::error(ERR_BAD_POINTER));
    }
    let free_slots = state
        .processes
        .get(process)
        .map(|p| p.handles.free_slots())
        .unwrap_or(0);
    if free_slots < message.handles.len() {
        return Some(SyscallReturn::error(ERR_NO_SPACE));
    }
    if user::copy_to_user(root, data_ptr, &message.bytes).is_err() {
        return Some(SyscallReturn::error(ERR_BAD_POINTER));
    }
    let Some(message) = state
        .channels
        .get_mut(channel.slot)
        .and_then(|endpoint| endpoint.queue.pop_front())
    else {
        return Some(SyscallReturn::error(ERR_BAD_HANDLE));
    };
    let mut handles = Vec::with_capacity(message.handles.len());
    for entry in message.handles {
        let Some(process_object) = state.processes.get_mut(process) else {
            return Some(SyscallReturn::error(ERR_BAD_HANDLE));
        };
        let Some(handle) = process_object.handles.insert(entry) else {
            return Some(SyscallReturn::error(ERR_NO_SPACE));
        };
        handles.push(handle);
    }
    if !handles.is_empty() {
        let encoded = encode_handles(&handles);
        if user::copy_to_user(root, handles_ptr, &encoded).is_err() {
            return Some(SyscallReturn::error(ERR_BAD_POINTER));
        }
    }
    Some(SyscallReturn::pair(
        message.bytes.len() as i64,
        handles.len() as u64,
    ))
}

fn complete_ring_read(
    state: &mut KernelState,
    process: SlabKey,
    ring: ObjectKey,
    channel: ObjectKey,
    data_ptr: usize,
    data_len: usize,
    id: u64,
) -> Option<SyscallReturn> {
    let root = current_root(state, process)?;
    let front = state
        .channels
        .get(channel.slot)
        .and_then(|endpoint| endpoint.queue.front().cloned());
    if let Some(message) = front {
        if message.bytes.len() > data_len {
            let completion = Completion {
                id,
                status: ERR_MESSAGE_TOO_LARGE,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            return ring_available(state, ring)
                .map(|available| SyscallReturn::ok(i64::from(available)));
        }
        let free_slots = state
            .processes
            .get(process)
            .map(|p| p.handles.free_slots())
            .unwrap_or(0);
        if free_slots < message.handles.len() {
            let completion = Completion {
                id,
                status: ERR_NO_SPACE,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            return ring_available(state, ring)
                .map(|available| SyscallReturn::ok(i64::from(available)));
        }
        if user::copy_to_user(root, data_ptr, &message.bytes).is_err() {
            let completion = Completion {
                id,
                status: ERR_BAD_POINTER,
                ..Completion::EMPTY
            };
            let _ = ring_push(state, ring, completion);
            return ring_available(state, ring)
                .map(|available| SyscallReturn::ok(i64::from(available)));
        }
        let Some(message) = state
            .channels
            .get_mut(channel.slot)
            .and_then(|endpoint| endpoint.queue.pop_front())
        else {
            return Some(SyscallReturn::error(ERR_BAD_HANDLE));
        };
        let mut handle_ids = [0u64; MAX_MESSAGE_HANDLES];
        let mut handle_count = 0usize;
        for entry in message.handles {
            let Some(process_object) = state.processes.get_mut(process) else {
                break;
            };
            if let Some(handle) = process_object.handles.insert(entry) {
                if let Some(slot) = handle_ids.get_mut(handle_count) {
                    *slot = handle;
                    handle_count += 1;
                }
            }
        }
        let completion = Completion {
            id,
            status: 0,
            length: message.bytes.len() as u64,
            handle_count: handle_count as u32,
            reserved: 0,
            handles: handle_ids,
        };
        if !ring_push(state, ring, completion) {
            return Some(SyscallReturn::error(ERR_NO_SPACE));
        }
        return ring_available(state, ring)
            .map(|available| SyscallReturn::ok(i64::from(available)));
    }
    let closed = state
        .channels
        .get(channel.slot)
        .map(|endpoint| endpoint.peer_closed)
        .unwrap_or(true);
    if !closed {
        return None;
    }
    let completion = Completion {
        id,
        status: ERR_PEER_CLOSED,
        ..Completion::EMPTY
    };
    if !ring_push(state, ring, completion) {
        return Some(SyscallReturn::error(ERR_NO_SPACE));
    }
    ring_available(state, ring).map(|available| SyscallReturn::ok(i64::from(available)))
}

fn try_complete_blocked(state: &mut KernelState, process: SlabKey) -> Option<SyscallReturn> {
    let pending = state.processes.get(process)?.pending?;
    let result = match pending {
        PendingOp::ChannelRead {
            channel,
            data,
            len,
            handles,
            handle_capacity,
        } => complete_channel_read(state, process, channel, data, len, handles, handle_capacity),
        PendingOp::RingRead {
            ring,
            channel,
            data,
            len,
            id,
        } => complete_ring_read(state, process, ring, channel, data, len, id),
        PendingOp::ProcessWait { target } => {
            state.processes.get(target.slot).and_then(|target_process| {
                if target_process.state == ProcessState::Dead {
                    Some(SyscallReturn::ok(target_process.exit_code))
                } else {
                    None
                }
            })
        }
        PendingOp::EventWait { event } => {
            state.events.get_mut(event.slot).and_then(|event_object| {
                if event_object.signaled > 0 {
                    event_object.signaled -= 1;
                    Some(SyscallReturn::ok(0))
                } else {
                    None
                }
            })
        }
    };
    if result.is_some() {
        if let Some(object) = state.processes.get_mut(process) {
            object.pending = None;
        }
    }
    result
}

fn cleanup_process_resources(state: &mut KernelState, process: SlabKey) {
    let (entries, space, thread, remove_object) = {
        let Some(object) = state.processes.get_mut(process) else {
            return;
        };
        let entries = object.handles.take_all();
        let space = object.space.take();
        let thread = object.thread.take();
        let remove_object = object.refs == 0 && !object.pinned;
        (entries, space, thread, remove_object)
    };
    for entry in entries {
        release_ref(state, entry.object);
    }
    if let Some(thread_key) = thread {
        let _ = state.threads.remove(thread_key.slot);
    }
    if let Some(space_key) = space {
        remove_address_space(state, space_key);
    }
    if remove_object {
        let _ = state.processes.remove(process);
    }
}

fn complete_blocked_processes() {
    loop {
        let blocked = {
            let state = STATE.lock();
            state
                .processes
                .keys()
                .into_iter()
                .filter(|key| {
                    state
                        .processes
                        .get(*key)
                        .is_some_and(|p| p.state == ProcessState::Blocked && p.pending.is_some())
                })
                .collect::<Vec<_>>()
        };
        if blocked.is_empty() {
            break;
        }
        let mut progress = false;
        for key in blocked {
            let mut state = STATE.lock();
            let Some(result) = try_complete_blocked(&mut state, key) else {
                continue;
            };
            if let Some(object) = state.processes.get_mut(key) {
                if object.state != ProcessState::Blocked {
                    continue;
                }
                if let Some(frame) = object.saved_frame.as_mut() {
                    frame.set_result(result.value as usize, result.extra as usize);
                }
                object.pending = None;
                object.state = ProcessState::Runnable;
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
}

fn flush_log_pending() {
    let bytes = {
        let mut state = STATE.lock();
        core::mem::take(&mut state.log_pending)
    };
    if bytes.is_empty() {
        return;
    }
    let saved = framework::arch::disable_interrupts();
    framework::arch::enable_interrupts();
    framework::console::write(&bytes);
    framework::arch::restore_interrupts(saved);
}

fn cleanup_dead_processes() {
    let dead = {
        let state = STATE.lock();
        state
            .processes
            .keys()
            .into_iter()
            .filter(|key| {
                state
                    .processes
                    .get(*key)
                    .is_some_and(|p| p.state == ProcessState::Dead)
            })
            .collect::<Vec<_>>()
    };
    for key in dead {
        let mut state = STATE.lock();
        let needs_cleanup = state
            .processes
            .get(key)
            .is_some_and(|p| p.space.is_some() || p.thread.is_some());
        if needs_cleanup {
            cleanup_process_resources(&mut state, key);
        }
    }
}

fn run_scheduler() {
    loop {
        complete_blocked_processes();
        cleanup_dead_processes();
        flush_log_pending();

        let selected = {
            let mut state = STATE.lock();
            let keys = state.processes.keys();
            let count = keys.len();
            let start = usize::try_from(state.schedule_cursor)
                .unwrap_or(0)
                .checked_rem(count.max(1))
                .unwrap_or(0);
            let mut selected = None;
            for offset in 0..count {
                let index = (start + offset) % count;
                let key = keys.get(index).copied();
                let runnable = key.is_some_and(|key| {
                    state.processes.get(key).is_some_and(|p| {
                        p.state == ProcessState::Runnable && p.saved_frame.is_some()
                    })
                });
                if runnable {
                    if let Some(key) = key {
                        state.schedule_cursor = key.index.saturating_add(1);
                        selected = Some(key);
                    }
                    break;
                }
            }
            selected
        };
        let Some(key) = selected else {
            break;
        };
        let root_and_frame = {
            let mut state = STATE.lock();
            state.current = Some(key);
            let space = state.processes.get(key).and_then(|process| process.space);
            let root = space.and_then(|space| {
                state
                    .spaces
                    .get(space.slot)
                    .map(|object| object.space.root_physical())
            });
            let frame = state
                .processes
                .get_mut(key)
                .and_then(|process| process.saved_frame.take());
            match (root, frame) {
                (Some(root), Some(frame)) => Some((root, frame)),
                _ => {
                    state.current = None;
                    None
                }
            }
        };
        let Some((root, frame)) = root_and_frame else {
            continue;
        };
        let _ = user::enter_user(root, &frame);
        {
            let mut state = STATE.lock();
            if state.current == Some(key) {
                state.current = None;
            }
        }
    }
    cleanup_dead_processes();
    flush_log_pending();
}

fn create_log_channel(state: &mut KernelState, process: SlabKey) -> Result<u64, i64> {
    let Some(sink_slot) = state.channels.insert(ChannelEndpointObject {
        peer: None,
        peer_closed: false,
        queue: VecDeque::new(),
        refs: 1,
        log_sink: true,
        kernel_owned: true,
    }) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(user_slot) = state.channels.insert(ChannelEndpointObject {
        peer: Some(ObjectKey::new(ObjectKind::Channel, sink_slot)),
        peer_closed: false,
        queue: VecDeque::new(),
        refs: 1,
        log_sink: false,
        kernel_owned: false,
    }) else {
        let _ = state.channels.remove(sink_slot);
        return Err(ERR_NO_MEMORY);
    };
    if let Some(sink) = state.channels.get_mut(sink_slot) {
        sink.peer = Some(ObjectKey::new(ObjectKind::Channel, user_slot));
    }
    let object = ObjectKey::new(ObjectKind::Channel, user_slot);
    match insert_handle_for(state, process, object, RIGHT_WRITE, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let _ = state.channels.remove(sink_slot);
            let _ = state.channels.remove(user_slot);
            Err(error)
        }
    }
}

fn create_memory_object(
    state: &mut KernelState,
    process: SlabKey,
    bytes: &'static [u8],
    rights: u32,
) -> Result<u64, i64> {
    let Some(slot) = state.memories.insert(MemoryObject {
        backing: MemoryBacking::Static(bytes),
        refs: 1,
    }) else {
        return Err(ERR_NO_MEMORY);
    };
    let object = ObjectKey::new(ObjectKind::Memory, slot);
    match insert_handle_for(state, process, object, rights, false) {
        Ok(handle) => Ok(handle),
        Err(error) => {
            let _ = state.memories.remove(slot);
            Err(error)
        }
    }
}

fn spawn_kernel_process(
    state: &mut KernelState,
    image: &[u8],
    arg: u64,
    with_log: bool,
) -> Result<SlabKey, i64> {
    let loaded = elf::load_image(image).map_err(|error| match error {
        ElfError::OutOfMemory => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::OutOfMemory) => ERR_NO_MEMORY,
        ElfError::User(framework::user::UserError::PageTable(_)) => ERR_NO_SPACE,
        _ => ERR_INVALID_ARGUMENT,
    })?;
    let address_space = AddressSpaceObject {
        space: loaded.space,
        owned: loaded.frames,
        mapped_memories: Vec::new(),
        next_map_va: USER_MMAP_BASE,
    };
    let Some(space_slot) = state.spaces.insert(address_space) else {
        return Err(ERR_NO_MEMORY);
    };
    let Some(thread_slot) = state.threads.insert(ThreadObject) else {
        let _ = state.spaces.remove(space_slot);
        return Err(ERR_NO_MEMORY);
    };
    let pid = state.next_pid;
    state.next_pid = state.next_pid.saturating_add(1);
    let process_slot = match state.processes.insert(ProcessObject {
        pid,
        space: Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot)),
        thread: Some(ObjectKey::new(ObjectKind::Thread, thread_slot)),
        handles: HandleTable::new(),
        state: ProcessState::Runnable,
        exit_code: 0,
        faulted: false,
        saved_frame: Some(TrapFrame::user(loaded.entry, loaded.stack, arg as usize, 0)),
        pending: None,
        refs: 0,
        pinned: true,
    }) {
        Some(slot) => slot,
        None => {
            let _ = state.threads.remove(thread_slot);
            let _ = state.spaces.remove(space_slot);
            return Err(ERR_NO_MEMORY);
        }
    };
    if with_log {
        if let Err(error) = create_log_channel(state, process_slot) {
            cleanup_process_resources(state, process_slot);
            let _ = state.processes.remove(process_slot);
            return Err(error);
        }
    }
    Ok(process_slot)
}

fn reap_pinned(state: &mut KernelState) {
    let keys = state.processes.keys();
    for key in keys {
        let remove = state
            .processes
            .get(key)
            .is_some_and(|p| p.pinned && p.state == ProcessState::Dead);
        if remove {
            cleanup_process_resources(state, key);
            let _ = state.processes.remove(key);
        }
    }
}

fn wait_until_idle() {
    run_scheduler();
    cleanup_dead_processes();
}

pub fn warm_up() {
    let mut state = STATE.lock();
    let process_keys = (0..4)
        .filter_map(|_| {
            state.processes.insert(ProcessObject {
                pid: 0,
                space: None,
                thread: None,
                handles: HandleTable::new(),
                state: ProcessState::Dead,
                exit_code: 0,
                faulted: false,
                saved_frame: None,
                pending: None,
                refs: 0,
                pinned: false,
            })
        })
        .collect::<Vec<_>>();
    let thread_keys = (0..4)
        .filter_map(|_| state.threads.insert(ThreadObject))
        .collect::<Vec<_>>();
    let space_keys = (0..4)
        .filter_map(|_| {
            let space = UserSpace::new().ok()?;
            state.spaces.insert(AddressSpaceObject {
                space,
                owned: Vec::new(),
                mapped_memories: Vec::new(),
                next_map_va: USER_MMAP_BASE,
            })
        })
        .collect::<Vec<_>>();
    let memory_keys = (0..4)
        .filter_map(|_| {
            state.memories.insert(MemoryObject {
                backing: MemoryBacking::Static(&[]),
                refs: 1,
            })
        })
        .collect::<Vec<_>>();
    let channel_keys = (0..4)
        .filter_map(|_| {
            state.channels.insert(ChannelEndpointObject {
                peer: None,
                peer_closed: false,
                queue: VecDeque::new(),
                refs: 1,
                log_sink: false,
                kernel_owned: false,
            })
        })
        .collect::<Vec<_>>();
    let event_keys = (0..4)
        .filter_map(|_| {
            state.events.insert(EventObject {
                signaled: 0,
                refs: 1,
            })
        })
        .collect::<Vec<_>>();
    for key in process_keys {
        let _ = state.processes.remove(key);
    }
    for key in thread_keys {
        let _ = state.threads.remove(key);
    }
    for key in space_keys {
        let _ = state.spaces.remove(key);
    }
    for key in memory_keys {
        let _ = state.memories.remove(key);
    }
    for key in channel_keys {
        let _ = state.channels.remove(key);
    }
    for key in event_keys {
        let _ = state.events.remove(key);
    }
}

pub fn run_init_scenario(init_image: &'static [u8], child_image: &'static [u8]) -> bool {
    let mut state = STATE.lock();
    let pid = state.next_pid;
    state.next_pid = state.next_pid.saturating_add(1);
    let Some(init_slot) = state.processes.insert(ProcessObject {
        pid,
        space: None,
        thread: None,
        handles: HandleTable::new(),
        state: ProcessState::Runnable,
        exit_code: 0,
        faulted: false,
        saved_frame: None,
        pending: None,
        refs: 0,
        pinned: true,
    }) else {
        return false;
    };
    let init_key = init_slot;
    let log_handle = match create_log_channel(&mut state, init_key) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = state.processes.remove(init_key);
            return false;
        }
    };
    let image_handle = match create_memory_object(
        &mut state,
        init_key,
        child_image,
        RIGHT_READ | RIGHT_EXECUTE,
    ) {
        Ok(handle) => handle,
        Err(_) => {
            cleanup_process_resources(&mut state, init_key);
            let _ = state.processes.remove(init_key);
            return false;
        }
    };
    let _ = (log_handle, image_handle);
    let loaded = match elf::load_image(init_image) {
        Ok(loaded) => loaded,
        Err(_) => {
            cleanup_process_resources(&mut state, init_key);
            let _ = state.processes.remove(init_key);
            return false;
        }
    };
    let Some(space_slot) = state.spaces.insert(AddressSpaceObject {
        space: loaded.space,
        owned: loaded.frames,
        mapped_memories: Vec::new(),
        next_map_va: USER_MMAP_BASE,
    }) else {
        cleanup_process_resources(&mut state, init_key);
        let _ = state.processes.remove(init_key);
        return false;
    };
    let Some(thread_slot) = state.threads.insert(ThreadObject) else {
        let _ = state.spaces.remove(space_slot);
        cleanup_process_resources(&mut state, init_key);
        let _ = state.processes.remove(init_key);
        return false;
    };
    let entry = loaded.entry;
    let stack = loaded.stack;
    if let Some(process) = state.processes.get_mut(init_key) {
        process.space = Some(ObjectKey::new(ObjectKind::AddressSpace, space_slot));
        process.thread = Some(ObjectKey::new(ObjectKind::Thread, thread_slot));
        process.saved_frame = Some(TrapFrame::user(entry, stack, 0, 0));
    } else {
        let _ = state.threads.remove(thread_slot);
        let _ = state.spaces.remove(space_slot);
        return false;
    }
    drop(state);

    wait_until_idle();
    let mut state = STATE.lock();
    let result = state.processes.get(init_key).is_some_and(|process| {
        process.state == ProcessState::Dead && process.exit_code == EXIT_NORMAL && !process.faulted
    });
    reap_pinned(&mut state);
    result
}

pub fn run_selftest_child(child_image: &'static [u8]) -> bool {
    let mut state = STATE.lock();
    let child_slot = match spawn_kernel_process(&mut state, child_image, 2, true) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    drop(state);
    wait_until_idle();
    let mut state = STATE.lock();
    let result = state.processes.get(child_slot).is_some_and(|process| {
        process.state == ProcessState::Dead && process.exit_code == EXIT_NORMAL && !process.faulted
    });
    reap_pinned(&mut state);
    result
}

pub fn run_fault_child(child_image: &'static [u8]) -> bool {
    let mut state = STATE.lock();
    let child_slot = match spawn_kernel_process(&mut state, child_image, 1, false) {
        Ok(slot) => slot,
        Err(_) => return false,
    };
    let faults_before = state.faults;
    drop(state);
    wait_until_idle();
    let mut state = STATE.lock();
    let result = state.processes.get(child_slot).is_some_and(|process| {
        process.state == ProcessState::Dead && process.exit_code == EXIT_FAULT && process.faulted
    }) && state.faults > faults_before;
    reap_pinned(&mut state);
    result
}

// SPDX-License-Identifier: GPL-2.0-only

//! Handles that can be taken back, see RFC 0013.
//!
//! A lent handle names a `Loan`, which knows the object behind it until it is over. All that
//! a program does with a handle starts with `access`, and this looks through the loan.

use super::*;

/// Loans of loans, and files that were opened through one and lent again.
const MAX_DEPTH: usize = 8;

const LOAN_RIGHTS: u32 = RIGHT_KILL | RIGHT_DUPLICATE | RIGHT_TRANSFER;

pub struct Loan {
    /// `None` when the loan is over.
    target: SpinLock<Option<ObjectKey>>,
    /// Handles with which it can be ended. It is over when the last one is gone.
    lenders: AtomicU32,
    /// Handles of both kinds, and objects that were opened through it.
    refs: AtomicU32,
    /// Processes that wait for something through this loan, or through one of it.
    waiters: Waiters,
    /// Whether somebody has mapped memory through it.
    mapped: AtomicBool,
    depth: usize,
    _charge: Charge,
}

impl Loan {
    fn new(target: ObjectKey, depth: usize, charge: Charge) -> Self {
        Self {
            target: SpinLock::new(Some(target)),
            lenders: AtomicU32::new(1),
            refs: AtomicU32::new(2),
            waiters: Waiters::new(),
            mapped: AtomicBool::new(false),
            depth,
            _charge: charge,
        }
    }
}

static LOANS: SpinLock<Slab<Arc<Loan>>> = SpinLock::new(Slab::new());

pub fn get(key: SlabKey) -> Option<Arc<Loan>> {
    LOANS.lock().get(key).cloned()
}

pub fn exists(key: SlabKey) -> bool {
    LOANS.lock().contains(key)
}

#[cfg(feature = "selftest")]
pub fn count() -> usize {
    LOANS.lock().len()
}

/// Lets the list of loans grow once, so that tests can compare the memory.
pub fn warm_up(count: usize) {
    let keys: Vec<_> = (0..count)
        .filter_map(|_| {
            let loan = Loan::new(DISKS, 1, Charge::none());
            LOANS.lock().insert(Arc::new(loan))
        })
        .collect();
    for key in keys {
        let removed = LOANS.lock().remove(key);
        drop(removed);
    }
}

pub fn add_ref(object: ObjectKey) {
    if let Some(loan) = get(object.slot) {
        loan.refs.fetch_add(1, Ordering::AcqRel);
        if object.kind == ObjectKind::Loan {
            loan.lenders.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Counts for both kinds of handles. Whatever has lost its last use goes into `orphaned`.
pub fn release(object: ObjectKey, orphaned: &mut Vec<ObjectKey>) {
    let Some(loan) = get(object.slot) else {
        return;
    };
    if object.kind == ObjectKind::Loan && decrement(&loan.lenders) == Some(1) {
        orphaned.extend(end(&loan));
    }
    if decrement(&loan.refs) == Some(1) {
        let removed = LOANS.lock().remove(object.slot);
        drop(removed);
    }
}

/// The loan through which a file, a directory or a partition was opened, or a program is watched.
/// It is over for them too when it ends.
pub struct Through(ObjectKey);

impl Drop for Through {
    fn drop(&mut self) {
        release_ref(self.0);
    }
}

impl Through {
    /// For something that is opened with a handle for `object`.
    pub(super) fn new(object: ObjectKey) -> Option<Self> {
        let lent = match object.kind {
            ObjectKind::Lent => object,
            _ => opened_through(object)?,
        };
        add_ref(lent);
        Some(Self(lent))
    }

    pub(super) fn object(&self) -> ObjectKey {
        self.0
    }
}

fn opened_through(object: ObjectKey) -> Option<ObjectKey> {
    match object.kind {
        ObjectKind::Block => get_block(object.slot)?.through.as_ref().map(|lent| lent.0),
        ObjectKind::Node => get_node(object.slot)?.through.as_ref().map(|lent| lent.0),
        ObjectKind::Watch => watches::through(object.slot),
        _ => None,
    }
}

/// Finds what a handle stands for, unless a loan on the way is over.
pub fn resolve(object: ObjectKey) -> Result<ObjectKey, i64> {
    let mut found = object;
    while found.kind == ObjectKind::Lent {
        let loan = get(found.slot).ok_or(ERR_REVOKED)?;
        let target = *loan.target.lock();
        found = target.ok_or(ERR_REVOKED)?;
    }
    if !object_exists(found) {
        return Err(ERR_BAD_HANDLE);
    }
    match opened_through(found) {
        // The depth of loans is limited, and so is this.
        Some(lent) => resolve(lent).map(|_| found),
        None => Ok(found),
    }
}

/// Whether something that was allowed through this loan no longer is.
pub fn is_over(lent: Option<ObjectKey>) -> bool {
    lent.is_some_and(|lent| resolve(lent).is_err())
}

/// The loans from this one to the original.
fn chain(lent: ObjectKey) -> impl Iterator<Item = Arc<Loan>> {
    let mut next = Some(lent);
    core::iter::from_fn(move || {
        let object = next.take()?;
        let loan = (object.kind == ObjectKind::Lent).then(|| get(object.slot))??;
        next = *loan.target.lock();
        Some(loan)
    })
}

fn depth(object: ObjectKey) -> usize {
    match object.kind {
        ObjectKind::Lent => get(object.slot).map_or(0, |loan| loan.depth),
        _ => opened_through(object).map_or(0, depth),
    }
}

/// Notes that the process waits through this loan. It has to look at the loan once more
/// afterwards.
pub fn wait(process: &ProcessObject, lent: Option<ObjectKey>) {
    for loan in lent.into_iter().flat_map(chain) {
        loan.waiters.add(process.key());
    }
}

/// Notes that memory gets mapped through this loan, like `wait`.
pub fn map(lent: Option<ObjectKey>) {
    for loan in lent.into_iter().flat_map(chain) {
        loan.mapped.store(true, Ordering::Relaxed);
    }
    sleep_wake_fence();
}

/// Ends the waits of a process whose loans are over.
pub fn end_waits(process: &ProcessObject) {
    complete_ring_operations(process, |pending| is_over(pending.lent));
    process.each_thread(|thread| {
        let mut state = thread.state.lock();
        // Without a pending operation, somebody is just trying to finish it and looks at the
        // loan afterwards.
        let waits = state.state == ThreadState::Blocked && state.pending.is_some();
        if waits && is_over(state.lent) {
            let cpu = make_runnable(&mut state, ERR_REVOKED as usize);
            drop(state);
            enqueue_woken(cpu, thread);
        }
    });
}

/// Ends the loan and returns the object that it has kept.
fn end(loan: &Loan) -> Option<ObjectKey> {
    let target = loan.target.lock().take()?;
    loan.waiters.wake(
        |_| false,
        |process| {
            end_waits(process);
            true
        },
    );
    if loan.mapped.load(Ordering::Relaxed) {
        unmap_ended();
    }
    watches::end_revoked();
    Some(target)
}

/// Takes away all memory that was mapped through loans that are over.
fn unmap_ended() {
    let mut taken = Vec::new();
    let spaces = SPACES.lock().keys();
    for key in spaces {
        let Some(space) = get_space(key) else {
            continue;
        };
        let mut inner = space.inner.lock();
        while let Some(mapping) = inner
            .mapped_memories
            .iter()
            .find(|mapping| is_over(mapping.lent))
            .copied()
        {
            taken.extend(inner.unmap(mapping.va).ok());
        }
    }
    if !taken.is_empty() {
        release_after_shootdown(taken);
    }
}

/// The channel that a handle keeps alive, itself or through loans.
pub fn channel_behind(object: ObjectKey) -> Option<ObjectKey> {
    let mut found = object;
    while matches!(found.kind, ObjectKind::Lent | ObjectKind::Loan) {
        let loan = get(found.slot)?;
        let target = *loan.target.lock();
        found = target?;
    }
    (found.kind == ObjectKind::Channel).then_some(found)
}

pub fn syscall_lend(process: &ProcessObject, args: [usize; 6]) -> DispatchOutcome {
    DispatchOutcome::Return(match lend(process, args[0] as u64, args[1]) {
        Ok((lent, loan)) => SyscallReturn::pair(lent as i64, loan),
        Err(error) => SyscallReturn::error(error),
    })
}

fn lend(process: &ProcessObject, handle: u64, rights: usize) -> Result<(u64, u64), i64> {
    // The loan keeps the reference, because it counts as a use of the object like a handle.
    let entry = hold_handle(process, handle, RIGHT_DUPLICATE)?;
    let slot = create(process, &entry, rights).inspect_err(|_| release_ref(entry.named))?;
    let [lent, loan] = [ObjectKind::Lent, ObjectKind::Loan].map(|kind| ObjectKey::new(kind, slot));
    let mut handles = process.handles.lock();
    let added = handles.reserve(2).and_then(|()| {
        let lent = handles.insert(HandleEntry {
            object: lent,
            rights: rights as u32,
        })?;
        let loan = handles.insert(HandleEntry {
            object: loan,
            rights: LOAN_RIGHTS,
        })?;
        Ok((lent, loan))
    });
    drop(handles);
    added.inspect_err(|_| {
        release_ref(lent);
        release_ref(loan);
    })
}

fn create(process: &ProcessObject, entry: &Access, rights: usize) -> Result<SlabKey, i64> {
    let rights = u32::try_from(rights).unwrap_or(u32::MAX);
    if rights == 0 || rights & !entry.rights != 0 {
        return Err(ERR_ACCESS_DENIED);
    }
    let depth = depth(entry.named) + 1;
    if depth > MAX_DEPTH {
        return Err(ERR_NO_SPACE);
    }
    let charge = process.charge(object_cost::<Loan>())?;
    let loan = Loan::new(entry.named, depth, charge);
    LOANS.lock().insert(Arc::new(loan)).ok_or(ERR_NO_MEMORY)
}

/// Ends the loan at once, whoever else can still end it.
pub fn kill(slot: SlabKey) {
    if let Some(target) = get(slot).and_then(|loan| end(&loan)) {
        release_ref(target);
    }
}

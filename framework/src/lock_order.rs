// SPDX-License-Identifier: GPL-2.0-only

//! Finds locks that can deadlock, in builds with debug assertions.
//!
//! All locks made at one place in the code form a class. The kernel notes which class was
//! taken while another was held, and which ones interrupt handlers use. Two orders that
//! contradict each other are an error even if they never met, and so is a lock that a
//! handler uses and other code takes with interrupts enabled. One run of each path is
//! enough to find them, where the deadlock itself would need bad luck.
//!
//! The kernel stops before it waits for the lock, and the panic names the places where
//! the locks were made.

use core::panic::Location;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::cpu::MAX_CPUS;

const MAX_CLASSES: usize = 128;
const MAX_HELD: usize = 16;
/// The number of a lock that nobody has taken yet.
const UNKNOWN: u8 = u8::MAX;
/// The number of locks that came when the table was full.
const UNCHECKED: u8 = UNKNOWN - 1;

/// The threads of the tests on the host are not CPUs, so only the tables work there.
const ON_THIS_TARGET: bool = cfg!(target_os = "none");

const USED_BY_HANDLER: u8 = 1;
const INTERRUPTIBLE: u8 = 2;

/// What a lock keeps of its class.
pub(crate) struct Class {
    place: &'static Location<'static>,
    number: AtomicU8,
}

impl Class {
    #[track_caller]
    pub(crate) const fn new() -> Self {
        Self {
            place: Location::caller(),
            number: AtomicU8::new(UNKNOWN),
        }
    }
}

/// Two classes that can deadlock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conflict {
    /// The second was taken while the first was held, and it also happens the other way
    /// round, perhaps with others in between.
    Order(usize, usize),
    /// An interrupt handler waits for the first while its CPU or another one that holds
    /// it waits for the second, which the interrupted code can hold.
    Handler(usize, usize),
}

/// A set of classes.
type Set = [u64; MAX_CLASSES / 64];

fn contains(set: &Set, class: usize) -> bool {
    set.get(class / 64)
        .is_some_and(|word| word & (1 << (class % 64)) != 0)
}

struct Graph {
    /// For each class, those that were taken while it was held.
    after: [[AtomicU64; MAX_CLASSES / 64]; MAX_CLASSES],
    usage: [AtomicU8; MAX_CLASSES],
}

impl Graph {
    const fn new() -> Self {
        Self {
            after: [const { [const { AtomicU64::new(0) }; MAX_CLASSES / 64] }; MAX_CLASSES],
            usage: [const { AtomicU8::new(0) }; MAX_CLASSES],
        }
    }

    fn knows_order(&self, held: usize, taken: usize) -> bool {
        self.after
            .get(held)
            .and_then(|row| row.get(taken / 64))
            .is_none_or(|word| word.load(Ordering::Relaxed) & (1 << (taken % 64)) != 0)
    }

    fn knows_usage(&self, class: usize, usage: u8) -> bool {
        self.usage
            .get(class)
            .is_none_or(|known| known.load(Ordering::Relaxed) & usage == usage)
    }

    /// Calls for changes have to come one after the other.
    fn add_order(&self, held: usize, taken: usize) -> Result<(), Conflict> {
        // Every single order is checked as it comes, so a cycle must contain this one.
        if held == taken || contains(&self.reachable(taken), held) {
            return Err(Conflict::Order(held, taken));
        }
        if let Some(word) = self.after.get(held).and_then(|row| row.get(taken / 64)) {
            word.fetch_or(1 << (taken % 64), Ordering::Relaxed);
        }
        self.check_handlers()
    }

    fn add_usage(&self, class: usize, usage: u8) -> Result<(), Conflict> {
        if let Some(known) = self.usage.get(class) {
            known.fetch_or(usage, Ordering::Relaxed);
        }
        self.check_handlers()
    }

    /// The classes that can be waited for while `class` is held, and the class itself.
    fn reachable(&self, class: usize) -> Set {
        let mut set: Set = Default::default();
        if let Some(word) = set.get_mut(class / 64) {
            *word |= 1 << (class % 64);
        }
        loop {
            let before = set;
            for (member, row) in self.after.iter().enumerate() {
                if contains(&before, member) {
                    for (word, more) in set.iter_mut().zip(row) {
                        *word |= more.load(Ordering::Relaxed);
                    }
                }
            }
            if set == before {
                return set;
            }
        }
    }

    fn check_handlers(&self) -> Result<(), Conflict> {
        for class in 0..MAX_CLASSES {
            if !self.uses(class, USED_BY_HANDLER) {
                continue;
            }
            let reachable = self.reachable(class);
            let conflict = (0..MAX_CLASSES)
                .find(|&other| contains(&reachable, other) && self.uses(other, INTERRUPTIBLE));
            if let Some(other) = conflict {
                return Err(Conflict::Handler(class, other));
            }
        }
        Ok(())
    }

    fn uses(&self, class: usize, usage: u8) -> bool {
        self.usage
            .get(class)
            .is_some_and(|known| known.load(Ordering::Relaxed) & usage != 0)
    }

    fn orders(&self) -> usize {
        self.after
            .iter()
            .flatten()
            .map(|word| word.load(Ordering::Relaxed).count_ones() as usize)
            .sum()
    }
}

/// The locks that a CPU holds or waits for. Only the CPU itself uses it, with interrupts
/// masked.
struct Held {
    count: AtomicUsize,
    classes: [AtomicU8; MAX_HELD],
    handlers: AtomicUsize,
}

static GRAPH: Graph = Graph::new();
static HELD: [Held; MAX_CPUS] = [const {
    Held {
        count: AtomicUsize::new(0),
        classes: [const { AtomicU8::new(UNCHECKED) }; MAX_HELD],
        handlers: AtomicUsize::new(0),
    }
}; MAX_CPUS];
static PLACES: [AtomicPtr<Location<'static>>; MAX_CLASSES] =
    [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CLASSES];
/// Guards changes. A `SpinLock` would check itself.
static CHANGING: AtomicBool = AtomicBool::new(false);
/// After an error the kernel only prints it and stops.
static STOPPED: AtomicBool = AtomicBool::new(false);
static COMPLETE: AtomicBool = AtomicBool::new(true);

fn exclusively<R>(change: impl FnOnce() -> R) -> R {
    while CHANGING.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let result = change();
    CHANGING.store(false, Ordering::Release);
    result
}

fn number(class: &Class) -> u8 {
    let known = class.number.load(Ordering::Relaxed);
    if known != UNKNOWN {
        return known;
    }
    let place = core::ptr::from_ref(class.place).cast_mut();
    let number = exclusively(|| {
        for (number, slot) in PLACES.iter().enumerate() {
            let known = slot.load(Ordering::Relaxed);
            // The compiler may keep one place at several addresses.
            // SAFETY: the table only holds places that live forever.
            let same = unsafe { known.as_ref() }.is_some_and(|known| known == class.place);
            if known.is_null() {
                slot.store(place, Ordering::Relaxed);
            }
            if known.is_null() || same {
                return number as u8;
            }
        }
        COMPLETE.store(false, Ordering::Relaxed);
        UNCHECKED
    });
    class.number.store(number, Ordering::Relaxed);
    number
}

fn here() -> Option<&'static Held> {
    HELD.get(crate::cpu::current_id())
}

/// Before the CPU waits for a lock. `waits` is false if it would rather go on without.
#[track_caller]
pub(crate) fn before_lock(class: &Class, waits: bool) {
    if !ON_THIS_TARGET {
        return;
    }
    let interruptible = crate::arch::interrupts_enabled();
    let caller = Location::caller();
    crate::arch::without_interrupts(|| {
        if STOPPED.load(Ordering::Relaxed) {
            return;
        }
        let Some(cpu) = here() else {
            return;
        };
        let number = number(class);
        let count = cpu.count.load(Ordering::Relaxed);
        if number != UNCHECKED {
            let result = check(cpu, count, usize::from(number), waits, interruptible);
            if let Err(conflict) = result {
                stop(conflict, caller);
            }
        }
        match cpu.classes.get(count) {
            Some(slot) => slot.store(number, Ordering::Relaxed),
            None => COMPLETE.store(false, Ordering::Relaxed),
        }
        cpu.count.store(count + 1, Ordering::Relaxed);
    });
}

fn check(
    cpu: &Held,
    count: usize,
    taken: usize,
    waits: bool,
    interruptible: bool,
) -> Result<(), Conflict> {
    if waits {
        for slot in cpu.classes.iter().take(count) {
            let held = slot.load(Ordering::Relaxed);
            if held != UNCHECKED && !GRAPH.knows_order(usize::from(held), taken) {
                exclusively(|| GRAPH.add_order(usize::from(held), taken))?;
            }
        }
    }
    let mut usage = 0;
    if cpu.handlers.load(Ordering::Relaxed) != 0 && waits {
        usage |= USED_BY_HANDLER;
    }
    if interruptible {
        usage |= INTERRUPTIBLE;
    }
    if !GRAPH.knows_usage(taken, usage) {
        exclusively(|| GRAPH.add_usage(taken, usage))?;
    }
    Ok(())
}

/// After a lock was released, or not taken after all.
pub(crate) fn after_unlock(class: &Class) {
    if !ON_THIS_TARGET {
        return;
    }
    crate::arch::without_interrupts(|| {
        if STOPPED.load(Ordering::Relaxed) {
            return;
        }
        let Some(cpu) = here() else {
            return;
        };
        let number = class.number.load(Ordering::Relaxed);
        let count = cpu.count.load(Ordering::Relaxed).saturating_sub(1);
        // Usually the last one, but guards can be dropped in any order.
        let mut moved = UNCHECKED;
        for slot in cpu.classes.iter().take(count + 1).rev() {
            let current = slot.swap(moved, Ordering::Relaxed);
            if current == number {
                break;
            }
            moved = current;
        }
        cpu.count.store(count, Ordering::Relaxed);
    });
}

/// Where the locks were made that a CPU holds or waits for, the last one at the end. The CPU
/// may change them at the same time.
pub(crate) fn held(cpu: usize) -> impl Iterator<Item = &'static Location<'static>> {
    let cpu = HELD.get(cpu);
    let count = cpu.map_or(0, |cpu| cpu.count.load(Ordering::Relaxed));
    let classes = cpu.map_or(&[][..], |cpu| &cpu.classes);
    classes.iter().take(count).filter_map(|class| {
        let place = PLACES.get(usize::from(class.load(Ordering::Relaxed)))?;
        // SAFETY: the table only holds places that live forever.
        unsafe { place.load(Ordering::Relaxed).as_ref() }
    })
}

/// Marks the time that this CPU spends in an interrupt handler.
#[cfg(target_os = "none")]
pub(crate) fn in_handler(handler: impl FnOnce()) {
    let count = |change: fn(usize) -> usize| {
        if let Some(cpu) = here() {
            let handlers = cpu.handlers.load(Ordering::Relaxed);
            cpu.handlers.store(change(handlers), Ordering::Relaxed);
        }
    };
    count(|handlers| handlers + 1);
    handler();
    count(|handlers| handlers - 1);
}

#[allow(clippy::panic)]
fn stop(conflict: Conflict, caller: &Location<'_>) -> ! {
    // The way to the console takes locks too.
    STOPPED.store(true, Ordering::Relaxed);
    let place = |class: usize| {
        let place = PLACES.get(class).map(|slot| slot.load(Ordering::Relaxed));
        // SAFETY: the table only holds places that live forever.
        place.and_then(|place| unsafe { place.as_ref() })
    };
    let (Conflict::Order(first, second) | Conflict::Handler(first, second)) = conflict;
    let (Some(first), Some(second)) = (place(first), place(second)) else {
        panic!("locks can deadlock, found at {caller}");
    };
    match conflict {
        Conflict::Order(..) => panic!(
            "locks can deadlock: the one made at {second} is taken at {caller} while the one \
             made at {first} is held, and elsewhere in the other order"
        ),
        Conflict::Handler(..) => panic!(
            "locks can deadlock: an interrupt handler uses the one made at {first}, and the \
             one made at {second} is held with interrupts enabled, found at {caller}"
        ),
    }
}

/// How many classes and orders the kernel has seen so far, and whether the tables had room
/// for all of them.
pub(crate) fn seen() -> (usize, usize, bool) {
    let classes = PLACES
        .iter()
        .filter(|place| !place.load(Ordering::Relaxed).is_null())
        .count();
    (classes, GRAPH.orders(), COMPLETE.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_orders_that_contradict_each_other_are_found() {
        let graph = Graph::new();
        assert_eq!(graph.add_order(1, 2), Ok(()));
        assert_eq!(graph.add_order(2, 100), Ok(()));
        assert_eq!(graph.add_order(1, 100), Ok(()));
        assert!(graph.knows_order(2, 100) && !graph.knows_order(100, 2));
        assert_eq!(graph.add_order(100, 1), Err(Conflict::Order(100, 1)));
        assert_eq!(graph.add_order(2, 1), Err(Conflict::Order(2, 1)));
        assert_eq!(graph.add_order(5, 5), Err(Conflict::Order(5, 5)));
        assert_eq!(graph.orders(), 3);
    }

    #[test]
    fn a_handler_must_not_wait_for_what_it_can_interrupt() {
        let graph = Graph::new();
        assert_eq!(graph.add_usage(3, USED_BY_HANDLER), Ok(()));
        assert_eq!(graph.add_usage(4, INTERRUPTIBLE), Ok(()));
        assert_eq!(
            graph.add_usage(3, INTERRUPTIBLE),
            Err(Conflict::Handler(3, 3))
        );

        // The handler waits for 3, whose holder waits for 5, which was interrupted.
        let graph = Graph::new();
        assert_eq!(graph.add_usage(3, USED_BY_HANDLER), Ok(()));
        assert_eq!(graph.add_usage(5, INTERRUPTIBLE), Ok(()));
        assert_eq!(graph.add_order(3, 4), Ok(()));
        assert_eq!(graph.add_order(4, 5), Err(Conflict::Handler(3, 5)));
    }

    #[test]
    fn locks_made_at_one_place_share_a_class() {
        let make = || Class::new();
        let (first, second, other) = (make(), make(), Class::new());
        assert_eq!(number(&first), number(&second));
        assert_ne!(number(&first), number(&other));
    }
}

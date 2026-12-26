// SPDX-License-Identifier: GPL-2.0-only

//! Failures on demand, for tests.
//!
//! Every place where programs can make the kernel run out of memory asks [`strikes`] first. A test
//! lets one of them after the other fail and looks at what the kernel makes of it. Without the
//! feature `faults`, the answer is always no and costs nothing.

#[cfg(feature = "faults")]
mod armed {
    use core::sync::atomic::{AtomicU64, Ordering};

    const NEVER: u64 = u64::MAX;

    /// How many places are still allowed to go on before one fails.
    static LEFT: AtomicU64 = AtomicU64::new(NEVER);

    /// Lets one place fail, after this many others.
    pub fn arm(after: u64) {
        LEFT.store(after, Ordering::Relaxed);
    }

    /// Returns whether a place has failed since `arm`. From now on, none does.
    pub fn disarm() -> bool {
        LEFT.swap(NEVER, Ordering::Relaxed) == NEVER
    }

    pub(crate) fn strikes() -> bool {
        LEFT.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
            // From 0, this goes to `NEVER`, so only one place fails.
            (left != NEVER).then(|| left.wrapping_sub(1))
        }) == Ok(0)
    }
}

#[cfg(feature = "faults")]
pub(crate) use armed::strikes;
#[cfg(feature = "faults")]
pub use armed::{arm, disarm};

#[cfg(not(feature = "faults"))]
pub(crate) const fn strikes() -> bool {
    false
}

// SPDX-License-Identifier: GPL-2.0-only

//! Tags that keep the translations of programs apart.
//!
//! The CPU stores each translation of a program together with the tag that was active, and
//! ignores those of other tags. A switch between programs therefore needs no flush, and a
//! program that comes back finds its translations where it left them.
//!
//! A tag is used again after its program has ended, and other CPUs may still hold old
//! translations with it. Every tag has a bit for each CPU that says so. The CPU flushes
//! the tag before it runs a program with it for the first time, so nobody has to be
//! interrupted for it.

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::cpu::MAX_CPUS;

/// Every AArch64 CPU has at least this many. More are not needed, because programs beyond
/// them only lose the advantage.
const LIMIT: usize = 256;

/// Programs that get no tag of their own share this one. The kernel uses it as well,
/// while no program is active.
const SHARED: u16 = 0;

const ALL_CPUS: u64 = u64::MAX >> (64 - MAX_CPUS);

static TAGS: Tags = Tags::new();

struct Tags {
    /// How many the CPU has. AArch64 leaves this at the limit.
    count: AtomicUsize,
    used: [AtomicU64; LIMIT / 64],
    /// The CPUs that have to flush each tag before they use it.
    stale: [AtomicU64; LIMIT],
}

impl Tags {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(LIMIT),
            used: [const { AtomicU64::new(0) }; LIMIT / 64],
            stale: [const { AtomicU64::new(0) }; LIMIT],
        }
    }

    fn take(&self) -> u16 {
        let count = self.count.load(Ordering::Relaxed).min(LIMIT);
        for tag in 1..count {
            let bit = 1u64 << (tag % 64);
            let Some(word) = self.used.get(tag / 64) else {
                break;
            };
            // Whoever sets the bit gets the tag.
            if word.load(Ordering::Relaxed) & bit == 0
                && word.fetch_or(bit, Ordering::Acquire) & bit == 0
            {
                let tag = tag as u16;
                self.expire(tag);
                return tag;
            }
        }
        SHARED
    }

    fn give_back(&self, tag: u16) {
        if tag == SHARED {
            return;
        }
        if let Some(word) = self.used.get(usize::from(tag) / 64) {
            word.fetch_and(!(1 << (tag % 64)), Ordering::Release);
        }
    }

    /// Makes every CPU flush the tag before it uses it again.
    fn expire(&self, tag: u16) {
        if let Some(stale) = self.stale.get(usize::from(tag)) {
            stale.store(ALL_CPUS, Ordering::Release);
        }
    }

    /// Whether `cpu` has to flush the tag now. It answers with yes only once, except for
    /// the shared tag, which always belongs to another program than before.
    fn needs_flush(&self, tag: u16, cpu: usize) -> bool {
        if tag == SHARED {
            return true;
        }
        let bit = 1u64 << (cpu % 64);
        self.stale.get(usize::from(tag)).is_none_or(|stale| {
            stale.load(Ordering::Acquire) & bit != 0
                && stale.fetch_and(!bit, Ordering::AcqRel) & bit != 0
        })
    }
}

/// The tag of one address space.
#[derive(Debug)]
pub(crate) struct Tag(u16);

impl Tag {
    pub(crate) fn new() -> Self {
        Self(TAGS.take())
    }

    pub(crate) fn value(&self) -> u16 {
        self.0
    }

    /// Called after new mappings on a CPU that can remember that a page was missing.
    #[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
    pub(crate) fn expire(&self) {
        TAGS.expire(self.0);
    }
}

impl Drop for Tag {
    fn drop(&mut self) {
        TAGS.give_back(self.0);
    }
}

pub(crate) fn needs_flush(tag: u16, cpu: usize) -> bool {
    TAGS.needs_flush(tag, cpu)
}

/// Says how many tags the CPU has. One means that it has none.
#[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
pub(crate) fn set_count(count: usize) {
    TAGS.count.store(count, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn every_program_gets_its_own_tag_until_none_is_left() {
        let tags = Tags::new();
        let mut taken: Vec<_> = (1..LIMIT).map(|_| tags.take()).collect();
        assert_eq!(tags.take(), SHARED);
        taken.sort_unstable();
        taken.dedup();
        assert_eq!(taken.len(), LIMIT - 1);
        assert!(!taken.contains(&SHARED));
        tags.give_back(SHARED);
        assert_eq!(tags.take(), SHARED);
        tags.give_back(77);
        assert_eq!(tags.take(), 77);
    }

    #[test]
    fn a_tag_is_flushed_once_on_each_cpu_after_every_reuse() {
        let tags = Tags::new();
        for _ in 0..2 {
            let tag = tags.take();
            for cpu in 0..MAX_CPUS {
                assert!(tags.needs_flush(tag, cpu));
                assert!(!tags.needs_flush(tag, cpu));
            }
            tags.expire(tag);
            assert!(tags.needs_flush(tag, 3));
            tags.give_back(tag);
        }
        assert!(tags.needs_flush(SHARED, 0));
        assert!(tags.needs_flush(SHARED, 0));
    }

    #[test]
    fn a_cpu_without_tags_shares_one() {
        let tags = Tags::new();
        tags.count.store(1, Ordering::Relaxed);
        assert_eq!(tags.take(), SHARED);
    }
}

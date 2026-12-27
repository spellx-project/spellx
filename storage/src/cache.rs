// SPDX-License-Identifier: GPL-2.0-only

//! Keeps parts of images in memory after they were read.
//!
//! All images share one cache, which lies between a file system and what it is on. So it holds
//! directories as well as files, compressed data as it is on the disk, and with a hash tree
//! only data that has passed its check.
//!
//! The cache takes memory that nobody else needs. It gives it back as soon as somebody does,
//! see `release`, and it never fills more than a quarter of the memory.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use block::BlockError;
use framework::mm::{FrameSpan, FRAME_SIZE, GLOBAL};
use framework::spin::SpinLock;

use crate::Source;

/// What is read and kept at a time. Whoever wants a few bytes soon wants those behind them.
const UNIT: usize = 64 * 1024;
/// The most that is read at once, and with it the most that one reader waits for.
const MOST: usize = 256 * 1024;
/// Units that leave the cache while its lock is held once.
const BATCH: usize = 32;

/// A source whose contents stay in memory for a while. They must not change below it: a
/// change is seen some time later or never.
#[derive(Clone)]
pub struct Cached<S>(Arc<Image<S>>);

struct Image<S> {
    source: S,
    number: u64,
}

impl<S: Source> Cached<S> {
    pub fn new(source: S) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(Arc::new(Image {
            source,
            number: NEXT.fetch_add(1, Ordering::Relaxed),
        }))
    }

    fn key(&self, index: u64) -> Key {
        Key {
            image: self.0.number,
            index,
        }
    }

    /// Reads all of a unit, returns the wanted part of it and keeps the rest too.
    async fn read_unit(
        &self,
        index: u64,
        skip: usize,
        output: &mut [u8],
    ) -> Result<(), BlockError> {
        let start = index * UNIT as u64;
        let len = self.unit_len(start);
        if let Some(mut span) = allocate(len) {
            let unit = span.as_mut_slice().get_mut(..len).unwrap_or(&mut []);
            // A bad place somewhere else in the unit is no reason to fail.
            if self.0.source.read_bytes(start, unit).await.is_ok() {
                let wanted = unit.get(skip..).and_then(|unit| unit.get(..output.len()));
                output.copy_from_slice(wanted.ok_or(BlockError::OutOfRange)?);
                keep(self.key(index), span);
                return Ok(());
            }
        }
        self.0.source.read_bytes(start + skip as u64, output).await
    }

    /// The last unit of an image can be shorter.
    fn unit_len(&self, start: u64) -> usize {
        self.size().saturating_sub(start).min(UNIT as u64) as usize
    }
}

impl<S: Source> Source for Cached<S> {
    fn size(&self) -> u64 {
        self.0.source.size()
    }

    async fn read_bytes(&self, position: u64, output: &mut [u8]) -> Result<(), BlockError> {
        position
            .checked_add(output.len() as u64)
            .filter(|end| *end <= self.size())
            .ok_or(BlockError::OutOfRange)?;
        let mut position = position;
        let mut rest = output;
        while !rest.is_empty() {
            let index = position / UNIT as u64;
            let skip = (position % UNIT as u64) as usize;
            let len = self.unit_len(position - skip as u64);
            let mut count = (len - skip).min(rest.len());
            if let Some(span) = find(self.key(index)) {
                let part = rest.get_mut(..count).unwrap_or(&mut []);
                if !span.shared().read(skip, part) {
                    return Err(BlockError::OutOfRange);
                }
            } else if count == len {
                // Units that are wanted as a whole need no detour, and one request can have
                // several.
                while count + UNIT <= rest.len().min(MOST)
                    && !contains(self.key(index + (count / UNIT) as u64))
                {
                    count += UNIT;
                }
                let part = rest.get_mut(..count).unwrap_or(&mut []);
                self.0.source.read_bytes(position, part).await?;
                for (index, unit) in (index..).zip(part.chunks(UNIT)) {
                    if let Some(mut span) = allocate(unit.len()) {
                        if let Some(copy) = span.as_mut_slice().get_mut(..unit.len()) {
                            copy.copy_from_slice(unit);
                            keep(self.key(index), span);
                        }
                    }
                }
            } else {
                let part = rest.get_mut(..count).unwrap_or(&mut []);
                self.read_unit(index, skip, part).await?;
            }
            position += count as u64;
            rest = rest.split_at_mut(count).1;
        }
        Ok(())
    }
}

impl<S> Drop for Image<S> {
    /// Nobody can find these units any more.
    fn drop(&mut self) {
        loop {
            let gone = UNITS.lock().forget(self.number);
            if gone.is_empty() {
                return;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    image: u64,
    index: u64,
}

struct Unit {
    span: Arc<FrameSpan>,
    /// When it was used last, and the key in its list.
    used: u64,
    list: List,
}

/// Units that were used once are the first to go. Reading one large file from start to end so
/// does not push out what everybody needs again and again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Once,
    Often,
}

struct Units {
    all: BTreeMap<Key, Unit>,
    once: BTreeMap<u64, Key>,
    often: BTreeMap<u64, Key>,
    pages: usize,
    often_pages: usize,
    /// Counts the uses.
    now: u64,
}

static UNITS: SpinLock<Units> = SpinLock::new(Units::new());

/// Memory for a unit, but only if a lot is left without it.
fn allocate(len: usize) -> Option<FrameSpan> {
    let stats = GLOBAL.stats();
    let pages = len.div_ceil(FRAME_SIZE);
    let plenty = stats.free >= stats.total / 8 + pages;
    if !plenty && release(pages) < pages {
        return None;
    }
    FrameSpan::allocate(pages)
}

fn find(key: Key) -> Option<Arc<FrameSpan>> {
    UNITS.lock().find(key)
}

fn contains(key: Key) -> bool {
    UNITS.lock().all.contains_key(&key)
}

fn keep(key: Key, span: FrameSpan) {
    let limit = limit();
    let mut units = UNITS.lock();
    units.insert(key, span);
    while units.pages > limit {
        let excess = units.pages - limit;
        let gone = units.evict(excess);
        drop(units);
        if gone.is_empty() {
            return;
        }
        drop(gone);
        units = UNITS.lock();
    }
}

fn limit() -> usize {
    GLOBAL.stats().total / 4
}

/// Gives back at least so many pages, if the cache has them, and returns how many it were.
/// Somebody who is copying from one keeps it a moment longer.
///
/// This may be called wherever memory can be allocated for programs.
pub fn release(pages: usize) -> usize {
    let mut released = 0;
    while released < pages {
        let gone = UNITS.lock().evict(pages - released);
        if gone.is_empty() {
            break;
        }
        released += gone.iter().map(|span| span.page_count()).sum::<usize>();
    }
    released
}

/// Pages that the cache has at the moment.
pub fn pages() -> usize {
    UNITS.lock().pages
}

impl Units {
    const fn new() -> Self {
        Self {
            all: BTreeMap::new(),
            once: BTreeMap::new(),
            often: BTreeMap::new(),
            pages: 0,
            often_pages: 0,
            now: 0,
        }
    }

    fn list(&mut self, list: List) -> &mut BTreeMap<u64, Key> {
        match list {
            List::Once => &mut self.once,
            List::Often => &mut self.often,
        }
    }

    fn find(&mut self, key: Key) -> Option<Arc<FrameSpan>> {
        let now = self.now;
        let unit = self.all.get_mut(&key)?;
        let span = unit.span.clone();
        // Somebody who reads a unit in small steps uses it only once.
        if unit.used == now {
            return Some(span);
        }
        let before = (unit.list, unit.used);
        self.now += 1;
        (unit.list, unit.used) = (List::Often, self.now);
        self.list(before.0).remove(&before.1);
        self.often.insert(self.now, key);
        if before.0 == List::Once {
            self.often_pages += span.page_count();
        }
        Some(span)
    }

    /// Units that were needed often, but long ago, have to be needed again on the other list.
    /// Otherwise new ones would soon find no place at all.
    fn make_room_for_new(&mut self) {
        while self.often_pages > self.pages / 4 * 3 {
            let Some((_, key)) = self.often.pop_first() else {
                return;
            };
            self.now += 1;
            let now = self.now;
            if let Some(unit) = self.all.get_mut(&key) {
                self.often_pages -= unit.span.page_count();
                (unit.list, unit.used) = (List::Once, now);
                self.once.insert(now, key);
            }
        }
    }

    /// Another reader may have brought the same unit in the meantime.
    fn insert(&mut self, key: Key, span: FrameSpan) {
        if self.all.contains_key(&key) {
            return;
        }
        self.now += 1;
        self.pages += span.page_count();
        self.once.insert(self.now, key);
        let unit = Unit {
            span: Arc::new(span),
            used: self.now,
            list: List::Once,
        };
        self.all.insert(key, unit);
    }

    /// Takes out units with at least `pages`, but not more than a batch.
    fn evict(&mut self, pages: usize) -> Vec<Arc<FrameSpan>> {
        let mut gone = Vec::new();
        let mut found = 0;
        self.make_room_for_new();
        while found < pages && gone.len() < BATCH {
            let oldest = self.once.first_key_value();
            let Some((_, key)) = oldest.or_else(|| self.often.first_key_value()) else {
                break;
            };
            let key = *key;
            let Some(span) = self.remove(key) else {
                break;
            };
            found += span.page_count();
            gone.push(span);
        }
        gone
    }

    fn remove(&mut self, key: Key) -> Option<Arc<FrameSpan>> {
        let unit = self.all.remove(&key)?;
        self.list(unit.list).remove(&unit.used);
        self.pages -= unit.span.page_count();
        if unit.list == List::Often {
            self.often_pages -= unit.span.page_count();
        }
        Some(unit.span)
    }

    fn forget(&mut self, image: u64) -> Vec<Arc<FrameSpan>> {
        let all = Key { image, index: 0 }..=Key {
            image,
            index: u64::MAX,
        };
        let keys: Vec<_> = self
            .all
            .range(all)
            .map(|(key, _)| *key)
            .take(BATCH)
            .collect();
        keys.into_iter()
            .filter_map(|key| self.remove(key))
            .collect()
    }
}

// SPDX-License-Identifier: GPL-2.0-only

//! The cache for images, over a source that notes every read.

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
// The lists hold ranges that were read, even if it is only one.
#![allow(clippy::single_range_in_vec_init)]

use std::future::Future;
use std::ops::Range;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use block::BlockError;
use framework::mm::frame::set_reclaim_hook;
use framework::mm::{FrameSpan, GLOBAL};
use framework::testing::{fake_program_memory, Random};
use storage::cache::{pages, release, Cached};
use storage::Source;

const UNIT: usize = 64 * 1024;

#[derive(Clone)]
struct Noted {
    contents: Arc<Vec<u8>>,
    reads: Arc<Mutex<Vec<Range<usize>>>>,
    /// Every read that touches it fails.
    bad: Option<usize>,
}

impl Source for Noted {
    fn size(&self) -> u64 {
        self.contents.len() as u64
    }

    async fn read_bytes(&self, position: u64, output: &mut [u8]) -> Result<(), BlockError> {
        let range = position as usize..position as usize + output.len();
        self.reads.lock().unwrap().push(range.clone());
        if self.bad.is_some_and(|bad| range.contains(&bad)) {
            return Err(BlockError::Device);
        }
        output.copy_from_slice(self.contents.get(range).ok_or(BlockError::OutOfRange)?);
        Ok(())
    }
}

/// The source never makes anybody wait.
fn now<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("a read waits"),
    }
}

/// All tests share the cache and its memory, so only one of them may run.
fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    let guard = ALONE.lock().unwrap_or_else(|error| error.into_inner());
    assert!(fake_program_memory(1).is_some());
    set_reclaim_hook(release);
    assert_eq!(pages(), 0);
    guard
}

fn image(len: usize, bad: Option<usize>) -> (Noted, Cached<Noted>) {
    let mut random = Random::new(len as u64);
    let contents = (0..len).map(|_| random.number() as u8).collect();
    let noted = Noted {
        contents: Arc::new(contents),
        reads: Arc::default(),
        bad,
    };
    (noted.clone(), Cached::new(noted))
}

impl Noted {
    /// Reads through the cache, compares, and returns what was read from the source.
    fn check(&self, cached: &Cached<Self>, range: Range<usize>) -> Vec<Range<usize>> {
        let mut output = vec![0; range.len()];
        now(cached.read_bytes(range.start as u64, &mut output)).unwrap();
        assert!(output == self.contents[range]);
        std::mem::take(&mut self.reads.lock().unwrap())
    }
}

#[test]
fn a_second_read_needs_no_disk() {
    let _alone = alone();
    let len = 3 * UNIT + 5000;
    let (noted, cached) = image(len, None);
    // A few bytes bring their whole unit.
    assert_eq!(noted.check(&cached, 70_000..70_010), [UNIT..2 * UNIT]);
    assert_eq!(noted.check(&cached, UNIT..2 * UNIT), []);
    // What is there already is not read again, and the rest in one piece.
    let rest = [0..UNIT, 2 * UNIT..3 * UNIT, 3 * UNIT..len];
    assert_eq!(noted.check(&cached, 0..len), rest);
    assert_eq!(noted.check(&cached, 0..len), []);
    // Three whole units and two pages for the short one.
    assert_eq!(pages(), 3 * 16 + 2);
    let mut output = [0; 2];
    let behind = now(cached.read_bytes(len as u64 - 1, &mut output));
    assert_eq!(behind, Err(BlockError::OutOfRange));
    let copy = cached.clone();
    drop(cached);
    assert_eq!(noted.check(&copy, 0..len), []);
    drop(copy);
    assert_eq!(pages(), 0);
}

#[test]
fn large_reads_go_to_the_disk_in_large_pieces() {
    let _alone = alone();
    let (noted, cached) = image(9 * UNIT, None);
    let pieces = [0..4 * UNIT, 4 * UNIT..8 * UNIT, 8 * UNIT..9 * UNIT];
    assert_eq!(noted.check(&cached, 0..9 * UNIT), pieces);
}

#[test]
fn random_reads_give_the_contents() {
    let _alone = alone();
    let (noted, cached) = image(40 * UNIT + 1, None);
    let mut random = Random::new(3);
    for _ in 0..2000 {
        let start = random.below(noted.contents.len());
        let most = [10, 5000, 3 * UNIT][random.below(3)];
        let end = noted.contents.len().min(start + random.below(most));
        noted.check(&cached, start..end);
        if random.below(20) == 0 {
            release(random.below(200));
        }
        assert!(pages() <= GLOBAL.stats().total / 4);
    }
}

#[test]
fn a_bad_place_fails_only_for_those_who_want_it() {
    let _alone = alone();
    let bad = UNIT + 1000;
    let (noted, cached) = image(2 * UNIT, Some(bad));
    noted.check(&cached, UNIT..bad);
    noted.check(&cached, bad + 1..2 * UNIT);
    let mut output = [0; 100];
    let read = now(cached.read_bytes(bad as u64 - 50, &mut output));
    assert_eq!(read, Err(BlockError::Device));
    // Nothing of the unit stays.
    assert_eq!(pages(), 0);
}

#[test]
fn what_is_needed_often_survives_a_large_file() {
    let _alone = alone();
    let (often, directory) = image(UNIT, None);
    let (once, file) = image(64 * UNIT, None);
    often.check(&directory, 0..100);
    once.check(&file, 0..100);
    often.check(&directory, 0..100);
    // In small steps, which still count as one use of each unit.
    for start in (0..64 * UNIT).step_by(UNIT / 4) {
        once.check(&file, start..start + UNIT / 4);
    }
    assert_eq!(often.check(&directory, 0..100), []);
    // But what was needed often long ago makes room at some time.
    for _ in 0..4 {
        for start in (0..64 * UNIT).step_by(4 * UNIT) {
            once.check(&file, start..start + 4 * UNIT);
            once.check(&file, start..start + 4 * UNIT);
        }
    }
    assert_eq!(often.check(&directory, 0..100), [0..UNIT]);
}

#[test]
fn memory_goes_back_to_whoever_needs_it() {
    let _alone = alone();
    let (noted, cached) = image(12 * UNIT, None);
    noted.check(&cached, 0..12 * UNIT);
    let before = pages();
    assert!(before > 32);
    assert!((20..36).contains(&release(20)));
    assert!(pages() <= before - 20);
    let left = pages();
    assert_eq!(release(usize::MAX), left);
    assert_eq!(pages(), 0);

    // An allocation that would fail empties the cache by itself.
    noted.check(&cached, 0..12 * UNIT);
    let all: Vec<_> = std::iter::from_fn(|| FrameSpan::allocate(8)).collect();
    assert_eq!(pages(), 0);
    // Without memory for it, everything works as if there were no cache.
    assert_eq!(noted.check(&cached, 5..10).last(), Some(&(5..10)));
    assert_eq!(pages(), 0);
    drop(all);
}

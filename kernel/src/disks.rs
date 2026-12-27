// SPDX-License-Identifier: GPL-2.0-only

//! The disks of the machine and the partitions on them.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;

use block::Disk;
use framework::cpu;
use framework::spin::SpinLock;
use framework::task::{spawn, Priority};
use storage::gpt::{self, Partition, Table, TableError};
use storage::Range;

use crate::{files, transfers, userland};

#[cfg(feature = "selftest")]
pub use selftest::{
    hash_speed, random_ns, root as selftest_root, run as selftest, run_cache as selftest_cache,
    run_files as selftest_files,
};

/// How long the boot waits for the partition tables. A disk that takes longer is
/// missing until its table arrives.
const SCAN_LIMIT: Duration = Duration::from_secs(5);

/// The number and the partitions of each disk, `None` for one without a table. It only
/// grows, so the position of a partition never changes.
static DISKS: SpinLock<Vec<(usize, Option<Table>)>> = SpinLock::new(Vec::new());

/// The partition with this position among those of all disks, and the number of its disk.
pub fn partition(index: usize) -> Option<(usize, Partition)> {
    let disks = DISKS.lock();
    let mut partitions = disks.iter().flat_map(|(number, table)| {
        let partitions = table.iter().flat_map(|table| &table.partitions);
        partitions.map(|partition| (*number, partition))
    });
    let (number, partition) = partitions.nth(index)?;
    Some((number, partition.clone()))
}

/// Starts the drivers and reads the partition tables.
pub fn start(disks: Vec<Disk>) {
    let count = disks.len();
    let scanned = Arc::new(AtomicUsize::new(0));
    // Each disk has a CPU that does its work and takes its interrupts.
    for ((number, disk), cpu) in disks.into_iter().enumerate().zip(cpus()) {
        let disk = Arc::new(disk);
        let whole = Range::whole(disk.clone());
        let scanned = scanned.clone();
        let started = spawn(cpu, Priority::Urgent, disk.serve()).and_then(|()| {
            spawn(cpu, Priority::Normal, async move {
                scan(number, whole).await;
                scanned.fetch_add(1, Ordering::Release);
            })
        });
        if let Err(error) = started {
            framework::error!("disk", "{number}: {error}");
        }
    }
    if count != 0 {
        if let Err(error) = transfers::start().and_then(|()| files::start()) {
            framework::error!("disk", "programs may not reach them: {error}");
        }
        userland::run_until(SCAN_LIMIT, || scanned.load(Ordering::Acquire) == count);
    }
}

/// The CPUs in turn, beginning with this one.
fn cpus() -> impl Iterator<Item = usize> {
    let first = cpu::current_id();
    (0..cpu::count())
        .map(move |offset| (first + offset) % cpu::count())
        .filter(|id| cpu::is_online(*id))
        .cycle()
}

/// Whether every CPU that works for a disk gets the interrupts of that disk.
#[cfg(feature = "selftest")]
pub fn interrupts_follow_the_work() -> bool {
    let count = DISKS.lock().len();
    let mut cpus = cpus().take(count);
    count != 0 && cpus.all(|id| framework::irq::taken_from_devices(id) != 0)
}

async fn scan(number: usize, disk: Range) {
    let size = disk.blocks().saturating_mul(u64::from(disk.block_size())) >> 20;
    let access = if disk.is_writable() {
        ""
    } else {
        ", read-only"
    };
    let table = gpt::read(&disk).await;
    match &table {
        Ok(table) => {
            let copy = if table.from_backup {
                ", first copy of the table damaged"
            } else {
                ""
            };
            framework::info!(
                "disk",
                "{number}: {size} MiB, block size {}, partitions: {}{access}{copy}",
                disk.block_size(),
                table.partitions.len()
            );
        }
        Err(TableError::Missing) => framework::info!(
            "disk",
            "{number}: {size} MiB, block size {}, no partition table{access}",
            disk.block_size()
        ),
        Err(error) => framework::error!("disk", "{number}: {size} MiB, {error}{access}"),
    }
    DISKS.lock().push((number, table.ok()));
}

#[cfg(feature = "selftest")]
mod selftest {
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use core::time::Duration;

    use block::BlockError;
    use framework::arch::timer_counter;
    use framework::cpu;
    use framework::mm::{FrameSpan, FRAME_SIZE};
    use framework::task::{spawn, Priority};
    use framework::timer::{ticks_to_duration, Timer};
    use storage::cache::{self, Cached};
    use storage::erofs::{Erofs, FsError, Kind};
    use storage::hash_tree::{Checked, Root};
    use storage::{Range, Source};

    use super::DISKS;
    use crate::userland;

    const LIMIT: Duration = Duration::from_secs(20);
    const TASKS_PER_CPU: usize = 4;
    const ROUNDS: u32 = 8;
    /// What the script that started QEMU looks for on the disk afterwards.
    const MARK: &[u8] = b"written by SpellX\n";

    #[derive(Default)]
    pub struct Report {
        pub disks: usize,
        pub compared: u64,
        pub written: u64,
        pub read_us: u128,
        pub megabytes_per_second: u128,
        pub refused: bool,
        pub pass: bool,
    }

    fn partition(name: &str) -> Option<Range> {
        let disks = DISKS.lock();
        let tables = disks.iter().filter_map(|(_, table)| table.as_ref());
        let mut partitions = tables.flat_map(|table| &table.partitions);
        partitions
            .find(|partition| partition.name == name)
            .map(|partition| partition.range.clone())
    }

    /// Runs one task on every CPU for each of `TASKS_PER_CPU` and waits for all.
    fn on_all_cpus<F>(make: impl Fn(usize) -> F) -> bool
    where
        F: core::future::Future<Output = Result<(), BlockError>> + Send + 'static,
    {
        let tasks = cpu::count() * TASKS_PER_CPU;
        let good = Arc::new(AtomicUsize::new(0));
        let ended = Arc::new(AtomicUsize::new(0));
        for index in 0..tasks {
            let (good, ended, work) = (good.clone(), ended.clone(), make(index));
            let task = async move {
                if work.await.is_ok() {
                    good.fetch_add(1, Ordering::AcqRel);
                }
                ended.fetch_add(1, Ordering::AcqRel);
            };
            if spawn(index % cpu::count(), Priority::Normal, task).is_err() {
                return false;
            }
        }
        userland::run_until(LIMIT, || ended.load(Ordering::Acquire) == tasks)
            && good.load(Ordering::Acquire) == tasks
    }

    /// Reads the partition from every CPU at once and compares it with the file that
    /// the firmware has loaded.
    fn compare(range: &Range, expected: &'static [u8], compared: &Arc<AtomicU64>) -> bool {
        let block_size = range.block_size() as usize;
        let step = range
            .max_request_blocks()
            .min(64 * 1024 / range.block_size());
        let next = Arc::new(AtomicU64::new(0));
        on_all_cpus(|_| {
            let (range, next, compared) = (range.clone(), next.clone(), compared.clone());
            async move {
                loop {
                    let start = next.fetch_add(u64::from(step), Ordering::Relaxed);
                    let offset = start as usize * block_size;
                    let Some(expected) = expected.get(offset..).filter(|rest| !rest.is_empty())
                    else {
                        return Ok(());
                    };
                    let expected = expected
                        .get(..step as usize * block_size)
                        .unwrap_or(expected);
                    let blocks = expected.len().div_ceil(block_size) as u32;
                    let buffer = range.read(start, blocks, range.buffer(blocks)?).await?;
                    if buffer.as_slice().get(..expected.len()) != Some(expected) {
                        return Err(BlockError::Device);
                    }
                    compared.fetch_add(expected.len() as u64, Ordering::Relaxed);
                }
            }
        })
    }

    fn pattern(task: usize, round: u32, at: usize) -> u8 {
        (task * 31 + round as usize * 7 + at) as u8
    }

    /// Every task writes blocks of its own again and again and reads them back.
    fn write_and_read(range: &Range, written: &Arc<AtomicU64>) -> bool {
        const BLOCKS: u32 = 16;
        on_all_cpus(|task| {
            let (range, written) = (range.clone(), written.clone());
            async move {
                // The first blocks are for the mark.
                let start = (task as u64 + 1) * u64::from(BLOCKS);
                let len = (BLOCKS * range.block_size()) as usize;
                let mut buffer = range.buffer(BLOCKS)?;
                for round in 0..ROUNDS {
                    for (at, byte) in buffer.as_mut_slice().iter_mut().enumerate() {
                        *byte = pattern(task, round, at);
                    }
                    buffer = range.write(start, BLOCKS, buffer).await?;
                    written.fetch_add(len as u64, Ordering::Relaxed);
                    if round % 4 == 0 {
                        range.flush().await?;
                    }
                    buffer.as_mut_slice().fill(0);
                    buffer = range.read(start, BLOCKS, buffer).await?;
                    let data = buffer.as_slice().get(..len).unwrap_or(&[]);
                    let right = data
                        .iter()
                        .enumerate()
                        .all(|(at, byte)| *byte == pattern(task, round, at));
                    if !right {
                        return Err(BlockError::Device);
                    }
                }
                Ok(())
            }
        })
    }

    /// Runs one piece of work and waits for its result.
    fn one<T: Send + 'static>(
        work: impl core::future::Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let result = Arc::new(framework::spin::SpinLock::new(None));
        let place = result.clone();
        spawn(cpu::current_id(), Priority::Normal, async move {
            let value = work.await;
            *place.lock() = Some(value);
        })
        .ok()?;
        userland::run_until(LIMIT, || result.lock().is_some());
        let value = result.lock().take();
        value
    }

    fn mark(range: Range) -> bool {
        one(async move {
            let mut buffer = range.buffer(1)?;
            if let Some(start) = buffer.as_mut_slice().get_mut(..MARK.len()) {
                start.copy_from_slice(MARK);
            }
            range.write(0, 1, buffer).await?;
            range.flush().await
        }) == Some(Ok(()))
    }

    /// The median time for one page, and how fast the partition arrives in large
    /// requests.
    fn measure(range: Range) -> Option<(u128, u128)> {
        one(async move {
            let page = 4096 / range.block_size();
            let mut buffer = range.buffer(page)?;
            let mut times = Vec::new();
            for sample in 0..101u64 {
                let start = timer_counter();
                buffer = range.read(sample * u64::from(page), page, buffer).await?;
                times.push(timer_counter().wrapping_sub(start));
            }
            times.sort_unstable();
            let median = times.get(times.len() / 2).copied().unwrap_or(0);

            let step = range.max_request_blocks();
            let mut buffer = range.buffer(step)?;
            let start = timer_counter();
            let mut position = 0;
            while position + u64::from(step) <= range.blocks() {
                buffer = range.read(position, step, buffer).await?;
                position += u64::from(step);
            }
            let time = duration(timer_counter().wrapping_sub(start)).as_micros();
            let bytes = u128::from(position * u64::from(range.block_size()));
            // Bytes in a microsecond are megabytes in a second.
            Ok::<_, BlockError>((duration(median).as_micros(), bytes / time.max(1)))
        })?
        .ok()
    }

    #[derive(Default)]
    pub struct FilesReport {
        pub image: &'static str,
        /// Every block was compared with its hash.
        pub checked: bool,
        pub files: usize,
        pub megabytes_per_second: u128,
        pub started: bool,
        pub pass: bool,
    }

    async fn read_file(
        files: &Erofs<impl Source>,
        path: &[u8],
        limit: usize,
    ) -> Result<Vec<u8>, FsError> {
        let node = files.find(path).await?;
        files.read_all(&node, limit).await
    }

    /// Each file in this folder holds its own name.
    async fn check_numbers(files: &Erofs<impl Source>) -> Result<usize, FsError> {
        let folder = files.find(b"numbers").await?;
        let mut count = 0;
        let mut block = 0;
        while let Some(entries) = files.entries(&folder, block).await? {
            for entry in entries.iter().filter(|entry| entry.kind == Kind::File) {
                let path = [b"numbers/", entry.name.as_slice()].concat();
                let contents = read_file(files, &path, 16).await?;
                if contents.strip_suffix(b"\n") != Some(entry.name.as_slice()) {
                    return Err(FsError::Corrupt);
                }
                count += 1;
            }
            block += 1;
        }
        Ok(count)
    }

    /// Reads every file of an image, compares it, and starts a program from there.
    fn read_files(source: impl Source + 'static, expected: &'static [u8]) -> FilesReport {
        let mut report = FilesReport::default();
        let work = async move {
            let files = Erofs::open(source).await?;
            let start = timer_counter();
            let archive = read_file(&files, b"initramfs.cpio", expected.len()).await?;
            let time = duration(timer_counter().wrapping_sub(start)).as_micros();
            let count = check_numbers(&files).await?;
            Ok::<_, FsError>((archive, time, count))
        };
        let Some(Ok((archive, time, count))) = one(work) else {
            return report;
        };
        report.files = count + 1;
        report.megabytes_per_second = archive.len() as u128 / time.max(1);
        report.started = framework::initramfs::parse(&archive)
            .ok()
            .and_then(|archive| archive.lookup("/child"))
            .is_some_and(|program| userland::run_selftest_child(program.data));
        report.pass = archive == expected && count == 300 && report.started;
        report
    }

    /// The root of the hash tree behind `selftest-lz4`, which the script passes as
    /// `selftest.root=<digest>,<blocks>`.
    pub fn root(command_line: &str) -> Option<Root> {
        let value = command_line
            .split_whitespace()
            .find_map(|word| word.strip_prefix("selftest.root="))?;
        let (hex, blocks) = value.split_once(',')?;
        let mut digest = [0; 32];
        if hex.len() != 64 {
            return None;
        }
        for (byte, digits) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(core::str::from_utf8(digits).ok()?, 16).ok()?;
        }
        Some(Root {
            digest,
            blocks: blocks.parse().ok()?,
        })
    }

    fn open_checked(range: &Range, root: Root) -> Option<Checked> {
        let range = range.clone();
        // The blocks of the image have 4 KiB, and the tree follows them.
        one(Checked::open(range, root.blocks * 4096, root))?.ok()
    }

    /// Changes one bit on the disk, which only the reads of its block may notice, and changes
    /// it back.
    fn finds_damage(range: &Range, checked: &Checked) -> bool {
        const PLACE: u64 = 20;
        const NEXT: u64 = 24 * 512;
        let (range, checked) = (range.clone(), checked.clone());
        let flip = |range: Range| async move {
            let mut buffer = range.read(PLACE, 1, range.buffer(1)?).await?;
            if let Some(byte) = buffer.as_mut_slice().get_mut(100) {
                *byte ^= 0x10;
            }
            range.write(PLACE, 1, buffer).await.map(|_| ())
        };
        one(async move {
            let mut byte = [0];
            let place = PLACE * u64::from(range.block_size());
            checked.read_bytes(place, &mut byte).await?;
            flip(range.clone()).await?;
            let changed = checked.read_bytes(place, &mut byte).await;
            let next = checked.read_bytes(NEXT, &mut byte).await;
            flip(range).await?;
            checked.read_bytes(place, &mut byte).await?;
            Ok::<_, BlockError>(changed == Err(BlockError::Damaged) && next.is_ok())
        }) == Some(Ok(true))
    }

    /// One image without compression and one with it, and the second one again with a check of
    /// every block.
    pub fn run_files(
        initramfs: Option<&'static [u8]>,
        command_line: Option<&str>,
    ) -> [FilesReport; 3] {
        let expected = initramfs.unwrap_or(&[]);
        let read = |image| {
            let report = partition(image).map(|range| read_files(range, expected));
            FilesReport {
                image,
                ..report.unwrap_or_default()
            }
        };
        let checked = || {
            let range = partition("selftest-lz4")?;
            let root = root(command_line?)?;
            let mut wrong = root;
            wrong.digest[0] ^= 1;
            let refused = open_checked(&range, wrong).is_none();
            let checked = open_checked(&range, root)?;
            let damage = finds_damage(&range, &checked);
            let mut report = read_files(checked, expected);
            report.pass &= refused && damage;
            Some(report)
        };
        [
            read("selftest-files"),
            read("selftest-lz4"),
            FilesReport {
                image: "selftest-lz4",
                checked: true,
                ..checked().unwrap_or_default()
            },
        ]
    }

    #[derive(Default)]
    pub struct CacheReport {
        /// Megabytes in a second from the disk, and again from memory.
        pub speeds: [u128; 2],
        pub pages: usize,
        /// Whether the memory went to somebody who needed all of it.
        pub released: bool,
        pub pass: bool,
    }

    /// Reads a large file twice, and then takes all memory away from the cache.
    pub fn run_cache(initramfs: Option<&'static [u8]>) -> CacheReport {
        let mut report = CacheReport::default();
        let Some((range, expected)) = partition("selftest-files").zip(initramfs) else {
            return report;
        };
        let work = async move {
            let files = Erofs::open(Cached::new(range)).await?;
            let mut same = true;
            let mut speeds = [0; 2];
            for speed in &mut speeds {
                let start = timer_counter();
                let archive = read_file(&files, b"initramfs.cpio", expected.len()).await?;
                let time = duration(timer_counter().wrapping_sub(start)).as_micros();
                *speed = archive.len() as u128 / time.max(1);
                same &= archive == expected;
            }
            let pages = cache::pages();
            // The last allocation fails and has asked for everything before.
            let all: Vec<_> = core::iter::from_fn(|| FrameSpan::allocate(64)).collect();
            let released = cache::pages() == 0;
            drop(all);
            // Without its memory, the cache reads from the disk again.
            same &= read_file(&files, b"initramfs.cpio", expected.len()).await? == expected;
            Ok::<_, FsError>((speeds, pages, released, same && cache::pages() > 0))
        };
        if let Some(Ok((speeds, pages, released, same))) = one(work) {
            let empty = cache::pages() == 0;
            report = CacheReport {
                speeds,
                pages,
                released,
                pass: same && released && empty && pages * FRAME_SIZE >= expected.len(),
            };
        }
        report
    }

    /// How many megabytes a CPU can hash in a second.
    pub fn hash_speed() -> u128 {
        const ROUNDS: usize = 256;
        let block = [0x5a; 4096];
        let start = timer_counter();
        for _ in 0..ROUNDS {
            core::hint::black_box(framework::sha256::sha256(core::hint::black_box(&block)));
        }
        let time = duration(timer_counter().wrapping_sub(start)).as_micros();
        (block.len() * ROUNDS) as u128 / time.max(1)
    }

    /// How many nanoseconds the kernel needs for 32 random bytes.
    pub fn random_ns() -> u128 {
        const ROUNDS: u32 = 1000;
        let start = timer_counter();
        for _ in 0..ROUNDS {
            let _ = framework::random::fill(core::hint::black_box(&mut [0; 32]));
        }
        duration(timer_counter().wrapping_sub(start)).as_nanos() / u128::from(ROUNDS)
    }

    fn duration(ticks: u64) -> Duration {
        ticks_to_duration(ticks, Timer::frequency_hz())
    }

    /// Needs the disks that `scripts/run-qemu-selftest.sh` makes. Returns `None` on a
    /// machine without disks.
    pub fn run(initramfs: Option<&'static [u8]>) -> Option<Report> {
        let mut report = Report {
            disks: DISKS.lock().len(),
            ..Report::default()
        };
        if report.disks == 0 {
            return None;
        }
        let names = ["selftest-read", "selftest-write", "selftest-locked"].map(String::from);
        let [Some(read), Some(write), Some(locked)] = names.map(|name| partition(&name)) else {
            return Some(report);
        };
        let compared = Arc::new(AtomicU64::new(0));
        let expected = initramfs.unwrap_or(&[]);
        let same = !expected.is_empty()
            && compare(&read, expected, &compared)
            && compare(&locked, expected, &compared);
        report.compared = compared.load(Ordering::Relaxed);

        let written = Arc::new(AtomicU64::new(0));
        let kept = write_and_read(&write, &written) && mark(write);
        report.written = written.load(Ordering::Relaxed);

        // The driver, the range and the device all know that this disk is read-only.
        let range = locked.clone();
        report.refused = one(async move {
            let buffer = range.buffer(1)?;
            range.write(0, 1, buffer).await.map(|_| ())
        }) == Some(Err(BlockError::ReadOnly));
        let measured = measure(read);
        if let Some((read_us, rate)) = measured {
            report.read_us = read_us;
            report.megabytes_per_second = rate;
        }
        report.pass = same && kept && report.refused && measured.is_some();
        Some(report)
    }
}

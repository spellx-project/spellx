// SPDX-License-Identifier: GPL-2.0-only

//! Random numbers that nobody can predict. The design is in RFC 0014.
//!
//! Noise goes into 32 pools in turn. The keys of the generators come from the pools, and each CPU
//! has a generator of its own. A generator forgets its key after every request.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use core::time::Duration;

use crate::chacha20::{self, Key};
use crate::cpu::{self, MAX_CPUS};
use crate::sha256::{sha256, Sha256};
use crate::spin::IrqSpinLock;
use crate::timer::{self, Timer};

pub use crate::chacha20::wipe;

const POOLS: usize = 32;
/// So much has to be collected before the first number, in bits.
const NEEDED: u32 = 256;
/// What one source from outside may contribute to that, because its maker may know it.
const MOST_FROM_OUTSIDE: u32 = NEEDED / 2;
/// Many interrupts are regular, so only this number of them counts as one bit.
const INTERRUPTS_FOR_ONE_BIT: u32 = 64;
const RENEWAL: Duration = Duration::from_secs(1);
const SHORT_SLEEP: Duration = Duration::from_micros(100);
/// Smaller differences between two sleeps may come from the resolution of the clock.
const SURPRISE: u64 = 4;

/// Somebody else made this noise and may know it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Firmware,
    Cpu,
    /// All drivers together.
    Driver,
}

/// Not enough noise yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotReady;

struct Collector {
    pools: [Sha256; POOLS],
    next: usize,
    /// How much of the noise nobody can know, in bits. It is only of interest up to `NEEDED`.
    bits: u32,
    from_outside: [u32; 3],
    /// The key that the generators get theirs from.
    key: Key,
    /// The number of keys so far. It is 0 before the first.
    generation: u64,
    /// Whether the first pool got anything since the last key.
    fresh: bool,
}

impl Collector {
    const fn new() -> Self {
        Self {
            // Interrupt handlers add noise, and they must leave the vector registers alone.
            pools: [const { Sha256::without_vectors() }; POOLS],
            next: 0,
            bits: 0,
            from_outside: [0; 3],
            key: [0; 32],
            generation: 0,
            fresh: false,
        }
    }

    fn add(&mut self, noise: &[u8], bits: u32) {
        if let Some(pool) = self.pools.get_mut(self.next) {
            // With the length, two pieces of noise never look like one.
            pool.update(&(noise.len() as u64).to_le_bytes());
            pool.update(noise);
        }
        self.fresh |= self.next == 0;
        self.next = (self.next + 1) % POOLS;
        self.bits = self.bits.saturating_add(bits);
    }

    fn add_from_outside(&mut self, source: Source, noise: &[u8]) {
        let bits = u32::try_from(noise.len()).map_or(u32::MAX, |bytes| bytes.saturating_mul(8));
        let before = &mut self.from_outside[source as usize];
        let counted = bits.min(MOST_FROM_OUTSIDE - *before);
        *before += counted;
        self.add(noise, counted);
    }

    /// Makes a new key from the pools whose turn it is. The first one takes all of them.
    fn renew(&mut self) -> Result<(), NotReady> {
        if self.bits < NEEDED {
            return Err(NotReady);
        }
        if !self.fresh {
            return Ok(());
        }
        let mut hash = Sha256::without_vectors();
        hash.update(&self.key);
        for (number, pool) in self.pools.iter_mut().enumerate() {
            if !self.generation.is_multiple_of(1 << number) {
                break;
            }
            let full = core::mem::replace(pool, Sha256::without_vectors());
            hash.update(&full.finish());
        }
        self.key = hash.finish();
        self.generation += 1;
        self.fresh = false;
        Ok(())
    }

    fn key_for_generator(&mut self) -> Generator {
        let mut key = [0; 32];
        generate(&mut self.key, &mut key);
        Generator {
            key,
            generation: self.generation,
        }
    }
}

struct Generator {
    key: Key,
    generation: u64,
}

/// Fills the output and replaces the key, so that the output cannot be found out later.
fn generate(key: &mut Key, output: &mut [u8]) {
    let mut block = [0; chacha20::BLOCK];
    chacha20::block(key, 0, &mut block);
    let (next_key, start) = block.split_at(key.len());
    let (first, rest) = output.split_at_mut(output.len().min(start.len()));
    first.copy_from_slice(&start[..first.len()]);
    let mut later = [0; chacha20::BLOCK];
    for (counter, chunk) in (1..).zip(rest.chunks_mut(chacha20::BLOCK)) {
        chacha20::block(key, counter, &mut later);
        chunk.copy_from_slice(&later[..chunk.len()]);
    }
    key.copy_from_slice(next_key);
    wipe(&mut block);
    wipe(&mut later);
}

static COLLECTOR: IrqSpinLock<Collector> = IrqSpinLock::new(Collector::new());
static GENERATORS: [IrqSpinLock<Generator>; MAX_CPUS] = [const {
    IrqSpinLock::new(Generator {
        key: [0; 32],
        generation: 0,
    })
}; MAX_CPUS];
/// The number of the newest key, for a look without the lock.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// From when on the key is old, in ticks of the counter.
static OLD_FROM: AtomicU64 = AtomicU64::new(0);

/// Fills the buffer with random bytes.
pub fn fill(output: &mut [u8]) -> Result<(), NotReady> {
    let now = timer::counter_ticks();
    let mut generation = GENERATION.load(Ordering::Acquire);
    if generation == 0 || now >= OLD_FROM.load(Ordering::Relaxed) {
        generation = renew(now)?;
    }
    let generators = &GENERATORS[cpu::current_id()];
    let mut generator = generators.lock();
    if generator.generation != generation {
        *generator = COLLECTOR.lock().key_for_generator();
    }
    generate(&mut generator.key, output);
    Ok(())
}

fn renew(now: u64) -> Result<u64, NotReady> {
    let mut from_cpu = [0; 32];
    let has_instruction = ask_cpu(&mut from_cpu);
    let mut collector = COLLECTOR.lock();
    if has_instruction {
        collector.add(&from_cpu, 0);
    }
    collector.renew()?;
    let renewal = timer::duration_to_ticks(Timer::frequency_hz(), RENEWAL);
    OLD_FROM.store(now.saturating_add(renewal), Ordering::Relaxed);
    GENERATION.store(collector.generation, Ordering::Release);
    Ok(collector.generation)
}

/// Whether there is enough noise for the first number.
pub fn is_ready() -> bool {
    collected() >= NEEDED
}

/// The bits that count so far.
pub fn collected() -> u32 {
    COLLECTOR.lock().bits
}

/// Adds something that may be hard to know, without relying on it. Every driver may call this,
/// also from an interrupt handler.
pub fn mix(noise: &[u8]) {
    COLLECTOR.lock().add(noise, 0);
}

/// Adds random bytes that somebody else made. They count only in part.
pub fn add(source: Source, noise: &[u8]) {
    COLLECTOR.lock().add_from_outside(source, noise);
}

/// Adds what the machine brings along: the devicetree with the seed of the firmware, and random
/// numbers of the CPU.
pub fn start(dtb: &[u8]) {
    mix(&sha256(dtb));
    let seed = crate::fdt::Fdt::parse(dtb).ok().and_then(|fdt| {
        let chosen = fdt.find_by_path("/chosen")?;
        chosen.property("rng-seed")
    });
    if let Some(seed) = seed {
        add(Source::Firmware, seed);
    }
    let mut from_cpu = [0; 32];
    if ask_cpu(&mut from_cpu) {
        add(Source::Cpu, &from_cpu);
    }
}

/// Sleeps for short times until there is enough noise, but not longer than the limit. How late
/// each sleep ends depends on everything else that the machine does.
pub async fn collect(limit: Duration) -> bool {
    let end = Timer::now().saturating_add(limit);
    let mut surprises = Surprises::default();
    while !is_ready() {
        if Timer::now() >= end {
            return false;
        }
        let before = timer::counter_ticks();
        Timer::sleep(SHORT_SLEEP).await;
        let after = timer::counter_ticks();
        let bit = surprises.is_one(after.wrapping_sub(before));
        COLLECTOR.lock().add(&after.to_le_bytes(), u32::from(bit));
    }
    true
}

/// Finds times that do not follow from the ones before them.
#[derive(Default)]
struct Surprises {
    /// The last time, the last difference between times, and the last one between differences.
    last: [u64; 3],
}

impl Surprises {
    fn is_one(&mut self, time: u64) -> bool {
        let mut value = time;
        let mut smallest = u64::MAX;
        for last in &mut self.last {
            let difference = value.abs_diff(*last);
            *last = value;
            value = difference;
            smallest = smallest.min(difference);
        }
        smallest >= SURPRISE
    }
}

struct Arrivals {
    mixed: [AtomicU64; 2],
    count: AtomicU32,
}

/// Only the handlers of a CPU touch its entry, so nothing gets lost between a load and a store.
static ARRIVALS: [Arrivals; MAX_CPUS] = [const {
    Arrivals {
        mixed: [AtomicU64::new(0), AtomicU64::new(0)],
        count: AtomicU32::new(0),
    }
}; MAX_CPUS];

/// Notes when an interrupt has arrived. This runs for each of them and has to be quick.
pub(crate) fn note_interrupt(number: u32) {
    let Some(arrivals) = ARRIVALS.get(cpu::current_id()) else {
        return;
    };
    let [first, second] = &arrivals.mixed;
    // Any odd number with many ones and zeros spreads the changes over the word.
    let time = (first.load(Ordering::Relaxed).rotate_left(23) ^ timer::counter_ticks())
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let all = second.load(Ordering::Relaxed).rotate_left(41) ^ time.wrapping_add(number.into());
    first.store(time, Ordering::Relaxed);
    second.store(all, Ordering::Relaxed);

    let count = arrivals.count.load(Ordering::Relaxed) + 1;
    arrivals
        .count
        .store(count % INTERRUPTS_FOR_ONE_BIT, Ordering::Relaxed);
    if count == INTERRUPTS_FOR_ONE_BIT {
        let mut noise = [0; 16];
        noise[..8].copy_from_slice(&time.to_le_bytes());
        noise[8..].copy_from_slice(&all.to_le_bytes());
        COLLECTOR.lock().add(&noise, 1);
    }
}

/// Fills the buffer with the random instruction of the CPU. Fails if there is none.
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
fn ask_cpu(output: &mut [u8; 32]) -> bool {
    output.as_chunks_mut().0.iter_mut().all(|bytes| {
        crate::arch::aarch64::random()
            .map(|value| *bytes = value.to_ne_bytes())
            .is_some()
    })
}

#[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
fn ask_cpu(_: &mut [u8; 32]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Collector {
        let mut collector = Collector::new();
        for number in 0..NEEDED {
            collector.add(&number.to_le_bytes(), 1);
        }
        collector.renew().unwrap();
        collector
    }

    #[test]
    fn there_is_no_key_without_enough_noise() {
        let mut collector = Collector::new();
        collector.add(b"noise", NEEDED - 1);
        assert_eq!(collector.renew(), Err(NotReady));
        assert_eq!(collector.generation, 0);
        collector.add(b"noise", 1);
        assert_eq!(collector.renew(), Ok(()));
        assert_eq!(collector.generation, 1);
        assert_ne!(collector.key, [0; 32]);
    }

    #[test]
    fn one_source_from_outside_is_not_enough() {
        let mut collector = Collector::new();
        for _ in 0..100 {
            collector.add_from_outside(Source::Firmware, &[1; 64]);
        }
        assert_eq!(collector.bits, NEEDED / 2);
        collector.add_from_outside(Source::Driver, &[2; 2]);
        assert_eq!(collector.bits, NEEDED / 2 + 16);
        collector.add_from_outside(Source::Cpu, &[3; 64]);
        assert_eq!(collector.renew(), Ok(()));
    }

    #[test]
    fn every_piece_of_noise_changes_the_first_key() {
        let key_with = |changed: Option<u32>| {
            let mut collector = Collector::new();
            for number in 0..NEEDED {
                let noise = [number, u32::from(changed == Some(number))];
                collector.add(&noise.map(|word| word as u8), 1);
            }
            collector.renew().unwrap();
            collector.key
        };
        let mut keys: Vec<_> = (0..NEEDED).map(|number| key_with(Some(number))).collect();
        keys.push(key_with(None));
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), NEEDED as usize + 1);
    }

    /// Pool n takes part in every 2^n-th key, so the later ones collect for longer.
    #[test]
    fn later_pools_wait_for_longer() {
        let mut collector = ready();
        let empty = Sha256::without_vectors().finish();
        for generation in 1..=64u64 {
            assert_eq!(collector.generation, generation);
            for number in 0..POOLS {
                collector.add(&[number as u8], 0);
            }
            collector.renew().unwrap();
            for (number, pool) in collector.pools.iter().enumerate() {
                let used = generation.is_multiple_of(1 << number);
                assert_eq!(
                    pool.clone().finish() == empty,
                    used,
                    "{generation} {number}"
                );
            }
        }
    }

    #[test]
    fn a_key_stays_without_new_noise() {
        let mut collector = ready();
        let key = collector.key;
        collector.next = 1;
        collector.add(b"for the second pool", 0);
        collector.renew().unwrap();
        assert_eq!((collector.key, collector.generation), (key, 1));
        collector.next = 0;
        collector.add(b"for the first pool", 0);
        collector.renew().unwrap();
        assert_ne!(collector.key, key);
    }

    #[test]
    fn generators_get_different_keys() {
        let mut collector = ready();
        let before = collector.key;
        let first = collector.key_for_generator();
        let second = collector.key_for_generator();
        assert_ne!(first.key, second.key);
        assert_ne!(collector.key, before);
        assert_eq!((first.generation, second.generation), (1, 1));
    }

    /// The first half of the first block is the next key, and the rest is the output.
    #[test]
    fn the_output_never_contains_the_next_key() {
        for length in [0, 1, 31, 32, 33, 95, 96, 97, 256, 1000] {
            let mut stream = [0; 17 * chacha20::BLOCK];
            for (counter, block) in stream.as_chunks_mut().0.iter_mut().enumerate() {
                chacha20::block(&[5; 32], counter as u32, block);
            }
            let mut key = [5; 32];
            let mut output = vec![0; length];
            generate(&mut key, &mut output);
            assert_eq!(key, stream[..32]);
            assert_eq!(output, stream[32..32 + length]);
        }
    }

    #[test]
    fn regular_times_are_no_surprise() {
        let count = |time: &dyn Fn(u64) -> u64| {
            let mut surprises = Surprises::default();
            (0..100).filter(|at| surprises.is_one(time(*at))).count()
        };
        // The first three have nothing before them.
        assert!(count(&|_| 1000) <= 3);
        assert!(count(&|at| 1000 + 50 * at) <= 3);
        assert!(count(&|at| 1000 + at % 3) <= 3);
        assert!(count(&|at| 1000 + at * at * at % 977) > 80);
    }
}

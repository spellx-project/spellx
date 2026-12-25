// SPDX-License-Identifier: GPL-2.0-only

//! Checks what a disk would contain if the power had failed at any moment of a selftest.
//!
//! QEMU logs every write and every flush in the format of the Linux target dm-log-writes. A
//! write is certain to be on the disk when a flush came after it. Any other write may be
//! there or not. This program goes through the log, builds the disks that are possible after
//! each entry and checks the journals on them.
//!
//! `run_journal` in `framework/userspace/child/` writes the journals. Each program has an area
//! of its own. It writes the data of a record into one of four places in turn, flushes, writes
//! the number of the record into the first block of the area, and flushes again. So the record
//! with this number has to be complete on every possible disk.

use std::collections::HashMap;
use std::process::ExitCode;

const SECTOR: usize = 512;
const LOG_MAGIC: u64 = 0x006a_7366_7773_6872;
const LOG_VERSION: u64 = 1;
const FLAG_FLUSH: u64 = 1;
const FLAG_FUA: u64 = 2;
const FLAG_DISCARD: u64 = 4;

const AREA: usize = 256 * 1024;
const RECORDS: usize = 64 * 1024;
const RECORD: usize = 32 * 1024;
const PLACES: u64 = 4;
/// The disk writes this much at once or not at all.
const PIECE: usize = 4096;
/// Possible disks to check after each entry of the log.
const GUESSES: u64 = 8;

type Failure = String;

fn number(bytes: &[u8], at: usize) -> Result<u64, Failure> {
    let word = bytes.get(at..at + 8).ok_or("the log ends too early")?;
    Ok(u64::from_le_bytes(
        word.try_into().map_err(|_| "not a number")?,
    ))
}

enum Entry<'a> {
    Write { position: usize, data: &'a [u8] },
    Flush,
}

fn parse(log: &[u8]) -> Result<Vec<Entry<'_>>, Failure> {
    if number(log, 0)? != LOG_MAGIC || number(log, 8)? != LOG_VERSION {
        return Err("this is not a log of writes".into());
    }
    let count = number(log, 16)?;
    let sector_size = number(log, 24)? & 0xffff_ffff;
    if sector_size != SECTOR as u64 {
        return Err(format!("sectors of {sector_size} bytes are not supported"));
    }
    let mut entries = Vec::new();
    let mut at = SECTOR;
    for _ in 0..count {
        let position = number(log, at)? as usize * SECTOR;
        let len = number(log, at + 8)? as usize * SECTOR;
        let flags = number(log, at + 16)?;
        at += SECTOR;
        if flags & FLAG_DISCARD != 0 {
            return Err("the kernel discarded blocks, which this check does not know".into());
        }
        if flags & FLAG_FLUSH != 0 {
            entries.push(Entry::Flush);
        }
        if len != 0 {
            let data = log.get(at..at + len).ok_or("the log ends too early")?;
            entries.push(Entry::Write { position, data });
            at += len;
        }
        if flags & FLAG_FUA != 0 {
            entries.push(Entry::Flush);
        }
    }
    Ok(entries)
}

/// Returns the number of the last record, zero for none.
fn check_area(area: &[u8], program: usize) -> Result<u64, Failure> {
    let record = number(area, 0)?;
    if record == 0 {
        return Ok(0);
    }
    let start = RECORDS + (record % PLACES) as usize * RECORD;
    for word in 0..RECORD / 8 {
        let expected = record << 32 | (program as u64) << 24 | word as u64;
        let found = number(area, start + word * 8)?;
        if found != expected {
            return Err(format!(
                "program {program} had completed record {record}, but its word {word} is {found:#x}"
            ));
        }
    }
    Ok(record)
}

fn copy(area: &mut [u8], position: usize, data: &[u8]) {
    if let Some(place) = area.get_mut(position..position + data.len()) {
        place.copy_from_slice(data);
    }
}

#[derive(Clone, Default)]
struct Area<'a> {
    /// What is certainly on the disk.
    durable: Vec<u8>,
    /// Writes that a power cut may lose, oldest first.
    pending: Vec<(usize, &'a [u8])>,
    last_record: u64,
}

struct Totals {
    disks: u64,
    records: u64,
    programs: usize,
}

/// `start` and `len` say where the journals are on the disk, in bytes.
fn check(log: &[u8], start: usize, len: usize) -> Result<Totals, Failure> {
    let mut areas: HashMap<usize, Area<'_>> = HashMap::new();
    let mut disks = 0;
    let mut random = 0x5350_454c_4c58u64;
    for (index, entry) in parse(log)?.into_iter().enumerate() {
        let Entry::Write { position, data } = entry else {
            for area in areas.values_mut() {
                for (position, data) in core::mem::take(&mut area.pending) {
                    copy(&mut area.durable, position, data);
                }
            }
            // The disk with all writes was checked after the last one of them.
            continue;
        };
        let Some(offset) = position.checked_sub(start).filter(|offset| *offset < len) else {
            continue;
        };
        let (program, offset) = (offset / AREA, offset % AREA);
        if offset + data.len() > AREA {
            return Err(format!("entry {index} leaves the area of a program"));
        }
        let area = areas.entry(program).or_default();
        area.durable.resize(AREA, 0);
        // A write does not have to arrive in one piece, and QEMU joins neighbours.
        let pieces = data.chunks(PIECE).enumerate();
        area.pending
            .extend(pieces.map(|(index, piece)| (offset + index * PIECE, piece)));
        for guess in 0..GUESSES {
            let mut possible = area.durable.clone();
            for (position, data) in &area.pending {
                random = random
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                // The first two have none and all of them.
                let written = match guess {
                    0 => false,
                    1 => true,
                    _ => random >> 63 == 1,
                };
                if written {
                    copy(&mut possible, *position, data);
                }
            }
            let record = check_area(&possible, program)
                .map_err(|error| format!("power cut after entry {index}: {error}"))?;
            area.last_record = area.last_record.max(record);
            disks += 1;
        }
    }
    let written: Vec<_> = areas
        .values()
        .filter(|area| area.last_record != 0)
        .collect();
    Ok(Totals {
        disks,
        records: written.iter().map(|area| area.last_record).sum(),
        programs: written.len(),
    })
}

fn run() -> Result<(), Failure> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [log, start, sectors] = arguments.as_slice() else {
        return Err("usage: power_cuts <log> <first sector> <sectors>".into());
    };
    let sectors_to_bytes = |text: &String| {
        text.parse::<usize>()
            .map(|sectors| sectors * SECTOR)
            .map_err(|error| format!("{text}: {error}"))
    };
    let (start, len) = (sectors_to_bytes(start)?, sectors_to_bytes(sectors)?);
    let log = std::fs::read(log).map_err(|error| format!("{log}: {error}"))?;
    let totals = check(&log, start, len)?;
    if totals.records == 0 {
        return Err("no program has written a journal".into());
    }
    println!(
        "power cuts: disks={} programs={} records={}",
        totals.disks, totals.programs, totals.records
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log {
        entries: Vec<u8>,
        count: u64,
    }

    impl Log {
        fn entry(&mut self, position: usize, data: &[u8], flags: u64) {
            let header = [
                (position / SECTOR) as u64,
                (data.len() / SECTOR) as u64,
                flags,
                0,
            ];
            let mut sector: Vec<u8> = header.iter().flat_map(|word| word.to_le_bytes()).collect();
            sector.resize(SECTOR, 0);
            self.entries.extend(sector);
            self.entries.extend(data);
            self.count += 1;
        }

        /// The data in pieces, from the last one to the first.
        fn data(&mut self, program: usize, record: u64) {
            let words = (0..RECORD / 8).flat_map(|word| {
                (record << 32 | (program as u64) << 24 | word as u64).to_le_bytes()
            });
            let data: Vec<u8> = words.collect();
            let start = program * AREA + RECORDS + (record % PLACES) as usize * RECORD;
            for (index, piece) in data.chunks(4096).enumerate().rev() {
                self.entry(AREA + start + index * 4096, piece, 0);
            }
        }

        fn commit(&mut self, program: usize, record: u64) {
            let mut sector = record.to_le_bytes().to_vec();
            sector.resize(SECTOR, 0);
            self.entry(AREA + program * AREA, &sector, 0);
        }

        fn flush(&mut self) {
            self.entry(0, &[], FLAG_FLUSH);
        }

        /// The journals start after one area that belongs to nobody.
        fn check(&self) -> Result<Totals, Failure> {
            let header = [LOG_MAGIC, LOG_VERSION, self.count, SECTOR as u64];
            let mut log: Vec<u8> = header.iter().flat_map(|word| word.to_le_bytes()).collect();
            log.resize(SECTOR, 0);
            log.extend(&self.entries);
            check(&log, AREA, 4 * AREA)
        }
    }

    #[test]
    fn a_program_that_flushes_never_loses_a_record() {
        let mut log = Log::default();
        for record in 1..=6 {
            log.data(0, record);
            log.data(3, record);
            log.flush();
            log.commit(3, record);
            log.commit(0, record);
            log.flush();
        }
        log.entry(0, &[0xff; 4096], 0);
        let totals = log.check().unwrap();
        assert_eq!((totals.records, totals.programs), (12, 2));
        assert_eq!(totals.disks, 6 * 2 * 9 * GUESSES);
    }

    #[test]
    fn a_missing_flush_is_noticed() {
        let mut log = Log::default();
        log.data(1, 1);
        log.commit(1, 1);
        assert!(log.check().is_err());

        let mut log = Log::default();
        log.flush();
        for record in 1..=5 {
            log.data(1, record);
            log.flush();
            log.commit(1, record);
        }
        // Each flush also covers the number of the record before.
        assert!(log.check().is_ok());
        // These need the places of the last records, whose numbers may still be missing.
        for record in 6..=9 {
            log.data(1, record);
        }
        assert!(log.check().is_err());
    }

    #[test]
    fn a_flush_that_comes_too_early_is_noticed() {
        let mut log = Log::default();
        log.flush();
        log.data(1, 1);
        log.commit(1, 1);
        log.flush();
        assert!(log.check().is_err());
    }

    #[test]
    fn a_damaged_log_is_refused() {
        assert!(check(&[], 0, AREA).is_err());
        assert!(check(&[0; 4096], 0, AREA).is_err());
        let mut log = Log::default();
        log.data(0, 1);
        log.entries.truncate(5000);
        assert!(log.check().is_err());
    }
}

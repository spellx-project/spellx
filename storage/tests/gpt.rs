// SPDX-License-Identifier: GPL-2.0-only

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use common::{disk, now};
use storage::gpt::{read, Table, TableError};

const BLOCKS: u64 = 2048;
const ENTRIES: usize = 128;
const ENTRY: usize = 128;

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |mut value, byte| {
        value ^= u32::from(*byte);
        for _ in 0..8 {
            value = (value >> 1) ^ ((value & 1) * 0xedb8_8320);
        }
        value
    })
}

struct Image {
    block_size: usize,
    bytes: Vec<u8>,
}

/// A disk with both copies of a table that lists these partitions.
fn image(block_size: usize, partitions: &[(&str, u64, u64)]) -> Image {
    let mut bytes = vec![0u8; BLOCKS as usize * block_size];
    bytes[450] = 0xee;
    bytes[510..512].copy_from_slice(&[0x55, 0xaa]);
    let mut image = Image { block_size, bytes };
    let mut table = vec![0u8; ENTRIES * ENTRY];
    for (index, (name, first, last)) in partitions.iter().enumerate() {
        let entry = &mut table[index * ENTRY..][..ENTRY];
        entry[..16].copy_from_slice(&[
            0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47,
            0x7d, 0xe4,
        ]);
        entry[16..32].fill(index as u8 + 1);
        entry[32..40].copy_from_slice(&first.to_le_bytes());
        entry[40..48].copy_from_slice(&last.to_le_bytes());
        for (at, unit) in name.encode_utf16().enumerate() {
            entry[56 + 2 * at..][..2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let table_blocks = (table.len() / block_size) as u64;
    for (header, start) in [(1, 2), (BLOCKS - 1, BLOCKS - 1 - table_blocks)] {
        let at = start as usize * block_size;
        image.bytes[at..at + table.len()].copy_from_slice(&table);
        let block = image.block(header);
        block[..8].copy_from_slice(b"EFI PART");
        block[8..12].copy_from_slice(&0x1_0000u32.to_le_bytes());
        block[12..16].copy_from_slice(&92u32.to_le_bytes());
        block[24..32].copy_from_slice(&header.to_le_bytes());
        block[40..48].copy_from_slice(&(2 + table_blocks).to_le_bytes());
        block[48..56].copy_from_slice(&(BLOCKS - 2 - table_blocks).to_le_bytes());
        block[72..80].copy_from_slice(&start.to_le_bytes());
        block[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
        block[84..88].copy_from_slice(&(ENTRY as u32).to_le_bytes());
        block[88..92].copy_from_slice(&crc32(&table).to_le_bytes());
        image.seal(header);
    }
    image
}

impl Image {
    fn block(&mut self, position: u64) -> &mut [u8] {
        &mut self.bytes[position as usize * self.block_size..][..self.block_size]
    }

    /// Makes the checksum of a header right again.
    fn seal(&mut self, header: u64) {
        let block = self.block(header);
        block[16..20].fill(0);
        let crc = crc32(&block[..92]);
        block[16..20].copy_from_slice(&crc.to_le_bytes());
    }

    /// Changes both headers and keeps their checksums right.
    fn change(mut self, offset: usize, bytes: &[u8]) -> Self {
        for header in [1, BLOCKS - 1] {
            self.block(header)[offset..][..bytes.len()].copy_from_slice(bytes);
            self.seal(header);
        }
        self
    }

    fn read(self) -> Result<Table, TableError> {
        let block_size = self.block_size as u32;
        now(read(&disk(self.bytes, block_size).0))
    }
}

const TWO: [(&str, u64, u64); 2] = [("system", 100, 199), ("данные", 200, 200)];

#[test]
fn partitions_are_found_with_every_block_size() {
    for block_size in [512, 1024, 4096] {
        let table = image(block_size, &TWO).read().unwrap_or_else(|error| {
            panic!("block size {block_size}: {error}");
        });
        assert!(!table.from_backup);
        let names: Vec<_> = table
            .partitions
            .iter()
            .map(|partition| (partition.name.as_str(), partition.range.blocks()))
            .collect();
        assert_eq!(names, [("system", 100), ("данные", 1)]);
        assert_eq!(
            table.partitions[0].kind.to_string(),
            "0fc63daf-8483-4772-8e79-3d69d8477de4"
        );
        assert_ne!(table.partitions[0].id, table.partitions[1].id);
    }
}

#[test]
fn the_second_copy_replaces_a_damaged_one() {
    // A wrong bit in the header, in its checksum, and in the entries.
    for at in [512 + 72, 512 + 16, 1024 + 56] {
        let mut damaged = image(512, &TWO);
        damaged.bytes[at] ^= 1;
        let table = damaged.read().unwrap_or_else(|error| {
            panic!("offset {at}: {error}");
        });
        assert!(table.from_backup, "offset {at}");
        assert_eq!(table.partitions.len(), 2);
    }
    let mut lost = image(512, &TWO);
    lost.block(1).fill(0);
    lost.block(BLOCKS - 1).fill(0);
    assert_eq!(lost.read().err(), Some(TableError::Damaged));
}

#[test]
fn a_disk_without_the_table_is_told_apart() {
    let mut other = image(512, &TWO);
    // An old partition type in place of the protective one.
    other.bytes[450] = 0x83;
    assert_eq!(other.read().err(), Some(TableError::Missing));
    let empty = Image {
        block_size: 512,
        bytes: vec![0; 1 << 20],
    };
    assert_eq!(empty.read().err(), Some(TableError::Missing));
}

#[test]
fn a_copy_of_a_header_in_another_place_does_not_count() {
    let mut moved = image(512, &TWO);
    let second = moved.block(BLOCKS - 1).to_vec();
    moved.block(1).copy_from_slice(&second);
    assert!(moved.read().is_ok_and(|table| table.from_backup));
}

#[test]
fn entries_that_make_no_sense_are_refused() {
    for partitions in [
        // Overlap, also when the entries are not in order.
        [("a", 100, 200), ("b", 200, 300)],
        [("a", 300, 400), ("b", 100, 300)],
        // The end before the start.
        [("a", 100, 99), ("b", 200, 300)],
        // Inside the table itself, and behind the end of the disk.
        [("a", 3, 200), ("b", 300, 300)],
        [("a", 100, BLOCKS), ("b", 90, 99)],
        [("a", 100, u64::MAX), ("b", 90, 99)],
    ] {
        assert_eq!(
            image(512, &partitions).read().err(),
            Some(TableError::Damaged),
            "{partitions:?}"
        );
    }
}

#[test]
fn headers_that_make_no_sense_are_refused() {
    for (offset, value) in [
        // Size of the header: too small, larger than the block.
        (12, 91u32),
        (12, 513),
        (12, u32::MAX),
        // Number of entries.
        (80, 0),
        (80, u32::MAX),
        // Size of an entry.
        (84, 0),
        (84, 64),
        (84, 129),
        (84, u32::MAX),
    ] {
        let image = image(512, &TWO).change(offset, &value.to_le_bytes());
        assert_eq!(
            image.read().err(),
            Some(TableError::Damaged),
            "offset {offset}, value {value}"
        );
    }
    for offset in [48, 72] {
        for value in [BLOCKS, u64::MAX] {
            let image = image(512, &TWO).change(offset, &value.to_le_bytes());
            assert_eq!(image.read().err(), Some(TableError::Damaged));
        }
    }
}

/// Random damage behind right checksums must neither panic nor lead outside the disk.
#[test]
fn random_damage_is_survived() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let intact = image(512, &TWO);
    for _ in 0..500 {
        let mut damaged = Image {
            block_size: 512,
            bytes: intact.bytes.clone(),
        };
        for _ in 0..1 + random() % 4 {
            let offset = (random() % 92) as usize;
            damaged.block(1)[offset] = random() as u8;
        }
        let entry = 1024 + (random() % 256) as usize;
        damaged.bytes[entry] = random() as u8;
        let table = crc32(&damaged.bytes[1024..1024 + ENTRIES * ENTRY]);
        damaged.block(1)[88..92].copy_from_slice(&table.to_le_bytes());
        damaged.seal(1);
        if let Ok(table) = damaged.read() {
            for partition in &table.partitions {
                assert!(partition.range.blocks() <= BLOCKS);
            }
        }
    }
}

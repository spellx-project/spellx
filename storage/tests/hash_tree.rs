// SPDX-License-Identifier: GPL-2.0-only

//! Builds hash trees, checks that `veritysetup` finds the same roots, and changes everything
//! that can be changed.

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use block::BlockError;
use common::{disk, now};
use framework::sha256::{sha256, Digest};
use storage::erofs::{Erofs, FsError};
use storage::hash_tree::{Checked, Root, TreeError};
use storage::Source;

/// Numbers that look random.
fn numbers() -> impl FnMut() -> u32 {
    let mut number = 1u32;
    move || {
        number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        number
    }
}

fn data(len: usize) -> Vec<u8> {
    let mut next = numbers();
    (0..len / 4).flat_map(|_| next().to_le_bytes()).collect()
}

struct Shape {
    data_block: usize,
    hash_block: usize,
    blocks: usize,
    salt: Vec<u8>,
}

impl Shape {
    fn small(blocks: usize) -> Self {
        Self {
            data_block: 1024,
            hash_block: 512,
            blocks,
            salt: vec![0xa5; 32],
        }
    }

    fn len(&self) -> usize {
        self.data_block * self.blocks
    }

    /// Where the header is.
    fn position(&self) -> u64 {
        self.len() as u64
    }
}

/// An image with its hash tree behind it, and the root of the tree.
fn image(shape: &Shape, mut image: Vec<u8>) -> (Vec<u8>, Root) {
    assert_eq!(image.len(), shape.len());
    let hash = |block: &[u8]| sha256(&[shape.salt.as_slice(), block].concat());
    let mut level: Vec<Digest> = image.chunks(shape.data_block).map(hash).collect();
    let mut levels = Vec::new();
    while level.len() > 1 {
        let mut bytes = level.concat();
        bytes.resize(bytes.len().next_multiple_of(shape.hash_block), 0);
        level = bytes.chunks(shape.hash_block).map(hash).collect();
        levels.push(bytes);
    }
    let mut header = vec![0; 512];
    header[..8].copy_from_slice(b"verity\0\0");
    header[8] = 1;
    header[12] = 1;
    header[32..38].copy_from_slice(b"sha256");
    header[64..68].copy_from_slice(&(shape.data_block as u32).to_le_bytes());
    header[68..72].copy_from_slice(&(shape.hash_block as u32).to_le_bytes());
    header[72..80].copy_from_slice(&(shape.blocks as u64).to_le_bytes());
    header[80..82].copy_from_slice(&(shape.salt.len() as u16).to_le_bytes());
    header[88..88 + shape.salt.len()].copy_from_slice(&shape.salt);
    image.extend(header);
    image.resize(image.len().next_multiple_of(shape.hash_block), 0);
    image.extend(levels.into_iter().rev().flatten());
    image.resize(image.len().next_multiple_of(4096), 0);
    let root = Root {
        digest: level[0],
        blocks: shape.blocks as u64,
    };
    (image, root)
}

fn open(image: Vec<u8>, shape: &Shape, root: Root) -> Result<Checked, TreeError> {
    now(Checked::open(disk(image, 512).0, shape.position(), root))
}

fn read(checked: &Checked, position: u64, len: usize) -> Result<Vec<u8>, BlockError> {
    let mut output = vec![0; len];
    now(checked.read_bytes(position, &mut output)).map(|()| output)
}

/// The roots are what `veritysetup format` prints for the same data.
#[test]
fn trees_of_every_height_match_veritysetup() {
    for (data_block, hash_block, blocks, salt, root) in [
        (
            4096,
            4096,
            1,
            vec![],
            "94c7b23d9b9556ae628631ed99d1d8793b7a601709af9b827fcd7920b96b29a1",
        ),
        (
            4096,
            4096,
            2,
            vec![0x00, 0x11, 0xaa, 0xbb],
            "6cf8d9250af217d4d421bdd314ddb19ca961824f89c532f817b9b2d0d76dedf3",
        ),
        (
            4096,
            4096,
            128,
            vec![0; 32],
            "5afea6771f759cc1fe7980a71e07fc35c13f4ca6340dbdd2e3cf7ca1d4c5fba4",
        ),
        (
            4096,
            4096,
            129,
            vec![0xff; 32],
            "a03abea8987b657b7173ea5dc02ccd4b735cc95235f37cde2aefacbf8dca29f9",
        ),
        (
            1024,
            512,
            300,
            vec![0xa5; 256],
            "44d18281e08eb9683d0b0683155ee112a2dd913482a68d812c547bedc7b86bd5",
        ),
        (
            512,
            1024,
            1025,
            vec![1],
            "f4fa5cedbaf03194074bbba2c0a3e611e969c1be263510f507252a3944c5bee4",
        ),
    ] {
        let shape = Shape {
            data_block,
            hash_block,
            blocks,
            salt,
        };
        let data = data(shape.len());
        let (image, found) = image(&shape, data.clone());
        let digest: String = found.digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(digest, root, "{blocks} blocks");

        let checked = open(image, &shape, found).unwrap();
        assert_eq!(checked.size(), data.len() as u64);
        assert_eq!(read(&checked, 0, data.len()).unwrap(), data);
        for (position, len) in [(0, 1), (511, 2), (data.len() - 7, 7), (data.len(), 0)] {
            let expected = &data[position..position + len];
            assert_eq!(read(&checked, position as u64, len).unwrap(), expected);
        }
        let end = data.len() as u64;
        assert_eq!(read(&checked, end, 1), Err(BlockError::OutOfRange));
        assert_eq!(read(&checked, end - 1, 2), Err(BlockError::OutOfRange));
        assert_eq!(read(&checked, u64::MAX, 2), Err(BlockError::OutOfRange));
    }
}

/// One changed bit anywhere: a read gives the right data or an error, never other data.
#[test]
fn no_changed_bit_goes_unnoticed() {
    let shape = Shape::small(300);
    let data = data(shape.len());
    let (image, root) = image(&shape, data.clone());
    let header = shape.len()..shape.len() + 120;
    let mut next = numbers();
    let mut refused = [0; 2];
    for round in 0..600 {
        let place = next() as usize;
        let at = match round % 3 {
            0 => place % data.len(),
            1 => header.start + place % header.len(),
            _ => header.start + 512 + place % (image.len() - header.start - 512),
        };
        let mut changed = image.clone();
        changed[at] ^= 1 << (place % 8);
        let Ok(checked) = open(changed, &shape, root) else {
            assert!(at >= data.len());
            refused[0] += 1;
            continue;
        };
        for (block, expected) in data.chunks(shape.data_block).enumerate() {
            let position = block * shape.data_block;
            match read(&checked, position as u64, shape.data_block) {
                Ok(found) => {
                    assert!(found == expected, "bit in {at}, block {block}");
                    assert!(!(position..position + shape.data_block).contains(&at));
                }
                Err(error) => {
                    assert_eq!(error, BlockError::Damaged);
                    refused[1] += 1;
                }
            }
        }
    }
    assert!(refused[0] > 100 && refused[1] > 300, "{refused:?}");
}

#[test]
fn a_tree_needs_the_right_root() {
    let shape = Shape::small(300);
    let (image, root) = image(&shape, data(shape.len()));
    let mut other = root;
    other.digest[31] ^= 1;
    assert_eq!(
        open(image.clone(), &shape, other).err(),
        Some(TreeError::Damaged)
    );
    let mut empty = image.clone();
    empty[shape.len()] = 0;
    assert_eq!(
        open(empty, &shape, root).err(),
        Some(TreeError::WrongFormat)
    );
    let mut sha1 = image;
    sha1[shape.len() + 32..][..6].copy_from_slice(b"sha1\0\0");
    assert_eq!(open(sha1, &shape, root).err(), Some(TreeError::Unsupported));
}

/// Without the number of blocks in the root, the highest block of hashes would be valid data
/// of an image with one block.
#[test]
fn hashes_do_not_pass_for_data() {
    let shape = Shape {
        data_block: 512,
        hash_block: 512,
        blocks: 16,
        salt: vec![7; 8],
    };
    let (image, root) = image(&shape, data(shape.len()));
    let hashes = image[shape.len() + 512..][..512].to_vec();
    let mut forged = hashes;
    forged.extend(&image[shape.len()..][..512]);
    forged[512 + 72] = 1;
    forged.resize(4096, 0);
    let small = Shape { blocks: 1, ..shape };
    assert_eq!(
        open(forged.clone(), &small, root).err(),
        Some(TreeError::Damaged)
    );
    // This is what the number prevents.
    let careless = Root { blocks: 1, ..root };
    assert!(open(forged, &small, careless).is_ok_and(|image| read(&image, 0, 512).is_ok()));
}

/// More blocks of the tree than stay in memory, read back and forth.
#[test]
fn blocks_that_were_forgotten_are_read_again() {
    let shape = Shape::small(2000);
    let data = data(shape.len());
    let (image, root) = image(&shape, data.clone());
    let (range, contents) = disk(image, 512);
    let checked = now(Checked::open(range, shape.position(), root)).unwrap();
    let mut next = numbers();
    for _ in 0..3000 {
        let position = next() as usize % (data.len() - 3000);
        let len = next() as usize % 3000;
        let found = read(&checked, position as u64, len).unwrap();
        assert!(found == data[position..position + len]);
    }
    // The disk changes while it is in use.
    contents.lock().unwrap()[5000] ^= 0x80;
    assert_eq!(read(&checked, 5000, 1), Err(BlockError::Damaged));
    assert_eq!(read(&checked, 6 * 1024, 10).unwrap(), data[6144..6154]);
}

#[test]
fn a_file_system_reports_the_damage() {
    let shape = Shape::small(8);
    let mut contents = data(shape.len());
    contents[1024..1028].copy_from_slice(&0xe0f5_e1e2u32.to_le_bytes());
    let (mut image, root) = image(&shape, contents);
    let checked = open(image.clone(), &shape, root).unwrap();
    // The hashes are right, but this is no file system.
    assert!(!matches!(
        now(Erofs::open(checked)).err(),
        None | Some(FsError::Disk(_))
    ));
    image[1100] ^= 1;
    let checked = open(image, &shape, root).unwrap();
    assert_eq!(
        now(Erofs::open(checked)).err(),
        Some(FsError::Disk(BlockError::Damaged))
    );
}

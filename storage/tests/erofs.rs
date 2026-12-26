// SPDX-License-Identifier: GPL-2.0-only

//! Reads images that `mkfs.erofs` has made and compares them with the files they were
//! made from. Without that program the tests pass without a check, except in CI.

// A test may fail loudly.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{disk, now};
use storage::erofs::{Erofs, FsError, Kind, Node};

/// A folder that is removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("spellx-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// Files of every size that is a border case, and names that need many blocks.
fn fill(root: &Path) {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for len in [
        0, 1, 100, 511, 512, 513, 4000, 4095, 4096, 4097, 8192, 70_000, 300_001,
    ] {
        fs::write(root.join(format!("random-{len}")), random.bytes(len)).unwrap();
        let text = b"the same text again and again, ".iter().copied().cycle();
        fs::write(
            root.join(format!("text-{len}")),
            text.take(len).collect::<Vec<_>>(),
        )
        .unwrap();
    }
    let many = root.join("many");
    fs::create_dir(&many).unwrap();
    for index in 0..1500 {
        fs::write(many.join(format!("file {index}")), index.to_string()).unwrap();
    }
    fs::write(many.join("n".repeat(254)), "long name").unwrap();
    let deep = root.join("a/b/c/d/e");
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("имя"), "deep").unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    symlink("a/b/c", root.join("link")).unwrap();
    symlink("x".repeat(3000), root.join("long link")).unwrap();
    // A hole between two pieces of data.
    let mut sparse = vec![0u8; 200_000];
    sparse[..10].fill(1);
    sparse[199_990..].fill(2);
    fs::write(root.join("sparse"), sparse).unwrap();
}

/// Makes an image with these options, or returns `None` without the program.
fn image(folder: &Folder, options: &[&str]) -> Option<Vec<u8>> {
    let tree = folder.0.join("tree");
    if !tree.exists() {
        fs::create_dir(&tree).unwrap();
        fill(&tree);
    }
    let path = folder.0.join("image");
    let _ = fs::remove_file(&path);
    match Command::new("mkfs.erofs")
        .arg("--quiet")
        .args(options)
        .arg(&path)
        .arg(&tree)
        .output()
    {
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{options:?}: {message}");
        }
        Err(error) => {
            assert!(std::env::var_os("CI").is_none(), "mkfs.erofs: {error}");
            eprintln!("skipped, because mkfs.erofs did not start: {error}");
            return None;
        }
    }
    let mut bytes = fs::read(path).unwrap();
    bytes.resize(bytes.len().next_multiple_of(4096), 0);
    Some(bytes)
}

fn open(bytes: Vec<u8>) -> Result<Erofs, FsError> {
    now(Erofs::open(disk(bytes, 512).0))
}

/// What `dump.erofs` says about a file, for the message of a failed test.
fn describe(folder: &Path, name: &[u8]) -> String {
    let path = Path::new("/").join(OsStr::from_bytes(name));
    let output = Command::new("dump.erofs")
        .arg("-e")
        .arg("--path")
        .arg(path)
        .arg(folder.join("image"))
        .output();
    output.map_or_else(
        |error| error.to_string(),
        |output| String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// The start of a node and what follows it, for the same purpose.
fn raw_node(folder: &Path, number: u64) -> String {
    let Ok(bytes) = fs::read(folder.join("image")) else {
        return String::new();
    };
    let first = u32::from_le_bytes(bytes[1064..1068].try_into().unwrap());
    let start = (u64::from(first) * 4096).wrapping_add(number.wrapping_mul(32)) as usize;
    let end = bytes.len().min(start.saturating_add(160));
    format!(
        "node {number:#x} at {start:#x}: {:02x?}",
        bytes.get(start..end)
    )
}

fn list(image: &Erofs, directory: &Node) -> Result<BTreeMap<Vec<u8>, (u64, Kind)>, FsError> {
    let mut names = BTreeMap::new();
    let mut block = 0;
    while let Some(entries) = now(image.entries(directory, block))? {
        for entry in entries {
            names.insert(entry.name, (entry.node, entry.kind));
        }
        block += 1;
    }
    Ok(names)
}

/// Compares a directory and everything in it with the original.
fn compare(image: &Erofs, directory: &Node, original: &Path) -> usize {
    let mut names = list(image, directory).unwrap();
    assert_eq!(names.remove(&b"."[..]).unwrap().0, directory.number);
    assert!(names.remove(&b".."[..]).is_some());
    let mut compared = 1;
    for entry in fs::read_dir(original).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().as_bytes();
        let (number, kind) = names
            .remove(name)
            .unwrap_or_else(|| panic!("{} is missing", path.display()));
        let node = now(image.lookup(directory, name)).unwrap_or_else(|error| {
            let folder = original.parent().unwrap();
            panic!(
                "{}: {error}\n{}\n{}",
                path.display(),
                describe(folder, name),
                raw_node(folder, number)
            )
        });
        assert_eq!((node.number, node.kind), (number, kind));
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert_eq!(u32::from(node.permissions), metadata.mode() & 0o7777);
        assert_eq!((node.user, node.group), (metadata.uid(), metadata.gid()));
        compared += match node.kind {
            Kind::Directory => compare(image, &node, &path),
            Kind::SymbolicLink => {
                let target = now(image.read_all(&node, 4096)).unwrap();
                assert_eq!(OsStr::from_bytes(&target), fs::read_link(&path).unwrap());
                1
            }
            Kind::File => {
                let expected = fs::read(&path).unwrap();
                let contents = now(image.read_all(&node, 1 << 20)).unwrap();
                assert!(contents == expected, "{} differs", path.display());
                1
            }
            Kind::Other => panic!("{} has a wrong kind", path.display()),
        };
    }
    assert!(names.is_empty(), "too many names: {names:?}");
    compared
}

fn compare_images(name: &str, variants: &[&[&str]]) {
    let folder = Folder::new(name);
    for options in variants {
        let Some(bytes) = image(&folder, options) else {
            return;
        };
        let image = open(bytes).unwrap_or_else(|error| panic!("{options:?}: {error}"));
        println!("image made with {options:?}");
        let root = now(image.root()).unwrap();
        let compared = compare(&image, &root, &folder.0.join("tree"));
        assert!(compared > 1500, "{options:?}: only {compared}");
    }
}

#[test]
fn files_without_compression_are_read_back() {
    compare_images(
        "erofs-plain",
        &[
            &[],
            &["-Eforce-inode-extended"],
            &["-Eforce-inode-compact", "-T0"],
            &["-Enoinline_data"],
            &["-b512"],
            &["-b1024", "-Eforce-inode-extended"],
        ],
    );
}

#[test]
fn files_in_chunks_are_read_back() {
    compare_images(
        "erofs-chunks",
        &[
            &["--chunksize=4096"],
            &["--chunksize=65536", "-Eforce-chunk-indexes"],
            &["--chunksize=4096", "-Ededupe"],
        ],
    );
}

// Blocks smaller than 4096 bytes are missing here, because mkfs.erofs 1.7.1 makes
// compressed images with them that its own fsck.erofs refuses.
#[test]
fn compressed_files_are_read_back() {
    compare_images(
        "erofs-lz4",
        &[&["-zlz4"], &["-zlz4hc,12"], &["-zlz4", "-Elegacy-compress"]],
    );
}

// Version 1.9 of mkfs.erofs makes images with this option that lack most files. Its own
// fsck.erofs refuses them too, so it is asked first.
#[test]
fn compressed_extents_that_files_share_are_read_back() {
    let options = &["-zlz4hc", "-Ededupe"][..];
    let folder = Folder::new("erofs-lz4-shared");
    if image(&folder, options).is_none() {
        return;
    }
    let check = Command::new("fsck.erofs")
        .arg(folder.0.join("image"))
        .output()
        .unwrap();
    if check.status.success() {
        compare_images("erofs-lz4-shared", &[options]);
    } else {
        eprintln!("skipped, because fsck.erofs refuses the image of mkfs.erofs");
    }
}

#[test]
fn compressed_extents_of_many_blocks_are_read_back() {
    compare_images(
        "erofs-lz4-large",
        &[
            &["-zlz4hc", "-C16384"],
            &["-zlz4hc", "-C65536", "-Eforce-inode-extended"],
            &["-zlz4hc", "-C1048576"],
            &["-zlz4hc", "-C65536", "-Elegacy-compress"],
        ],
    );
}

#[test]
fn paths_and_pieces_of_files_are_found() {
    let folder = Folder::new("erofs-paths");
    for options in [&[][..], &["-zlz4"], &["-zlz4hc", "-C65536"]] {
        if let Some(bytes) = image(&folder, options) {
            find_pieces(&folder, &open(bytes).unwrap());
        }
    }
}

fn find_pieces(folder: &Folder, image: &Erofs) {
    let file = now(image.find("/a/b//c/d/e/имя".as_bytes())).unwrap();
    assert_eq!(now(image.read_all(&file, 100)).unwrap(), b"deep");
    assert_eq!(now(image.read_all(&file, 3)), Err(FsError::OutOfMemory));
    let directory = now(image.find(b"a/b")).unwrap();
    let same = now(image.find_below(directory, "c/d/e/имя".as_bytes()));
    assert_eq!(same, Ok(file));
    assert_eq!(
        now(image.find_below(directory, b"a")),
        Err(FsError::NotFound)
    );
    for (path, error) in [
        (&b"a/x"[..], FsError::NotFound),
        (b"!", FsError::NotFound),
        (b"zzz", FsError::NotFound),
        (b"many/file 15000", FsError::NotFound),
        (b"text-1/x", FsError::NotDirectory),
        (b"link/d", FsError::NotDirectory),
    ] {
        assert_eq!(now(image.find(path)), Err(error));
    }

    for name in ["random-70000", "text-70000"] {
        let expected = fs::read(folder.0.join("tree").join(name)).unwrap();
        let file = now(image.find(name.as_bytes())).unwrap();
        for (offset, len) in [
            (0, 1),
            (4095, 2),
            (30_001, 9000),
            (65_530, 10),
            (69_990, 100),
            (69_999, 1),
        ] {
            let mut part = vec![0u8; len];
            let count = now(image.read(&file, offset as u64, &mut part)).unwrap();
            let end = (offset + len).min(expected.len());
            assert_eq!(part[..count], expected[offset..end]);
        }
        let mut part = [7u8; 4];
        assert_eq!(now(image.read(&file, 70_000, &mut part)), Ok(0));
        assert_eq!(now(image.read(&file, u64::MAX, &mut part)), Ok(0));
    }
}

#[test]
fn a_damaged_superblock_is_noticed() {
    let folder = Folder::new("erofs-superblock");
    let Some(bytes) = image(&folder, &[]) else {
        return;
    };
    for at in 1024..1024 + 128 {
        let mut damaged = bytes.clone();
        damaged[at] ^= 0x10;
        assert!(open(damaged).is_err(), "byte {at}");
    }
    assert_eq!(open(vec![0; 8192]).err(), Some(FsError::WrongFormat));
    assert_eq!(open(vec![0; 512]).err(), Some(FsError::WrongFormat));
    // Cut off in the middle.
    assert_eq!(
        open(bytes[..bytes.len() / 2 / 512 * 512].to_vec()).err(),
        Some(FsError::Corrupt)
    );
}

/// Reads everything that a damaged image still offers. Errors are fine, a panic or a
/// loop without an end is not.
fn wander(image: &Erofs, directory: &Node, budget: &mut usize) {
    let Ok(names) = list(image, directory) else {
        return;
    };
    for (name, (number, _)) in names {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let _ = now(image.lookup(directory, &name));
        let Ok(node) = now(image.node(number)) else {
            continue;
        };
        if node.kind == Kind::Directory {
            if name != b"." && name != b".." && node.size < 1 << 20 {
                wander(image, &node, budget);
            }
        } else {
            let _ = now(image.read_all(&node, 1 << 20));
            let _ = now(image.read(&node, node.size / 2, &mut [0; 100]));
        }
    }
}

fn damage(name: &str, options: &[&str], seed: u64) {
    let folder = Folder::new(name);
    let mut random = Random(seed);
    let Some(intact) = image(&folder, options) else {
        return;
    };
    for _ in 0..40 {
        let mut damaged = intact.clone();
        // Without the checksum, damage in the superblock gets further.
        damaged[1024 + 8] &= !1;
        for _ in 0..1 + random.next() % 40 {
            // Most of the structures are close to the start.
            let area = if random.next().is_multiple_of(2) {
                damaged.len()
            } else {
                damaged.len().min(40_000)
            };
            let at = 1024 + 12 + random.next() as usize % (area - 1036);
            damaged[at] = random.next() as u8;
        }
        if let Ok(image) = open(damaged) {
            if let Ok(root) = now(image.root()) {
                wander(&image, &root, &mut 300);
            }
        }
    }
}

#[test]
fn damage_without_compression_is_survived() {
    damage("erofs-damage", &["-b512"], 1);
}

#[test]
fn damage_in_chunks_is_survived() {
    let options = ["--chunksize=4096", "-Eforce-chunk-indexes"];
    damage("erofs-damage-chunks", &options, 2);
}

#[test]
fn damage_in_compressed_files_is_survived() {
    damage("erofs-damage-lz4", &["-zlz4hc", "-C16384"], 3);
}

#[test]
fn damage_in_large_indexes_is_survived() {
    let options = ["-zlz4", "-Elegacy-compress"];
    damage("erofs-damage-legacy", &options, 4);
}

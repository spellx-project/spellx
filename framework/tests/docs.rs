// SPDX-License-Identifier: GPL-2.0-only

//! Compares the documentation with the code: the numbers of the interface for programs, and
//! the files that the text points to.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap()
}

/// A number, a constant from above, or some of them with `+`, `*` or `<<` between them.
fn evaluate(text: &str, known: &BTreeMap<String, i64>) -> Option<i64> {
    let binary = |operator: &str, apply: fn(i64, i64) -> i64| {
        let (left, right) = text.split_once(operator)?;
        Some(apply(evaluate(left, known)?, evaluate(right, known)?))
    };
    let text = text.trim();
    binary("<<", |left, right| left << right)
        .or_else(|| binary("+", |left, right| left + right))
        .or_else(|| binary("*", |left, right| left * right))
        .or_else(|| known.get(text).copied())
        .or_else(|| number(text))
}

fn number(text: &str) -> Option<i64> {
    let digits = text.trim().trim_end_matches(',').replace('_', "");
    match digits.strip_prefix("0x") {
        Some(digits) => i64::from_str_radix(digits, 16).ok(),
        None => digits.parse().ok(),
    }
}

/// The constants that programs see.
fn constants() -> BTreeMap<String, i64> {
    let source = read("framework/src/user_abi.rs");
    let mut known = BTreeMap::new();
    for item in source.split("pub const ").skip(1) {
        let Some((name, rest)) = item.split_once(':') else {
            continue;
        };
        let value = rest
            .split_once('=')
            .and_then(|(_, rest)| rest.split_once(';'));
        if let Some(value) = value.and_then(|(value, _)| evaluate(value, &known)) {
            known.insert(name.to_owned(), value);
        }
    }
    known
}

/// The cells of every line of a table, without the backquotes.
fn rows(text: &str) -> impl Iterator<Item = Vec<String>> + '_ {
    text.lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            let cells = line.trim_matches('|').split('|');
            cells.map(|cell| cell.trim().replace('`', "")).collect()
        })
}

/// The number that a cell starts with.
fn first_number(cell: &str) -> Option<i64> {
    number(cell.split_whitespace().next()?)
}

#[test]
fn the_interface_for_programs_is_documented_with_the_right_numbers() {
    let constants = constants();
    let text = read("docs/system-calls.md") + &read("docs/rings.md");
    let mut documented = BTreeMap::new();
    for row in rows(&text) {
        let [first, second, ..] = row.as_slice() else {
            continue;
        };
        if first.starts_with("ERR_") {
            // The reasons for an error, which has its number in another table.
            continue;
        }
        if let Some(value) = constants.get(first) {
            assert_eq!(first_number(second), Some(*value), "{first} in the table");
            documented.insert(first.clone(), *value);
        } else if let Some(value) = constants.get(second) {
            // Rights have their bit in the first column and the value in the third.
            let cell = row.get(2).filter(|_| second.starts_with("RIGHT_"));
            let shown = first_number(cell.unwrap_or(first));
            assert_eq!(shown, Some(*value), "{second} in the table");
            documented.insert(second.clone(), *value);
        } else if let Some(shown) = first_number(first) {
            // The arguments follow the name of the call.
            let name = second.split_whitespace().next().unwrap_or("");
            let name = format!("SYSCALL_{}", name.to_uppercase());
            if let Some(value) = constants.get(&name) {
                assert_eq!(shown, *value, "{second} in the table");
                documented.insert(name, *value);
            }
        }
    }
    let missing: Vec<&String> = constants
        .keys()
        .filter(|name| {
            [
                "SYSCALL_",
                "ERR_",
                "EXIT_",
                "RIGHT_",
                "MAX_",
                "RING_",
                "RESOURCE_",
                "USER_",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        })
        .filter(|name| !documented.contains_key(*name))
        .collect();
    assert!(missing.is_empty(), "not documented: {missing:?}");
    assert!(documented.len() > 60, "found only {}", documented.len());
}

/// The guide for programs shows parts of programs that exist.
#[test]
fn the_code_in_the_guide_for_programs_is_that_of_the_programs() {
    let programs = ["hello", "init"]
        .map(|name| read(&format!("framework/userspace/{name}/src/main.rs")))
        .concat();
    let guide = read("docs/writing-a-program.md");
    let blocks: Vec<&str> = guide.split("```rust\n").skip(1).collect();
    assert!(blocks.len() > 3);
    for block in blocks {
        let code = block.split("```").next().unwrap();
        assert!(programs.contains(code), "no program contains:\n{code}");
    }
}

/// Every Markdown file of the repository except for those that `target` contains.
fn documents() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut directories = vec![root()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    directories.push(path);
                }
            } else if name.ends_with(".md") {
                found.push(path);
            }
        }
    }
    found
}

/// The names under which GitHub offers the headings of a document as links.
fn anchors(text: &str) -> Vec<String> {
    let mut in_code = false;
    let mut found = Vec::new();
    for line in text.lines() {
        if line.starts_with("```") {
            in_code = !in_code;
        }
        if in_code || !line.starts_with('#') {
            continue;
        }
        let heading = line.trim_start_matches('#').trim().to_lowercase();
        found.push(
            heading
                .chars()
                .filter(|letter| letter.is_alphanumeric() || " -_".contains(*letter))
                .map(|letter| if letter == ' ' { '-' } else { letter })
                .collect(),
        );
    }
    found
}

#[test]
fn links_lead_to_places_that_exist() {
    let mut links = 0;
    for document in documents() {
        let text = fs::read_to_string(&document).unwrap();
        for link in text.split("](").skip(1) {
            let link = link.split(')').next().unwrap();
            if link.contains("://") {
                continue;
            }
            let (target, anchor) = link.split_once('#').unwrap_or((link, ""));
            let path = if target.is_empty() {
                document.clone()
            } else {
                document.parent().unwrap().join(target)
            };
            assert!(path.exists(), "{}: {link}", document.display());
            if !anchor.is_empty() {
                let known = anchors(&fs::read_to_string(&path).unwrap());
                assert!(
                    known.iter().any(|name| name == anchor),
                    "{}: {link} is none of {known:?}",
                    document.display()
                );
            }
            links += 1;
        }
    }
    assert!(links > 20, "found only {links}");
}

/// A page that no other page links to is a page that nobody finds.
#[test]
fn every_document_can_be_found_from_the_index() {
    let index = root().join("docs/README.md").canonicalize().unwrap();
    let mut found = vec![index];
    let mut next = 0;
    while let Some(document) = found.get(next).cloned() {
        next += 1;
        let text = fs::read_to_string(&document).unwrap();
        for link in text.split("](").skip(1) {
            let target = link.split([')', '#']).next().unwrap();
            let path = document.parent().unwrap().join(target);
            if !target.ends_with(".md") || target.contains("://") {
                continue;
            }
            let path = path.canonicalize().unwrap();
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    let docs = root().join("docs").canonicalize().unwrap();
    for document in documents() {
        let document = document.canonicalize().unwrap();
        assert!(
            !document.starts_with(&docs) || found.contains(&document),
            "nothing links to {}",
            document.display()
        );
    }
}

#[test]
fn files_that_the_text_names_exist() {
    let directories: Vec<String> = fs::read_dir(root())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| name != "target" && !name.starts_with('.'))
        .collect();
    let mut files = 0;
    for document in documents() {
        // A proposal is not changed when a file moves later.
        if document.to_string_lossy().contains("docs/rfc/") {
            continue;
        }
        let text = fs::read_to_string(&document).unwrap();
        for code in text.split('`').skip(1).step_by(2) {
            // The rest can be the arguments of a script.
            let name = code.split_whitespace().next().unwrap_or("");
            let first = name.split('/').next().unwrap_or("");
            let is_path = name.contains('/')
                && name
                    .chars()
                    .all(|letter| letter.is_ascii_alphanumeric() || "/._-".contains(letter));
            if !is_path
                || !directories.iter().any(|directory| directory == first)
                // Those belong to Linux.
                || name.ends_with(".c")
            {
                continue;
            }
            assert!(root().join(name).exists(), "{}: {name}", document.display());
            files += 1;
        }
    }
    assert!(files > 30, "found only {files}");
}

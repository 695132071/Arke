// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A Subversion working copy's records: the database `.svn/wc.db` at its top (Subversion 1.7 and
//! later; before that every folder had records of its own, in another form).

use std::collections::HashMap;
use std::path::Path;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::sqlite::{Database, Row};
use super::{Look, Recorded, Stamp, Tracked, Tree, VcsScan, VcsStatus, folder_in, split};
use crate::entry::{Entry, EntryKind};

/// The database in the `.svn` folder.
pub(super) const DATABASE: &str = "wc.db";

/// What Subversion ignores everywhere unless the user's settings say otherwise.
const IGNORED: &str = "*.o *.lo *.la *.al .libs *.so *.so.[0-9]* *.a *.pyc *.pyo __pycache__ \
                       *.rej *~ #*# .#* .*.swp .DS_Store [Tt]humbs.db";

/// Items in the folder `?1` and below it: `?2` and `?3` are where the paths below it start and
/// end (`/` is followed by `0`). The top folder's path is empty, and so is `?2` then.
macro_rules! below {
    ($select:literal, $from:literal, $rest:literal) => {
        text(concat!(
            "SELECT ",
            $select,
            " FROM ",
            $from,
            " WHERE local_relpath = ?1 OR (local_relpath >= ?2 AND (?3 = '' OR local_relpath < ?3)) ",
            $rest,
            "\0"
        ))
    };
}

/// A query put together with the NUL at its end; none at all without one, which no test gets by.
const fn text(query: &'static str) -> &'static std::ffi::CStr {
    match std::ffi::CStr::from_bytes_with_nul(query.as_bytes()) {
        Ok(query) => query,
        Err(_) => c"",
    }
}

/// A change copied, moved or added stands over what was there before, at a higher `op_depth`: the
/// last row of a path is the one that counts.
const NODES: &std::ffi::CStr = below!(
    "local_relpath, op_depth, presence, kind, translated_size, last_mod_time, checksum, properties",
    "nodes",
    "ORDER BY local_relpath, op_depth"
);
/// Changes to properties, and conflicts.
const ACTUAL: &std::ffi::CStr = below!(
    "local_relpath, conflict_data IS NOT NULL, properties",
    "actual_node",
    ""
);
/// The same in the databases of Subversion 1.7.
const ACTUAL_17: &std::ffi::CStr = below!(
    "local_relpath, conflict_old IS NOT NULL OR conflict_new IS NOT NULL OR \
     conflict_working IS NOT NULL OR prop_reject IS NOT NULL OR tree_conflict_data IS NOT NULL, \
     properties",
    "actual_node",
    ""
);
/// The properties of the folder `?1` and of those it is in.
const PROPERTIES: &std::ffi::CStr = c"SELECT local_relpath, properties FROM (\
     SELECT local_relpath, op_depth, properties FROM nodes \
     UNION ALL SELECT local_relpath, 1000000, properties FROM actual_node \
     WHERE properties IS NOT NULL) \
     WHERE local_relpath = ?1 ORDER BY op_depth";

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Folder,
    File,
    /// What Windows has in the place of a link isn't compared.
    Link,
}

/// What a node is, from its rows.
struct Node {
    kind: NodeKind,
    /// On disk, by the records; one deleted, or left out of the working copy, isn't.
    present: bool,
    /// Added since the last commit, or deleted when it isn't present.
    differs: bool,
    size: Option<u64>,
    stamp: Option<Stamp>,
    recorded: Option<Recorded>,
}

pub(super) fn scan(
    look: &mut Look<'_>,
    dir: &Path,
    below: &str,
    records: &Path,
    entries: &[Entry],
) -> Option<VcsScan> {
    let database = Database::open(&records.join(DATABASE))?;
    // Subversion's own spelling of the folder, which the database is searched by.
    let folder = spelled(look, &database, dir, below)?;
    let (from, to) = if folder.is_empty() {
        (String::new(), String::new())
    } else {
        (format!("{folder}/"), format!("{folder}0"))
    };
    let words = [folder.as_str(), &from, &to];
    let mut nodes: HashMap<String, Node> = HashMap::new();
    database.rows(NODES, &words, |row| {
        if (look.stale)() {
            return None;
        }
        let key = look.fold(row.text(0)?);
        let before = nodes.remove(&key);
        nodes.insert(key, node(row, before.as_ref())?);
        Some(())
    })?;
    let mut tree = Tree::new();
    for (path, node) in &nodes {
        if path == below || !node.present {
            continue;
        }
        let (parent, name) = split(path);
        let status = node.differs.then_some(VcsStatus::Added);
        let parent = folder_in(&mut tree, below, parent);
        if node.kind == NodeKind::Folder {
            *parent.folders.entry(name.to_owned()).or_default() = status;
            folder_in(&mut tree, below, path);
        } else {
            parent.files.insert(
                name.to_owned(),
                Tracked {
                    size: node.size,
                    stamp: node.stamp,
                    recorded: node.recorded,
                    runs: None,
                    status,
                    let_be: node.kind == NodeKind::Link,
                },
            );
        }
    }
    // A deletion that isn't committed is a change to the folder it was in.
    for (path, node) in &nodes {
        if !node.present && node.differs && path != below {
            note(&mut tree, below, split(path).0, VcsStatus::Modified);
        }
    }
    let mut changed = |row: &Row<'_>| {
        let key = look.fold(row.text(0)?);
        let status = if row.number(1).is_some_and(|conflict| conflict != 0) {
            VcsStatus::Conflicted
        } else if row.bytes(2).is_some() {
            VcsStatus::Modified
        } else {
            return Some(());
        };
        if key != below {
            note(&mut tree, below, &key, status);
        }
        Some(())
    };
    database
        .rows(ACTUAL, &words, &mut changed)
        .or_else(|| database.rows(ACTUAL_17, &words, &mut changed))?;
    let ignored = ignored(look, &database, dir, &folder);
    let known = nodes.get(below).is_some_and(|node| node.present);
    let fs = look.fs;
    let items = look.marks(&tree, dir, below, entries, &mut |path, entry| {
        let is_folder = entry.kind == EntryKind::Dir;
        // In a folder that isn't under version control itself, only that one is told. Another
        // working copy (an external) has records of its own.
        known
            && !ignored.matched(path, is_folder).is_ignore()
            && !(is_folder
                && [".svn", ".git"]
                    .iter()
                    .any(|name| fs.stat(&path.join(name)).is_ok()))
    })?;
    Some(VcsScan {
        records: records.to_path_buf(),
        items,
    })
}

/// Notes `status` of the item `path` in `tree`, unless a worse one is known.
fn note(tree: &mut Tree, below: &str, path: &str, status: VcsStatus) {
    // The folder looked at has no mark here: it is an item of the one above.
    if path == below {
        return;
    }
    let (parent, name) = split(path);
    let folder = folder_in(tree, below, parent);
    if let Some(file) = folder.files.get_mut(name) {
        file.status = file.status.max(Some(status));
    } else {
        let known = folder.folders.entry(name.to_owned()).or_default();
        *known = (*known).max(Some(status));
    }
}

/// `dir` as the database spells it. A folder it doesn't know is `below`, as it was given.
fn spelled(look: &Look<'_>, database: &Database, dir: &Path, below: &str) -> Option<String> {
    let given = dir.strip_prefix(&look.root).ok()?.to_str()?;
    let given = given.replace('\\', "/");
    let mut found = None;
    database.rows(
        c"SELECT local_relpath FROM nodes WHERE local_relpath = ?1 LIMIT 1",
        &[&given],
        |row| {
            found = row.text(0).map(str::to_owned);
            Some(())
        },
    )?;
    // Another letter case than Subversion has it in: rare, so all folders may be looked through.
    if found.is_none() && look.folds {
        database.rows(
            c"SELECT DISTINCT local_relpath FROM nodes WHERE kind = 'dir'",
            &[],
            |row| {
                let path = row.text(0)?;
                if look.fold(path) == below {
                    found = Some(path.to_owned());
                }
                Some(())
            },
        )?;
    }
    Some(found.unwrap_or(given))
}

/// What `row` of [`NODES`] says, over what the path's rows before it did.
fn node(row: &Row<'_>, before: Option<&Node>) -> Option<Node> {
    let changed = row.number(1)? > 0;
    let presence = row.text(2)?;
    let present = matches!(presence, "normal" | "incomplete");
    let existed = before.is_some_and(|before| before.present);
    Some(Node {
        kind: match row.text(3)? {
            "dir" => NodeKind::Folder,
            "symlink" => NodeKind::Link,
            _ => NodeKind::File,
        },
        present,
        // One in the place of another is a changed file, not a new one.
        differs: changed && (present != existed || before.is_some_and(|before| before.differs)),
        size: row.number(4).and_then(|size| u64::try_from(size).ok()),
        stamp: row
            .number(5)
            .filter(|&micros| micros != 0)
            .map(|micros| Stamp {
                nanos: i128::from(micros) * 1000,
                unit: 1000,
            }),
        recorded: row.text(6).and_then(|sum| {
            let hex = sum.strip_prefix("$sha1$")?;
            Some(Recorded::Plain(
                crate::format::from_hex(hex)?.try_into().ok()?,
            ))
        }),
    })
}

/// The names ignored in the folder looked at: `svn:ignore` of the folder itself,
/// `svn:global-ignores` of it and of those it is in, and Subversion's own list.
fn ignored(look: &Look<'_>, database: &Database, dir: &Path, folder: &str) -> Gitignore {
    let mut builder = GitignoreBuilder::new(dir);
    let _ = builder.case_insensitive(look.folds);
    let mut add = |patterns: &str| {
        for pattern in patterns.split_whitespace() {
            // These two only mean something to Git.
            let own = if pattern.starts_with(['#', '!']) {
                "\\"
            } else {
                ""
            };
            let _ = builder.add_line(None, &format!("{own}{pattern}"));
        }
    };
    add(IGNORED);
    let mut at = folder;
    loop {
        let mut properties = None;
        let _ = database.rows(PROPERTIES, &[at], |row| {
            properties = row
                .bytes(1)
                .map(<[u8]>::to_vec)
                .or_else(|| properties.take());
            Some(())
        });
        for (name, value) in pairs(&properties.unwrap_or_default()) {
            if name == "svn:global-ignores" || (name == "svn:ignore" && at == folder) {
                add(&value);
            }
        }
        if at.is_empty() {
            break;
        }
        at = split(at).0;
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// The names and values in a list of properties, as Subversion writes them: `(name value ...)`,
/// each either a word as it is, or its length, a space, and its bytes.
fn pairs(list: &[u8]) -> Vec<(String, String)> {
    fn item<'l>(rest: &mut &'l [u8]) -> Option<&'l [u8]> {
        *rest = rest.trim_ascii_start();
        let first = *rest.first()?;
        let end = rest
            .iter()
            .position(|&b| b.is_ascii_whitespace() || b == b')')
            .unwrap_or(rest.len());
        let word = &rest[..end];
        if first.is_ascii_digit() {
            let len: usize = std::str::from_utf8(word).ok()?.parse().ok()?;
            let start = end + 1;
            let value = rest.get(start..start.checked_add(len)?)?;
            *rest = &rest[start + len..];
            return Some(value);
        }
        *rest = &rest[end..];
        (!word.is_empty()).then_some(word)
    }
    let mut found = Vec::new();
    let Some(mut rest) = list.trim_ascii().strip_prefix(b"(") else {
        return found;
    };
    while let Some(name) = item(&mut rest) {
        let Some(value) = item(&mut rest) else { break };
        found.push((
            String::from_utf8_lossy(name).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        ));
    }
    found
}

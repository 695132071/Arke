// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Git and Subversion would say of a folder's items: changed, added, in conflict or not
//! under version control, for the marks after the names (#271).
//!
//! Read from the working copy's own records (Git's index and objects, Subversion's `wc.db`), and
//! never by running `git` or `svn`: both run programs a working copy's configuration names, so
//! opening a folder somebody else made would run what they like.
//!
//! - A file whose size and date are what the records have is unchanged, as both programs take it;
//!   only one whose date alone differs is read and compared ([`Compared`] keeps the answers).
//! - A folder tells the worst of what is below it: that takes listing the folders with files under
//!   version control in it, and ends at the first change found.
//! - Files not under version control only count for themselves, not for the folders above them, and
//!   ignored ones have no mark.
//! - The records name other places (`.git` can be a file that does), and somebody else may have
//!   written them: one that leads to a server isn't gone to, unless the working copy is on it
//!   itself.
//!
//! Everything here reads the disk: background threads only.

mod git;
mod objects;
mod sqlite;
mod svn;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::entry::{Entry, EntryKind};
use crate::fs::Fs;

/// How an item differs from what version control has of it, the least important first. One that
/// doesn't differ has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VcsStatus {
    /// Not under version control, and not ignored.
    Untracked,
    /// New: in the next commit, and not in the last one.
    Added,
    /// Changed since the last commit, or a folder with a change in it.
    Modified,
    /// A merge left it for the user to settle, or a folder with such a file.
    Conflicted,
}

/// What a folder in a working copy holds.
#[derive(Debug)]
pub struct VcsScan {
    /// The folder where version control keeps its records: they change when something is added or
    /// committed, which nothing in the folder shown tells.
    pub records: PathBuf,
    /// The items with something to tell, by name.
    pub items: HashMap<Arc<str>, VcsStatus>,
}

/// Files read and compared before, so a file whose date changed and nothing else (a large one, or
/// one of many) isn't read again each time its folder is looked at.
#[derive(Debug, Default)]
pub struct Compared(HashMap<PathBuf, Answer>);

#[derive(Debug)]
struct Answer {
    size: u64,
    modified: Option<SystemTime>,
    recorded: Recorded,
    same: bool,
}

/// The records of a working copy couldn't be read now (another program holds them, their drive is
/// busy), or nobody waits any more: what they told before still is the best that is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unread;

/// The records of a working copy found above a folder.
enum Records {
    /// The folder `.git` is, or names.
    Git(PathBuf),
    /// The `.svn` folder.
    Svn(PathBuf),
}

/// Whether `name` is the folder (or file) version control keeps its records in.
fn is_records(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".svn")
}

/// The working copy `dir` is in: its top folder, and its records. None inside the records.
fn working_copy(fs: &dyn Fs, dir: &Path) -> Result<Option<(PathBuf, Records)>, Unread> {
    if dir
        .components()
        .any(|part| part.as_os_str().to_str().is_some_and(is_records))
    {
        return Ok(None);
    }
    for root in dir.ancestors() {
        let git = root.join(".git");
        if let Ok(entry) = fs.stat(&git) {
            let records = git::records(fs, root, git, &entry)?;
            return Ok(records.map(|records| (root.to_path_buf(), Records::Git(records))));
        }
        let svn = root.join(".svn");
        if fs.stat(&svn.join(svn::DATABASE)).is_ok() {
            return Ok(Some((root.to_path_buf(), Records::Svn(svn))));
        }
    }
    Ok(None)
}

/// Where `named`, a path read from the records of the working copy at `root`, leads from the
/// folder `from`. `None` when that is a server, unless `root` is on the same share: asking a
/// server for anything tells it who asks, and whoever made the records would only have to have the
/// folder opened for that. So is a path spelled for a device, which may be one too.
///
/// Judged by the name alone; nothing is asked of the disk.
fn led(root: &Path, from: &Path, named: &str) -> Option<PathBuf> {
    let to = crate::path::normalize(&from.join(named));
    let volume = crate::watches::volume_key;
    if volume(&to) == volume(root) {
        return Some(to);
    }
    let drive = matches!(
        to.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    (drive && !crate::fs::is_network_path(&to)).then_some(to)
}

/// The file `path` of the records, if there is one.
fn read_if_there(fs: &dyn Fs, path: &Path) -> Result<Option<Vec<u8>>, Unread> {
    match fs.read(path, u64::MAX) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Unread),
    }
}

/// Reads the marks of folders, one after the other: those in the same repository share one reading
/// of its records, which is most of the work in a large one.
pub struct Scanner<'a> {
    fs: &'a dyn Fs,
    compared: &'a mut Compared,
    /// Says once nobody waits any more.
    stale: &'a dyn Fn() -> bool,
    /// The repository of the folder last read.
    git: Option<git::Repository<'a>>,
}

impl<'a> Scanner<'a> {
    /// `stale` ends what is being read once it says that nobody waits any more.
    pub fn new(fs: &'a dyn Fs, compared: &'a mut Compared, stale: &'a dyn Fn() -> bool) -> Self {
        Self {
            fs,
            compared,
            stale,
            git: None,
        }
    }

    /// What version control says of `entries`, the items of the folder `dir`. `None` when it is in
    /// no working copy, or in one whose records make no sense.
    pub fn scan(&mut self, dir: &Path, entries: &[Entry]) -> Result<Option<VcsScan>, Unread> {
        let Some((root, records)) = working_copy(self.fs, dir)? else {
            return Ok(None);
        };
        let mut look = Look {
            fs: self.fs,
            folds: self.fs.folds_case(&root),
            root,
            compared: &mut *self.compared,
            stale: self.stale,
        };
        let Some(below) = look.key_of(dir) else {
            return Ok(None);
        };
        match records {
            Records::Git(records) => {
                self.git = match self.git.take() {
                    Some(git) if git.is(&look.root, &records) => Some(git),
                    _ => git::Repository::open(self.fs, &look.root, records)?,
                };
                let Some(git) = &mut self.git else {
                    return Ok(None);
                };
                git.scan(&mut look, dir, &below, entries)
            }
            // Whatever goes wrong there, the database couldn't be asked.
            Records::Svn(records) => svn::scan(&mut look, dir, &below, &records, entries)
                .map(Some)
                .ok_or(Unread),
        }
    }
}

/// The hash of a file's content the records have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recorded {
    /// Git's, of the content with a header before it.
    Blob(git::Oid),
    /// Subversion's SHA-1 of the content alone.
    Plain([u8; 20]),
}

/// A date the records have, in units of `unit` nanoseconds: they don't all keep it as exactly as
/// the file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    nanos: i128,
    unit: i128,
}

impl Stamp {
    fn is(self, modified: SystemTime) -> bool {
        nanos_of(modified).div_euclid(self.unit) == self.nanos.div_euclid(self.unit)
    }
}

/// `time` in nanoseconds since 1970, negative before.
fn nanos_of(time: SystemTime) -> i128 {
    let whole = |time: Duration| i128::try_from(time.as_nanos()).unwrap_or(i128::MAX);
    time.duration_since(UNIX_EPOCH)
        .map_or_else(|before| -whole(before.duration()), whole)
}

/// A file under version control, as the records have it.
#[derive(Debug)]
struct Tracked {
    /// Its size when it was last known to be unchanged; `None` when the records don't say.
    size: Option<u64>,
    /// Its date then; `None` when that proves nothing.
    stamp: Option<Stamp>,
    /// `None`: nothing to compare its content with.
    recorded: Option<Recorded>,
    /// Whether it may be run, where the file system knows and the records are to be believed.
    runs: Option<bool>,
    /// What the records alone tell.
    status: Option<VcsStatus>,
    /// It may be missing or differ: the user told version control not to look at it, or it is of a
    /// kind that isn't compared (a link).
    let_be: bool,
}

/// What the records have of one folder; names are keys ([`Look::fold`]).
#[derive(Debug, Default)]
struct Folder {
    files: HashMap<String, Tracked>,
    /// Its folders with something under version control, and what the records alone tell of each.
    folders: HashMap<String, Option<VcsStatus>>,
}

/// The folders with something under version control in the part of the working copy looked at, by
/// their path below its top, `/` between the names and "" for the top.
type Tree = HashMap<String, Folder>;

/// `name` in the folder `parent`, as [`Tree`] names it.
fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// Whether `path` is in the folder `below` of [`Tree`], or in one below it.
fn is_below(path: &str, below: &str) -> bool {
    below.is_empty()
        || path
            .strip_prefix(below)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The folder of [`Tree`] `path` is in, and its own name.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The entry of `folder` in `tree`, made with the folders above it down from `base`.
fn folder_in<'t>(tree: &'t mut Tree, base: &str, folder: &str) -> &'t mut Folder {
    if !tree.contains_key(folder) {
        tree.insert(folder.to_owned(), Folder::default());
        let mut at = folder;
        while at != base {
            let (parent, name) = split(at);
            // One that was there is in the folder above it already.
            let known = tree.contains_key(parent);
            tree.entry(parent.to_owned())
                .or_default()
                .folders
                .entry(name.to_owned())
                .or_default();
            if known {
                break;
            }
            at = parent;
        }
    }
    tree.entry(folder.to_owned()).or_default()
}

/// One look at a working copy.
struct Look<'a> {
    fs: &'a dyn Fs,
    /// Its top folder.
    root: PathBuf,
    /// Names there match whatever their letter case.
    folds: bool,
    compared: &'a mut Compared,
    stale: &'a dyn Fn() -> bool,
}

impl Look<'_> {
    /// `name` as names are compared here.
    fn fold(&self, name: &str) -> String {
        if self.folds {
            name.to_lowercase()
        } else {
            name.to_owned()
        }
    }

    /// `dir` below the top, as [`Tree`] names it.
    fn key_of(&self, dir: &Path) -> Option<String> {
        let below = dir.strip_prefix(&self.root).ok()?;
        let parts: Option<Vec<String>> = below
            .components()
            .map(|part| part.as_os_str().to_str().map(|name| self.fold(name)))
            .collect();
        Some(parts?.join("/"))
    }

    /// What `entry`, the file at `path`, is: what the records tell, or whether it was changed.
    fn file(&mut self, path: &Path, entry: &Entry, tracked: &Tracked) -> Option<VcsStatus> {
        if tracked.status.is_some() || tracked.let_be {
            return tracked.status;
        }
        self.changed(path, entry, tracked)
            .then_some(VcsStatus::Modified)
    }

    fn changed(&mut self, path: &Path, entry: &Entry, tracked: &Tracked) -> bool {
        match entry.kind {
            // A link where the records have a file: its content is another file's.
            EntryKind::Link { .. } => return false,
            EntryKind::Dir => return true,
            EntryKind::File => {}
        }
        if let Some(runs) = tracked.runs
            && entry.mode != 0
            && (entry.mode & 0o100 != 0) != runs
        {
            return true;
        }
        // Git keeps the lower half of a size only.
        let size = match tracked.recorded {
            Some(Recorded::Blob(_)) => entry.size & u64::from(u32::MAX),
            Some(Recorded::Plain(_)) | None => entry.size,
        };
        if tracked.size.is_some_and(|recorded| recorded != size) {
            return true;
        }
        if let (Some(stamp), Some(modified)) = (tracked.stamp, entry.modified)
            && stamp.is(modified)
        {
            return false;
        }
        // Reading it would download it, for a date the sync client may have set.
        if entry.is_cloud_placeholder() {
            return false;
        }
        let Some(recorded) = tracked.recorded else {
            return true;
        };
        if let Some(known) = self.compared.0.get(path)
            && known.size == entry.size
            && known.modified == entry.modified
            && known.recorded == recorded
        {
            return !known.same;
        }
        // Can't be read, or nobody waits: nothing is known of it, and nothing claimed.
        let Some(same) = self.same_content(path, entry.size, recorded) else {
            return false;
        };
        self.compared.0.insert(
            path.to_path_buf(),
            Answer {
                size: entry.size,
                modified: entry.modified,
                recorded,
                same,
            },
        );
        !same
    }

    /// Whether the file at `path`, `size` long, holds what `recorded` is the hash of: as it is,
    /// with the line ends version control keeps (`\n`, where Windows has `\r\n`), or through Git
    /// LFS.
    fn same_content(&self, path: &Path, size: u64, recorded: Recorded) -> Option<bool> {
        let (as_is, line_ends) = self.hash(path, size, recorded, false)?;
        if as_is == recorded {
            return Some(true);
        }
        if line_ends > 0 {
            let (plain, _) = self.hash(path, size.checked_sub(line_ends)?, recorded, true)?;
            if plain == recorded {
                return Some(true);
            }
        }
        if let Recorded::Blob(oid) = recorded {
            let mut whole = Sha256::new();
            self.each_piece(path, |piece| whole.update(piece))?;
            let pointer = git::lfs_pointer(&whole.finalize(), size);
            return Some(git::Oid::of_blob(oid, pointer.as_bytes()) == oid);
        }
        Some(false)
    }

    /// Reads the file at `path` in pieces. `None` when it can't be read or nobody waits any more.
    fn each_piece(&self, path: &Path, mut each: impl FnMut(&[u8])) -> Option<()> {
        let mut file = self.fs.open_sequential(path).ok()?;
        let mut piece = vec![0; 256 * 1024];
        loop {
            if (self.stale)() {
                return None;
            }
            match file.read(&mut piece) {
                Ok(0) => return Some(()),
                Ok(n) => each(&piece[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// The hash of the file at `path` as `like` is one, taken as `size` long, and how many line
    /// ends in it are `\r\n`; with `plain` those are hashed as `\n`.
    fn hash(&self, path: &Path, size: u64, like: Recorded, plain: bool) -> Option<(Recorded, u64)> {
        let mut hasher = Hasher::new(like, size);
        let mut line_ends = 0;
        // A `\r` at the end of a piece waits for what follows it.
        let mut held = false;
        self.each_piece(path, |piece| {
            let mut from = 0;
            if held {
                held = false;
                if piece[0] == b'\n' {
                    line_ends += 1;
                } else if plain {
                    hasher.update(b"\r");
                }
            }
            for at in memchr::memchr_iter(b'\r', piece) {
                match piece.get(at + 1) {
                    Some(b'\n') => {
                        line_ends += 1;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                    Some(_) => {}
                    None => {
                        held = true;
                        if plain {
                            hasher.update(&piece[from..at]);
                            from = at + 1;
                        }
                    }
                }
            }
            hasher.update(&piece[from..]);
        })?;
        if held && plain {
            hasher.update(b"\r");
        }
        Some((hasher.finish(), line_ends))
    }

    /// What the folder at `path`, `key` in `tree`, holds that is worth a mark; `known` is what the
    /// records alone tell of it.
    fn folder(
        &mut self,
        tree: &Tree,
        key: &str,
        path: &Path,
        known: Option<VcsStatus>,
    ) -> Option<VcsStatus> {
        let recorded = worst_recorded(tree, key).max(known);
        match recorded {
            Some(VcsStatus::Conflicted) => return recorded,
            // All of it is new, whatever happened to it since.
            _ if known == Some(VcsStatus::Added) => return known,
            Some(_) => return Some(VcsStatus::Modified),
            None => {}
        }
        let mut folders = vec![(key.to_owned(), path.to_path_buf())];
        while let Some((key, path)) = folders.pop() {
            let Some(folder) = tree.get(&key) else {
                continue;
            };
            if (self.stale)() {
                return None;
            }
            let Ok(listing) = self.fs.read_dir(&path) else {
                continue;
            };
            let here: HashMap<String, Entry> = listing
                .flatten()
                .map(|entry| (self.fold(&entry.name), entry))
                .collect();
            for (name, tracked) in &folder.files {
                let changed = here.get(name).map_or(!tracked.let_be, |entry| {
                    self.file(&path.join(&*entry.name), entry, tracked)
                        .is_some()
                });
                if changed {
                    return Some(VcsStatus::Modified);
                }
            }
            for name in folder.folders.keys() {
                let key = join(&key, name);
                match here.get(name) {
                    Some(entry) if entry.kind == EntryKind::Dir => {
                        folders.push((key, path.join(&*entry.name)));
                    }
                    None if expected(tree, &key) => return Some(VcsStatus::Modified),
                    Some(_) | None => {}
                }
            }
        }
        None
    }

    /// The marks of `entries`, the items of the folder `dir` (`below` in `tree`). `untracked`
    /// says whether one the records don't know is worth telling, and not ignored.
    fn marks(
        &mut self,
        tree: &Tree,
        dir: &Path,
        below: &str,
        entries: &[Entry],
        untracked: &mut dyn FnMut(&Path, &Entry) -> bool,
    ) -> Option<HashMap<Arc<str>, VcsStatus>> {
        let nothing = Folder::default();
        let folder = tree.get(below).unwrap_or(&nothing);
        let mut items = HashMap::new();
        for entry in entries.iter().filter(|entry| !is_records(&entry.name)) {
            if (self.stale)() {
                return None;
            }
            let key = self.fold(&entry.name);
            let path = dir.join(&*entry.name);
            let status = if let Some(tracked) = folder.files.get(&key) {
                self.file(&path, entry, tracked)
            } else if let Some(known) = folder.folders.get(&key) {
                if entry.kind == EntryKind::Dir {
                    self.folder(tree, &join(below, &key), &path, *known)
                } else {
                    None
                }
            } else {
                untracked(&path, entry).then_some(VcsStatus::Untracked)
            };
            if let Some(status) = status {
                items.insert(Arc::clone(&entry.name), status);
            }
        }
        Some(items)
    }
}

/// The worst the records alone tell of what is below `key`.
fn worst_recorded(tree: &Tree, key: &str) -> Option<VcsStatus> {
    let mut worst = None;
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        for tracked in folder.files.values() {
            worst = worst.max(tracked.status);
        }
        for (name, known) in &folder.folders {
            worst = worst.max(*known);
            folders.push(join(&key, name));
        }
    }
    worst
}

/// Whether the records expect a file on disk below `key`: a folder whose files were all left out
/// of the working copy isn't missing.
fn expected(tree: &Tree, key: &str) -> bool {
    let mut folders = vec![key.to_owned()];
    while let Some(key) = folders.pop() {
        let Some(folder) = tree.get(&key) else {
            continue;
        };
        if folder.files.values().any(|tracked| !tracked.let_be) {
            return true;
        }
        folders.extend(folder.folders.keys().map(|name| join(&key, name)));
    }
    false
}

/// Hashes content as a [`Recorded`] is hashed.
enum Hasher {
    Blob(git::BlobHasher),
    Plain(Sha1),
}

impl Hasher {
    fn new(like: Recorded, size: u64) -> Self {
        match like {
            Recorded::Blob(oid) => Self::Blob(git::BlobHasher::new(oid, size)),
            Recorded::Plain(_) => Self::Plain(Sha1::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Blob(hasher) => hasher.update(bytes),
            Self::Plain(hasher) => hasher.update(bytes),
        }
    }

    fn finish(self) -> Recorded {
        match self {
            Self::Blob(hasher) => Recorded::Blob(hasher.finish()),
            Self::Plain(hasher) => Recorded::Plain(hasher.finalize().into()),
        }
    }
}

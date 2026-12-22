// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The marks next to what the programs themselves say: Git's repositories are made with `git`, and
//! Subversion's database in the form Subversion 1.14 writes it.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::sqlite::Database;
use super::*;
use crate::fake::FakeFs;
use crate::fs::RealFs;

/// What a look at `dir` alone tells.
fn scan(
    fs: &dyn Fs,
    dir: &Path,
    entries: &[Entry],
    compared: &mut Compared,
) -> Result<Option<VcsScan>, Unread> {
    Scanner::new(fs, compared, &|| false).scan(dir, entries)
}

/// The marks of the items in `dir`, by name.
fn marks(dir: &Path) -> BTreeMap<String, VcsStatus> {
    marks_with(dir, &mut Compared::default())
}

fn marks_with(dir: &Path, compared: &mut Compared) -> BTreeMap<String, VcsStatus> {
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    by_name(scan(&RealFs, dir, &entries, compared).unwrap().unwrap())
}

fn by_name(scan: VcsScan) -> BTreeMap<String, VcsStatus> {
    scan.items
        .into_iter()
        .map(|(name, status)| (name.to_string(), status))
        .collect()
}

fn told<'a>(items: impl IntoIterator<Item = (&'a str, VcsStatus)>) -> BTreeMap<String, VcsStatus> {
    items
        .into_iter()
        .map(|(name, status)| (name.to_owned(), status))
        .collect()
}

/// Runs `git` with `args` in `dir`, with none of the user's settings. Its output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=A Tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .output()
        .expect("git is installed where the tests run");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // A merge that leaves conflicts fails.
    assert!(
        output.status.success() || args[0] == "merge",
        "git {args:?}: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn age(dir: &Path, name: &str, seconds: u64) {
    std::fs::File::options()
        .write(true)
        .open(dir.join(name))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .unwrap();
}

/// A repository with one commit: `kept.txt`, `src/main.rs`, `src/deep/er/one.txt`, `docs/a.md`.
fn repository(options: &[&str]) -> tempfile::TempDir {
    let made = tempfile::tempdir().unwrap();
    let dir = made.path();
    git(dir, &[&["init", "-q", "-b", "main"], options].concat());
    for (name, text) in [
        ("kept.txt", "kept\n"),
        ("other.txt", "other\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("src/deep/er/one.txt", "one\n"),
        ("docs/a.md", "# a\n"),
        (".gitignore", "*.log\n/target/\n!keep.log\n"),
    ] {
        write(dir, name, text);
        // Older than the index, whose own date then proves they weren't changed after it.
        age(dir, name, 100);
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "one"]);
    made
}

#[test]
fn unchanged_files_have_no_mark() {
    let made = repository(&[]);
    assert_eq!(marks(made.path()), told([]));
    assert_eq!(marks(&made.path().join("src")), told([]));
    // Inside the records nothing is told, and neither is outside a working copy.
    let git = made.path().join(".git");
    let outside = tempfile::tempdir().unwrap();
    for dir in [git.as_path(), outside.path()] {
        let no = scan(&RealFs, dir, &[], &mut Compared::default());
        assert!(no.unwrap().is_none());
    }
}

#[test]
fn changes_are_told_and_folders_tell_what_is_in_them() {
    use VcsStatus::{Added, Modified, Untracked};
    for options in [&[][..], &["--object-format=sha256"], &["--template="]] {
        let made = repository(options);
        let dir = made.path();
        write(dir, "kept.txt", "changed\n");
        write(dir, "src/deep/er/one.txt", "two\n");
        write(dir, "new.txt", "new\n");
        write(dir, "added.txt", "added\n");
        write(dir, "fresh/in.txt", "in\n");
        write(dir, "loose/in.txt", "in\n");
        write(dir, "logs/only.log", "ignored\n");
        write(dir, "some.log", "ignored\n");
        write(dir, "keep.log", "not ignored\n");
        write(dir, "target/out.txt", "ignored\n");
        std::fs::create_dir(dir.join("empty")).unwrap();
        git(dir, &["add", "added.txt", "fresh"]);
        assert_eq!(
            marks(dir),
            told([
                ("kept.txt", Modified),
                ("src", Modified),
                ("new.txt", Untracked),
                ("added.txt", Added),
                ("fresh", Added),
                ("loose", Untracked),
                ("keep.log", Untracked),
            ]),
            "{options:?}"
        );
        assert_eq!(marks(&dir.join("src")), told([("deep", Modified)]));
        assert_eq!(marks(&dir.join("target")), told([]));
        assert_eq!(marks(&dir.join("fresh")), told([("in.txt", Added)]));
        assert_eq!(marks(&dir.join("loose")), told([("in.txt", Untracked)]));
    }
}

/// What is in the next commit already is as much a change as what isn't, however Git keeps the
/// last commit: as single objects, or packed with changes to other objects.
#[test]
fn staged_changes_are_told() {
    use VcsStatus::Modified;
    let made = repository(&[]);
    let dir = made.path();
    for number in 0..40 {
        write(dir, &format!("many/{number}.txt"), &"line\n".repeat(number));
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "many"]);
    write(dir, "many/7.txt", "else\n");
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "seven"]);
    for packed in [false, true] {
        if packed {
            git(dir, &["reset", "-q", "--hard"]);
            git(dir, &["gc", "-q", "--aggressive", "--prune=now"]);
            assert_eq!(marks(dir), told([]));
        }
        write(dir, "many/7.txt", "staged\n");
        write(dir, "docs/a.md", "# staged\n");
        git(dir, &["add", "."]);
        git(dir, &["rm", "-q", "--cached", "src/deep/er/one.txt"]);
        std::fs::remove_file(dir.join("src/deep/er/one.txt")).unwrap();
        assert_eq!(
            marks(dir),
            told([("many", Modified), ("docs", Modified), ("src", Modified)]),
            "packed: {packed}"
        );
        assert_eq!(marks(&dir.join("many")), told([("7.txt", Modified)]));
    }
}

/// Older index forms, and the short one, say the same.
#[test]
fn every_index_version_is_read() {
    let made = repository(&[]);
    let dir = made.path();
    write(dir, "src/named.txt", "");
    for version in ["2", "3", "4"] {
        git(
            dir,
            &["update-index", "--index-version", version, "--force-write"],
        );
        // Only its name added: this one needs version 3 or later, which Git sees to.
        git(dir, &["add", "-N", "src/named.txt"]);
        write(dir, "docs/a.md", "# changed\n");
        assert_eq!(
            marks(&dir.join("src")),
            told([("named.txt", VcsStatus::Added)]),
            "version {version}"
        );
        assert_eq!(
            marks(&dir.join("docs")),
            told([("a.md", VcsStatus::Modified)])
        );
    }
}

/// Only its date changed: its content is compared, once, however its lines end.
#[test]
fn a_file_with_another_date_is_compared() {
    let made = repository(&[]);
    let dir = made.path();
    age(dir, "kept.txt", 50);
    let mut compared = Compared::default();
    assert_eq!(marks_with(dir, &mut compared), told([]));
    assert_eq!(compared.0.len(), 1);
    // As long as before, and another text.
    write(dir, "kept.txt", "tpek\n");
    age(dir, "kept.txt", 40);
    let changed = told([("kept.txt", VcsStatus::Modified)]);
    assert_eq!(marks_with(dir, &mut compared), changed);

    git(dir, &["config", "core.autocrlf", "true"]);
    // One is read in two pieces that part a line end.
    let long = format!("{}\r\nend\r\n", "x".repeat(256 * 1024 - 1));
    let files = [
        ("crlf.txt", "a\r\nb\r\n"),
        ("mixed.txt", "a\r\nb\r\r\n\r"),
        ("long.txt", &long),
    ];
    for (name, text) in files {
        write(dir, name, text);
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "crlf"]);
    for (name, _) in files {
        age(dir, name, 30);
    }
    assert_eq!(marks(dir), told([]));
}

/// The pointer Git LFS keeps for a file stands for the file.
#[test]
fn a_file_kept_with_lfs_is_unchanged() {
    let made = repository(&[]);
    let dir = made.path();
    let content = "a large picture\n";
    let pointer = git::lfs_pointer(&Sha256::digest(content), content.len() as u64);
    write(dir, "large.png", content);
    let mut compared = Compared::default();
    let look = Look {
        fs: &RealFs,
        root: dir.to_path_buf(),
        folds: false,
        compared: &mut compared,
        stale: &|| false,
    };
    let like = git::Oid::from_bytes(&[0; 20]).unwrap();
    let kept = Recorded::Blob(git::Oid::of_blob(like, pointer.as_bytes()));
    let path = dir.join("large.png");
    let same = |size: usize| look.same_content(&path, size as u64, kept);
    assert_eq!(same(content.len()), Some(true));
    assert_eq!(same(content.len() + 1), Some(false));
}

#[test]
fn conflicts_and_left_out_files() {
    use VcsStatus::{Conflicted, Modified};
    let made = repository(&[]);
    let dir = made.path();
    git(dir, &["checkout", "-q", "-b", "side"]);
    write(dir, "src/main.rs", "fn side() {}\n");
    git(dir, &["commit", "-q", "-am", "side"]);
    git(dir, &["checkout", "-q", "main"]);
    write(dir, "src/main.rs", "fn other() {}\n");
    git(dir, &["commit", "-q", "-am", "other"]);
    git(dir, &["merge", "-q", "side"]);
    assert_eq!(marks(dir), told([("src", Conflicted)]));
    assert_eq!(marks(&dir.join("src")), told([("main.rs", Conflicted)]));
    git(dir, &["reset", "-q", "--hard"]);

    // Told to be left alone, or left out of the working copy; one deleted is a change.
    write(dir, "kept.txt", "mine\n");
    git(dir, &["update-index", "--assume-unchanged", "kept.txt"]);
    git(dir, &["update-index", "--skip-worktree", "docs/a.md"]);
    std::fs::remove_dir_all(dir.join("docs")).unwrap();
    assert_eq!(marks(dir), told([]));
    std::fs::remove_dir_all(dir.join("src/deep")).unwrap();
    assert_eq!(marks(dir), told([("src", Modified)]));
}

/// A further working copy of a repository, and another repository inside one.
#[test]
fn linked_working_copies_and_submodules() {
    let made = repository(&[]);
    let dir = made.path();
    let more = tempfile::tempdir().unwrap();
    let linked = more.path().join("linked");
    git(
        dir,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "w"],
    );
    write(&linked, "kept.txt", "changed\n");
    git(&linked, &["add", "kept.txt"]);
    write(&linked, "docs/a.md", "# changed\n");
    assert_eq!(
        marks(&linked),
        told([
            ("kept.txt", VcsStatus::Modified),
            ("docs", VcsStatus::Modified)
        ])
    );
    assert_eq!(marks(dir), told([]));

    let inner = repository(&[]);
    git(
        dir,
        &[
            "submodule",
            "--quiet",
            "add",
            inner.path().to_str().unwrap(),
            "inner",
        ],
    );
    git(dir, &["commit", "-q", "-m", "inner"]);
    git(dir, &["init", "-q", "nested"]);
    assert_eq!(marks(dir), told([]));
    write(&dir.join("inner"), "docs/a.md", "# changed\n");
    assert_eq!(
        marks(&dir.join("inner")),
        told([("docs", VcsStatus::Modified)])
    );
}

/// Before the first commit everything added is new.
#[test]
fn a_repository_without_a_commit() {
    let made = tempfile::tempdir().unwrap();
    let dir = made.path();
    git(dir, &["init", "-q"]);
    write(dir, "a.txt", "a\n");
    write(dir, "b.txt", "b\n");
    let untracked = VcsStatus::Untracked;
    assert_eq!(
        marks(dir),
        told([("a.txt", untracked), ("b.txt", untracked)])
    );
    git(dir, &["add", "a.txt"]);
    assert_eq!(
        marks(dir),
        told([("a.txt", VcsStatus::Added), ("b.txt", untracked)])
    );
}

/// Nothing a repository holds makes reading it fail in another way than with no marks.
#[test]
fn a_broken_index_is_no_working_copy() {
    let made = repository(&[]);
    let dir = made.path();
    let index = dir.join(".git/index");
    let bytes = std::fs::read(&index).unwrap();
    let entries: Vec<Entry> = RealFs.read_dir(dir).unwrap().flatten().collect();
    for len in 0..bytes.len() {
        std::fs::write(&index, &bytes[..len]).unwrap();
        let _ = scan(&RealFs, dir, &entries, &mut Compared::default());
    }
    for at in 0..bytes.len() {
        let mut broken = bytes.clone();
        broken[at] ^= 0xff;
        std::fs::write(&index, &broken).unwrap();
        let _ = scan(&RealFs, dir, &entries, &mut Compared::default());
    }
}

/// The top of the working copy on the made-up drive.
fn top() -> PathBuf {
    PathBuf::from(if cfg!(windows) { r"C:\repo" } else { "/repo" })
}

fn listed(name: &str, kind: EntryKind) -> Entry {
    Entry::new(name, kind, 1, None, 0)
}

/// An index with these files.
fn index_of(files: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2_u32.to_be_bytes());
    bytes.extend(u32::try_from(files.len()).unwrap().to_be_bytes());
    for name in files {
        let mut entry = vec![0; 24];
        entry.extend(0o100_644_u32.to_be_bytes());
        entry.extend([0; 12]);
        entry.extend([7; 20]);
        entry.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
        entry.extend(name.as_bytes());
        // One zero at least, up to a multiple of eight.
        entry.resize((entry.len() + 8) & !7, 0);
        bytes.extend(entry);
    }
    bytes.extend([0; 20]);
    bytes
}

/// A repository without a commit yet, with `files` added.
fn made_up(files: &[&str]) -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let records = top().join(".git");
    fs.insert_dir(
        &records,
        vec![
            listed("HEAD", EntryKind::File),
            listed("index", EntryKind::File),
        ],
    );
    fs.set_content(records.join("HEAD"), b"ref: refs/heads/main\n".to_vec());
    fs.set_content(records.join("index"), index_of(files));
    fs
}

/// What the records name is gone to on this PC, and on the share the working copy is on.
#[cfg(windows)]
#[test]
fn records_dont_lead_to_another_server() {
    let here = Path::new(r"C:\repo");
    let share = Path::new(r"\\server\share\repo");
    let elsewhere = [
        "//other/share/x",
        r"\\other\share\x",
        r"\/other\share/x",
        r"/\other/share\x",
        r"\\?\UNC\other\share\x",
        "//?/UNC/other/share/x",
        r"\\.\UNC\other\share\x",
        "//./UNC/other/share/x",
        r"\\?\GLOBALROOT\Device\Mup\other\share\x",
        r"\\other@SSL\share\x",
        r"\\server\more\x",
        r"\\.\UNC\server\share\x",
    ];
    for named in elsewhere {
        assert_eq!(led(here, here, named), None, "{named}");
        assert_eq!(led(share, share, named), None, "{named} from a share");
    }
    let leads = |root: &Path, named: &str, to: &str| {
        let from = root.join(".git").join("worktrees");
        assert_eq!(led(root, &from, named), Some(PathBuf::from(to)), "{named}");
    };
    leads(here, "../modules/inner", r"C:\repo\.git\modules\inner");
    leads(here, r"..\..\..\..\..\x", r"C:\x");
    leads(here, "C:/main/.git", r"C:\main\.git");
    leads(here, "/main/.git", r"C:\main\.git");
    leads(share, "../../../../x", r"\\server\share\x");
    leads(share, "//SERVER/Share/x", r"\\SERVER\Share\x");
    leads(share, r"\\?\UNC\server\share\x", r"\\?\UNC\server\share\x");
    leads(share, "C:/main/.git", r"C:\main\.git");
}

/// Opening a folder somebody else made asks no server for anything, whichever file names it.
#[cfg(windows)]
#[test]
fn no_server_is_asked_for_what_the_records_name() {
    let records = top().join(".git");
    let outside = |path: &PathBuf| path.to_string_lossy().starts_with(r"\\");
    let no_marks = |fs: &FakeFs| {
        let scan = scan(fs, &top(), &[], &mut Compared::default());
        assert!(scan.unwrap().is_none());
    };
    let asked = |fs: &FakeFs, what: &str| {
        assert!(!fs.read_paths().iter().any(outside), "{what} is read");
        assert!(!fs.statted().iter().any(outside), "{what} is looked at");
    };

    let fs = FakeFs::new();
    fs.insert_dir(top(), vec![listed(".git", EntryKind::File)]);
    fs.set_content(&records, b"gitdir: //server/share/x\n".to_vec());
    no_marks(&fs);
    asked(&fs, "gitdir");

    let fs = made_up(&["a.txt"]);
    fs.set_content(records.join("commondir"), b"//server/share/x\n".to_vec());
    no_marks(&fs);
    asked(&fs, "commondir");

    let fs = made_up(&["a.txt"]);
    fs.set_content(
        records.join("objects").join("info").join("alternates"),
        b"../more\n\\\\server\\share\\x\n".to_vec(),
    );
    no_marks(&fs);
    asked(&fs, "alternates");

    // No branch is called that: what the index says still is told.
    let fs = made_up(&["a.txt"]);
    fs.set_content(records.join("HEAD"), b"ref: //server/share/x\n".to_vec());
    let scan = scan(&*fs, &top(), &[], &mut Compared::default());
    assert!(scan.unwrap().is_some());
    asked(&fs, "HEAD");
}

/// An index that is there and can't be read now isn't one that isn't there.
#[test]
fn records_that_cant_be_read_now_are_told_from_none() {
    let fs = FakeFs::new();
    let records = top().join(".git");
    fs.insert_dir(&records, vec![listed("index", EntryKind::File)]);
    let entries = [listed("a.txt", EntryKind::File)];
    let look = || scan(&*fs, &top(), &entries, &mut Compared::default());
    assert_eq!(look().unwrap_err(), Unread);
    fs.set_content(records.join("index"), index_of(&["a.txt"]));
    let marks = by_name(look().unwrap().unwrap());
    assert_eq!(marks.len(), 0, "without a branch only the index is known");
    // Nobody waits any more.
    let mut compared = Compared::default();
    let stale = || true;
    let mut given_up = Scanner::new(&*fs, &mut compared, &stale);
    assert_eq!(given_up.scan(&top(), &entries).unwrap_err(), Unread);
}

/// Folders of one repository looked at together share one reading of it.
#[test]
fn the_index_is_read_once_for_all_folders() {
    let fs = made_up(&["a.txt", "src/b.txt", "src/deep/c.txt"]);
    let mut compared = Compared::default();
    let stale = || false;
    let mut scanner = Scanner::new(&*fs, &mut compared, &stale);
    let src = top().join("src");
    let deep = src.join("deep");
    for (dir, name) in [(top(), "a.txt"), (src, "b.txt"), (deep, "c.txt")] {
        let entries = [
            listed(name, EntryKind::File),
            listed("new.txt", EntryKind::File),
        ];
        let marks = by_name(scanner.scan(&dir, &entries).unwrap().unwrap());
        let want = told([(name, VcsStatus::Added), ("new.txt", VcsStatus::Untracked)]);
        assert_eq!(marks, want);
    }
    let index = top().join(".git").join("index");
    let read = fs.read_paths();
    assert_eq!(read.iter().filter(|path| **path == index).count(), 1);
}

/// Where names match in any case, the folder looked at may be spelled in another than the index
/// has it in, with letters of any script.
#[test]
fn folders_are_found_in_the_index_in_any_case() {
    let fs = made_up(&[
        "Src/a.txt",
        "src2/a.txt",
        "stra\u{df}e/a.txt",
        "\u{212a}/a.txt",
    ]);
    fs.set_folds_case(true);
    let entries = [listed("A.txt", EntryKind::File)];
    // The capital of the third; the last is the Kelvin sign, whose small letter is a plain k.
    for folder in ["sRC", "SRC2", "STRA\u{1e9e}E", "k"] {
        let dir = top().join(folder);
        let scan = scan(&*fs, &dir, &entries, &mut Compared::default());
        let marks = by_name(scan.unwrap().unwrap());
        assert_eq!(marks, told([("A.txt", VcsStatus::Added)]), "{folder}");
    }
    let dir = top().join("sr");
    let scan = scan(&*fs, &dir, &entries, &mut Compared::default());
    let marks = by_name(scan.unwrap().unwrap());
    assert_eq!(marks, told([("A.txt", VcsStatus::Untracked)]));
}

/// A working copy whose database has `rows` of the nodes and `actual` ones of the changes.
fn subversion(rows: &[String], actual: &[&str]) -> tempfile::TempDir {
    let made = tempfile::tempdir().unwrap();
    std::fs::create_dir(made.path().join(".svn")).unwrap();
    let database = Database::create(&made.path().join(".svn/wc.db"))
        .expect("the system has SQLite where the tests run");
    let run = |text: String| {
        let text = std::ffi::CString::new(text).unwrap();
        database.rows(&text, &[], |_| Some(())).expect("runs");
    };
    run(
        "CREATE TABLE nodes (wc_id INTEGER, local_relpath TEXT, op_depth INTEGER, \
         parent_relpath TEXT, presence TEXT, kind TEXT, translated_size INTEGER, \
         last_mod_time INTEGER, checksum TEXT, properties BLOB, \
         PRIMARY KEY (wc_id, local_relpath, op_depth))"
            .into(),
    );
    run(
        "CREATE TABLE actual_node (wc_id INTEGER, local_relpath TEXT, parent_relpath TEXT, \
         properties BLOB, conflict_data BLOB, PRIMARY KEY (wc_id, local_relpath))"
            .into(),
    );
    for row in rows {
        run(format!(
            "INSERT INTO nodes (wc_id, local_relpath, op_depth, presence, kind, translated_size, \
             last_mod_time, checksum, properties) VALUES (1, {row})"
        ));
    }
    for row in actual {
        run(format!(
            "INSERT INTO actual_node (wc_id, local_relpath, conflict_data, properties) \
             VALUES (1, {row})"
        ));
    }
    made
}

/// The row of a file with `text`, last seen `age` seconds ago, in the layer `layer`.
fn versioned(path: &str, layer: u32, text: &str, when: SystemTime) -> String {
    let sum = crate::format::hex(&Sha1::digest(text));
    let micros = nanos_of(when) / 1000;
    format!(
        "'{path}', {layer}, 'normal', 'file', {}, {micros}, '$sha1${sum}', NULL",
        text.len()
    )
}

#[test]
fn a_subversion_working_copy_is_read() {
    use VcsStatus::{Added, Conflicted, Modified, Untracked};
    let then = SystemTime::now() - Duration::from_secs(100);
    let folder = |path: &str, layer: u32, presence: &str, properties: &str| {
        format!("'{path}', {layer}, '{presence}', 'dir', NULL, NULL, NULL, {properties}")
    };
    let made = subversion(
        &[
            folder("", 0, "normal", "'(svn:ignore 12 *.log\n#bak#\n)'"),
            folder("src", 0, "normal", "NULL"),
            folder("src/deep", 0, "normal", "NULL"),
            folder("Gone", 0, "normal", "NULL"),
            folder("Gone", 1, "base-deleted", "NULL"),
            folder("fresh", 1, "normal", "NULL"),
            folder("fine", 0, "normal", "NULL"),
            folder("clash", 0, "normal", "NULL"),
            versioned("kept.txt", 0, "kept\n", then),
            versioned("touched.txt", 0, "same\n", then),
            versioned("changed.txt", 0, "before\n", then),
            versioned("size.txt", 0, "before\n", then),
            versioned("properties.txt", 0, "p\n", then),
            versioned("new.txt", 1, "new\n", then),
            versioned("fresh/in.txt", 1, "in\n", then),
            versioned("fine/in.txt", 0, "in\n", then),
            versioned("clash/in.txt", 0, "in\n", then),
            versioned("src/deep/one.txt", 0, "one\n", then),
        ],
        &[
            "'properties.txt', NULL, '(svn:executable 1 *)'",
            "'clash/in.txt', '(conflict)', NULL",
        ],
    );
    let dir = made.path();
    for (name, text) in [
        ("kept.txt", "kept\n"),
        ("touched.txt", "same\n"),
        ("changed.txt", "behind\n"),
        ("size.txt", "longer than before\n"),
        ("properties.txt", "p\n"),
        ("new.txt", "new\n"),
        ("fresh/in.txt", "in\n"),
        ("fine/in.txt", "in\n"),
        ("clash/in.txt", "in\n"),
        ("src/deep/one.txt", "two\n"),
        ("loose.txt", "loose\n"),
        ("some.log", "ignored\n"),
        ("#bak#", "ignored\n"),
        ("Thumbs.db", "ignored\n"),
        ("elsewhere/.svn/wc.db", "another working copy\n"),
    ] {
        write(dir, name, text);
    }
    for name in ["kept.txt", "properties.txt", "fine/in.txt", "clash/in.txt"] {
        std::fs::File::options()
            .write(true)
            .open(dir.join(name))
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
    assert_eq!(
        marks(dir),
        told([
            ("changed.txt", Modified),
            ("size.txt", Modified),
            ("properties.txt", Modified),
            ("new.txt", Added),
            ("fresh", Added),
            ("clash", Conflicted),
            ("src", Modified),
            ("loose.txt", Untracked),
        ])
    );
    assert_eq!(marks(&dir.join("src")), told([("deep", Modified)]));
    assert_eq!(marks(&dir.join("clash")), told([("in.txt", Conflicted)]));
}

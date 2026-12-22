// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the marks of what Git says of an item (#271, `explorer/version_marks.rs`). How a
//! working copy is read is tested in `arke-core` (`vcs/tests.rs`), with real repositories.

use std::collections::BTreeMap;

use super::*;
use crate::explorer::{ViewMode, drawn};
use crate::settings::SettingsStore;

const DIR: &str = r"C:\repo";
const RECORDS: &str = r"C:\repo\.git";

/// An index with `files`: their name and their size when they were added.
fn index(files: &[(&str, u32)]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2_u32.to_be_bytes());
    bytes.extend(u32::try_from(files.len()).unwrap().to_be_bytes());
    for (name, size) in files {
        let mut entry = vec![0; 24];
        entry.extend(0o100_644_u32.to_be_bytes());
        entry.extend([0; 8]);
        entry.extend(size.to_be_bytes());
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

/// A repository without a commit yet: `new.txt` wasn't added, the others were.
pub(super) fn repository() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let file = |name: &str, size| Entry::new(name, EntryKind::File, size, None, 0);
    let folder = |name: &str| Entry::new(name, EntryKind::Dir, 0, None, 0);
    fs.insert_dir(
        DIR,
        vec![
            folder(".git"),
            folder("src"),
            file("changed.txt", 9),
            file("new.txt", 1),
        ],
    );
    fs.insert_dir(
        RECORDS,
        vec![folder("objects"), file("HEAD", 1), file("index", 1)],
    );
    fs.insert_dir(r"C:\repo\src", vec![file("deep.txt", 5)]);
    fs.set_content(r"C:\repo\.git\HEAD", b"ref: refs/heads/main\n".to_vec());
    fs.set_content(
        r"C:\repo\.git\index",
        index(&[("changed.txt", 4), ("src/deep.txt", 4)]),
    );
    fs
}

/// The marks of the `kind` drawn now ("version: ", "marked by "), by item.
fn marks(cx: &mut VisualTestContext, kind: &str) -> BTreeMap<String, String> {
    drawn::take();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    drawn::take()
        .into_iter()
        .filter_map(|(name, marks)| {
            let mark = marks.iter().find_map(|mark| mark.strip_prefix(kind))?;
            Some((name, mark.to_owned()))
        })
        .collect()
}

/// Draws until the marks of version control are `want`.
fn draws(cx: &mut VisualTestContext, want: &[(&str, &str)]) {
    draws_marks(cx, "version: ", want);
}

/// Draws until the marks of the `kind` are `want`.
pub(super) fn draws_marks(cx: &mut VisualTestContext, kind: &str, want: &[(&str, &str)]) {
    let want: BTreeMap<String, String> = want
        .iter()
        .map(|(name, mark)| ((*name).to_owned(), (*mark).to_owned()))
        .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // The time between two reads.
        cx.executor().advance_clock(Duration::from_secs(1));
        let got = marks(cx, kind);
        if got == want {
            return;
        }
        assert!(Instant::now() < deadline, "drew {got:?}, not {want:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const FIRST: [(&str, &str); 3] = [
    ("changed.txt", "Added"),
    ("new.txt", "Untracked"),
    ("src", "Added"),
];

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_view_marks_what_git_says(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, repository(), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    // A screen reader is told too.
    screen::connect(cx);
    let says = |cx: &mut VisualTestContext, name: &str, words: &str| {
        let screen = screen::Screen::read(cx);
        let told = screen
            .nodes()
            .any(|node| node.label().contains(name) && node.label().contains(words));
        assert!(told, "{name} isn't told to be {words:?}");
    };
    says(cx, "changed", &t!("version.added"));
    says(cx, "new", &t!("version.untracked"));
    for mode in [
        ViewMode::List,
        ViewMode::Icons,
        ViewMode::Photos,
        ViewMode::Columns,
    ] {
        view.update(cx, |v, cx| v.pick_view_mode(mode, cx));
        cx.run_until_parked();
        draws(cx, &FIRST);
    }
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_follow_the_records_the_files_and_the_window(cx: &mut TestAppContext) {
    let fs = repository();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    // Added with git: only its records change.
    fs.set_content(
        r"C:\repo\.git\index",
        index(&[("changed.txt", 4), ("new.txt", 1), ("src/deep.txt", 4)]),
    );
    fs.emit_changed(Path::new(RECORDS), &["index.lock"]);
    cx.run_until_parked();
    draws(cx, &FIRST);
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    draws(
        cx,
        &[
            ("changed.txt", "Added"),
            ("new.txt", "Added"),
            ("src", "Added"),
        ],
    );
    // A new file in the folder shown.
    fs.add_file(Path::new(DIR), "later.txt", 1);
    fs.emit_changed(Path::new(DIR), &["later.txt"]);
    draws(
        cx,
        &[
            ("changed.txt", "Added"),
            ("later.txt", "Untracked"),
            ("new.txt", "Added"),
            ("src", "Added"),
        ],
    );
}

/// Draws until a read found that the records can't be read.
fn wait_unread(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !view.read_with(cx, |v, _| v.version_marks.unread()) {
        assert!(Instant::now() < deadline, "the records weren't read");
        std::thread::sleep(Duration::from_millis(5));
        // The time between two reads.
        cx.executor().advance_clock(Duration::from_secs(1));
        marks(cx, "version: ");
    }
}

/// Records that another program holds for a moment take no mark away, and are heard of again.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_stay_while_the_records_cant_be_read(cx: &mut TestAppContext) {
    let fs = repository();
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    let at = r"C:\repo\.git\index";
    fs.clear_content(at);
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    wait_unread(cx, &view);
    let shown = marks(cx, "version: ");
    assert_eq!(shown.len(), FIRST.len(), "{shown:?}");
    assert!(view.read_with(cx, |v, _| v.version_marks.in_working_copy()));
    fs.set_content(at, index(&[("new.txt", 1)]));
    fs.emit_changed(Path::new(RECORDS), &["index"]);
    draws(
        cx,
        &[
            ("changed.txt", "Untracked"),
            ("new.txt", "Added"),
            ("src", "Untracked"),
        ],
    );
}

/// Records that couldn't be read the first time are read when the window is come back to.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn records_unread_at_first_are_read_again(cx: &mut TestAppContext) {
    let fs = repository();
    let at = r"C:\repo\.git\index";
    fs.clear_content(at);
    let folder = r"C:\repo\src";
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), folder);
    wait_until(cx, &view, "load", loaded(folder));
    wait_unread(cx, &view);
    draws(cx, &[]);
    fs.set_content(at, index(&[("src/deep.txt", 4)]));
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    draws(cx, &[("deep.txt", "Added")]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn marks_can_be_turned_off_and_leave_with_the_folder(cx: &mut TestAppContext) {
    let fs = repository();
    fs.insert_dir(
        r"C:\plain",
        vec![Entry::new("new.txt", EntryKind::File, 1, None, 0)],
    );
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::new(FakeShell::default()), DIR);
    wait_until(cx, &view, "load", loaded(DIR));
    draws(cx, &FIRST);
    assert!(view.update(cx, |v, _| v.version_marks.in_working_copy()));
    let set = |cx: &mut VisualTestContext, on: bool| {
        cx.update(|_, cx| {
            SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.status_marks = on, cx));
        });
        cx.run_until_parked();
    };
    set(cx, false);
    draws(cx, &[]);
    set(cx, true);
    draws(cx, &FIRST);
    // Elsewhere nothing is marked, and the records aren't watched any more.
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\plain"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\plain"));
    draws(cx, &[]);
    wait_shell_in(cx, "the watch closes", || {
        fs.watcher_count(Path::new(RECORDS)) == 0
    });
}

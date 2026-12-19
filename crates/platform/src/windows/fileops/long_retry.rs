//! What the copy engine leaves of an item with a path past `MAX_PATH` (#1905).
//!
//! The engine can't copy such a path. It reports the first item it can't take (as an 8.3 name, or
//! as a bare name with no folder, `SEGMEN~1`) and stops the whole operation there, so besides that
//! item what comes after it is never tried and nothing says so. After it ran,
//! [`complete`] finds the items of the copy that hold the failed path, and copies here, by
//! [`fast_copy::copy_too_long`], whatever of them is not at the destination yet (the same for the
//! items it never got to), to any drive. Costs nothing when the engine had no such failure.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::failure::FailReason;

use super::engine::EngineUndo;
use crate::error::PlatformError;
use crate::types::{ItemFailure, Landing, OpOutcome, OpProgress, SettledOp, Undo};
use crate::windows::{fast_copy, long_path};

/// Entries looked at, at most, when finding a failed item by its short name or what is left to
/// copy of a folder.
const SCAN_MAX: usize = 200_000;

/// Whether the engine failed on `failure` for a path it can't take: its reason (every code the
/// engine and Windows give for a path too long map to [`FailReason::PathTooLong`], in
/// `arke_core::failure`), or a path past `MAX_PATH` whatever it says (a long path that "isn't
/// found" is one the engine couldn't parse).
fn too_long(failure: &ItemFailure) -> bool {
    failure.reason == FailReason::PathTooLong || long_path::engine_cannot_take(&failure.path)
}

/// `path` relative to `base`, the names compared without regard to case; `None` when it isn't in it.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    use arke_core::path::unverbatim;
    let (path, base) = (unverbatim(path), unverbatim(base));
    let lower = |c: std::path::Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let mut inside = path.components();
    for part in base.components() {
        if lower(inside.next()?) != lower(part) {
            return None;
        }
    }
    Some(inside.as_path().to_path_buf())
}

/// Whether anything under `root` is named `short` (an 8.3 name) or has it as its short name.
fn holds_short_name(root: &Path, short: &std::ffi::OsStr) -> bool {
    let mut dirs = vec![arke_core::path::verbatim(root)];
    let mut seen = 0usize;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > SCAN_MAX {
                return false;
            }
            let path = entry.path();
            let named = entry.file_name().eq_ignore_ascii_case(short)
                || long_path::short_form(&path)
                    .and_then(|s| s.file_name().map(|n| n.eq_ignore_ascii_case(short)))
                    .unwrap_or(false);
            if named {
                return true;
            }
            if entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                dirs.push(path);
            }
        }
    }
    false
}

/// Which of `sources` (the items being copied) holds `failed`, as the engine reported it: by a
/// path (in 8.3 form or not, read back to the long names), or, when it gave only a name, by that
/// name looked for inside each (as its short name too).
fn owner_of(sources: &[&Path], failed: &Path) -> Option<usize> {
    let has_folder = failed.parent().is_some_and(|p| !p.as_os_str().is_empty());
    if has_folder {
        let long = super::long_form(failed);
        // A source can be given in 8.3 form too (a temp folder under C:\Users\RUNNER~1): both
        // sides are compared by their long names as well.
        return sources.iter().position(|source| {
            relative_to(failed, source).is_some()
                || relative_to(&long, source).is_some()
                || relative_to(&long, &super::long_form(source)).is_some()
        });
    }
    let name = failed.file_name()?;
    sources
        .iter()
        .position(|source| holds_short_name(source, name))
}

/// What of the folder `source` isn't in its copy `copy` yet: each missing entry with the folder it
/// goes into. Folders in both are looked into.
fn missing_in(source: &Path, copy: &Path, out: &mut Vec<(PathBuf, PathBuf)>, seen: &mut usize) {
    use arke_core::path::verbatim;
    let Ok(entries) = std::fs::read_dir(verbatim(source)) else {
        return;
    };
    for entry in entries.flatten() {
        *seen += 1;
        if *seen > SCAN_MAX {
            return;
        }
        let name = entry.file_name();
        let (from, into) = (source.join(&name), copy.join(&name));
        match std::fs::symlink_metadata(verbatim(&into)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                out.push((from, copy.to_path_buf()));
            }
            Ok(there)
                if there.is_dir()
                    && entry
                        .file_type()
                        .is_ok_and(|t| t.is_dir() && !t.is_symlink()) =>
            {
                missing_in(&from, &into, out, seen);
            }
            _ => {}
        }
    }
}

/// What finishing one item of the operation here came to ([`finish_item`]).
struct Finished {
    /// What failed while copying, or couldn't be taken.
    failed: Vec<ItemFailure>,
    /// Top-level copies made, for the undo.
    made_top: Vec<PathBuf>,
    /// Everything of the item is now at its copy.
    clean: bool,
}

/// Copies here what is missing of `item` at `copy` (all of it when nothing is there), folder by
/// folder. Sets `cancelled` when the operation is cancelled; stops then.
fn finish_item(
    item: &crate::types::Placed,
    copy: &Path,
    progress: &Arc<OpProgress>,
    cancelled: &mut bool,
) -> Finished {
    let mut parts: Vec<(PathBuf, PathBuf)> = Vec::new();
    if fast_copy::absent(&arke_core::path::verbatim(copy)) {
        parts.push((item.source.clone(), item.folder.clone()));
    } else {
        missing_in(&item.source, copy, &mut parts, &mut 0);
    }
    let mut done = Finished {
        failed: Vec::new(),
        made_top: Vec::new(),
        clean: true,
    };
    let mut folders: Vec<PathBuf> = Vec::new();
    for (_, folder) in &parts {
        if !folders.contains(folder) {
            folders.push(folder.clone());
        }
    }
    for folder in folders {
        if *cancelled || progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            *cancelled = true;
            break;
        }
        let from: Vec<PathBuf> = parts
            .iter()
            .filter(|(_, into)| *into == folder)
            .map(|(from, _)| from.clone())
            .collect();
        let copied = fast_copy::copy_too_long(&from, &folder, progress);
        *cancelled = copied.cancelled;
        done.clean &= copied.failed.is_empty() && copied.rest.is_empty();
        done.failed.extend(copied.failed);
        // What it couldn't take stays unsaid by the engine too: say it here.
        done.failed.extend(
            copied
                .rest
                .into_iter()
                .map(|(_, path)| ItemFailure::new(path, FailReason::Other, String::new())),
        );
        if folder == item.folder {
            done.made_top
                .extend(copied.made.into_iter().map(|(_, shown)| shown));
        }
    }
    done
}

/// After the copy engine ran with `done`: copies here what it couldn't for a path past `MAX_PATH`
/// (module docs). What that copies is no longer a failure and joins the undo; what can't be taken
/// stays reported, and what fails there is reported with its own reason.
pub(super) fn complete(
    op: &SettledOp,
    (result, undo): (Result<OpOutcome, PlatformError>, EngineUndo),
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, PlatformError>, EngineUndo) {
    let Err(PlatformError::Items { failed }) = &result else {
        return (result, undo);
    };
    let longs: Vec<usize> = (0..failed.len())
        .filter(|&at| too_long(&failed[at]))
        .collect();
    if longs.is_empty() {
        return (result, undo);
    }
    let items: Vec<_> = op
        .items
        .iter()
        .filter(|item| item.landing == Landing::Free && item.source.file_name().is_some())
        .collect();
    let sources: Vec<&Path> = items.iter().map(|item| item.source.as_path()).collect();
    let copy_of = |at: usize| {
        let item = items[at];
        item.folder
            .join(item.source.file_name().unwrap_or_default())
    };
    let owners: Vec<(usize, usize)> = longs
        .iter()
        .filter_map(|&at| Some((at, owner_of(&sources, &failed[at].path)?)))
        .collect();
    // The items holding a failure, and those the engine never got to (nothing of them is there,
    // and nothing says why).
    let mut wanted: BTreeSet<usize> = owners.iter().map(|&(_, item)| item).collect();
    for (at, item) in items.iter().enumerate() {
        let untouched = fast_copy::absent(&arke_core::path::verbatim(&copy_of(at)))
            && !failed
                .iter()
                .any(|f| relative_to(&f.path, &item.source).is_some());
        if untouched {
            wanted.insert(at);
        }
    }
    let mut extra: Vec<ItemFailure> = Vec::new();
    let mut made_top: Vec<PathBuf> = Vec::new();
    let mut whole: BTreeSet<usize> = BTreeSet::new();
    let mut cancelled = false;
    for &at in &wanted {
        let done = finish_item(items[at], &copy_of(at), progress, &mut cancelled);
        extra.extend(done.failed);
        made_top.extend(done.made_top);
        if done.clean {
            whole.insert(at);
        }
    }
    let resolved: BTreeSet<usize> = owners
        .iter()
        .filter(|(_, item)| whole.contains(item))
        .map(|&(at, _)| at)
        .collect();
    if resolved.is_empty() && extra.is_empty() && made_top.is_empty() && !cancelled {
        return (result, undo);
    }
    let mut remaining: Vec<ItemFailure> = failed
        .iter()
        .enumerate()
        .filter(|(at, _)| !resolved.contains(at))
        .map(|(_, fail)| fail.clone())
        .collect();
    remaining.extend(extra);
    let result = if cancelled {
        Ok(OpOutcome::Cancelled)
    } else if remaining.is_empty() {
        Ok(OpOutcome::Done)
    } else {
        Err(PlatformError::Items { failed: remaining })
    };
    let undo = if made_top.is_empty() {
        undo
    } else {
        undo.and(EngineUndo::Recorded(Some(Undo::Remove(made_top))))
    };
    (result, undo)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A failed path is found inside its item whatever its case or `\\?\` form.
    #[test]
    fn a_failed_path_is_found_inside_its_item() {
        let base = Path::new(r"C:\Src\Folder");
        assert_eq!(
            relative_to(Path::new(r"c:\src\folder\a\b.txt"), base),
            Some(PathBuf::from(r"a\b.txt"))
        );
        assert_eq!(
            relative_to(Path::new(r"\\?\C:\Src\Folder"), base),
            Some(PathBuf::new())
        );
        assert_eq!(relative_to(Path::new(r"C:\Src\Other\a.txt"), base), None);
        assert_eq!(relative_to(Path::new(r"C:\Src"), base), None);
    }

    /// Every code the engine and Windows give for a path too long counts, and so does a failure
    /// of a path past the limit whatever its reason.
    #[test]
    fn a_too_long_failure_is_told_by_code_or_by_path() {
        let of = |hr: u32, path: &str| {
            ItemFailure::new(
                PathBuf::from(path),
                arke_core::failure::from_hresult(hr.cast_signed()),
                String::new(),
            )
        };
        // COPYENGINE_E_PATH_TOO_DEEP_SRC / _DEST, ERROR_FILENAME_EXCED_RANGE as an HRESULT.
        for hr in [0x8027_001D, 0x8027_001E, 0x8007_00CE] {
            assert!(too_long(&of(hr, r"C:\a")), "{hr:#x}");
        }
        assert!(!too_long(&of(0x8007_0005, r"C:\a")), "access denied");
        let deep = format!(r"C:\{}", "d".repeat(270));
        assert!(
            too_long(&of(0x8007_0003, &deep)),
            "not found on a long path"
        );
    }

    /// The engine reports the first long folder as `SEGMEN~1`, with its folder or with nothing:
    /// either finds the item that holds it. Needs 8.3 names on the temp drive.
    #[test]
    fn a_short_name_finds_its_item() {
        let tmp = tempfile::Builder::new()
            .prefix("arke-test-longretry-")
            .tempdir()
            .unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        let chain = one.join("segment-of-a-long-path-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
        fs::create_dir_all(&chain).unwrap();
        fs::write(chain.join("deep.txt"), b"x").unwrap();
        fs::create_dir_all(&two).unwrap();
        let Some(short) = long_path::short_form(&chain) else {
            return;
        };
        let sources = [two.as_path(), one.as_path()];
        assert_eq!(owner_of(&sources, &short), Some(1), "by its 8.3 path");
        let bare = PathBuf::from(short.file_name().unwrap());
        assert_eq!(owner_of(&sources, &bare), Some(1), "by the name alone");
        assert_eq!(owner_of(&sources, Path::new("NOTHER~1")), None);
    }

    /// What of a folder isn't in its copy yet, however deep, and not what is.
    #[test]
    fn what_is_missing_from_a_copy_is_found() {
        let tmp = tempfile::Builder::new()
            .prefix("arke-test-longretry-")
            .tempdir()
            .unwrap();
        let (src, copy) = (tmp.path().join("src"), tmp.path().join("copy"));
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::create_dir_all(copy.join("a")).unwrap();
        fs::write(src.join("a/there.txt"), b"1").unwrap();
        fs::write(copy.join("a/there.txt"), b"1").unwrap();
        fs::write(src.join("a/b/deep.txt"), b"2").unwrap();
        fs::write(src.join("top.txt"), b"3").unwrap();
        let mut out = Vec::new();
        missing_in(&src, &copy, &mut out, &mut 0);
        out.sort();
        assert_eq!(
            out,
            [
                (src.join("a/b"), copy.join("a")),
                (src.join("top.txt"), copy.clone()),
            ]
        );
    }
}

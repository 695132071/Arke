//! `index.delta`: what changed since the saved index was built, kept as a log that only grows
//! between merges. Each save appends what changed since the one before (the records changed,
//! the journal positions, the rules when they moved) instead of writing everything again, and
//! once the file is more than twice what it holds it is written anew with only that. Each record
//! carries a CRC: one cut short by a power loss, or damaged, ends the log there, and what came
//! before it still counts.
//!
//! Layout: magic, the saved index's build time (the log belongs to that index only) and its
//! root count, then records: length (`u32`, of kind and payload), kind (`u8`), payload, CRC-32
//! of kind and payload. A later record of the same kind or path wins.

use std::path::PathBuf;

use super::Followed;
use super::checkpoint::{put_rules, put_str, take_rules, take_str, take_u8, take_u32, take_u64};
use crate::index::{LateRules, Overlay, Seen};
use crate::journal::Cursor;

/// File magic; a format change gets a new one (a log that can't be read only costs a replay of
/// the journal from the saved index's position).
pub(super) const MAGIC: &[u8; 8] = b"ARKEDLT1";

const RULES: u8 = 1;
const CURSORS: u8 = 2;
const ADDED: u8 = 3;
const REMOVED: u8 = 4;
const SKIPPED: u8 = 5;

/// Bytes a record adds besides its payload: length, kind, CRC.
const FRAME: usize = 4 + 1 + 4;

/// What the service knows of the log on disk, to append to it.
#[derive(Debug, Default)]
pub(super) struct DeltaFile {
    /// The index it belongs to (build time); `None` before one was read or written.
    pub built_at: Option<u64>,
    /// Its length in bytes.
    pub len: u64,
    /// The overlay's sequence number and the skipped folders' it has every change up to.
    pub seq: u64,
    pub skipped_seq: u64,
    /// Something was dropped from the changes that records can't say (needless removals,
    /// folders left out), or its end is damaged: written anew next time.
    pub stale: bool,
}

/// The log beside the saved index (`index.bin` -> `index.delta`). Shared by both saved files;
/// it says which index it belongs to.
pub(super) fn delta_path(cache: &std::path::Path) -> PathBuf {
    cache.with_extension("delta")
}

/// What a log holds once read: the state it was saved in.
#[derive(Debug, Default)]
pub(super) struct Saved {
    /// The rules the index follows by now and what changed in it for them; `None` if none
    /// were saved.
    pub rules: Option<(Followed, LateRules)>,
    /// The last journal positions saved, one per root.
    pub cursors: Option<Vec<Option<Cursor>>>,
    /// The changes since the build.
    pub overlay: Overlay,
    /// The skipped folders that changed since the index counted them (path keys).
    pub skipped: Vec<String>,
}

/// The header of a log for the index built at `built_at` with `roots` roots.
pub(super) fn header(built_at: u64, roots: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&built_at.to_le_bytes());
    out.extend_from_slice(&(roots as u32).to_le_bytes());
    out
}

/// Appends one record of `kind` with `payload` to `out`.
fn frame(out: &mut Vec<u8>, kind: u8, payload: &[u8]) {
    out.extend_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
    out.push(kind);
    out.extend_from_slice(payload);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&[kind]);
    crc.update(payload);
    out.extend_from_slice(&crc.finalize().to_le_bytes());
}

/// The rules record.
pub(super) fn rules(out: &mut Vec<u8>, followed: &Followed, late: &LateRules) {
    let mut payload = Vec::new();
    put_rules(&mut payload, followed, late);
    frame(out, RULES, &payload);
}

/// The journal positions record, one per root (`None`: not followed).
pub(super) fn cursors(out: &mut Vec<u8>, cursors: &[Option<Cursor>]) {
    let mut payload = Vec::with_capacity(4 + 17 * cursors.len());
    payload.extend_from_slice(&(cursors.len() as u32).to_le_bytes());
    for cursor in cursors {
        match cursor {
            Some(c) => {
                payload.push(1);
                payload.extend_from_slice(&c.journal.to_le_bytes());
                payload.extend_from_slice(&c.usn.to_le_bytes());
            }
            None => payload.extend_from_slice(&[0; 17]),
        }
    }
    frame(out, CURSORS, &payload);
}

/// A change: `path` is there with `seen`, or gone (`None`).
pub(super) fn change(out: &mut Vec<u8>, path: &std::path::Path, seen: Option<&Seen>) {
    let mut payload = Vec::with_capacity(path.as_os_str().len() + 24);
    put_str(&mut payload, &path.to_string_lossy());
    match seen {
        Some(seen) => {
            // Hidden in the low bit, cloud placeholder in the next, the attribute byte above, as
            // `Overlay::write_to` keeps them.
            let attrs = u8::from(seen.hidden) | (u8::from(seen.cloud) << 1) | (seen.attrs << 2);
            payload.extend_from_slice(&[u8::from(seen.is_dir), attrs]);
            payload.extend_from_slice(&seen.size.to_le_bytes());
            payload.extend_from_slice(&seen.modified.to_le_bytes());
            frame(out, ADDED, &payload);
        }
        None => frame(out, REMOVED, &payload),
    }
}

/// A skipped folder that changed since the index counted it, by its path key.
pub(super) fn skipped(out: &mut Vec<u8>, key: &str) {
    let mut payload = Vec::with_capacity(key.len() + 4);
    put_str(&mut payload, key);
    frame(out, SKIPPED, &payload);
}

/// Reads a log written for the index built at `built_at` with `roots` roots: what it holds up
/// to its first record that is cut short or damaged, and how many bytes that is (appending goes
/// on from there). `None` if it is another index's, or no log.
pub(super) fn read(bytes: &[u8], built_at: u64, roots: usize) -> Option<(Saved, usize)> {
    let mut r = bytes;
    let (magic, rest) = r.split_at_checked(8)?;
    r = rest;
    if magic != MAGIC || take_u64(&mut r)? != built_at || take_u32(&mut r)? != roots {
        return None;
    }
    let mut saved = Saved::default();
    let mut good = bytes.len() - r.len();
    let mut skipped: Vec<String> = Vec::new();
    while let Some((kind, payload, rest)) = next_record(r) {
        if apply(&mut saved, &mut skipped, kind, payload).is_none() {
            break;
        }
        r = rest;
        good = bytes.len() - r.len();
    }
    skipped.sort();
    skipped.dedup();
    saved.skipped = skipped;
    Some((saved, good))
}

/// The record at the front of `r` (kind, payload) and what follows it, if it is whole and its
/// CRC matches.
fn next_record(r: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let mut rest = r;
    let len = take_u32(&mut rest)?;
    let (body, rest) = rest.split_at_checked(len)?;
    let (crc, rest) = rest.split_at_checked(4)?;
    let (&kind, payload) = body.split_first()?;
    (crc32fast::hash(body) == u32::from_le_bytes(crc.try_into().ok()?))
        .then_some((kind, payload, rest))
}

/// Applies one record to what was read so far; `None` if it can't be made sense of.
fn apply(saved: &mut Saved, skipped: &mut Vec<String>, kind: u8, payload: &[u8]) -> Option<()> {
    let mut r = payload;
    match kind {
        RULES => saved.rules = Some(take_rules(&mut r)?),
        CURSORS => {
            let count = take_u32(&mut r)?;
            let mut cursors = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let (c, rest) = r.split_at_checked(17)?;
                r = rest;
                cursors.push((c[0] == 1).then(|| Cursor {
                    journal: u64::from_le_bytes(c[1..9].try_into().unwrap_or_default()),
                    usn: i64::from_le_bytes(c[9..17].try_into().unwrap_or_default()),
                }));
            }
            saved.cursors = Some(cursors);
        }
        ADDED => {
            let path = PathBuf::from(take_str(&mut r)?);
            let is_dir = take_u8(&mut r)? != 0;
            let attrs = take_u8(&mut r)?;
            let seen = Seen {
                is_dir,
                hidden: attrs & 1 != 0,
                cloud: attrs & 2 != 0,
                attrs: attrs >> 2,
                size: take_u64(&mut r)?,
                modified: take_u64(&mut r)?,
            };
            saved.overlay.record(path, Some(seen));
        }
        REMOVED => saved.overlay.record(PathBuf::from(take_str(&mut r)?), None),
        SKIPPED => skipped.push(take_str(&mut r)?),
        // A kind from a later version: passed over.
        _ => {}
    }
    Some(())
}

/// Bytes the log of `state` takes when written anew: what it is compared with to tell when the
/// log has grown to twice that.
pub(super) fn full_size(overlay: &Overlay, skipped: usize, roots: usize) -> usize {
    const ROUGH_RULES: usize = 256;
    20 + ROUGH_RULES
        + FRAME
        + 4
        + 17 * roots
        + overlay.saved_bytes(FRAME)
        + skipped * (FRAME + 4 + 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(size: u64) -> Seen {
        Seen {
            is_dir: false,
            hidden: true,
            cloud: false,
            attrs: 3,
            size,
            modified: 1_700_000_000,
        }
    }

    fn log() -> Vec<u8> {
        let mut out = header(42, 2);
        cursors(
            &mut out,
            &[
                Some(Cursor {
                    journal: 7,
                    usn: 100,
                }),
                None,
            ],
        );
        change(
            &mut out,
            std::path::Path::new(r"C:\a\one.txt"),
            Some(&seen(1)),
        );
        change(
            &mut out,
            std::path::Path::new(r"C:\a\two.txt"),
            Some(&seen(2)),
        );
        skipped(&mut out, r"c:\vm");
        // Appended later: one changed again, one gone, newer positions.
        change(
            &mut out,
            std::path::Path::new(r"C:\a\one.txt"),
            Some(&seen(10)),
        );
        change(&mut out, std::path::Path::new(r"C:\a\two.txt"), None);
        cursors(
            &mut out,
            &[
                Some(Cursor {
                    journal: 7,
                    usn: 200,
                }),
                None,
            ],
        );
        out
    }

    /// A later record wins, as the changes were made.
    #[test]
    fn a_log_reads_back_as_the_changes_went() {
        let bytes = log();
        let (saved, good) = read(&bytes, 42, 2).unwrap();
        assert_eq!(good, bytes.len());
        assert_eq!(saved.overlay.len(), 2);
        assert!(
            saved
                .overlay
                .has_removal(std::path::Path::new(r"C:\a\two.txt"))
        );
        assert_eq!(saved.cursors.unwrap()[0].unwrap().usn, 200);
        assert_eq!(saved.skipped, [r"c:\vm"]);
        assert!(saved.rules.is_none());
    }

    /// Another index's log, or a log of another set of roots, isn't read at all.
    #[test]
    fn a_log_belongs_to_one_index() {
        let bytes = log();
        assert!(read(&bytes, 43, 2).is_none());
        assert!(read(&bytes, 42, 3).is_none());
        assert!(read(b"ARKECKP3", 42, 2).is_none());
    }

    /// A record cut short (power lost while appending) or damaged ends the log there; what came
    /// before still counts, and appending goes on from where it ends.
    #[test]
    fn a_damaged_record_ends_the_log() {
        let bytes = log();
        let whole = read(&bytes, 42, 2).unwrap().0.overlay.len();
        let cut = &bytes[..bytes.len() - 3];
        let (saved, good) = read(cut, 42, 2).unwrap();
        assert!(good < cut.len());
        assert_eq!(
            saved.cursors.unwrap()[0].unwrap().usn,
            100,
            "the last one was cut"
        );
        assert_eq!(saved.overlay.len(), whole);
        let mut damaged = bytes.clone();
        // A byte inside the first change's path.
        let at = 20 + FRAME + 4 + 2 * 17 + 10;
        damaged[at] ^= 0x20;
        let (saved, _) = read(&damaged, 42, 2).unwrap();
        assert!(saved.overlay.is_empty(), "nothing after the damaged record");
        assert!(saved.cursors.is_some(), "what came before it stays");
    }

    /// The rules record reads back as written.
    #[test]
    fn rules_read_back() {
        let followed = Followed {
            excluded: vec![PathBuf::from(r"D:\Media")],
            skip_build_dirs: true,
            added_back: vec!["winsxs".to_owned()],
        };
        let late = LateRules {
            left_out: vec![(5, None)],
            back: vec![9],
        };
        let mut bytes = header(1, 1);
        rules(&mut bytes, &followed, &late);
        let (saved, _) = read(&bytes, 1, 1).unwrap();
        assert_eq!(saved.rules, Some((followed, late)));
    }
}

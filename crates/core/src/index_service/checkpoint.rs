//! Checkpoints: the latest journal positions and the changes since the build, saved now and
//! then (and when quitting) so a restart resumes instead of rebuilding. Also the rules the index
//! follows by now, when they changed since its build without a rebuild ([`super::align`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::{CHECKPOINT_MAGIC, CHECKPOINT_MAGIC_V2, CHECKPOINTS, Followed, Shared};
use crate::dirsize::{CATEGORY_COUNT, Usage};
use crate::index::{LateRules, Overlay};
use crate::journal::Cursor;

/// A little-endian `u32` from the front of `r`, which then starts after it.
fn take_u32(r: &mut &[u8]) -> Option<usize> {
    let (head, rest) = r.split_at_checked(4)?;
    *r = rest;
    Some(u32::from_le_bytes(head.try_into().ok()?) as usize)
}

fn take_u64(r: &mut &[u8]) -> Option<u64> {
    let (head, rest) = r.split_at_checked(8)?;
    *r = rest;
    Some(u64::from_le_bytes(head.try_into().ok()?))
}

fn take_u8(r: &mut &[u8]) -> Option<u8> {
    let (&first, rest) = r.split_first()?;
    *r = rest;
    Some(first)
}

fn take_str(r: &mut &[u8]) -> Option<String> {
    let len = take_u32(r)?;
    let (text, rest) = r.split_at_checked(len)?;
    *r = rest;
    String::from_utf8(text.to_vec()).ok()
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// The rules an index follows and what changed in it for them, as a checkpoint keeps them.
fn put_rules(out: &mut Vec<u8>, followed: &Followed, late: &LateRules) {
    out.push(u8::from(followed.skip_build_dirs));
    out.extend_from_slice(&(followed.excluded.len() as u32).to_le_bytes());
    for dir in &followed.excluded {
        put_str(out, &dir.to_string_lossy());
    }
    out.extend_from_slice(&(followed.added_back.len() as u32).to_le_bytes());
    for id in &followed.added_back {
        put_str(out, id);
    }
    out.extend_from_slice(&(late.left_out.len() as u32).to_le_bytes());
    for (id, usage) in &late.left_out {
        out.extend_from_slice(&id.to_le_bytes());
        match usage {
            Some(usage) => {
                out.push(1);
                for word in [usage.bytes, usage.on_disk, usage.files, usage.folders] {
                    out.extend_from_slice(&word.to_le_bytes());
                }
                out.push(u8::from(usage.partial));
                for word in usage.categories {
                    out.extend_from_slice(&word.to_le_bytes());
                }
            }
            None => out.push(0),
        }
    }
    out.extend_from_slice(&(late.back.len() as u32).to_le_bytes());
    for id in &late.back {
        out.extend_from_slice(&id.to_le_bytes());
    }
}

fn take_rules(r: &mut &[u8]) -> Option<(Followed, LateRules)> {
    let skip_build_dirs = take_u8(r)? != 0;
    let mut excluded = Vec::new();
    for _ in 0..take_u32(r)? {
        excluded.push(PathBuf::from(take_str(r)?));
    }
    let mut added_back = Vec::new();
    for _ in 0..take_u32(r)? {
        added_back.push(take_str(r)?);
    }
    let mut late = LateRules::default();
    for _ in 0..take_u32(r)? {
        let id = u32::try_from(take_u32(r)?).ok()?;
        let usage = if take_u8(r)? == 1 {
            let mut usage = Usage {
                bytes: take_u64(r)?,
                on_disk: take_u64(r)?,
                files: take_u64(r)?,
                folders: take_u64(r)?,
                partial: take_u8(r)? != 0,
                ..Usage::default()
            };
            for slot in &mut usage.categories[..CATEGORY_COUNT] {
                *slot = take_u64(r)?;
            }
            Some(usage)
        } else {
            None
        };
        late.left_out.push((id, usage));
    }
    for _ in 0..take_u32(r)? {
        late.back.push(u32::try_from(take_u32(r)?).ok()?);
    }
    Some((
        Followed {
            excluded,
            skip_build_dirs,
            added_back,
        },
        late,
    ))
}

/// The rules the index built at `built_at` (Unix seconds) followed when the checkpoint beside
/// `cache` was written, if it was written for that index and has them (one from before 0.14.1
/// doesn't). Reads only the front of the file.
pub(super) fn followed_in_checkpoint(cache: &Path, built_at: u64) -> Option<Followed> {
    use std::io::Read as _;
    let mut front = Vec::new();
    std::fs::File::open(checkpoint_path(cache))
        .ok()?
        .take(1 << 20)
        .read_to_end(&mut front)
        .ok()?;
    let mut r = front.as_slice();
    let (magic, rest) = r.split_at_checked(8)?;
    r = rest;
    if magic != CHECKPOINT_MAGIC || take_u64(&mut r)? != built_at {
        return None;
    }
    take_rules(&mut r).map(|(followed, _)| followed)
}

impl Shared {
    /// Saves a checkpoint: the latest journal position per root plus changes recorded since the
    /// build. After a reboot the journal has usually overwritten the build-time position; with this
    /// we resume from the latest one instead of rebuilding. Roots without the journal are watched,
    /// and what the watcher saw can't be seen again after a restart: saved here too, it is found
    /// after one (until then a fresh saved index was loaded without it). Skipped while a rebuild
    /// runs. While changes are waiting to be stat'ed it saves the positions up to which they are
    /// in the overlay (`Shared::applied`): waiting for an empty queue instead, which a busy
    /// system drive hardly ever has, left the checkpoint where it was, and every start replayed
    /// from the same old position (#1389). `now`: whenever anything changed since the last one,
    /// not when [`CHECKPOINTS`] says (quitting). The index brought in line with other rules
    /// since the last one is always due: a restart must know.
    pub(super) fn save_checkpoint(&self, now: bool) {
        let Some(cache) = &self.opts.cache else {
            return;
        };
        // One at a time: the periodic one and the one at quit write the same files.
        let _saving = self.saving.lock();
        let watched = !self.opts.passive && self.has_unjournaled();
        // Take positions before checking the queue: anything arriving later has a newer position
        // and is replayed on restart, never lost.
        let latest = self.latest.lock().clone();
        let realigned = self.rules_unsaved.load(Ordering::Acquire);
        if !watched && !realigned && latest.iter().all(Option::is_none) {
            return;
        }
        if self.building.load(Ordering::Acquire) {
            return;
        }
        let quiet = self.pending.lock().is_empty() && !self.draining.load(Ordering::Acquire);
        // Changes still waiting (or being stat'ed) may be before `latest`: save the positions
        // whose changes are all in the overlay instead; the rest are replayed after a restart.
        // What the watcher saw of the roots without the journal is in the next checkpoint.
        let cursors = if quiet {
            latest
        } else {
            self.applied.lock().1.clone()
        };
        let moved = cursors != *self.checkpointed.lock();
        let last = *self.last_checkpoint.lock();
        let changes = self
            .overlay
            .lock()
            .seq()
            .saturating_sub(last.map_or(0, |(_, seq)| seq));
        let due = realigned
            || if now {
                changes > 0 || moved
            } else {
                CHECKPOINTS.due(changes, moved, last.map(|(at, _)| at.elapsed()))
            };
        if !due {
            return;
        }
        let Some(index) = self.index.read().clone() else {
            return;
        };
        let Some(followed) = self.followed.lock().clone() else {
            return;
        };
        // Cleared before taking what is saved: an alignment meanwhile sets it again.
        self.rules_unsaved.store(false, Ordering::Release);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(CHECKPOINT_MAGIC);
        bytes.extend_from_slice(&crate::index::unix_secs(index.built_at()).to_le_bytes());
        put_rules(&mut bytes, &followed, &index.late_rules());
        // One per root, `None` for one without the journal (and for every one before it follows).
        let roots = self.opts.roots.len();
        bytes.extend_from_slice(&(roots as u32).to_le_bytes());
        for cursor in (0..roots).map(|i| cursors.get(i).copied().flatten()) {
            match cursor {
                Some(c) => {
                    bytes.push(1);
                    bytes.extend_from_slice(&c.journal.to_le_bytes());
                    bytes.extend_from_slice(&c.usn.to_le_bytes());
                }
                None => bytes.extend_from_slice(&[0; 17]),
            }
        }
        let seq = {
            let overlay = self.overlay.lock();
            if overlay.write_to(&mut bytes).is_err() {
                self.rules_unsaved.store(realigned, Ordering::Release);
                return;
            }
            overlay.seq()
        };
        // The skipped folders changed since the index counted them: the journal isn't replayed
        // from before this position again.
        {
            let skipped = self.skipped.lock();
            bytes.extend_from_slice(&(skipped.changed.len() as u32).to_le_bytes());
            for key in skipped.changed.keys() {
                put_str(&mut bytes, key);
            }
        }
        let path = checkpoint_path(cache);
        // Not flushed to disk (`fs::replace_file`): checkpoints are frequent, and one cut short by a
        // power loss fails its magic check on load and is rebuilt.
        let tmp = path.with_extension("checkpoint.tmp");
        let written = std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, &path));
        match written {
            Ok(()) => {
                *self.checkpointed.lock() = cursors;
                *self.last_checkpoint.lock() = Some((Instant::now(), seq));
                self.checkpoint_writes.fetch_add(1, Ordering::Relaxed);
                self.checkpoint_bytes
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            }
            Err(err) => {
                self.rules_unsaved.store(realigned, Ordering::Release);
                log::warn!("failed to save index checkpoint {}: {err}", path.display());
            }
        }
    }

    /// Loads the checkpoint (after the saved index): if it belongs to the same index, puts its
    /// changes back in the overlay (taking what they remove out of the index), the rules the
    /// index follows by now, and records the latest positions for `choose_sources`. One written
    /// before 0.14.1 has no rules: the index then follows the ones it was built with.
    pub(super) fn load_checkpoint(&self) {
        type Parsed = (
            Option<(Followed, LateRules)>,
            Vec<Option<Cursor>>,
            Overlay,
            Vec<String>,
        );
        let Some(cache) = &self.opts.cache else {
            return;
        };
        let Ok(bytes) = std::fs::read(checkpoint_path(cache)) else {
            return;
        };
        let Some(index) = self.index.read().clone() else {
            return;
        };
        let parsed = (|| -> Option<Parsed> {
            let mut r = bytes.as_slice();
            let (magic, rest) = r.split_at_checked(8)?;
            r = rest;
            let with_rules = match magic {
                m if m == CHECKPOINT_MAGIC => true,
                m if m == CHECKPOINT_MAGIC_V2 => false,
                _ => return None,
            };
            let built = take_u64(&mut r)?;
            if built != crate::index::unix_secs(index.built_at()) {
                return None;
            }
            let rules = if with_rules {
                Some(take_rules(&mut r)?)
            } else {
                None
            };
            let count = take_u32(&mut r)?;
            if count != self.opts.roots.len() {
                return None;
            }
            let mut cursors = Vec::with_capacity(count);
            for _ in 0..count {
                let (c, rest) = r.split_at_checked(17)?;
                r = rest;
                cursors.push((c[0] == 1).then(|| Cursor {
                    journal: u64::from_le_bytes(c[1..9].try_into().unwrap_or_default()),
                    usn: i64::from_le_bytes(c[9..17].try_into().unwrap_or_default()),
                }));
            }
            let overlay = Overlay::read_from(&mut r).ok()?;
            let mut skipped = Vec::new();
            for _ in 0..take_u32(&mut r)? {
                skipped.push(take_str(&mut r)?);
            }
            Some((rules, cursors, overlay, skipped))
        })();
        match parsed {
            Some((rules, cursors, overlay, skipped)) => {
                // How many roots have a position tells a report whether the journal was followed
                // when it was written (none: the roots were watched).
                log::info!(
                    "resuming index from checkpoint ({} changes, journal positions for {} of {} \
                     roots)",
                    overlay.len(),
                    cursors.iter().flatten().count(),
                    cursors.len()
                );
                if let Some((followed, late)) = rules {
                    index.restore_late_rules(&late);
                    *self.followed.lock() = Some(followed);
                }
                let taken = index.forget_removed(&overlay);
                if taken > 0 {
                    log::debug!("global search: {taken} items removed since the build left out");
                }
                *self.overlay.lock() = overlay;
                let mut changes = self.skipped.lock();
                for key in skipped {
                    changes.seq += 1;
                    let seq = changes.seq;
                    changes.changed.insert(key, seq);
                }
                drop(changes);
                self.checkpointed.lock().clone_from(&cursors);
                *self.resumed_from.lock() = cursors;
            }
            None => log::info!("global search: checkpoint doesn't match index, ignored"),
        }
    }
}

/// Journal checkpoint file name (`index.bin` -> `index.checkpoint`). Shared by both saved
/// files; it records which index it belongs to.
fn checkpoint_path(cache: &Path) -> PathBuf {
    cache.with_extension("checkpoint")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules an index follows and what changed in it for them read back as written.
    #[test]
    fn rules_read_back_as_written() {
        let followed = Followed {
            excluded: vec![PathBuf::from(r"D:\Media"), PathBuf::from("/data/vm")],
            skip_build_dirs: true,
            added_back: vec!["cache".to_owned(), "winsxs".to_owned()],
        };
        let mut usage = Usage {
            bytes: 120,
            on_disk: 8192,
            files: 2,
            folders: 1,
            ..Usage::default()
        };
        usage.categories[0] = 120;
        let late = LateRules {
            left_out: vec![(7, Some(usage)), (9, None)],
            back: vec![3],
        };
        let mut bytes = Vec::new();
        put_rules(&mut bytes, &followed, &late);
        bytes.push(42);
        let mut r = bytes.as_slice();
        assert_eq!(take_rules(&mut r), Some((followed, late)));
        assert_eq!(r, [42], "the rest starts after them");
        assert!(take_rules(&mut &bytes[..5]).is_none(), "cut short");
    }
}

//! Folding the delta into a new index ([`Index::merged`]) without walking again.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::gone::bit_set;
use super::sizes::skipped_words;
use super::storage::{Column, Names, entry_name, push_name};
use super::{
    BuildRules, CHANGE_PART, Delta, FLAG_CLOUD, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED,
    Index, NAME_MAX, NO_PARENT, Node, SKIPPED_WORDS, Seen, attrs_of, lists_into,
};

/// Output of [`Index::merged`].
pub struct Merged {
    /// The index with the changes folded in.
    pub index: Index,
    /// Items of the delta it left out: their folder is one the index doesn't go into (or the
    /// index is full), so what is in it isn't kept.
    pub unplaced: Vec<PathBuf>,
}

impl Index {
    /// A new index with `delta`'s changes folded in, without walking or reading the MFT again:
    /// what was taken out is dropped (`gone`, the bits of [`Self::gone_bits`] when the delta was
    /// taken, while changes go on being recorded; the bits now without it), a copy in the delta
    /// takes its main item's place, and the delta's new items are appended in id order (a
    /// folder before what it holds). Items whose folder the index doesn't go into come back in
    /// [`Merged::unplaced`]. `None` if cancelled.
    ///
    /// The result keeps the walk time plus one second: it stays as stale as the walk for volumes
    /// that miss changes while Arke is closed, yet sorts after the index it came from, so the
    /// newer file is loaded and old checkpoints don't apply to it.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index, then one over the delta"
    )]
    pub fn merged(
        &self,
        delta: Option<&Delta>,
        gone: Option<&[u64]>,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<Merged> {
        debug_assert!(
            delta.is_none_or(|d| std::sync::Arc::as_ptr(d.main()) == std::ptr::from_ref(self))
        );
        let was_gone = |id: u32| match gone {
            Some(bits) => bit_set(bits, id),
            None => self.is_gone(id),
        };
        let added = delta.map_or(0, Delta::live_len);
        // Names no item uses any more pile up in the pool with each merge (removed items,
        // temporary files): past 1/16 of it the pool is made anew, each name once, the new ones
        // sharing the entries there are. Otherwise it is copied and the new names appended.
        let dead = self.pool_waste();
        let anew = dead * CHANGE_PART >= self.names.len().max(1);
        let mut out = Self {
            roots: self.roots.clone(),
            built_at: self.built_at + 1,
            cursors: self.cursors.clone(),
            // The rules changed since the build are in it now ([`Index::leave_out`]).
            skipped_build_dirs: rules.skip_build_dirs,
            excluded_hash: rules.fingerprint(),
            // What this version doesn't know of goes on as it was.
            extensions: self.extensions.clone(),
            names: Names::Owned(String::with_capacity(
                self.names.len().saturating_sub(if anew { dead } else { 0 }) + added * 16,
            )),
            ..Self::default()
        };
        if anew {
            out.dedup = Some(hashbrown::HashTable::with_capacity(self.name_count));
        } else {
            out.names.push_str(&self.names);
            out.name_marks = Column::Owned(self.name_marks.to_vec());
            out.name_count = self.name_count;
        }
        out.nodes.owned().reserve(self.nodes.len() + added);
        out.sizes.owned().reserve(self.nodes.len() + added);
        out.mtimes.owned().reserve(self.nodes.len() + added);
        out.attrs.owned().reserve(self.nodes.len() + added);
        // Old id -> new id (NO_PARENT: dropped).
        let mut new_id = vec![NO_PARENT; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = u32::try_from(i).ok()?;
            // Changed since the build: its copy in the delta takes its place.
            let copy = delta.and_then(|d| d.replacement(id).and_then(|c| d.look(c)));
            // Taken out since the build (removed, or inside a folder left out since).
            if copy.is_none() && was_gone(id) {
                continue;
            }
            let name = self.name(node);
            let parent = if node.parent() == NO_PARENT {
                NO_PARENT
            } else {
                let parent = new_id[node.parent() as usize];
                if parent == NO_PARENT {
                    continue;
                }
                parent
            };
            let (mut flags, size, mtime, attrs) = match &copy {
                Some(copy) => (copy.flags, copy.size, copy.mtime, copy.attrs),
                None => (node.flags(), self.size(i), self.mtimes[i], self.attrs[i]),
            };
            // Renamed in letter case only: the name it has now.
            let renamed = copy.as_ref().map(|c| c.name).filter(|now| *now != name);
            if renamed.is_some_and(|now| now.len() > NAME_MAX) {
                return None;
            }
            // A folder whose contents the rules leave out since the build, or go into again.
            if flags & (FLAG_DIR | FLAG_LINK) == FLAG_DIR {
                if self.is_left_out_late(id) {
                    flags |= FLAG_PRUNED;
                } else if self.is_taken_back(id) {
                    flags &= !FLAG_PRUNED;
                }
            }
            let new = if anew {
                // Into the new pool, through its dedup table, as a build adds an item.
                out.push_item(parent, renamed.unwrap_or(name), flags, size, mtime, attrs)?
            } else {
                let name_start = match renamed {
                    Some(now) => {
                        let start = u32::try_from(out.names.len()).ok()?;
                        push_name(
                            &mut out.names,
                            &mut out.name_marks,
                            &mut out.name_count,
                            now,
                        );
                        start
                    }
                    None => node.name,
                };
                let new = u32::try_from(out.nodes.len()).ok()?;
                out.nodes.push(Node::new(parent, name_start, flags));
                out.push_size(new, size);
                out.mtimes.push(mtime);
                out.attrs.push(attrs);
                new
            };
            new_id[i] = new;
        }
        // Skipped folders still there, and still folders, keep their totals (what changed inside
        // them since is the index service's to follow); so do the ones left out since the build,
        // with the totals counted then.
        let mut skipped: Vec<(u32, [u64; SKIPPED_WORDS])> = Vec::new();
        let still = |new: u32| {
            out.nodes.get(new as usize).is_some_and(|n| {
                n.flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK) == FLAG_DIR | FLAG_PRUNED
            })
        };
        for (k, &id) in self.skipped_ids.iter().enumerate() {
            let new = new_id.get(id as usize).copied().unwrap_or(NO_PARENT);
            if still(new)
                && let Some(words) = self.skipped.get(k * SKIPPED_WORDS..(k + 1) * SKIPPED_WORDS)
                && let Ok(words) = <[u64; SKIPPED_WORDS]>::try_from(words)
            {
                skipped.push((new, words));
            }
        }
        for (id, usage) in self.late_rules().left_out {
            let new = new_id.get(id as usize).copied().unwrap_or(NO_PARENT);
            if still(new)
                && let Some(usage) = usage
            {
                skipped.push((new, skipped_words(&usage)));
            }
        }
        skipped.sort_unstable_by_key(|(id, _)| *id);
        skipped.dedup_by_key(|(id, _)| *id);
        for (id, words) in skipped {
            out.skipped_ids.push(id);
            for word in words {
                out.skipped.push(word);
            }
        }
        // The delta's new items, in id order (a folder before what it holds).
        let mut unplaced = Vec::new();
        if let Some(delta) = delta {
            let base = delta.main_len();
            // Local id -> new id.
            let mut placed = vec![NO_PARENT; delta.len()];
            for local in 0..u32::try_from(delta.len()).ok()? {
                if local % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let id = delta.global(local);
                // A copy took its main item's place above.
                if !delta.is_there(id) || delta.is_copy(id) {
                    continue;
                }
                let Some(look) = delta.look(id) else {
                    continue;
                };
                let p = delta.parent_of(id);
                let parent = match p.checked_sub(base) {
                    Some(at) => placed.get(at as usize).copied(),
                    None => new_id.get(p as usize).copied(),
                }
                .unwrap_or(NO_PARENT);
                let parent_ok = parent != NO_PARENT
                    && out.nodes[parent as usize].flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK)
                        == FLAG_DIR;
                if !parent_ok {
                    unplaced.push(delta.path_of(id));
                    continue;
                }
                let mut flags = look.flags;
                // Gone into by the same rules as a build's: what the folder is (a hidden system
                // folder isn't, `lists_into`) and what the rules leave out (build folders beside
                // their project file, exclusions). The changes inside one that isn't are dropped
                // as they come, so it is marked as having no contents.
                let entered = || {
                    let entry = crate::entry::Entry::new(
                        look.name,
                        crate::entry::EntryKind::Dir,
                        0,
                        None,
                        attrs_of(look.attrs),
                    );
                    lists_into(&entry)
                        && !rules.skips_folder(
                            &entry.sort_key,
                            || delta.path_of(id),
                            |marks| delta.any_file_in(p, marks),
                        )
                };
                if flags & FLAG_DIR != 0 && flags & FLAG_LINK == 0 && !entered() {
                    flags |= FLAG_PRUNED;
                }
                let Some(new) =
                    out.push_item(parent, look.name, flags, look.size, look.mtime, look.attrs)
                else {
                    unplaced.push(delta.path_of(id));
                    continue;
                };
                placed[local as usize] = new;
            }
        }
        // Build-time only, as after a build.
        out.dedup = None;
        Some(Merged {
            index: out,
            unplaced,
        })
    }

    /// Bytes of the name pool that no item uses any more (removed since, or taken out): a bit
    /// per 4-byte slot of the pool for the entries items point at (1/32 of the pool, while it
    /// runs), then one pass over the pool's entries.
    fn pool_waste(&self) -> usize {
        let pool: &str = &self.names;
        let mut used = vec![0u64; (pool.len() / 4 + 1).div_ceil(64)];
        for (i, node) in self.nodes.iter().enumerate() {
            if self.is_gone(u32::try_from(i).unwrap_or(NO_PARENT)) {
                continue;
            }
            let slot = node.name as usize / 4;
            if let Some(word) = used.get_mut(slot / 64) {
                *word |= 1 << (slot % 64);
            }
        }
        let mut dead = 0;
        let mut at = 0;
        while at < pool.len() {
            let Some((_, next)) = entry_name(pool, at) else {
                break;
            };
            let slot = at / 4;
            if used
                .get(slot / 64)
                .is_none_or(|word| word & (1 << (slot % 64)) == 0)
            {
                dead += next - at;
            }
            at = next;
        }
        dead
    }
}

/// Index flags for a stat result; the link mark carries over from `old`, and so does the pruned
/// mark of a folder that stays one. A file's cloud mark comes from the stat.
pub(super) const fn seen_flags(seen: &Seen, old: u8) -> u8 {
    let mut flags = old & FLAG_LINK;
    if seen.is_dir {
        flags |= FLAG_DIR;
        if old & FLAG_DIR != 0 {
            flags |= old & FLAG_PRUNED;
        }
    } else if seen.cloud && old & FLAG_LINK == 0 {
        flags |= FLAG_CLOUD;
    }
    if seen.hidden {
        flags |= FLAG_HIDDEN;
    }
    flags
}

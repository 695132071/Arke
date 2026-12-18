//! Folding the overlay into a new index ([`Index::merged`]) without walking again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::sizes::skipped_words;
use super::storage::{Column, Names, entry_name, push_name};
use super::{
    BuildRules, CHANGE_PART, FLAG_CLOUD, FLAG_DIR, FLAG_HIDDEN, FLAG_LINK, FLAG_PRUNED, Index,
    NAME_MAX, NO_PARENT, Node, Overlay, SKIPPED_WORDS, Seen, attrs_of, lists_into, rel_components,
};

/// Output of [`Index::merged`].
pub struct Merged {
    /// The index with the changes folded in.
    pub index: Index,
    /// Recorded paths whose folder isn't in the index; they stay overlay records.
    pub unplaced: Vec<PathBuf>,
}

impl Index {
    /// A new index with `overlay` folded in, without walking or reading the MFT again: removed
    /// paths are dropped with everything below them, changed ones get their new size and time,
    /// and added ones are appended under their folder (parents stay before children). Paths
    /// whose folder isn't in the index come back in [`Merged::unplaced`] (keep them in the
    /// overlay). `None` if cancelled.
    ///
    /// The result keeps the walk time plus one second: it stays as stale as the walk for volumes
    /// that miss changes while Arke is closed, yet sorts after the index it came from, so the
    /// newer file is loaded and old checkpoints don't apply to it.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the index, then one over the adds"
    )]
    pub fn merged(
        &self,
        overlay: &Overlay,
        rules: &BuildRules,
        cancel: &AtomicBool,
    ) -> Option<Merged> {
        let tries: Vec<MergeTrie> = self
            .roots
            .iter()
            .map(|r| MergeTrie::new(r, overlay))
            .collect();
        let added = overlay.added.len();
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
        // Old ids on an overlay path -> (root, trie node).
        let mut on_trie: HashMap<u32, (usize, usize)> = HashMap::new();
        // Per root and trie node: the new id it got.
        let mut placed: Vec<Vec<u32>> = tries
            .iter()
            .map(|t| vec![NO_PARENT; t.nodes.len()])
            .collect();
        // Kept items whose contents go (a folder replaced by a file).
        let mut barren: HashSet<u32> = HashSet::new();
        for (i, node) in self.nodes.iter().enumerate() {
            if i % (64 * 1024) == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let id = u32::try_from(i).ok()?;
            // Taken out since the build (removed, or inside a folder left out since).
            if self.is_gone(id) {
                continue;
            }
            let name = self.name(node);
            let (parent, here) = if node.parent() == NO_PARENT {
                let root = self
                    .roots
                    .iter()
                    .position(|r| *r.to_string_lossy() == *name);
                (NO_PARENT, root.map(|r| (r, 0)))
            } else {
                let parent = new_id[node.parent() as usize];
                if parent == NO_PARENT || (!barren.is_empty() && barren.contains(&node.parent())) {
                    continue;
                }
                let here = on_trie
                    .get(&node.parent())
                    .and_then(|&(r, t)| tries[r].child(t, name).map(|c| (r, c)));
                (parent, here)
            };
            let (mut flags, mut size, mut mtime) = (node.flags(), self.size(i), self.mtimes[i]);
            let mut attrs = self.attrs[i];
            // Renamed in letter case only: the name it has now.
            let mut renamed: Option<&str> = None;
            let mut drop_children = false;
            if let Some((r, c)) = here.filter(|&(_, c)| c != 0) {
                let t = &tries[r].nodes[c];
                match &t.seen {
                    None if t.removed => continue,
                    None => {}
                    Some(seen) => {
                        let was_dir = flags & FLAG_DIR != 0;
                        flags = seen_flags(seen, flags);
                        size = seen.size;
                        mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
                        attrs = seen.attrs;
                        drop_children = was_dir && !seen.is_dir;
                        if t.name != name {
                            if t.name.len() > NAME_MAX {
                                return None;
                            }
                            renamed = Some(&t.name);
                        }
                    }
                }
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
            if drop_children {
                barren.insert(id);
            }
            if let Some((r, c)) = here {
                on_trie.insert(id, (r, c));
                placed[r][c] = new;
            }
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
        // Added paths not in the index yet, in trie order (a folder before its contents).
        let mut unplaced = Vec::new();
        for (r, trie) in tries.iter().enumerate() {
            for (c, t) in trie.nodes.iter().enumerate().skip(1) {
                if c % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some(seen) = &t.seen else { continue };
                if placed[r][c] != NO_PARENT {
                    continue;
                }
                let parent = placed[r][t.parent];
                let parent_ok = parent != NO_PARENT
                    && out.nodes[parent as usize].flags() & (FLAG_DIR | FLAG_PRUNED | FLAG_LINK)
                        == FLAG_DIR;
                if !parent_ok {
                    // Under a folder that's gone: gone too. Otherwise its folder isn't indexed
                    // (yet); it stays an overlay record.
                    if !trie.under_removed(c) {
                        unplaced.push(t.path.clone());
                    }
                    continue;
                }
                let mut flags = seen_flags(seen, 0);
                // Gone into by the same rules as a build's: what the folder is (a hidden system
                // folder isn't, `lists_into`) and what the rules leave out (build folders beside
                // their project file among the changes here, exclusions). The changes inside one
                // that isn't are dropped as they come, so it is marked as having no contents.
                let entered = || {
                    let entry = crate::entry::Entry::new(
                        t.name.as_str(),
                        crate::entry::EntryKind::Dir,
                        0,
                        None,
                        attrs_of(seen.attrs),
                    );
                    lists_into(&entry)
                        && !rules.skips_folder(
                            &entry.sort_key,
                            || t.path.clone(),
                            |marks| trie.nodes[t.parent].children.keys().any(|name| marks(name)),
                        )
                };
                if seen.is_dir && !entered() {
                    flags |= FLAG_PRUNED;
                }
                let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
                let Some(new) = out.push_item(parent, &t.name, flags, seen.size, mtime, seen.attrs)
                else {
                    unplaced.push(t.path.clone());
                    continue;
                };
                placed[r][c] = new;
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

/// Overlay paths below one root as a tree, for [`Index::merged`].
struct MergeTrie {
    nodes: Vec<MergeNode>,
}

#[derive(Default)]
struct MergeNode {
    /// Children by lowercase name.
    children: HashMap<String, usize>,
    parent: usize,
    /// Name as recorded (the added path's letter case when there is one).
    name: String,
    /// Full path, for added records.
    path: PathBuf,
    /// Added or changed since the build.
    seen: Option<Seen>,
    /// Removed since the build.
    removed: bool,
}

impl MergeTrie {
    fn new(root: &Path, overlay: &Overlay) -> Self {
        let mut trie = Self {
            nodes: vec![MergeNode::default()],
        };
        let added = overlay.added.iter().map(|(p, (seen, _))| (p, Some(*seen)));
        let removed = overlay.removed.keys().map(|p| (p, None));
        for (path, seen) in added.chain(removed) {
            let Some(rel) = rel_components(path, root).filter(|r| !r.is_empty()) else {
                continue;
            };
            let mut cur = 0;
            for part in rel {
                let key = part.to_lowercase();
                cur = if let Some(&next) = trie.nodes[cur].children.get(&key) {
                    next
                } else {
                    let next = trie.nodes.len();
                    trie.nodes.push(MergeNode {
                        parent: cur,
                        name: part,
                        ..MergeNode::default()
                    });
                    trie.nodes[cur].children.insert(key, next);
                    next
                };
            }
            let node = &mut trie.nodes[cur];
            match seen {
                Some(seen) => {
                    node.seen = Some(seen);
                    node.path.clone_from(path);
                    if let Some(name) = path.file_name() {
                        node.name = name.to_string_lossy().into_owned();
                    }
                }
                None => node.removed = true,
            }
        }
        trie
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        let children = &self.nodes.get(parent)?.children;
        if children.is_empty() {
            return None;
        }
        children.get(&name.to_lowercase()).copied()
    }

    /// Whether a folder above node `c` was removed (and not added back).
    fn under_removed(&self, mut c: usize) -> bool {
        while c != 0 {
            c = self.nodes[c].parent;
            let node = &self.nodes[c];
            if node.removed && node.seen.is_none() {
                return true;
            }
        }
        false
    }
}

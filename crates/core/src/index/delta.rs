//! The changes since the saved index was built, as an index of their own ([`Delta`]): the same
//! columns as the saved one (nodes, sizes, times, attributes, a name pool with each name once),
//! so a search scans it with the same code, at the same cost per item, and about 50 bytes an
//! item instead of a path-keyed record's 200 to 300.
//!
//! Its items have ids of their own; their parents are global: below the main index's length an
//! item of the main index, from it on one of the delta's. An item of the main index that changed
//! is taken out of it (a bit, [`Index::forget_one`]) and copied here; its children stay where
//! they are, under its main id, which stays the folder's id for everything recorded inside it.
//!
//! Readers hold an `Arc<Delta>`; the one thread that records changes takes it with
//! [`Arc::make_mut`], which changes it in place unless a search holds it at that moment, and
//! copies it then.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::merge::seen_flags;
use super::search::{Search, SearchResult};
use super::storage::name_entry;
use super::{Index, IndexHit, Seen, name_hash};

/// The changes since the main index was built (see the module docs).
#[derive(Debug)]
pub struct Delta {
    /// The items: an index of their own whose `base` is the main index.
    items: Index,
    /// The main index.
    main: Arc<Index>,
    /// Its length: global ids from it on are the delta's (less it).
    len: u32,
    /// Main items changed since the build, each with its copy here (local id).
    replaced: HashMap<u32, u32>,
    /// The other way: each copy's main item (local id to main id).
    copy_of: HashMap<u32, u32>,
    /// The item recorded last in each folder by name: (the folder's global id, the hash of the
    /// lowercase name) to its local id.
    by_name: HashMap<(u32, u64), u32>,
    /// The items recorded in each folder (by its global id), local ids.
    kids: HashMap<u32, Vec<u32>>,
}

impl Delta {
    /// An empty delta over `main`, which must have its children table
    /// ([`Index::index_children`]) for removals to reach what is below a folder.
    pub fn new(main: Arc<Index>) -> Self {
        let len = u32::try_from(main.len()).unwrap_or(u32::MAX);
        Self {
            items: Index {
                roots: main.roots.clone(),
                built_at: main.built_at,
                dedup: Some(hashbrown::HashTable::new()),
                base: Some((Arc::clone(&main), len)),
                ..Index::default()
            },
            main,
            len,
            replaced: HashMap::new(),
            copy_of: HashMap::new(),
            by_name: HashMap::new(),
            kids: HashMap::new(),
        }
    }

    /// The main index it records the changes of.
    pub const fn main(&self) -> &Arc<Index> {
        &self.main
    }

    /// Items recorded (taken out again ones too).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Nothing recorded.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items recorded and still there.
    pub fn live_len(&self) -> usize {
        self.items.live_len()
    }

    /// The global id of local item `local`.
    pub const fn global(&self, local: u32) -> u32 {
        self.len + local
    }

    /// The local id of global id `id`, if it is the delta's.
    const fn local(&self, id: u32) -> Option<u32> {
        id.checked_sub(self.len)
    }

    /// The item recorded last as `name` (any letter case) in folder `parent` (a global id), if
    /// it is still there: its global id.
    pub fn lookup(&self, parent: u32, name: &str) -> Option<u32> {
        let local = *self
            .by_name
            .get(&(parent, name_hash(&name.to_lowercase())))?;
        (!self.items.is_gone(local)).then(|| self.global(local))
    }

    /// The copy of main item `id`, if it changed since the build: its global id.
    pub fn replacement(&self, id: u32) -> Option<u32> {
        self.replaced
            .get(&id)
            .filter(|&&local| !self.items.is_gone(local))
            .map(|&local| self.global(local))
    }

    /// Records `name` in folder `parent` (a global id) as `seen`: in place of the item the delta
    /// had there by that name, and of main item `replaces` (changed since the build), which is
    /// first taken out of the main index, so a search in between may miss it but never finds it
    /// twice. Its global id; `None` when the index is full or the name too long.
    pub fn put(
        &mut self,
        parent: u32,
        name: &str,
        seen: &Seen,
        replaces: Option<u32>,
    ) -> Option<u32> {
        let key = (parent, name_hash(&name.to_lowercase()));
        // A link or a folder left out stays one while it stays a folder (`seen_flags`).
        let before = self.by_name.get(&key).copied();
        // Changed again: the new copy stands for the same main item.
        let replaces = replaces.or_else(|| before.and_then(|old| self.copy_of.get(&old).copied()));
        let old_flags = match (before, replaces) {
            (Some(old), _) => self.items.nodes.get(old as usize).map(|n| n.flags()),
            (None, Some(id)) => self.main.nodes.get(id as usize).map(|n| n.flags()),
            (None, None) => None,
        };
        let flags = seen_flags(seen, old_flags.unwrap_or(0));
        let mtime = u32::try_from(seen.modified).unwrap_or(u32::MAX);
        if let Some(id) = replaces {
            self.main.forget_one(id);
        }
        let local = self
            .items
            .push_item(parent, name, flags, seen.size, mtime, seen.attrs)?;
        self.items.since.grow(self.items.len());
        if let Some(old) = before {
            self.items.since.take_out(old);
        }
        if let Some(id) = replaces {
            self.replaced.insert(id, local);
            self.copy_of.insert(local, id);
        }
        self.by_name.insert(key, local);
        self.kids.entry(parent).or_default().push(local);
        Some(self.global(local))
    }

    /// Takes item `id` (a global id) out with everything below it: of the main index its
    /// subtree (and their copies here), and the items recorded here inside any of them. Bits
    /// only, no disk access: what is below a folder is found through the main index's children
    /// table and the delta's own.
    pub fn remove(&mut self, id: u32) {
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            if let Some(local) = self.local(at) {
                self.items.since.take_out(local);
            } else {
                self.main.forget_one(at);
                if let Some(&copy) = self.replaced.get(&at) {
                    self.items.since.take_out(copy);
                }
                if let Some(children) = &self.main.children {
                    stack.extend_from_slice(children.of_folder(at));
                }
            }
            if let Some(kids) = self.kids.get(&at) {
                stack.extend(kids.iter().map(|&local| self.len + local));
            }
        }
    }

    /// Full path of item `id` (a global id).
    pub fn path_of(&self, id: u32) -> PathBuf {
        match self.local(id) {
            Some(local) => self.items.path_of(local),
            None => self.main.path_of(id),
        }
    }

    /// A query over the items recorded, by the same scan as the main index's (items taken out
    /// skipped); ids in [`SearchResult::matched`] are local.
    pub fn search(&self, s: &Search) -> SearchResult {
        self.items.search(s)
    }

    /// Bytes it holds: its columns and name pool, and its lookup tables (about).
    pub fn heap_bytes(&self) -> usize {
        self.items.heap_bytes()
            + self
                .items
                .dedup
                .as_ref()
                .map_or(0, |d| d.capacity() * size_of::<u32>())
            + (self.replaced.len() + self.copy_of.len()) * 16
            + self.by_name.len() * 24
            + self.kids.values().map(|k| 32 + k.len() * 4).sum::<usize>()
    }
}

impl Clone for Delta {
    /// A copy to change while a search holds this one ([`Arc::make_mut`]): its columns, which
    /// items were taken out, and its lookup tables, its name pool's dedup table made again.
    fn clone(&self) -> Self {
        let mut items = self.items.snapshot();
        let mut dedup = hashbrown::HashTable::with_capacity(items.len());
        {
            let names: &str = &items.names;
            let nodes = &*items.nodes;
            let name_of = |id: u32| name_entry(names, nodes[id as usize].name).unwrap_or("");
            for (i, node) in nodes.iter().enumerate() {
                let Ok(id) = u32::try_from(i) else {
                    break;
                };
                let name = name_entry(names, node.name).unwrap_or("");
                let hash = name_hash(name);
                if dedup.find(hash, |&other| name_of(other) == name).is_none() {
                    dedup.insert_unique(hash, id, |&other| name_hash(name_of(other)));
                }
            }
        }
        items.dedup = Some(dedup);
        items.since.grow(items.len());
        for local in 0..u32::try_from(items.len()).unwrap_or(u32::MAX) {
            if self.items.is_gone(local) {
                items.since.take_out(local);
            }
        }
        Self {
            items,
            main: Arc::clone(&self.main),
            len: self.len,
            replaced: self.replaced.clone(),
            copy_of: self.copy_of.clone(),
            by_name: self.by_name.clone(),
            kids: self.kids.clone(),
        }
    }
}

/// The hits of the main index and of its delta as one list, best first, at most `limit`: each
/// list comes sorted by score, and at equal scores the main index's keep their place ahead (as
/// the changes recorded before them were merged in).
pub fn merge_hits(main: Vec<IndexHit>, delta: Vec<IndexHit>, limit: usize) -> Vec<IndexHit> {
    let mut all = main;
    all.extend(delta);
    // Stable: equal scores keep their order.
    all.sort_by_key(|hit| Reverse(hit.score));
    all.truncate(limit);
    all
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::index::{FLAG_DIR, NO_PARENT};
    use crate::index_query::{Clock, Query};

    fn seen(size: u64) -> Seen {
        Seen {
            is_dir: false,
            hidden: false,
            cloud: false,
            attrs: 0,
            size,
            modified: 1_700_000_000,
        }
    }

    /// `C:\Users\me` with `docs\plan.txt` and `report.txt`, installed (children table).
    fn main() -> (Arc<Index>, u32, u32, u32) {
        let mut index = Index {
            roots: vec![PathBuf::from(r"C:\")],
            ..Index::default()
        };
        let root = index.push(NO_PARENT, r"C:\", FLAG_DIR, 0, 0).unwrap();
        let users = index.push(root, "Users", FLAG_DIR, 0, 0).unwrap();
        let me = index.push(users, "me", FLAG_DIR, 0, 0).unwrap();
        let docs = index.push(me, "docs", FLAG_DIR, 0, 0).unwrap();
        index.push(docs, "plan.txt", 0, 1, 0).unwrap();
        let report = index.push(me, "report.txt", 0, 1, 0).unwrap();
        index.index_children();
        (Arc::new(index), me, docs, report)
    }

    fn found(index: &Index, delta: &Delta, text: &str) -> Vec<String> {
        let query = Query::parse(text, Clock::default());
        let main = index.find(&query, 10, true, 1);
        let mine = delta
            .search(&Search {
                query: &query,
                limit: 10,
                show_hidden: true,
                threads: 1,
                within: None,
                collect_matched: false,
                cancel: Some(&AtomicBool::new(false)),
            })
            .hits;
        merge_hits(main, mine, 10)
            .into_iter()
            .map(|hit| hit.path.display().to_string())
            .collect()
    }

    /// A new item is found by the same scan, with its path going on into the main index, also
    /// by a folder part.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_new_item_is_found_with_its_whole_path() {
        let (main, me, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let id = delta.put(docs, "notes.txt", &seen(5), None).unwrap();
        assert_eq!(id, delta.global(0));
        assert_eq!(
            delta.path_of(id),
            PathBuf::from(r"C:\Users\me\docs\notes.txt")
        );
        assert_eq!(
            found(&main, &delta, "notes"),
            [r"C:\Users\me\docs\notes.txt"]
        );
        assert_eq!(
            found(&main, &delta, r"docs\notes"),
            [r"C:\Users\me\docs\notes.txt"]
        );
        // A folder made since, with an item inside it.
        let made = delta
            .put(
                me,
                "made",
                &Seen {
                    is_dir: true,
                    ..seen(0)
                },
                None,
            )
            .unwrap();
        delta.put(made, "inside.txt", &seen(1), None).unwrap();
        assert_eq!(
            found(&main, &delta, "inside"),
            [r"C:\Users\me\made\inside.txt"]
        );
        assert_eq!(delta.lookup(me, "MADE"), Some(made));
    }

    /// A main item that changed is found once, with what it is now.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_changed_item_is_found_once_as_it_is_now() {
        let (main, me, _, report) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        let copy = delta
            .put(me, "report.txt", &seen(99), Some(report))
            .unwrap();
        assert!(main.is_gone(report));
        assert_eq!(delta.replacement(report), Some(copy));
        assert_eq!(found(&main, &delta, "report"), [r"C:\Users\me\report.txt"]);
        // Changed again: the first copy goes.
        let again = delta.put(me, "report.txt", &seen(100), None).unwrap();
        assert_eq!(delta.lookup(me, "report.txt"), Some(again));
        assert_eq!(
            delta.replacement(report),
            Some(again),
            "still the main item's copy"
        );
        assert_eq!(delta.live_len(), 1);
        assert_eq!(found(&main, &delta, "report"), [r"C:\Users\me\report.txt"]);
    }

    /// A removed folder takes out its subtree in the main index and what was recorded inside it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_removed_folder_takes_its_contents_with_it() {
        let (main, _, docs, _) = main();
        let mut delta = Delta::new(Arc::clone(&main));
        delta.put(docs, "notes.txt", &seen(5), None).unwrap();
        delta.remove(docs);
        assert!(found(&main, &delta, "plan").is_empty());
        assert!(found(&main, &delta, "notes").is_empty());
        assert_eq!(delta.live_len(), 0);
        assert!(delta.lookup(docs, "notes.txt").is_none());
    }

    /// Changed while a search holds it, it is copied: the search's stays as it was.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_delta_held_by_a_search_is_copied_to_change() {
        let (main, me, docs, _) = main();
        let mut shared = Arc::new(Delta::new(Arc::clone(&main)));
        Arc::make_mut(&mut shared)
            .put(docs, "first.txt", &seen(1), None)
            .unwrap();
        let held = Arc::clone(&shared);
        let changed = Arc::make_mut(&mut shared);
        let first = changed.lookup(docs, "first.txt").unwrap();
        changed.remove(first);
        changed.put(me, "second.txt", &seen(1), None).unwrap();
        // The same name again shares the pool's entry in the copy too.
        let names = changed.items.name_bytes();
        changed.put(docs, "second.txt", &seen(1), None).unwrap();
        assert_eq!(changed.items.name_bytes(), names);
        assert_eq!(held.live_len(), 1);
        assert_eq!(shared.live_len(), 2);
        assert_eq!(
            found(&main, &held, "first"),
            [r"C:\Users\me\docs\first.txt"]
        );
        assert!(found(&main, &shared, "first").is_empty());
    }
}

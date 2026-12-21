//! What other programs do to tagged items (#312): the list of tags follows.
//!
//! - Items of a folder shown that went away, or came back, are looked for by the number the file
//!   system knows them by: moved on the same drive they keep their tags, wherever they are now.
//! - The rest of a drive's tagged items are looked at when a folder of it is shown and when the
//!   window comes to the front, so what is below other folders is counted right. Only drives of
//!   this PC, and only as often as it takes no time to speak of ([`WORTH`]).
//! - An item that says it has tags the list knows nothing of (copied here by another program, on
//!   a stick from another PC) gets them back: as it appears in the folder shown, and as it is
//!   previewed. With the list lost, every item of the folders shown is asked, once.
//!
//! One thread asks the disk, in the order it is told; the UI never waits for it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::tags::{FileId, Item, Mark, row_key};
use arke_core::{Entry, Fs};
use gpui::Context;

use super::{TagStore, can_tag, tags};
use crate::shell::{Shell, Whereabouts};

/// How many times as long as looking at a drive's items took passes before they are looked at
/// again: a hundredth of the time at most goes into it.
const WORTH: u32 = 100;

/// An item to look for: where the list has it, and its number.
type Sought = (PathBuf, Option<FileId>);

/// A drive's items, looked at.
pub(super) enum Looked {
    /// They are being looked at.
    Now,
    /// They were, and it took this long.
    Done { at: Instant, took: Duration },
}

/// What the thread is asked.
enum Ask {
    /// Which of the folder's tagged items the `entries` listed don't agree with, and what became
    /// of those.
    Folder {
        folder: String,
        entries: Arc<Vec<Entry>>,
        tagged: Vec<Item>,
    },
    /// What became of the items of a drive.
    Drive { drive: String, tagged: Vec<Sought> },
    /// The tags kept with these items. `make`: see [`TagStore::adopt`].
    Kept { paths: Vec<PathBuf>, make: bool },
    /// As [`Self::Kept`], for everything listed in a folder.
    All {
        folder: PathBuf,
        entries: Arc<Vec<Entry>>,
        make: bool,
    },
}

/// What it found out.
enum Told {
    Looks(Vec<(PathBuf, Look)>),
    Drive {
        drive: String,
        looks: Vec<(PathBuf, Look)>,
        took: Duration,
    },
    Kept {
        found: Vec<(PathBuf, Vec<Mark>)>,
        make: bool,
    },
}

/// What became of a tagged item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// It is there.
    Here,
    /// It is there as another file, which took its place: many programs save that way.
    Replaced,
    /// Something else is there under its name, and it is in the Recycle Bin.
    Another,
    /// It was deleted, and may come back.
    Deleted,
    /// It is somewhere else.
    Moved(PathBuf),
    /// Nobody can tell.
    Unknown,
}

/// Looks for the item that was at `path`, numbered `file`. Background thread.
pub(crate) fn look(fs: &dyn Fs, shell: &dyn Shell, path: &Path, file: Option<FileId>) -> Look {
    if fs.stat(path).is_ok() {
        return match (file, shell.file_id(path)) {
            (Some(was), Some(is)) if was != is => match shell.locate(was, path) {
                // Beside it is the backup a program made as it saved.
                Whereabouts::At(to) if to.parent() != path.parent() => Look::Moved(to),
                Whereabouts::Recycled => Look::Another,
                _ => Look::Replaced,
            },
            _ => Look::Here,
        };
    }
    match file.map(|file| shell.locate(file, path)) {
        Some(Whereabouts::At(to)) => Look::Moved(to),
        Some(Whereabouts::Recycled | Whereabouts::Gone) => Look::Deleted,
        Some(Whereabouts::Unknown) | None => Look::Unknown,
    }
}

/// The items of `tagged`, all in the folder keyed `folder`, that `entries` lists though they are
/// gone as far as is known, or the other way round.
fn out_of_step(folder: &str, entries: &[Entry], tagged: Vec<Item>) -> Vec<Sought> {
    let keyed: HashSet<String> = tagged
        .iter()
        .map(|item| arke_core::path::key(&item.path))
        .collect();
    let mut listed = HashSet::new();
    for entry in entries {
        let key = row_key(folder, &entry.name);
        if keyed.contains(&key) {
            listed.insert(key);
            if listed.len() == keyed.len() {
                break;
            }
        }
    }
    tagged
        .into_iter()
        .filter(|item| listed.contains(&arke_core::path::key(&item.path)) == item.gone)
        .map(|item| (item.path, item.file))
        .collect()
}

fn answer(fs: &dyn Fs, shell: &dyn Shell, ask: Ask) -> Told {
    let looks = |sought: Vec<Sought>| -> Vec<(PathBuf, Look)> {
        let look = |(path, file): Sought| {
            let look = look(fs, shell, &path, file);
            (path, look)
        };
        sought.into_iter().map(look).collect()
    };
    let kept = |paths: &mut dyn Iterator<Item = PathBuf>, make| Told::Kept {
        found: paths
            .map(|path| {
                let marks = shell.kept_tags(&path);
                (path, marks)
            })
            .filter(|(_, marks)| !marks.is_empty())
            .collect(),
        make,
    };
    match ask {
        Ask::Folder {
            folder,
            entries,
            tagged,
        } => Told::Looks(looks(out_of_step(&folder, &entries, tagged))),
        Ask::Drive { drive, tagged } => {
            let start = Instant::now();
            let looks = looks(tagged);
            Told::Drive {
                drive,
                looks,
                took: start.elapsed(),
            }
        }
        Ask::Kept { paths, make } => kept(&mut paths.into_iter(), make),
        Ask::All {
            folder,
            entries,
            make,
        } => kept(
            &mut entries.iter().map(|entry| folder.join(&*entry.name)),
            make,
        ),
    }
}

/// The thread, and what was asked of it.
#[derive(Default)]
pub(super) struct Outside {
    asks: Option<flume::Sender<Ask>>,
    drives: HashMap<String, Looked>,
}

impl TagStore {
    fn ask(&mut self, ask: Ask, cx: &Context<Self>) {
        let Some((fs, shell)) = self.disk.clone() else {
            return;
        };
        let asks = self.outside.asks.get_or_insert_with(|| {
            let (asks, asked) = flume::unbounded::<Ask>();
            let (tell, told) = flume::unbounded::<Told>();
            crate::explorer::spawn_thread("tags-outside", move || {
                while let Ok(ask) = asked.recv() {
                    if tell.send(answer(fs.as_ref(), shell.as_ref(), ask)).is_err() {
                        return;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while let Ok(told) = told.recv_async().await {
                    if this.update(cx, |store, cx| store.told(told, cx)).is_err() {
                        return;
                    }
                }
            })
            .detach();
            asks
        });
        if asks.send(ask).is_err() {
            self.outside.asks = None;
        }
    }

    fn told(&mut self, told: Told, cx: &mut Context<Self>) {
        match told {
            Told::Looks(looks) => self.found(looks, cx),
            Told::Drive { drive, looks, took } => {
                let at = Instant::now();
                self.outside.drives.insert(drive, Looked::Done { at, took });
                self.found(looks, cx);
            }
            Told::Kept { found, make } => self.adopt(found, make, cx),
        }
    }

    /// The folder at `path` is shown and lists `entries`: what changed in it since the list of
    /// tags was last told is made up for. `false` while that isn't known yet.
    pub(crate) fn folder_listed(
        &mut self,
        path: &Path,
        entries: &Arc<Vec<Entry>>,
        cx: &Context<Self>,
    ) -> bool {
        if !self.loaded {
            return false;
        }
        if self.disk.is_none() || arke_core::site::off_disk(path) {
            return true;
        }
        let folder = arke_core::path::key(path);
        let lost = self.looking.as_mut();
        if lost.is_some_and(|looked| looked.insert(folder.clone())) {
            let ask = Ask::All {
                folder: path.to_path_buf(),
                entries: Arc::clone(entries),
                make: !arke_core::fs::is_network_path(path),
            };
            self.ask(ask, cx);
        }
        let tagged: Vec<Item> = self
            .items
            .directly_in(&folder)
            .map(|(_, item)| item.clone())
            .collect();
        if !tagged.is_empty() {
            let ask = Ask::Folder {
                folder,
                entries: Arc::clone(entries),
                tagged,
            };
            self.ask(ask, cx);
        }
        true
    }

    /// A folder of `path`'s drive is shown, or its window came to the front: the tagged items of
    /// that drive are looked at, unless they just were.
    pub(crate) fn look_at_drive(&mut self, path: &Path, cx: &Context<Self>) {
        let on_this_pc = !arke_core::site::off_disk(path) && !arke_core::fs::is_network_path(path);
        let Some(drive) = path.ancestors().last().filter(|_| on_this_pc) else {
            return;
        };
        if self.items.is_empty() || self.disk.is_none() {
            return;
        }
        let drive = arke_core::path::key(drive);
        let not_yet = match self.outside.drives.get(&drive) {
            None => false,
            Some(Looked::Now) => true,
            Some(Looked::Done { at, took }) => at.elapsed() < *took * WORTH,
        };
        if not_yet {
            return;
        }
        let tagged = self.items.all_below(&drive);
        self.outside.drives.insert(drive.clone(), Looked::Now);
        self.ask(Ask::Drive { drive, tagged }, cx);
    }

    /// Whether the items asked for could say something the list doesn't know: with no tags made
    /// there is nothing to look for.
    fn worth_asking(&self, cx: &Context<Self>) -> bool {
        self.loaded && self.disk.is_some() && !tags(cx).is_empty()
    }

    /// Items at `paths` appeared: the tags they come with are taken in.
    pub(crate) fn appeared(&mut self, paths: Vec<PathBuf>, cx: &Context<Self>) {
        let unknown = |path: &PathBuf| {
            let known = self.items.get(&arke_core::path::key(path));
            can_tag(path) && known.is_none_or(|item| item.gone)
        };
        if !self.worth_asking(cx) {
            return;
        }
        let paths: Vec<PathBuf> = paths.into_iter().filter(unknown).collect();
        if let Some(first) = paths.first() {
            // A name nobody here has a tag of isn't taken from a shared folder: it may be
            // someone else's.
            let make = !arke_core::fs::is_network_path(first);
            self.ask(Ask::Kept { paths, make }, cx);
        }
    }

    /// Takes in what became of items.
    pub(super) fn found(&mut self, looked: Vec<(PathBuf, Look)>, cx: &mut Context<Self>) {
        let revision = self.items.revision();
        let mut again = Vec::new();
        for (path, look) in looked {
            match look {
                Look::Here => self.items.set_gone(&path, false),
                Look::Replaced => {
                    self.items.set_gone(&path, false);
                    // The new file knows nothing of its tags yet.
                    again.push(path);
                }
                Look::Another => self.items.forget(&path),
                Look::Deleted => self.items.set_gone(&path, true),
                Look::Moved(to) => {
                    self.items.moved(&[(path, to)]);
                }
                Look::Unknown => {}
            }
        }
        if !again.is_empty() {
            self.keep(again, &[], cx);
        }
        if self.items.revision() != revision {
            self.changed(cx);
        }
    }

    /// Items were found that say they have tags the list doesn't know of. `make`: a tag nobody
    /// here has is made.
    fn adopt(&mut self, found: Vec<(PathBuf, Vec<Mark>)>, make: bool, cx: &mut Context<Self>) {
        let revision = self.items.revision();
        for (path, marks) in found {
            let key = arke_core::path::key(&path);
            // What the list says holds: it is the newer of the two.
            if self.items.get(&key).is_some_and(|item| !item.gone) {
                continue;
            }
            for mark in marks {
                let known = arke_core::tags::named(&tags(cx), &mark.name).map(|tag| tag.id);
                let id = match known {
                    Some(id) => Some(id),
                    None if make => self.make_tag(&mark.name, mark.color, cx),
                    None => None,
                };
                if let Some(id) = id {
                    self.items.set([path.as_path()], id, true);
                }
            }
        }
        if self.items.revision() != revision {
            self.changed(cx);
        }
    }
}

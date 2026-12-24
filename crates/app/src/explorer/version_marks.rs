// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Git and Subversion say of the items shown, for the marks after their names (#271).
//!
//! - Read on a background thread once the listing is complete ([`arke_core::vcs`]), for the folder
//!   shown and the folders expanded in it, and again when one of them changes, when version control
//!   writes its records (a commit, a file added), and when the window is come back to: something
//!   deeper may have changed, which the folder's own watch doesn't tell.
//! - A folder in no working copy is looked at once and left alone.
//! - Records that can't be read for a moment (another program holds them) take nothing away: what
//!   was shown stays until the next read, for one of the reasons above.
//! - The next read waits as long as the last one took, so a huge repository keeps no more than
//!   half a processor busy while it is built in; and the thread that reads lets others go first.
//! - Only places on this PC's file system, and on a network only where thumbnails are read too.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::Entry;
use arke_core::fs::{Fs, WatchEvent};
use arke_core::vcs::{Compared, Scanner, Unread, VcsStatus};
use gpui::{Context, Task};
use parking_lot::Mutex;

use super::{Explorer, spawn_thread};

/// Shortest time between two reads of the same folder while it keeps changing.
const REREAD_GAP: Duration = Duration::from_millis(500);

/// The marks of the items shown, by row name.
pub(super) type Statuses = Arc<HashMap<Arc<str>, VcsStatus>>;

/// What was listed when the marks were read: the folder's version and that of what is expanded.
type Version = (u64, u64);

/// This tab's marks.
#[derive(Default)]
pub(crate) struct VersionMarks {
    /// The folder they are of.
    dir: Option<PathBuf>,
    /// The listing last read, or being read.
    version: Option<Version>,
    /// A read is running; set to end it.
    reading: Option<Arc<AtomicBool>>,
    statuses: Statuses,
    /// Changes with `statuses` ([`Explorer::states_stamp`]).
    revision: u64,
    /// The next read waits for this.
    wait: Option<Task<()>>,
    /// When the last read ended, and how long it took.
    last: Option<(Instant, Duration)>,
    /// Long enough ago for the next one.
    rested: bool,
    /// Version control's records of the folder shown, while it is in a working copy.
    records: Option<Records>,
    /// [`Self::records`] are of the folder shown, not of the one shown before.
    records_known: bool,
    /// The last read couldn't read some of the records.
    unread: bool,
    compared: Arc<Mutex<Compared>>,
}

/// The records' folder and its watch.
struct Records {
    folder: PathBuf,
    /// `None` when it couldn't be watched.
    watch: Option<Box<dyn Send>>,
    /// Hears of the changes.
    _heard: Task<()>,
}

impl Drop for Records {
    fn drop(&mut self) {
        // Closing a watch waits for its thread.
        if let Some(watch) = self.watch.take() {
            spawn_thread("version-marks-unwatch", move || drop(watch));
        }
    }
}

/// What a read found.
struct Found {
    statuses: HashMap<Arc<str>, VcsStatus>,
    /// The records of the folder shown; `None` when it is in no working copy.
    records: Result<Option<PathBuf>, Unread>,
    /// Some folder's records couldn't be read: it has the marks it had.
    unread: bool,
    /// The watch of [`Self::records`], when it wasn't watched yet.
    watch: Option<Watched>,
    took: Duration,
}

/// A watch just set up.
struct Watched {
    /// `None` when that failed.
    watch: Option<Box<dyn Send>>,
    /// Told of each change.
    changed: flume::Receiver<()>,
}

/// One folder to read: the row its items are below (`None`: the folder shown), and its listing.
struct Listing {
    row: Option<Arc<str>>,
    dir: PathBuf,
    entries: Arc<Vec<Entry>>,
}

impl VersionMarks {
    /// The marks, to look up while drawing rows.
    pub(super) fn snapshot(&self) -> Statuses {
        Arc::clone(&self.statuses)
    }

    /// Counts the changes of the marks.
    pub(super) const fn revision(&self) -> u64 {
        self.revision
    }

    /// The mark of the row `name`.
    pub(crate) fn of(&self, name: &str) -> Option<VcsStatus> {
        self.statuses.get(name).copied()
    }

    /// Ends a read that is running: its folder isn't shown any more.
    fn give_up(&mut self) {
        if let Some(reading) = self.reading.take() {
            reading.store(true, Ordering::Relaxed);
        }
    }

    /// Whether version control's records of the folder shown are known.
    #[cfg(test)]
    pub(crate) fn in_working_copy(&self) -> bool {
        self.records.is_some()
    }

    /// Whether the last read couldn't read some of the records.
    #[cfg(test)]
    pub(crate) const fn unread(&self) -> bool {
        self.unread
    }

    /// Whether the folder shown is in a Git or Subversion working copy; `None` until it was
    /// looked at.
    pub(super) const fn is_working_copy(&self) -> Option<bool> {
        if self.last.is_none() {
            return None;
        }
        Some(self.records.is_some())
    }
}

impl Drop for VersionMarks {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Whether a change in the records' folder may change what is told of a file. Locks come and go
/// with every command, and what they are renamed to follows.
fn tells(event: &WatchEvent) -> bool {
    match event {
        WatchEvent::Changed(paths) => paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    [
                        "index",
                        "HEAD",
                        "ORIG_HEAD",
                        "MERGE_HEAD",
                        "packed-refs",
                        "wc.db",
                    ]
                    .iter()
                    .any(|known| name.eq_ignore_ascii_case(known))
                })
        }),
        WatchEvent::Rescan | WatchEvent::Partial => true,
    }
}

/// Reads the marks of `listings`; the first is the folder shown. `before`: the marks they have.
/// `watched`: the records watched already.
fn read(
    fs: &dyn Fs,
    listings: &[Listing],
    before: &HashMap<Arc<str>, VcsStatus>,
    watched: Option<&PathBuf>,
    compared: &Mutex<Compared>,
    given_up: &AtomicBool,
) -> Found {
    let started = Instant::now();
    let stale = || given_up.load(Ordering::Relaxed);
    let mut statuses = HashMap::new();
    let mut records = Ok(None);
    let mut unread = false;
    let mut compared = compared.lock();
    let mut scanner = Scanner::new(fs, &mut compared, &stale);
    for listing in listings {
        let scan = match scanner.scan(&listing.dir, &listing.entries) {
            Ok(Some(scan)) => scan,
            // In no working copy: neither is what is below it, or it has records of its own that
            // are read when it is opened.
            Ok(None) if listing.row.is_none() => break,
            Ok(None) => continue,
            Err(err) => {
                unread = true;
                if listing.row.is_none() {
                    records = Err(err);
                }
                let of_these = before
                    .iter()
                    .filter(|(row, _)| arke_core::tree::parent(row) == listing.row.as_deref());
                statuses.extend(of_these.map(|(row, status)| (Arc::clone(row), *status)));
                continue;
            }
        };
        if listing.row.is_none() {
            records = Ok(Some(scan.records));
        }
        statuses.extend(scan.items.into_iter().map(|(name, status)| {
            let row = match &listing.row {
                Some(row) => arke_core::tree::join(Some(row), &name),
                None => name,
            };
            (row, status)
        }));
    }
    drop(scanner);
    drop(compared);
    let watch = records
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .filter(|folder| watched != Some(*folder))
        .map(|folder| {
            let (changed_tx, changed_rx) = flume::bounded(1);
            let watch = fs.watch(
                folder,
                Box::new(move |event| {
                    if tells(&event) {
                        // One waiting to be heard says as much as ten.
                        let _ = changed_tx.try_send(());
                    }
                }),
            );
            if let Err(err) = &watch {
                log::info!("version control's records not watched: {err}");
            }
            Watched {
                watch: watch.ok(),
                changed: changed_rx,
            }
        });
    Found {
        statuses,
        records,
        unread,
        watch,
        took: started.elapsed(),
    }
}

impl Explorer {
    /// Before each render: reads the marks when the folder is new or changed.
    pub(super) fn sync_version_marks(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .model
            .as_ref()
            .filter(|_| self.display.status_marks && !self.off_disk());
        let Some(model) = shown else {
            if self.version_marks.dir.is_some() {
                self.version_marks = VersionMarks::default();
            }
            return;
        };
        if self.version_marks.dir.as_deref() != Some(model.path.as_path()) {
            let marks = &mut self.version_marks;
            marks.give_up();
            marks.statuses = Statuses::default();
            marks.revision += 1;
            marks.version = None;
            marks.last = None;
            marks.wait = None;
            marks.records_known = false;
            marks.unread = false;
            marks.dir = Some(model.path.clone());
        }
        let version = (model.version, self.tree_revision());
        let marks = &self.version_marks;
        if !model.complete || marks.reading.is_some() || marks.version == Some(version) {
            return;
        }
        // In no working copy the last time: only one made in the folder itself changes that here.
        if marks.version.is_some()
            && marks.records.is_none()
            && !marks.unread
            && !model
                .entries
                .iter()
                .any(|entry| matches!(&*entry.name, ".git" | ".svn"))
        {
            self.version_marks.version = Some(version);
            return;
        }
        if !self.media.update(cx, |m, _| m.media_allowed(&model.path)) {
            return;
        }
        if let Some((ended, took)) = marks.last.filter(|_| !marks.rested) {
            let left = REREAD_GAP.max(took).saturating_sub(ended.elapsed());
            if !left.is_zero() {
                if marks.wait.is_none() {
                    self.version_marks.wait = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(left).await;
                        let _ = this.update(cx, |this, cx| {
                            this.version_marks.wait = None;
                            this.version_marks.rested = true;
                            cx.notify();
                        });
                    }));
                }
                return;
            }
        }
        let shown = Listing {
            row: None,
            dir: model.path.clone(),
            entries: Arc::clone(&model.entries),
        };
        let expanded = self
            .expanded_listings()
            .filter(|(_, model)| model.complete)
            .map(|(row, model)| Listing {
                row: Some(Arc::clone(row)),
                dir: model.path.clone(),
                entries: Arc::clone(&model.entries),
            });
        let listings: Vec<Listing> = std::iter::once(shown).chain(expanded).collect();
        let marks = &mut self.version_marks;
        let given_up = Arc::new(AtomicBool::new(false));
        marks.reading = Some(Arc::clone(&given_up));
        marks.version = Some(version);
        let watched = marks.records.as_ref().map(|records| records.folder.clone());
        let before = Arc::clone(&marks.statuses);
        let compared = Arc::clone(&marks.compared);
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded(1);
        let ended = Arc::clone(&given_up);
        spawn_thread("version-marks", move || {
            // Not in tests, which wait for the marks.
            #[cfg(not(test))]
            crate::platform::sys::lower_io_priority();
            let watched = watched.as_ref();
            let found = read(&*fs, &listings, &before, watched, &compared, &given_up);
            let _ = tx.send(found);
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Another folder is shown by now, or the marks were turned off.
                if !ended.load(Ordering::Relaxed) {
                    this.version_marks_read(found, cx);
                }
            });
        })
        .detach();
    }

    fn version_marks_read(&mut self, found: Found, cx: &mut Context<Self>) {
        let listed = self
            .model
            .as_ref()
            .map(|model| (model.version, self.tree_revision()));
        let marks = &mut self.version_marks;
        let was_working_copy = marks.is_working_copy();
        marks.reading = None;
        marks.last = Some((Instant::now(), found.took));
        marks.rested = false;
        marks.unread = found.unread;
        let changed = *marks.statuses != found.statuses;
        if changed {
            marks.statuses = Arc::new(found.statuses);
            marks.revision += 1;
        }
        let known = found.records.is_ok();
        match (found.records, found.watch) {
            // What is known of the folder still holds; of another one it says nothing here.
            (Err(Unread), _) if marks.records_known => {}
            (Err(Unread) | Ok(None), _) => marks.records = None,
            (Ok(Some(folder)), Some(Watched { watch, changed })) => {
                let heard = cx.spawn(async move |this, cx| {
                    while changed.recv_async().await.is_ok() {
                        let read = this.update(cx, Self::reread_version_marks);
                        if read.is_err() {
                            break;
                        }
                    }
                });
                marks.records = Some(Records {
                    folder,
                    watch,
                    _heard: heard,
                });
            }
            (Ok(Some(_)), None) => {}
        }
        marks.records_known |= known;
        // The listing, or the records, may have changed again while reading.
        if changed || marks.is_working_copy() != was_working_copy || marks.version != listed {
            cx.notify();
        }
    }

    /// Something in the working copy may have changed that no listing tells: the marks are read
    /// again, if the folder is in one, or that couldn't be told.
    pub(super) fn reread_version_marks(&mut self, cx: &mut Context<Self>) {
        if self.version_marks.records.is_some() || self.version_marks.unread {
            self.version_marks.version = None;
            cx.notify();
        }
    }
}

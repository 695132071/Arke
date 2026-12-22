// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the mouse rests on (#865): the item's whole name, its type and what one would open
//! Properties for (a program's version, a picture's size in pixels, a video's length), then its
//! size and date, at the right end of the status row (`status_chip.rs`). There, not in a card
//! beside the pointer, so it never covers a file.
//!
//! - After the time Windows takes for a resting pointer, so moving across the list says nothing.
//! - What the list knows shows at once; what has to be read from the file follows, read on a
//!   thread of its own, one file at a time. Files that aren't on this PC (a cloud file, a server's
//!   or a phone's) aren't read for it.
//! - An item that is the whole selection already has its size and dates in the row: only the rest
//!   is added.
//! - Screen readers don't hear it: it follows the mouse alone, and the preview pane and Properties
//!   say the same of the item the keyboard is on.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::filetype::can_read_version;
use arke_core::format::{format_size, type_label};
use arke_core::site::off_disk;
use gpui::{Context, MouseMoveEvent, Task};
use rust_i18n::t;

use super::Explorer;
use super::sizes::FolderSize;
use crate::shell::Shell;

/// The item under the resting mouse, if any.
#[derive(Default)]
pub(super) struct HoverInfo {
    item: Option<Hovered>,
    /// A file is being read for it: the next one waits its turn.
    reading: bool,
}

struct Hovered {
    ix: usize,
    entry: Entry,
    path: PathBuf,
    /// The mouse has rested on it: it shows.
    rested: bool,
    /// What was read from the file, once it was.
    read: Option<Vec<String>>,
    _rest: Task<()>,
}

impl Explorer {
    /// The mouse moved over item `ix`. A button down or a drag isn't a resting mouse.
    pub(super) fn hover_info_moved(
        &mut self,
        ix: usize,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.display.status_chip
            || event.pressed_button.is_some()
            || cx.has_active_drag()
            || crate::platform::sys::pointer_is_touch_or_pen()
        {
            self.end_hover_info(cx);
            return;
        }
        let Some(entry) = self.entry_at(ix) else {
            return;
        };
        if let Some(item) = &self.hover_info.item
            && item.ix == ix
            && item.entry.name == entry.name
            && item.entry.modified == entry.modified
            && item.entry.size == entry.size
        {
            return;
        }
        let Some((path, _)) = self.path_at(ix) else {
            return;
        };
        // Along a list the row goes from one item to the next without going empty between them.
        let was_shown = self.hover_info.item.as_ref().is_some_and(|i| i.rested);
        let wait = crate::platform::sys::mouse_hover_time();
        self.hover_info.item = Some(Hovered {
            ix,
            entry,
            path,
            rested: false,
            read: None,
            _rest: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(item) = this.hover_info.item.as_mut() {
                        item.rested = true;
                        this.read_hovered(cx);
                        cx.notify();
                    }
                });
            }),
        });
        if was_shown {
            cx.notify();
        }
    }

    /// The mouse left item `ix`.
    pub(super) fn hover_info_left(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.hover_info.item.as_ref().is_some_and(|i| i.ix == ix) {
            self.end_hover_info(cx);
        }
    }

    fn end_hover_info(&mut self, cx: &mut Context<Self>) {
        if self.hover_info.item.take().is_some_and(|i| i.rested) {
            cx.notify();
        }
    }

    /// Reads what the file under the mouse says of itself, unless another is still being read: this
    /// one is then read after it, if the mouse is still there.
    fn read_hovered(&mut self, cx: &mut Context<Self>) {
        if self.hover_info.reading {
            return;
        }
        let Some(item) = self.hover_info.item.as_ref().filter(|i| i.rested) else {
            return;
        };
        if item.read.is_some() || !has_more(&item.entry) || off_disk(&item.path) {
            return;
        }
        self.hover_info.reading = true;
        let (entry, path) = (item.entry.clone(), item.path.clone());
        let (fs, shell) = (
            Arc::clone(&self.services.fs),
            Arc::clone(&self.services.shell),
        );
        let (tx, rx) = flume::bounded(1);
        super::spawn_thread("hover-info", move || {
            let read = read_more(fs.as_ref(), shell.as_ref(), &path, &entry);
            let _ = tx.send((path, read));
        });
        cx.spawn(async move |this, cx| {
            let done = rx.recv_async().await;
            let _ = this.update(cx, |this, cx| {
                this.hover_info.reading = false;
                let Ok((path, read)) = done else { return };
                match this.hover_info.item.as_mut() {
                    Some(item) if item.path == path => {
                        item.read = Some(read);
                        cx.notify();
                    }
                    _ => this.read_hovered(cx),
                }
            });
        })
        .detach();
    }

    /// The row's text for the item under the resting mouse.
    pub(crate) fn hover_info_text(&self) -> Option<String> {
        let item = self.hover_info.item.as_ref().filter(|i| i.rested)?;
        let entry = &item.entry;
        // The list may have changed under a mouse that didn't move.
        if self.path_at(item.ix)?.0 != item.path {
            return None;
        }
        let name = arke_core::path::shown_name(&item.path);
        let mut parts = vec![name, type_label(entry)];
        parts.extend(item.read.iter().flatten().cloned());
        let alone =
            !self.search.mode && self.selection.len() == 1 && self.selection.contains(&entry.name);
        if !alone {
            if !entry.is_dir_like() {
                parts.push(format_size(entry.size));
            } else if !self.search.mode
                && let FolderSize::Known { bytes, .. } = self.folder_size(&entry.name)
            {
                parts.push(format_size(bytes));
            }
            if entry.modified.is_some() {
                let date = self.date_text(entry.modified, crate::prefs::full_dates());
                parts.push(t!("sel.modified", date = date.to_string()).into_owned());
            }
        }
        Some(parts.join(" · "))
    }

    /// Item `ix` of the list or of the search results.
    fn entry_at(&self, ix: usize) -> Option<Entry> {
        if self.search.mode {
            return self.search_hit(Some(ix)).map(|hit| hit.entry.clone());
        }
        self.view()?.get(ix).cloned()
    }
}

/// Whether the file says more of itself than the list knows.
fn has_more(entry: &Entry) -> bool {
    can_read_version(entry) || super::reads::is_readable(entry)
}

/// What the file says of itself: a program's description and version, a picture's or video's size
/// in pixels, a video's or song's length and bitrate.
fn read_more(
    fs: &dyn arke_core::Fs,
    shell: &dyn Shell,
    path: &std::path::Path,
    entry: &Entry,
) -> Vec<String> {
    if can_read_version(entry) {
        let program = shell.program_version(path).unwrap_or_default();
        return [program.description, program.version]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect();
    }
    super::reads::read_one(fs, shell, path, entry).texts()
}

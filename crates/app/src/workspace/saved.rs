// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Dual pane extras and saved workspaces, the parts of `Workspace` that look at more than one
//! pane or tab at a time:
//!
//! - **Synchronized browsing** (Ctrl+Shift+S): going into a subfolder or up in the active pane
//!   repeats the same relative move in the other pane, when that folder exists there.
//! - **Compare folders** (Ctrl+Shift+D): marks items that only one side has or that differ in size
//!   or modified time (`arke_core::compare`, run off the UI thread). Stops when either pane goes
//!   to another folder; refreshes when a listing changes.
//! - **Saved workspaces**: the open tabs, with their splits, folders and the folders expanded in
//!   their lists, saved under a name (`saved_workspaces.rs`). Opening one replaces the open tabs,
//!   which stay in the workspace they were in or, in none, are kept as the unsaved ones. A
//!   workspace keeps up with its window while that is on for it (#1064), else it is changed only
//!   when asked ("Update with current tabs", #445).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use arke_core::path::{PathMove, apply_move, path_move};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, Focusable, SharedString, Subscription, Task,
    Window, div, prelude::*,
};
use rust_i18n::t;

use super::Workspace;
use super::icon_picker::{IconPicker, IconPickerEvent};
use super::sides::Spot;
use super::tabs::ClosedTab;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore, Workspaces, clean_name, same_name};
use crate::settings::{Session, SessionTab, SessionWindow, SettingsStore};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// This window's saved workspaces: the Workspaces panel while it is open, and the saved workspace
/// its tabs came from. Only this module changes it; the session code reads what the window shows
/// with [`Saved::shown`] and puts it back with [`Saved::restore_shown`].
pub(super) struct Saved {
    /// The Workspaces panel, while it is open.
    panel: Option<(Entity<WorkspacesPanel>, Subscription)>,
    /// The panel closed without a choice, fading out (it draws itself leaving).
    closing: Option<crate::motion::Leaving<Entity<WorkspacesPanel>>>,
    /// "Change icon…" of a workspace, while it is open, and closed without a choice.
    picker: Option<(Entity<IconPicker>, Subscription)>,
    picker_closing: Option<crate::motion::Leaving<Entity<IconPicker>>>,
    /// The saved workspace this window was opened from or saved as last (#269).
    shown: Option<ShownWorkspace>,
    /// The last session brought `shown` back, without the folders expanded in its lists: they
    /// come from the saved workspace once it is read, and until then it isn't written over.
    expand: bool,
    /// The workspace to go to once the saved ones are read ("Open first when Arke starts").
    first: Option<First>,
    /// The tabs of the workspaces this window left, for where Back and Forward went in each. In
    /// memory only: what must not be lost is in the workspace.
    away: Vec<Away>,
}

/// The workspace opened first when Arke starts.
struct First {
    name: String,
    /// The window has the tabs of the last session, not one Arke opened to start with.
    replaces_session: bool,
    /// The pinned tabs of the last session, which the window doesn't have.
    pinned: Option<Session>,
}

/// The tabs of a workspace a window left.
struct Away {
    /// `None`: they were in none.
    name: Option<String>,
    tabs: Vec<ClosedTab>,
}

/// What became of the tabs a window leaves for others.
enum Left {
    /// The workspace of this name has them, or with `None` the unsaved ones do.
    Kept(Option<String>),
    /// Nothing keeps them: they close, and Ctrl+Shift+T brings them back.
    Closed,
    /// Arke opened them itself on its way to the workspace it opens first.
    Start,
}

impl Saved {
    /// No panel open and no saved workspace shown. The window follows the saved workspaces itself
    /// (`redraw::Stores::WORKSPACES`).
    pub(super) const fn new() -> Self {
        Self {
            panel: None,
            closing: None,
            picker: None,
            picker_closing: None,
            shown: None,
            expand: false,
            first: None,
            away: Vec::new(),
        }
    }

    /// The saved workspace this window shows, if any.
    pub(super) const fn shown(&self) -> Option<&ShownWorkspace> {
        self.shown.as_ref()
    }

    /// The window shows `shown` again, as the last session left it.
    pub(super) fn restore_shown(&mut self, shown: ShownWorkspace) {
        self.shown = Some(shown);
        self.expand = true;
    }

    /// The workspace `from` is called `to` now.
    fn renamed(&mut self, from: &str, to: &str) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.is(from)) {
            to.clone_into(&mut shown.name);
        }
        for away in &mut self.away {
            if away.name.as_deref().is_some_and(|n| same_name(n, from)) {
                away.name = Some(to.to_owned());
            }
        }
    }

    /// The tabs of `name` as this window left them, if it did.
    fn take_away(&mut self, name: Option<&str>) -> Vec<ClosedTab> {
        let ix = self.away.iter().position(|a| a.name.as_deref() == name);
        ix.map_or_else(Vec::new, |ix| self.away.swap_remove(ix).tabs)
    }

    /// The dialog of a workspace's icons to draw, as [`Self::panel`].
    pub(super) fn icon_picker(&self) -> Option<Entity<IconPicker>> {
        self.picker.as_ref().map_or_else(
            || {
                self.picker_closing
                    .as_ref()
                    .map(|ghost| ghost.value.clone())
            },
            |(picker, _)| Some(picker.clone()),
        )
    }

    /// The Workspaces panel to draw: the open one, or one closed without a choice fading out.
    pub(super) fn panel(&self) -> Option<Entity<WorkspacesPanel>> {
        self.panel.as_ref().map_or_else(
            || self.closing.as_ref().map(|ghost| ghost.value.clone()),
            |(panel, _)| Some(panel.clone()),
        )
    }
}

/// A running folder comparison of the two panes shown.
#[derive(Default)]
pub(super) struct CompareState {
    /// The panes compared, left and right, once the comparison ran.
    views: Option<[gpui::WeakEntity<Explorer>; 2]>,
    /// Listing (generation, version) of each pane the current marks belong to; when either
    /// changes (a refresh, a file copied over) the comparison runs again.
    seen: Option<[(u64, u64); 2]>,
    _task: Option<Task<()>>,
}

impl CompareState {
    /// The comparison is over: the panes lose their marks.
    pub(super) fn end(self, cx: &mut App) {
        for view in self.views.iter().flatten() {
            let _ = view.update(cx, |e, cx| e.set_compare(None, cx));
        }
    }

    /// Whether the marks are for these two panes, or for none yet.
    fn is_for(&self, now: &[Entity<Explorer>; 2]) -> bool {
        self.views.as_ref().is_none_or(|views| {
            views
                .iter()
                .zip(now)
                .all(|(then, now)| then.entity_id() == now.entity_id())
        })
    }
}

impl Workspace {
    // --- Synchronized browsing ---

    /// Turns synchronized browsing on or off. Not in a pinned tab: its panes keep their folders,
    /// so there would be nothing to repeat.
    pub(super) fn toggle_sync(&mut self, cx: &mut Context<Self>) {
        if !self.pair_syncable() {
            return;
        }
        let Some(pair) = self.pair_mut() else {
            return;
        };
        pair.synced = !pair.synced;
        // Start from where both panes are now.
        for spot in self.shown().spots() {
            let pane = &mut self.tabs[spot.tab].panes[spot.pane];
            pane.last = pane.view.read(cx).current_path().map(Path::to_path_buf);
        }
        cx.notify();
    }

    /// A pane finished opening `path`. Ends a comparison, and with synchronized browsing repeats
    /// the move in the other pane (only for moves the user made in the active pane, so the
    /// repeated move doesn't bounce back).
    pub(super) fn pane_navigated(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        let Some(pane) = tab.panes.get_mut(pane_ix) else {
            return;
        };
        // The mark of "Open folders in Arke" (#285) holds only while this side stays on its folder.
        if pane
            .early
            .as_ref()
            .is_some_and(|(early, _)| !crate::explorer::same_folder(early, path))
        {
            pane.early = None;
        }
        let old = pane.last.replace(path.to_path_buf());
        if old.as_deref() == Some(path) {
            // A refresh: the comparison picks the new listing up by itself.
            return;
        }
        let in_use = pane_ix == tab.active_pane;
        let spot = Spot {
            tab: tab_ix,
            pane: pane_ix,
        };
        let Some(beside) = self.beside(spot) else {
            return;
        };
        let pinned = [spot, beside].iter().any(|s| self.tabs[s.tab].pinned);
        // Of two sides, the one in use is the active tab's.
        let in_use = in_use && (beside.tab == tab_ix || tab_ix == self.active);
        let Some(pair) = self.pair_of(spot) else {
            return;
        };
        let synced = pair.synced;
        if let Some(compare) = pair.compare.take() {
            compare.end(cx);
            cx.notify();
        }
        if !synced || pinned || !in_use {
            return;
        }
        let Some(step) = old.and_then(|old| path_move(&old, path)) else {
            return;
        };
        let other = self.view_at(beside).clone();
        let Some(base) = other.read(cx).current_path().map(Path::to_path_buf) else {
            return;
        };
        // A parent always exists; a subfolder of the same name may not, which is looked up off
        // the UI thread (it may be a slow network folder).
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded(1);
        let from = base.clone();
        crate::explorer::spawn_thread("sync-browse", move || {
            let target = match &step {
                PathMove::Down(names) => find_subfolder(fs.as_ref(), &from, names),
                PathMove::Up(_) => apply_move(&from, &step),
            };
            let _ = tx.send(target);
        });
        cx.spawn(async move |_, cx| {
            let Ok(Some(target)) = rx.recv_async().await else {
                return;
            };
            other.update(cx, |e, cx| {
                // Skip it if that pane went somewhere else in the meantime.
                if e.current_path() == Some(base.as_path()) {
                    e.navigate(target, NavKind::New, cx);
                }
            });
        })
        .detach();
    }

    // --- Compare folders ---

    pub(super) fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.pair_mut() else {
            return;
        };
        match pair.compare.take() {
            Some(compare) => compare.end(cx),
            None => pair.compare = Some(CompareState::default()),
        }
        cx.notify();
    }

    pub(super) fn select_differences(&self, cx: &mut Context<Self>) {
        if self.pair().is_none_or(|pair| pair.compare.is_none()) {
            return;
        }
        for spot in self.shown().spots() {
            self.view_at(spot).update(cx, Explorer::select_compared);
        }
    }

    /// Before paint: (re)runs the comparison of the two panes shown once both listings are
    /// complete and whenever either changes. The work happens on a background thread. Another
    /// tab shown on one of the window's sides ends it, as another folder does.
    pub(super) fn refresh_compare(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown();
        let (Some(left), Some(right)) = (shown.get(0), shown.get(1)) else {
            return;
        };
        let views = [left, right].map(|spot| self.view_at(spot).clone());
        let Some(pair) = self.pair_mut() else {
            return;
        };
        let Some(compare) = &pair.compare else {
            return;
        };
        if !compare.is_for(&views) {
            if let Some(compare) = pair.compare.take() {
                compare.end(cx);
                cx.notify();
            }
            return;
        }
        let seen = compare.seen;
        let listing = |ix: usize| {
            views[ix]
                .read(cx)
                .model
                .as_ref()
                .filter(|m| m.complete)
                .map(|m| ((m.generation, m.version), Arc::clone(&m.entries)))
        };
        let (Some((left_key, left)), Some((right_key, right))) = (listing(0), listing(1)) else {
            return;
        };
        let key = [left_key, right_key];
        if seen == Some(key) {
            return;
        }
        let marked = [views[0].downgrade(), views[1].downgrade()];
        let work = cx
            .background_executor()
            .spawn(async move { arke_core::compare::compare(&left, &right) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                // Still comparing the same listings?
                let [left, right] = views;
                let current = this
                    .locate(&left)
                    .and_then(|(tab, pane)| this.pair_of(Spot { tab, pane }))
                    .and_then(|pair| pair.compare.as_ref())
                    .is_some_and(|c| c.seen == Some(key));
                if !current {
                    return;
                }
                left.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.left)), cx));
                right.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.right)), cx));
            });
        });
        if let Some(pair) = self.pair_mut() {
            pair.compare = Some(CompareState {
                views: Some(marked),
                seen: Some(key),
                _task: Some(task),
            });
        }
    }

    // --- Saved workspaces ---

    /// Opens the Workspaces panel: save the open tabs (under a name made from them), open, update,
    /// rename or delete saved ones.
    pub(crate) fn open_workspaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saved.panel.is_some() {
            return;
        }
        let snapshot = self.workspace_snapshot(cx);
        let base = self.name_from_tabs(snapshot.tabs.len(), cx);
        let panel = cx.new(|cx| WorkspacesPanel::new(snapshot, &base, window, cx));
        let events = cx.subscribe_in(&panel, window, |this, panel, event, window, cx| {
            if let PanelEvent::Renamed { from, to } = event {
                // The panel stays open; the name shown beside the tabs follows.
                this.workspace_renamed(from, to, cx);
                return;
            }
            this.saved.panel = None;
            match event {
                PanelEvent::Open(name) => this.open_saved_workspace(name, window, cx),
                PanelEvent::Saved(name) => {
                    this.show_as(name.clone());
                    Self::only_window_showing(name, true, cx);
                }
                PanelEvent::Update(name) => this.update_workspace(name, cx),
                PanelEvent::Delete(name) => this.delete_workspace(name, cx),
                PanelEvent::Closed => {
                    crate::motion::Leaving::start(
                        this,
                        panel.clone(),
                        |this| &mut this.saved.closing,
                        cx,
                    );
                }
                PanelEvent::Renamed { .. } => {}
            }
            this.focus_active(window, cx);
            cx.notify();
        });
        self.saved.panel = Some((panel, events));
        cx.notify();
    }

    /// "Rename…" of the workspace `name`: the Workspaces panel, its row a box with the name.
    pub(super) fn rename_workspace(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_workspaces(window, cx);
        if let Some((panel, _)) = &self.saved.panel {
            panel.update(cx, |panel, cx| panel.start_rename(name, window, cx));
        }
    }

    /// "Change icon…" of the workspace `name`: the glyphs there are, or a file.
    pub(super) fn pick_workspace_icon(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saved.picker.is_some() {
            return;
        }
        let now = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(&name)
            .and_then(|saved| saved.icon.clone());
        let picker = cx.new(|cx| IconPicker::new(name.clone(), now, window, cx));
        let events = cx.subscribe_in(&picker, window, move |this, picker, event, window, cx| {
            this.saved.picker = None;
            match event {
                IconPickerEvent::Pick(icon) => this.set_workspace_icon(&name, icon.clone(), cx),
                IconPickerEvent::File => this.choose_workspace_icon(name.clone(), window, cx),
                IconPickerEvent::Closed => crate::motion::Leaving::start(
                    this,
                    picker.clone(),
                    |this| &mut this.saved.picker_closing,
                    cx,
                ),
            }
            this.focus_active(window, cx);
            cx.notify();
        });
        self.saved.picker = Some((picker, events));
        cx.notify();
    }

    /// The icon of the workspace `name` from a file chosen in Windows' dialog.
    fn choose_workspace_icon(&self, name: String, window: &Window, cx: &mut Context<Self>) {
        let request = crate::shell::PickRequest {
            folders: false,
            title: t!("sidebar.icon_pick_title").into_owned(),
            filter_name: t!("sidebar.icon_filter").into_owned(),
            patterns: crate::media::chosen::PATTERNS.to_owned(),
            folder: None,
        };
        let shell = &self.services.shell;
        crate::pick_file::pick_file(shell, request, window, cx, move |this, file, cx| {
            this.icon_from_file(&name, file, cx);
        });
    }

    /// The workspace `from` is called `to` now: every window that shows it or left it says so, and
    /// it stays the one opened first.
    fn workspace_renamed(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let was_first = is_start_workspace(from, cx);
        self.saved.renamed(from, to);
        let names = (from.to_owned(), to.to_owned());
        in_other_windows(cx, move |ws| ws.saved.renamed(&names.0, &names.1));
        if was_first {
            Self::set_start_workspace(Some(to.to_owned()), cx);
        }
        cx.notify();
    }

    /// The name a new workspace is offered under (#829): the title of the first tab that isn't
    /// pinned (pinned tabs are often the same ones, so they don't tell one apart), and how many
    /// tabs come with it, as in "Downloads + 2". `count` is the number of tabs saved. "Workspace"
    /// when no tab has a title.
    fn name_from_tabs(&self, count: usize, cx: &App) -> String {
        let tab = self
            .tabs
            .iter()
            .find(|t| !t.pinned)
            .or_else(|| self.tabs.first());
        let title = tab.map(|tab| {
            let view = tab.view();
            tab.name
                .clone()
                .filter(|_| tab.pinned)
                .or_else(|| self.page_title(view.entity_id()).map(|(title, _)| title))
                .unwrap_or_else(|| view.read(cx).folder_title().to_string())
        });
        match title.as_deref().map(clean_name).filter(|t| !t.is_empty()) {
            Some(title) if count > 1 => t!(
                "workspaces.name_more",
                name = title,
                count = arke_core::format::format_count(count - 1)
            )
            .into_owned(),
            Some(title) => title,
            None => t!("workspaces.default_name").into_owned(),
        }
    }

    /// Opens the saved workspace `name`: its tabs replace the open ones, which stay in the
    /// workspace they were in, or are kept as the unsaved tabs. One that keeps up with its window
    /// is open in one window only: asked for again, that window comes forward.
    pub(crate) fn open_saved_workspace(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved: Option<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .cloned();
        let Some(saved) = saved.filter(|w| !w.tabs.is_empty()) else {
            return;
        };
        if saved.auto {
            if self.shown_workspace_name(cx).as_ref() == Some(&saved.name) {
                self.focus_active(window, cx);
                return;
            }
            if let Some(other) = window_showing(&saved.name, Some(window.window_handle()), cx) {
                come_forward(other, cx);
                return;
            }
        }
        let left = self.leave_tabs(cx);
        self.switch_tabs(left, &saved.session(), window, cx);
    }

    /// Opens the kept tabs that are in no workspace: they are this window's again, no longer kept.
    pub(crate) fn open_unsaved_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kept = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(Workspaces::take_unsaved, cx));
        if let Some(kept) = kept {
            let left = self.leave_tabs(cx);
            self.switch_tabs(left, &kept, window, cx);
            // They leave one file for the other, the last session's, which is written first: one
            // of the two has them whatever stops Arke in between.
            self.save_session_if_changed(window, cx);
            let session = SettingsStore::global(cx).read(cx).state.clone();
            WorkspaceStore::global(cx).update(cx, |store, _| {
                store.write_after(move || session.save_blocking());
            });
        }
    }

    /// Replaces the window's tabs with those of `to`, and has it show `to`'s workspace. What
    /// became of the ones it had is `left` ([`Self::leave_tabs`]).
    fn switch_tabs(
        &mut self,
        left: Left,
        to: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let replaced: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let name = to.workspace.as_ref().map(|w| w.name.as_str());
        let mut back = self.saved.take_away(name);
        let ids = self.restore_tabs(to, false, window, cx);
        // Behind the ones they replace, which come back in the places they had; the pinned ones
        // among those kept the new ones from their order.
        let front = self.tabs.get(self.active).map(|t| t.id);
        let order = |t: &super::Tab| ids.iter().position(|id| *id == Some(t.id));
        self.tabs.sort_by_key(order);
        self.active = (self.tabs.iter().position(|t| Some(t.id) == front)).unwrap_or(0);
        // Closed before the new ones' pages open: Settings and the Recycle Bin are open once.
        match left {
            Left::Kept(name) => {
                let tabs = self.put_away(&replaced, cx);
                self.saved.away.retain(|a| a.name != name);
                self.saved.away.push(Away { name, tabs });
            }
            Left::Closed => self.close_replaced(&replaced, cx),
            Left::Start => drop(self.put_away(&replaced, cx)),
        }
        // Back and Forward go where they did when this window left these tabs.
        let mut with_steps = Vec::new();
        for (saved, id) in to.tabs.iter().zip(&ids) {
            let Some(ix) = id.and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                continue;
            };
            if let Some(panes) = ClosedTab::take_panes(&mut back, saved) {
                self.restore_panes(ix, panes, true, window, cx);
                self.activate_pane(ix, saved.active_pane, window, cx);
                with_steps.extend(*id);
            }
        }
        self.restore_pages(to, &ids, window, cx);
        self.saved.shown = None;
        self.restore_shown_workspace(to.workspace.as_ref(), &ids, None);
        self.saved.expand = false;
        self.restore_sides(to.split.as_ref(), &ids, cx);
        self.sort_tabs();
        let active = ids.get(to.active).copied().flatten();
        let active = active.or_else(|| ids.iter().copied().flatten().next());
        self.active = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == active)
            .unwrap_or(0);
        self.note_kept_histories(&with_steps, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The window is about to show other tabs: the ones it has go into the workspace it shows, or
    /// in none become the unsaved ones. A workspace that doesn't keep up stays as it was saved;
    /// only the tabs pinned since are kept, as unsaved ones.
    fn leave_tabs(&self, cx: &mut Context<Self>) -> Left {
        let now = self.workspace_snapshot(cx);
        let shown = self.shown_workspace(cx);
        let store = WorkspaceStore::global(cx);
        match shown {
            Some(shown) if shown.auto => {
                store.update(cx, |store, _| store.follow(&shown.name, &now));
                Left::Kept(Some(shown.name))
            }
            Some(shown) => {
                let pinned = Session {
                    tabs: (now.tabs.into_iter())
                        .filter(|tab| tab.pinned && !shown.has_pinned(tab))
                        .collect(),
                    ..Session::default()
                };
                store.update(cx, |store, cx| {
                    store.update(|w| w.keep_unsaved(&pinned), cx);
                });
                Left::Closed
            }
            None if self.is_just_opened(cx) => Left::Closed,
            None => {
                store.update(cx, |store, cx| {
                    store.update(|w| w.keep_unsaved(&now), cx);
                });
                Left::Kept(None)
            }
        }
    }

    /// The window has nothing to keep: one tab, not pinned, on Home or the user's folder.
    fn is_just_opened(&self, cx: &App) -> bool {
        let [tab] = self.tabs.as_slice() else {
            return false;
        };
        !tab.pinned
            && !tab.is_split()
            && (self.tab_has_home(0)
                || self.tab_page(0, cx).is_none()
                    && (tab.view().read(cx).display_path())
                        .is_some_and(|path| path == super::home()))
    }

    /// Before each frame: the tabs of a workspace that keeps up with this window are all of the
    /// window's. Once the saved workspaces are read, what waited for them is done after the frame.
    pub(super) fn sync_shown_workspace(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saved.shown.is_none() && self.saved.first.is_none() {
            return;
        }
        let Some(store) = WorkspaceStore::try_global(cx).filter(|s| s.read(cx).loaded()) else {
            return;
        };
        if self.saved.expand || self.saved.first.is_some() {
            cx.defer_in(window, |this, window, cx| {
                this.expand_as_saved(cx);
                this.go_to_first(window, cx);
            });
        }
        let Some(shown) = self.saved.shown.as_mut() else {
            return;
        };
        let auto = (store.read(cx).workspaces())
            .get(&shown.name)
            .is_some_and(|w| w.auto);
        if auto && !(self.tabs.iter().map(|t| t.id)).eq(shown.tabs.iter().copied()) {
            shown.tabs = self.tabs.iter().map(|t| t.id).collect();
        }
    }

    /// The last session brought back the tabs of a workspace that keeps up with its window; the
    /// folders expanded in their lists are only in the workspace.
    fn expand_as_saved(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.saved.expand) {
            return;
        }
        let Some(saved) = self.shown_workspace(cx).filter(|w| w.auto) else {
            return;
        };
        for (ix, tab) in self.tabs.iter().enumerate() {
            let page = self.tab_page(ix, cx);
            let on = |saved: &&SessionTab| {
                saved.page == page
                    && (tab.panes.iter().map(|p| p.view.read(cx).kept_path()))
                        .eq(saved.panes.iter().map(|path| Some(path.as_path())))
            };
            let Some(saved) = saved.tabs.iter().find(on) else {
                continue;
            };
            for (pane, (path, names)) in
                (tab.panes.iter()).zip(saved.panes.iter().zip(&saved.expanded))
            {
                if !names.is_empty() {
                    pane.view
                        .update(cx, |e, _| e.restore_expanded(path.clone(), names));
                }
            }
        }
    }

    /// Arke starts with this window: it goes to the workspace chosen to open first (#1759), once
    /// the saved ones are read. `session` are the windows of the last session coming back, this
    /// one among them; one of them may show the workspace already. Returns the `pinned` tabs of
    /// the last session when they are to be opened as usual.
    pub(crate) fn go_to_start_workspace(
        &mut self,
        session: &[SessionWindow],
        pinned: Option<Session>,
        cx: &App,
    ) -> Option<Session> {
        let chosen = SettingsStore::try_global(cx)
            .and_then(|store| store.read(cx).settings.start_workspace.clone());
        let Some(name) = chosen else {
            return pinned;
        };
        let shows = |w: &SessionWindow| {
            (w.session.workspace.as_ref()).is_some_and(|shown| same_name(&shown.name, &name))
        };
        if session.iter().any(shows) {
            return pinned;
        }
        self.saved.first = Some(First {
            name,
            replaces_session: !session.is_empty(),
            pinned,
        });
        None
    }

    /// On to the workspace of [`Self::go_to_start_workspace`].
    fn go_to_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = self.saved.first.take() else {
            return;
        };
        let store = WorkspaceStore::global(cx);
        let saved = store.read(cx).workspaces();
        let to = (saved.get(&first.name))
            .filter(|w| !w.tabs.is_empty())
            .map(SavedWorkspace::session);
        let Some(to) = to else {
            // Gone with its file: a start as usual.
            if let Some(pinned) = &first.pinned {
                self.restore_session_before(pinned, window, cx);
            }
            return;
        };
        // Those pinned in no workspace stay in none.
        if let Some(mut pinned) = first.pinned {
            let known = |tab: &SessionTab| saved.list().iter().any(|w| w.has_pinned(tab));
            pinned.tabs.retain(|tab| !known(tab));
            store.update(cx, |store, cx| {
                store.update(|w| w.keep_unsaved(&pinned), cx);
            });
        }
        let left = if first.replaces_session {
            self.leave_tabs(cx)
        } else {
            Left::Start
        };
        self.switch_tabs(left, &to, window, cx);
    }

    /// The name of the workspace that keeps up with this window, with its tabs as they are to be
    /// kept in it. `None` when there is none, or it wasn't read yet.
    pub(super) fn followed(&self, cx: &App) -> Option<(String, Session)> {
        let shown = self.saved.shown.as_ref().filter(|_| !self.saved.expand)?;
        let store = WorkspaceStore::try_global(cx)?;
        let auto = (store.read(cx).workspaces())
            .get(&shown.name)
            .is_some_and(|w| w.auto);
        auto.then(|| (shown.name.clone(), self.workspace_snapshot(cx)))
    }

    /// Opens the workspace `name` in a window of its own, unless it keeps up with one already:
    /// that comes forward.
    pub(super) fn open_workspace_window(&self, name: &str, cx: &mut Context<Self>) {
        let saved = (WorkspaceStore::global(cx).read(cx).workspaces())
            .get(name)
            .cloned();
        let Some(saved) = saved.filter(|w| !w.tabs.is_empty()) else {
            return;
        };
        let services = self.services.clone();
        cx.defer(move |cx| {
            // A second window on it would keep other tabs in it.
            let there = saved.auto.then(|| window_showing(&saved.name, None, cx));
            if let Some(there) = there.flatten() {
                come_forward(there, cx);
            } else {
                crate::app_windows::open_saved_window(cx, &services, saved.session());
            }
        });
    }

    /// Whether the workspace `name` keeps up with the window that shows it (#1064). Turned on, it
    /// takes the tabs of this window if this one shows it, and other windows showing it go on
    /// with their tabs in none.
    pub(super) fn set_workspace_auto(&mut self, name: &str, auto: bool, cx: &mut Context<Self>) {
        let here = self.saved.shown.as_ref().is_some_and(|s| s.is(name));
        let now = here.then(|| self.workspace_snapshot(cx));
        WorkspaceStore::global(cx).update(cx, |store, cx| {
            store.update(
                |w| {
                    w.change(name, |saved| saved.auto = auto);
                    if let Some(now) = &now {
                        w.follow(name, now);
                    }
                },
                cx,
            );
        });
        self.saved.expand &= !here;
        Self::only_window_showing(name, here, cx);
        cx.notify();
    }

    /// The workspace `name` keeps up with one window: this one if it is shown `here`, else the
    /// first that shows it. The others show none from now on.
    fn only_window_showing(name: &str, here: bool, cx: &mut Context<Self>) {
        let auto = (WorkspaceStore::global(cx).read(cx).workspaces())
            .get(name)
            .is_some_and(|w| w.auto);
        if !auto {
            return;
        }
        let (mut taken, name) = (here, name.to_owned());
        in_other_windows(cx, move |ws| {
            if ws.saved.shown.as_ref().is_some_and(|s| s.is(&name))
                && std::mem::replace(&mut taken, true)
            {
                ws.saved.shown = None;
            }
        });
    }

    /// Puts this window's tabs in the workspace `name`, in place of those it had (#445), with
    /// Undo on the toast. The window shows it from now on.
    pub(super) fn update_workspace(&mut self, name: &str, cx: &mut Context<Self>) {
        let now = self.workspace_snapshot(cx);
        let before = WorkspaceStore::global(cx).update(cx, |store, cx| {
            let before = store.workspaces().get(name).cloned()?;
            let saved = store.update(|w| w.save_window(&before.name, &now), cx);
            saved.ok().map(|_| before)
        });
        if let Some(before) = before {
            self.show_as(before.name.clone());
            Self::only_window_showing(name, true, cx);
            let text = t!("workspaces.updated", name = before.name.as_str()).into_owned();
            self.offer_undo(text, cx, move |cx| {
                WorkspaceStore::global(cx).update(cx, |store, cx| {
                    store.update(|w| w.put_back(before.clone()), cx);
                });
            });
            cx.notify();
        }
    }

    /// Deletes the workspace `name`; the toast offers Undo for a while, which puts it back in its
    /// place. A window that shows it keeps its tabs.
    pub(super) fn delete_workspace(&self, name: &str, cx: &mut Context<Self>) {
        let taken =
            WorkspaceStore::global(cx).update(cx, |store, cx| store.update(|w| w.take(name), cx));
        let Some((ix, saved)) = taken else {
            return;
        };
        let was_first = is_start_workspace(name, cx);
        if was_first {
            Self::set_start_workspace(None, cx);
        }
        let text = t!("workspaces.deleted", name = saved.name.as_str()).into_owned();
        self.offer_undo(text, cx, move |cx| {
            WorkspaceStore::global(cx).update(cx, |store, cx| {
                store.update(|w| w.restore(ix, saved.clone()), cx);
            });
            if was_first {
                Self::set_start_workspace(Some(saved.name.clone()), cx);
            }
        });
    }

    /// Deletes the kept tabs that are in no workspace; the toast offers Undo.
    pub(super) fn delete_unsaved_tabs(&self, cx: &mut Context<Self>) {
        let kept = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(Workspaces::take_unsaved, cx));
        if let Some(kept) = kept {
            let text = t!("workspaces.unsaved_deleted").into_owned();
            self.offer_undo(text, cx, move |cx| {
                WorkspaceStore::global(cx).update(cx, |store, cx| {
                    store.update(|w| w.put_back_unsaved(kept.clone()), cx);
                });
            });
        }
    }

    /// The workspace `name` opens first when Arke starts, or no longer (#1759).
    pub(super) fn set_start_workspace(name: Option<String>, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.start_workspace = name, cx);
        });
    }

    /// The window's tabs are the workspace `name` from now on.
    fn show_as(&mut self, name: String) {
        self.saved.shown = Some(ShownWorkspace {
            name,
            tabs: self.tabs.iter().map(|t| t.id).collect(),
        });
        self.saved.expand = false;
    }

    /// A notice saying `text`, with Undo for a while.
    pub(super) fn offer_undo(
        &self,
        text: String,
        cx: &mut Context<Self>,
        undo: impl Fn(&mut App) + 'static,
    ) {
        self.active_view().update(cx, |view, cx| {
            view.notice.text = Some(text.clone());
            view.notice.actions = vec![crate::explorer::NoticeAction {
                text,
                label: t!("toast.undo").into_owned().into(),
                run: std::rc::Rc::new(undo),
            }];
            cx.notify();
        });
    }
}

/// Whether the workspace `name` is the one opened first when Arke starts.
pub(super) fn is_start_workspace(name: &str, cx: &App) -> bool {
    SettingsStore::try_global(cx).is_some_and(|store| {
        (store.read(cx).settings.start_workspace.as_deref()).is_some_and(|s| same_name(s, name))
    })
}

/// Runs `f` on every other file window and draws it anew, once this one is done: until then it
/// can't be told from them.
fn in_other_windows(cx: &mut Context<Workspace>, mut f: impl FnMut(&mut Workspace) + 'static) {
    let own = cx.entity_id();
    cx.defer(move |cx| {
        for window in cx.windows() {
            let Some(window) = window.downcast::<Workspace>() else {
                continue;
            };
            let _ = window.update(cx, |ws, _, cx| {
                if cx.entity_id() != own {
                    f(ws);
                    cx.notify();
                }
            });
        }
    });
}

/// The window that shows the workspace `name`, but for `besides`.
fn window_showing(
    name: &str,
    besides: Option<gpui::AnyWindowHandle>,
    cx: &App,
) -> Option<gpui::WindowHandle<Workspace>> {
    cx.windows()
        .into_iter()
        .filter(|w| Some(*w) != besides)
        .filter_map(|w| w.downcast::<Workspace>())
        .find(|w| {
            w.read(cx)
                .is_ok_and(|ws| ws.saved.shown.as_ref().is_some_and(|s| s.is(name)))
        })
}

/// Brings `window` to the front, once this one is done.
fn come_forward(window: gpui::WindowHandle<Workspace>, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    });
}

/// `base` followed by `names`, each matched case-insensitively against the folders actually
/// there (so the path keeps the other side's own spelling). `None` if one is missing.
fn find_subfolder(
    fs: &dyn arke_core::Fs,
    base: &Path,
    names: &[std::ffi::OsString],
) -> Option<PathBuf> {
    let mut dir = base.to_path_buf();
    for name in names {
        let want = name.to_string_lossy().to_lowercase();
        let found = fs
            .read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .find(|e| e.is_dir_like() && *e.sort_key == *want.as_str())?;
        dir.push(&*found.name);
    }
    Some(dir)
}

/// The saved workspace a window shows (#269): opened from it, or saved as it last.
pub(super) struct ShownWorkspace {
    name: String,
    /// The tabs that came from it (or were saved in it): once they are all closed, the window
    /// no longer shows it.
    tabs: Vec<u64>,
}

impl ShownWorkspace {
    /// The workspace `name` shown by the tabs `tabs` (ids), as the last session left it.
    pub(super) const fn new(name: String, tabs: Vec<u64>) -> Self {
        Self { name, tabs }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Whether the tab `id` came from the workspace.
    pub(super) fn has(&self, id: u64) -> bool {
        self.tabs.contains(&id)
    }

    /// Whether it is the workspace `name`.
    fn is(&self, name: &str) -> bool {
        same_name(&self.name, name)
    }
}

impl Workspace {
    /// The name of the saved workspace this window shows, while one of its tabs is open and it
    /// is still saved.
    pub(crate) fn shown_workspace_name(&self, cx: &App) -> Option<String> {
        self.shown_workspace_in(cx).map(|w| w.name.clone())
    }

    /// The saved workspace this window shows, as it is saved now.
    fn shown_workspace(&self, cx: &App) -> Option<SavedWorkspace> {
        self.shown_workspace_in(cx).cloned()
    }

    fn shown_workspace_in<'a>(&self, cx: &'a App) -> Option<&'a SavedWorkspace> {
        let shown = self.saved.shown.as_ref()?;
        let saved = (WorkspaceStore::try_global(cx)?.read(cx).workspaces()).get(&shown.name)?;
        // One that keeps up is shown whichever tabs are open.
        (saved.auto || self.tabs.iter().any(|t| shown.has(t.id))).then_some(saved)
    }

    /// The tab list's name for screen readers: "Tabs", then the workspace's name.
    pub(super) fn tabs_label(&self, cx: &mut App) -> String {
        tabs_label_of(self.shown_workspace_name(cx))
    }

    /// Opens the Workspaces panel of window `ws`, from the title row while the sidebar, whose
    /// bottom row has the workspaces, isn't drawn.
    pub(super) fn workspaces_button(ws: gpui::WeakEntity<Self>) -> gpui::Stateful<gpui::Div> {
        crate::components::IconButton::new(
            "open-workspaces",
            Icon::Workspaces,
            t!("workspaces.title").into_owned(),
        )
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = ws.update(cx, |this, cx| this.open_workspaces(window, cx));
        })
        .tooltip_below(t!("workspaces.title").into_owned())
    }
}

/// The tab list's name for screen readers: "Tabs", then the name of the saved workspace shown.
pub(super) fn tabs_label_of(name: Option<String>) -> String {
    let tabs = t!("sidebar.tabs");
    match name {
        Some(name) => crate::a11y::item_label(&tabs, &[name]),
        None => tabs.into_owned(),
    }
}

/// What the panel asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PanelEvent {
    Open(String),
    /// The open tabs were saved under this name (the panel closes).
    Saved(String),
    /// This saved workspace is to hold the open tabs instead of its own (the panel closes, so the
    /// toast with Undo is in reach, #445).
    Update(String),
    /// A saved workspace was renamed (the panel stays open).
    Renamed {
        from: String,
        to: String,
    },
    /// This saved workspace is to go (the panel closes, for the toast with Undo).
    Delete(String),
    Closed,
}

/// The Workspaces panel: a name field to save the open tabs, then the saved workspaces, each
/// opened with a click and updated with the open tabs, renamed or deleted from its row. It saves
/// and renames itself, to say why a name isn't possible; the rest is the window's.
pub(crate) struct WorkspacesPanel {
    /// The open tabs when the panel opened (it is modal, so they can't change meanwhile).
    open: crate::settings::Session,
    name: Entity<TextInput>,
    /// The dialog's own focus, which keeps Tab inside it (#795).
    focus: gpui::FocusHandle,
    error: Option<SharedString>,
    /// Row being renamed: its current name and the input.
    renaming: Option<(String, Entity<TextInput>, Subscription)>,
    rename_error: Option<SharedString>,
    /// Closed without a choice, and fading out until the window drops it.
    leaving: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for WorkspacesPanel {}

impl WorkspacesPanel {
    /// `base`: the name offered for the open tabs, made free of the saved ones' names.
    fn new(
        open: crate::settings::Session,
        base: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name =
            cx.new(|cx| TextInput::new(t!("workspaces.name_hint").into_owned(), cx).key_stop());
        // A free name ready to keep or type over.
        let suggested = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .free_name(&clean_name(base));
        name.update(cx, |input, cx| {
            input.set_text(suggested, cx);
            input.select_all_text(cx);
        });
        let focus = name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let events = cx.subscribe_in(&name, window, |this, _, event, window, cx| match event {
            InputEvent::Confirm => this.save(window, cx),
            InputEvent::Cancel => this.close(cx),
            InputEvent::Changed => {
                this.error = None;
                cx.notify();
            }
        });
        let mut subscriptions = crate::redraw::follow(crate::redraw::Stores::WORKSPACES, cx);
        subscriptions.push(events);
        Self {
            open,
            name,
            focus: cx.focus_handle(),
            error: None,
            renaming: None,
            rename_error: None,
            leaving: false,
            _subscriptions: subscriptions,
        }
    }

    /// Saves the open tabs under the typed name (replacing a workspace of that name).
    /// Closes the panel without a choice (Esc, a press outside): it fades out.
    fn close(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.leaving, true) {
            cx.emit(PanelEvent::Closed);
        }
    }

    /// The panel's one "go" button and Enter in the name box: while a row is being renamed they
    /// finish that rename, not save the open tabs under the name box's text (#2051).
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.finish_rename(window, cx);
            return;
        }
        self.save_tabs(cx);
    }

    fn save_tabs(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).committed_text();
        let open = &self.open;
        let result = WorkspaceStore::global(cx).update(cx, |store, cx| {
            store.update(|w| w.save_window(&name, open), cx)
        });
        match result {
            Ok(name) => cx.emit(PanelEvent::Saved(name)),
            Err(problem) => {
                self.error = Some(problem.to_string().into());
                cx.notify();
            }
        }
    }

    fn start_rename(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new(String::new(), cx).key_stop());
        input.update(cx, |input, cx| {
            input.set_text(name.clone(), cx);
            input.select_all_text(cx);
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Confirm => this.finish_rename(window, cx),
            InputEvent::Cancel => this.cancel_rename(window, cx),
            InputEvent::Changed => {
                this.rename_error = None;
                cx.notify();
            }
        });
        self.renaming = Some((name, input, events));
        self.rename_error = None;
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, input, _)) = self.renaming.as_ref() else {
            return;
        };
        let (from, to) = (from.clone(), input.read(cx).committed_text());
        let result = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(|w| w.rename(&from, &to), cx));
        match result {
            Ok(to) => {
                cx.emit(PanelEvent::Renamed { from, to });
                self.cancel_rename(window, cx);
            }
            Err(problem) => {
                self.rename_error = Some(problem.to_string().into());
                cx.notify();
            }
        }
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = None;
        self.rename_error = None;
        let focus = self.name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn render_row(
        &self,
        ix: usize,
        saved: &SavedWorkspace,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let renaming = self
            .renaming
            .as_ref()
            .filter(|(name, _, _)| *name == saved.name)
            .map(|(_, input, _)| input.clone());
        if let Some(input) = renaming {
            return div()
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(field(&input, window, cx))
                .children(self.rename_error.clone().map(crate::components::error_line))
                .into_any_element();
        }
        let group = SharedString::from(format!("ws-row-{ix}"));
        let open = saved.name.clone();
        let update = saved.name.clone();
        let rename = saved.name.clone();
        let delete = saved.name.clone();
        let panes: usize = saved.tabs.iter().map(|t| t.panes.len()).sum();
        let detail = if panes > saved.tabs.len() {
            tn!("workspaces.tabs_split", saved.tabs.len(), panes = panes).into_owned()
        } else {
            tn!("workspaces.tabs", saved.tabs.len()).into_owned()
        };
        let spoken = (saved.name.clone(), detail.clone());
        div()
            .id(("ws-row", ix))
            .debug_selector(move || format!("ws-row-{ix}"))
            .a11y_lazy(gpui::Role::ListItem, move || {
                crate::a11y::item_label(&spoken.0, &[&spoken.1])
            })
            .group(group.clone())
            .h(theme::h_row())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .child(div().flex_none().child(crate::workspace_icon::draw(
                &saved.name,
                saved.icon.as_ref(),
                theme::icon(),
            )))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(saved.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(theme::s_2())
                    .invisible()
                    .group_hover(group, gpui::Styled::visible)
                    // One that keeps up with its window has nothing to update.
                    .children((!saved.auto).then(|| {
                        row_button(("ws-update", ix), Icon::Refresh, t!("workspaces.update"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(PanelEvent::Update(update.clone()));
                            }))
                    }))
                    .child(
                        row_button(("ws-rename", ix), Icon::Rename, t!("workspaces.rename"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.start_rename(rename.clone(), window, cx);
                            })),
                    )
                    .child(
                        row_button(("ws-delete", ix), Icon::Trash, t!("workspaces.delete"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(PanelEvent::Delete(delete.clone()));
                            })),
                    ),
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(PanelEvent::Open(open.clone()));
            }))
            .into_any_element()
    }
}

/// A text field in the panel, growing with its row.
fn field(input: &Entity<TextInput>, window: &Window, cx: &App) -> impl IntoElement {
    crate::components::field(input, window, cx)
        .flex_1()
        .min_w_0()
}

/// A saved workspace's update, rename and delete buttons: 24 px icon buttons with their tooltip.
fn row_button(
    id: impl Into<gpui::ElementId>,
    icon: Icon,
    tip: impl std::fmt::Display,
) -> crate::components::IconButton {
    let tip = tip.to_string();
    crate::components::IconButton::new(id, icon, tip.clone())
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .tooltip(crate::workspace::tooltip(tip))
}

impl Render for WorkspacesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        let list: Vec<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .to_vec();
        let typed = clean_name(self.name.read(cx).text());
        let replaces = list
            .iter()
            .any(|w| w.name.to_lowercase() == typed.to_lowercase());
        let rows: Vec<gpui::AnyElement> = list
            .iter()
            .enumerate()
            .map(|(ix, saved)| self.render_row(ix, saved, window, cx))
            .collect();
        let empty = rows.is_empty();
        crate::components::Dialog::new("workspaces-panel", t!("workspaces.title").into_owned())
            .width(crate::components::DialogWidth::Form)
            .message(t!("workspaces.intro").into_owned())
            .leaving(self.leaving.then(|| "workspaces-leave".into()))
            .focus_scope(&self.focus)
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.close(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(field(&self.name, window, cx))
                    .child(
                        // Beside the name box, at its height.
                        crate::components::Button::new(
                            "workspaces-save",
                            if self.renaming.is_some() {
                                t!("workspaces.rename").into_owned()
                            } else if replaces {
                                t!("workspaces.replace").into_owned()
                            } else {
                                t!("workspaces.save").into_owned()
                            },
                        )
                        .variant(crate::components::ButtonVariant::Primary)
                        .size(crate::components::ButtonSize::Regular)
                        .key_stop()
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)),
                        ),
                    ),
            )
            // Read out as it appears: a screen reader hears why the name was refused.
            .children(self.error.clone().map(|error| {
                div()
                    .id("workspaces-error")
                    .a11y_live(gpui::Role::Alert, error.clone())
                    .child(crate::components::error_line(error))
            }))
            .child(
                theme::type_panel_label(div().pt(theme::s_4()))
                    .child(t!("workspaces.saved").into_owned()),
            )
            .child(
                div()
                    .id("workspaces-list")
                    .max_h(crate::theme::scaled_px(320.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .when(empty, |d| {
                        d.child(
                            div()
                                .h(theme::h_row())
                                .px(theme::s_8())
                                .flex()
                                .items_center()
                                .text_color(theme::text_subtle())
                                .child(t!("workspaces.none").into_owned()),
                        )
                    })
                    .children(rows),
            )
    }
}

impl Focusable for WorkspacesPanel {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.name.read(cx).focus_handle(cx)
    }
}

//! Dual pane: splitting a tab and merging two, the panes' layout, and drawing the area under the
//! title row with the divider between the panes and their shared preview.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{
    AnyElement, Context, Entity, MouseDownEvent, MouseMoveEvent, Window, div, prelude::*, px,
};
use rust_i18n::t;

use super::{DraggedTab, Tab, Workspace};
use crate::explorer::{Explorer, PaneInfo};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Minimum width of each side in dual pane.
fn pane_min() -> gpui::Pixels {
    crate::theme::scaled_px(420.)
}

/// A split tab put together by dragging a tab onto another (`merge_tabs`): what the dragged tab
/// had of its own, so closing the split gives both tabs back (#1300).
pub(super) struct Merged {
    /// The dragged tab's id and its side.
    id: u64,
    side: gpui::EntityId,
    pinned: bool,
    name: Option<String>,
    /// The split tab took its pin from the dragged tab.
    carried: bool,
}

impl Merged {
    /// The split tab was pinned or unpinned since: that is the choice for the tab left after
    /// closing the split, and the dragged tab comes back without a pin.
    pub(super) fn repinned(&mut self) {
        self.pinned = false;
        self.name = None;
        self.carried = false;
    }
}

impl Workspace {
    /// Splits a tab into two panes, opening `path` on the right as the active side. In a pinned
    /// tab that side isn't pinned: it opens on the tab's own folder, so kept there it could never
    /// show another one (#1366).
    pub(crate) fn split(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_ix).is_none_or(Tab::is_split) {
            return;
        }
        let mut pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.split_cue.0 = Some(pane.view.entity_id());
        self.split_cue.1.fire();
        let tab = &mut self.tabs[tab_ix];
        tab.hold_all();
        pane.free = tab.pinned;
        tab.panes.push(pane);
        tab.active_pane = 1;
        tab.ratio = 0.5;
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Unsplits, keeping `keep` and closing the other side, as closing a tab does: Ctrl+Shift+T
    /// brings it back as a tab of its own. Splitting and unsplitting over and over doesn't pile
    /// up tabs (#796). A split put together from two tabs comes apart into them instead (#1300).
    pub(super) fn unsplit(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix).filter(|t| t.is_split()) else {
            return;
        };
        if tab.merged.is_some() {
            self.take_apart(tab_ix, keep, window, cx);
            return;
        }
        self.close_pane(tab_ix, 1 - keep.min(1), window, cx);
    }

    /// Splits tab `tab_ix`, put together from two tabs (`merge_tabs`), into them again: the side
    /// that came from the dragged tab is that tab once more, right after this one, with its id,
    /// pin and name. Side `keep` is the one shown after.
    fn take_apart(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = &mut self.tabs[tab_ix];
        let Some(merged) = tab.merged.take() else {
            return;
        };
        let Some(side) = tab
            .panes
            .iter()
            .position(|p| p.view.entity_id() == merged.side)
        else {
            return;
        };
        let shown = tab.panes[keep.min(1)].view.entity_id();
        let mut pane = tab.panes.remove(side);
        pane.free = false;
        tab.active_pane = 0;
        tab.synced = false;
        if tab.compare.take().is_some() {
            for half in [&tab.panes[0], &pane] {
                half.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
        if merged.carried {
            tab.pinned = false;
            tab.name = None;
        }
        let mut back = Tab::new(pane);
        back.id = merged.id;
        back.pinned = merged.pinned;
        back.name = merged.name;
        // A new tab takes its share again.
        self.release_tab_widths();
        self.tabs.insert(tab_ix + 1, back);
        self.keep_pins_first();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == shown))
            .unwrap_or(0);
        self.sync_locks(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Drops tab `from` on the right half of the content area: merges it with tab `into` as a split, `from` on the right.
    /// A pinned `from` keeps its pin: the merged tab is pinned too, in the place `from` had, so
    /// closing a side later doesn't leave the pinned folder behind as an ordinary tab (#1300).
    pub(crate) fn merge_tabs(
        &mut self,
        from: usize,
        into: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == into
            || from >= self.tabs.len()
            || into >= self.tabs.len()
            || self.tabs[from].is_split()
            || self.tabs[into].is_split()
        {
            return;
        }
        let moved = self.tabs.remove(from);
        let mut into = if from < into { into - 1 } else { into };
        self.tabs[into].synced = false;
        let carries_pin = moved.pinned && !self.tabs[into].pinned;
        // Closing the split gives both tabs back (#1300).
        let merged = moved.panes.first().map(|pane| Merged {
            id: moved.id,
            side: pane.view.entity_id(),
            pinned: moved.pinned,
            name: moved.name.clone(),
            carried: carries_pin,
        });
        let tab = &mut self.tabs[into];
        tab.merged = merged;
        if carries_pin {
            tab.pinned = true;
            tab.name = moved.name;
        }
        tab.panes.extend(moved.panes);
        tab.hold_all();
        tab.active_pane = 1;
        tab.ratio = 0.5;
        if carries_pin {
            // Back among the pinned tabs, where `from` was (they are always a prefix).
            let pinned = self.tabs.iter().filter(|t| t.pinned).count();
            let to = from.min(pinned - 1);
            let merged = self.tabs.remove(into);
            self.tabs.insert(to, merged);
            into = to;
            self.sync_locks(cx);
        }
        self.active = into;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Before paint, gives each pane its layout info (split, active, the other side's folder).
    pub(super) fn sync_panes(&mut self, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let split = tab.is_split();
        // A side showing Home (#1031) has no folder in sight to preview or to send items to.
        let home = |i: usize| {
            tab.panes
                .get(i)
                .is_some_and(|p| self.home_of(p.view.entity_id()).is_some())
        };
        // Split view shows one preview for the tab, at its right end, following the active side.
        // A side in the column view previews in its own last column instead, so none is drawn
        // then: it would only say so, in a panel taking room from the columns (#806).
        let active = tab.view().read(cx);
        let shared = if split
            && !home(tab.active_pane)
            && active.display.preview_pane
            && !active.columns_active()
        {
            let mins = [0, 1].map(|i| tab.panes[i].view.read(cx).bare_list_width());
            let wants = [0, 1].map(|i| tab.panes[i].view.read(cx).comfy_list_width());
            crate::explorer::shared_preview(
                self.last_viewport_width,
                self.panes_width_hint(),
                tab.ratio,
                mins,
                wants,
                crate::prefs::preview_width(),
                crate::prefs::preview_room(),
            )
        } else {
            None
        };
        let reserve = shared.map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let paths: Vec<Option<PathBuf>> = tab
            .panes
            .iter()
            .map(|p| p.view.read(cx).current_path().map(Path::to_path_buf))
            .collect();
        let last = tab.panes.len() - 1;
        for (i, pane) in tab.panes.iter().enumerate() {
            let info = PaneInfo {
                split,
                active: i == tab.active_pane,
                peer: if split && !home(1 - i.min(1)) {
                    paths[1 - i.min(1)].clone()
                } else {
                    None
                },
                synced: split && tab.synced && !tab.pinned,
                syncable: split && !tab.pinned,
                comparing: split && tab.compare.is_some(),
                pair_toggles: split && i == last,
                share: match (split, i) {
                    (false, _) => 1.,
                    (true, 0) => tab.ratio,
                    (true, _) => 1. - tab.ratio,
                },
                reserve,
                trailing: shared.is_some() && i == last,
                preview_host: shared.filter(|_| i == tab.active_pane),
            };
            pane.view.update(cx, |e, cx| e.set_pane_info(info, cx));
        }
        self.shared_preview = shared;
        self.note_panes_drawn(cx);
    }

    /// Tells the panes that came to the front since the last frame, and the ones now behind
    /// another tab, so what those keep up to date waits until they are back. One that went to
    /// another window hears from that one.
    fn note_panes_drawn(&mut self, cx: &mut Context<Self>) {
        let panes = &self.tabs[self.active].panes;
        let same = panes.len() == self.panes_drawn.len()
            && panes
                .iter()
                .zip(&self.panes_drawn)
                .all(|(pane, drawn)| pane.view.entity_id() == drawn.entity_id());
        if same {
            return;
        }
        let now: Vec<Entity<Explorer>> = panes.iter().map(|p| p.view.clone()).collect();
        let before = std::mem::replace(
            &mut self.panes_drawn,
            now.iter().map(Entity::downgrade).collect(),
        );
        for view in before.iter().filter_map(gpui::WeakEntity::upgrade) {
            if !now.contains(&view) && self.locate(&view).is_some() {
                view.update(cx, |e, cx| e.set_tab_behind(true, cx));
            }
        }
        for view in now {
            view.update(cx, |e, cx| e.set_tab_behind(false, cx));
        }
    }

    /// The divider between the panes moved: they share what the tab's preview leaves at that
    /// ratio, each keeping at least `pane_min()` so the top bar and columns don't get crushed.
    fn drag_pane_gutter(&mut self, x: gpui::Pixels, window: &Window, cx: &mut Context<Self>) {
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let width = window.viewport_size().width - theme::sidebar_width() - reserve;
        let ratio = (x - theme::sidebar_width()) / width;
        let min = (pane_min() / width).min(0.5);
        self.tabs[self.active].ratio = ratio.clamp(min, 1. - min);
        cx.notify();
    }

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans both panes of a split, so splitting doesn't move it.
    /// With the tabs in the title bar the window draws the title row (`title_bar.rs`), and the
    /// search is in each pane's path box.
    /// A side showing Home has Home's title row while it is the active one (#1031).
    pub(super) fn render_panes(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let home_row = self.home_title_row(window, cx);
        let title_row = home_row.or_else(|| {
            if Self::tabs_in_title(cx) {
                return None;
            }
            let view = self.active_view().clone();
            let title = self.title_layout.clone();
            let row = view.update(cx, |e, cx| e.render_title_row(&title, window, cx));
            // Without the sidebar's column (`theme::sidebar_gone`), the row starts with what its
            // top row had: the mark and Settings.
            if !theme::sidebar_gone() {
                return Some(row);
            }
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(Self::window_lead(cx))
                    .child(div().flex_1().min_w_0().child(row))
                    .into_any_element(),
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(title_row)
            .children(self.tab_strip_under_bar(window, cx))
            .child(self.render_pane_area(window, cx))
            .into_any_element()
    }

    fn render_pane_area(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        // While the layout editor is open a split tab shows both panes, the other one faded
        // (`edit_layout.rs`): one pane bar is arranged for both, and both draw it.
        if !tab.is_split() {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(tab.view().clone())
                .into_any_element();
        }
        // Zero-width divider; the hit area extends left into the gap between the two papers,
        // centered on it.
        let gap = theme::paper_gap();
        let hit = div()
            .absolute()
            .top_0()
            .bottom(gap)
            .left(-gap / 2. - theme::s_6())
            .w(theme::s_12())
            .flex()
            .items_center()
            .justify_center();
        let pill = div()
            .w(crate::theme::scaled_px(3.))
            .h(theme::s_32() + theme::s_8())
            .rounded(theme::R_FULL)
            .bg(theme::line_strong());
        let handle = Splitter::new("pane-gutter", gpui::CursorStyle::ResizeColumn)
            .round(true)
            .dragging(self.dividers.panes)
            .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dividers.panes = true;
                cx.notify();
            }))
            // Double click resets to 50/50.
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.tabs[this.active].ratio = 0.5;
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                this.drag_pane_gutter(e.position.x, window, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if std::mem::take(&mut this.dividers.panes) {
                    cx.notify();
                }
            }))
            .render(hit, pill);
        let gutter = div().relative().w(px(0.)).h_full().child(handle);
        // The divider's ratio applies to what the shared preview leaves. The right pane's box runs
        // on under the preview, and the preview sits on top of it.
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let shared = self.shared_preview.and_then(|shared| {
            let host = tab.view().clone();
            let preview = host.update(cx, |e, cx| e.render_shared_preview(window, cx))?;
            Some(
                div()
                    .absolute()
                    .top_0()
                    .bottom(gap)
                    .right(gap)
                    .w(shared.width)
                    .child(preview),
            )
        });
        // A side showing Home draws it in its place; the other side stays (#1031).
        let left = self
            .render_home_side(0, window, cx)
            .unwrap_or_else(|| tab.panes[0].view.clone().into_any_element());
        let right = self
            .render_home_side(1, window, cx)
            .unwrap_or_else(|| tab.panes[1].view.clone().into_any_element());
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .h_full()
                    .w((self.panes_width_hint() - reserve) * tab.ratio)
                    .flex_none()
                    .child(left),
            )
            .child(gutter)
            .child(self.render_split_right(tab, right, window))
            .children(shared)
            .into_any_element()
    }

    /// The right pane of a split tab, `right` drawn. Just split, it slides in from the right as
    /// it fades in, already laid out (the left pane has its new width at once) and taking clicks.
    fn render_split_right(&self, tab: &Tab, right: AnyElement, window: &Window) -> gpui::Div {
        let id = tab.panes[1].view.entity_id();
        let pane = div().h_full().flex_1().min_w_0().child(right);
        if self.split_cue.0 == Some(id) {
            let ease = crate::motion::ease_out;
            self.split_cue
                .1
                .slide(pane, window, ease, crate::motion::SLIDE_LG, 0.)
        } else {
            pane
        }
    }

    /// While dragging a tab over the content area, the right half is a drop zone for split view (Arc's split gesture).
    pub(super) fn render_split_drop_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let from = self.tab_drag.tab?;
        let into = self.active;
        if from == into
            || self.tabs.get(from).is_none_or(Tab::is_split)
            || self.tabs[into].is_split()
        {
            return None;
        }
        let title = self.tabs[from].view().read(cx).tab_title();
        Some(
            div()
                .id("split-drop-zone")
                .absolute()
                .top(Self::top_rows_height(cx))
                .bottom(theme::paper_gap())
                .right(theme::paper_gap())
                .w((self.panes_width_hint() - theme::paper_gap()) / 2.)
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_paper())
                .border_2()
                .border_color(theme::signal_line())
                .bg(theme::signal_wash())
                .text_color(theme::text())
                .font_weight(theme::FW_STRONG)
                .child(t!("split.drop_here", name = title).to_string())
                .drag_over::<DraggedTab>(|s, _, _, _| s.border_color(theme::signal()))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                    // The tab may already have moved during the drag; use its current index.
                    let from = this.tab_drag.tab.take().unwrap_or(dragged.ix);
                    this.merge_tabs(from, into, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    fn panes_width_hint(&self) -> gpui::Pixels {
        self.last_viewport_width - theme::sidebar_width()
    }
}

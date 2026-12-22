// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Sort flyout, opened from the Sort button beside the view switcher (#179). One column: the
//! heading, the columns the folder can be sorted by with the current one checked, Ascending and
//! Descending side by side, then "Group by" (#402) and where folders go (#309), each a row with its
//! current choice that opens a submenu. "Group by" holds not grouped, by the sort's column, the
//! columns, and folders as a group of their own (#995). Icons and Columns have no column headers,
//! so this is how they are sorted; in Details it is the same as the headers. The background menu's
//! "Sort by" submenu offers the same choices, with "Group by" as a submenu of it
//! (`explorer/menu/build.rs`).
//!
//! A sort goes through [`Explorer::set_sort`], as a header click does: the list resorts and the
//! sort is remembered for the folder; so are where folders go and the grouping. The flyout stays
//! open, so a column and a direction can be picked in a row, and so does a submenu after a pick;
//! clicking outside closes it, and Esc closes the submenu, then the flyout. It is only built while
//! open.
//!
//! Its parts line up: the heading, the names, the direction buttons and the two rows' labels start
//! at one edge, with the check marks left of it; the direction buttons and the chevrons end at
//! one edge; the two values start together after the longer label. Its width follows the longest
//! of these in the language shown, between [`FLYOUT_W`]'s ends; what still doesn't fit ends in
//! "…" and shows whole in a tooltip.
//!
//! A submenu opens beside its row once the pointer rests there, after the context menu's delay, or
//! at once on a click; on the side with room, inside the window. It is drawn in the flyout's own
//! element, so it is in the flyout's dialog for screen readers and the flyout keeps the keys.
//! From the keyboard it works as `explorer/toolbar.rs` says (#322): Up and Down go through the
//! rows, with the two directions one row, entered on the one in use; Left and Right go between
//! the directions, and into and out of a submenu, which Enter and Space open too, on its current
//! choice.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use arke_core::{SortColumn, SortSpec};
use gpui::{
    AnimationExt as _, AnyElement, AvailableSpace, Bounds, ClickEvent, Context, Div, ElementId,
    FontWeight, MouseButton, MouseDownEvent, Pixels, ScrollHandle, Stateful, Task, Window,
    anchored, canvas, deferred, div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Explorer;
use super::toolbar::{Choice, Mark, ToolbarStop as _};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::FolderOrder;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// The flyout's narrowest and widest, at 100%: in between, as wide as its longest row needs.
const FLYOUT_W: (f32, f32) = (260., 360.);

/// The same for a submenu.
const SUBMENU_W: (f32, f32) = (190., 320.);

/// The widest the labels of "Group by" and "Folders" get, at 100%: past it they are cut.
const LABEL_MAX_W: f32 = 170.;

/// The empty part of the chevron's box right of its arrow, as a share of the box: the box reaches
/// past the edge by this much, so the arrow ends where the direction buttons do
/// (`chevron-right.svg` draws it up to 11.15 of 16).
const CHEVRON_BLANK: f32 = 4.85 / 16.;

/// Where the names start in a row: after its padding, the check mark and the gap.
fn names_left() -> Pixels {
    theme::s_8() + theme::icon() + theme::s_8()
}

/// Between a row's label and its value.
fn value_gap() -> Pixels {
    theme::s_12()
}

/// Where folders can go, in the order Settings lists them.
const FOLDER_ORDERS: [FolderOrder; 3] = [
    FolderOrder::First,
    FolderOrder::AlwaysFirst,
    FolderOrder::Mixed,
];

/// The name of where folders go, as Settings gives it.
fn folder_order_label(order: FolderOrder) -> Cow<'static, str> {
    match order {
        FolderOrder::First => t!("settings.folders_first"),
        FolderOrder::AlwaysFirst => t!("settings.folders_always_first"),
        FolderOrder::Mixed => t!("settings.folders_mixed"),
    }
}

/// Where folders can go, with their names as Settings gives them.
pub(super) fn folder_orders() -> [(FolderOrder, Cow<'static, str>); 3] {
    FOLDER_ORDERS.map(|order| (order, folder_order_label(order)))
}

/// Short stable name of a folder order, for test selectors.
const fn folder_order_key(order: FolderOrder) -> &'static str {
    match order {
        FolderOrder::First => "first",
        FolderOrder::AlwaysFirst => "always-first",
        FolderOrder::Mixed => "mixed",
    }
}

/// The columns offered, in the order of the Files app's menu and then the extra ones. Link target
/// has nothing to sort by (see `Col::sort_column`).
pub(crate) const SORT_COLUMNS: [SortColumn; 10] = [
    SortColumn::Name,
    SortColumn::Modified,
    SortColumn::Type,
    SortColumn::Size,
    SortColumn::Created,
    SortColumn::Extension,
    SortColumn::Attributes,
    SortColumn::Dimensions,
    SortColumn::Length,
    SortColumn::Bitrate,
];

/// The column's name, as its Details header shows it.
pub(super) fn column_label(column: SortColumn) -> Cow<'static, str> {
    match column {
        SortColumn::Name => t!("col.name"),
        SortColumn::Modified => t!("col.modified"),
        SortColumn::Type => t!("col.type"),
        SortColumn::Size => t!("col.size"),
        SortColumn::Created => t!("col.created"),
        SortColumn::Extension => t!("col.extension"),
        SortColumn::Attributes => crate::prefs::attributes_title(),
        SortColumn::Dimensions => t!("col.dimensions"),
        // The preview's "Length" row names it already.
        SortColumn::Length => t!("preview.duration"),
        SortColumn::Bitrate => t!("preview.bitrate"),
    }
}

/// Short stable name, for test selectors.
const fn column_key(column: SortColumn) -> &'static str {
    match column {
        SortColumn::Name => "name",
        SortColumn::Modified => "modified",
        SortColumn::Type => "type",
        SortColumn::Size => "size",
        SortColumn::Created => "created",
        SortColumn::Extension => "extension",
        SortColumn::Attributes => "attributes",
        SortColumn::Dimensions => "dimensions",
        SortColumn::Length => "length",
        SortColumn::Bitrate => "bitrate",
    }
}

/// One entry of the "Group by" list (#402, #995). The flyout, its keyboard order and Settings'
/// default grouping (#1748, #1749) all take their entries from [`group_picks`], so they offer
/// the same and in the same order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupPick {
    /// Not grouped.
    Off,
    /// Grouped by the sort's own column.
    BySort,
    /// Grouped by this column.
    By(SortColumn),
    /// Folders as a group of their own: a switch, not an alternative to the others.
    FoldersOwn,
}

impl GroupPick {
    /// Its name, as the flyout and Settings show it.
    pub(crate) fn label(self) -> Cow<'static, str> {
        match self {
            Self::Off => t!("menu.group_none"),
            Self::BySort => t!("menu.group_same_as_sort"),
            Self::By(column) => column_label(column),
            Self::FoldersOwn => t!("menu.folders_own_group"),
        }
    }

    /// The flyout's choice for it.
    const fn choice(self) -> Choice {
        match self {
            Self::Off => Choice::GroupOff,
            Self::BySort => Choice::GroupBy(None),
            Self::By(column) => Choice::GroupBy(Some(column)),
            Self::FoldersOwn => Choice::FoldersOwnGroup,
        }
    }
}

/// The "Group by" list in order, for a folder that offers `columns`: not grouped, by the sort's
/// column, by each of `columns`, then folders as a group of their own.
pub(crate) fn group_picks(columns: &[SortColumn]) -> Vec<GroupPick> {
    [GroupPick::Off, GroupPick::BySort]
        .into_iter()
        .chain(columns.iter().copied().map(GroupPick::By))
        .chain([GroupPick::FoldersOwn])
        .collect()
}

/// The flyout's rows that open a submenu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SortSubmenu {
    /// "Group by".
    Group,
    /// Where folders go.
    Folders,
}

impl SortSubmenu {
    /// The row's label, which also names the submenu.
    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Group => t!("menu.group_by"),
            Self::Folders => t!("settings.folders"),
        }
    }

    /// Short stable name, for test selectors.
    const fn key(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Folders => "folders",
        }
    }
}

/// The flyout's choices in order: the `columns`, the two directions, and the rows that open the
/// submenus.
pub(super) fn sort_choices(columns: &[SortColumn]) -> Vec<Choice> {
    columns
        .iter()
        .copied()
        .map(Choice::SortBy)
        .chain([Choice::SortOrder(true), Choice::SortOrder(false)])
        .chain([
            Choice::Submenu(SortSubmenu::Group),
            Choice::Submenu(SortSubmenu::Folders),
        ])
        .collect()
}

/// A submenu's choices in order, for a folder that offers `columns`.
fn submenu_choices(of: SortSubmenu, columns: &[SortColumn]) -> Vec<Choice> {
    match of {
        SortSubmenu::Group => group_picks(columns)
            .into_iter()
            .map(GroupPick::choice)
            .collect(),
        SortSubmenu::Folders => FOLDER_ORDERS.map(Choice::FolderOrder).to_vec(),
    }
}

/// Where the row of `choice`, the `at`th of its list, is among the children of the list's scroll
/// area, which holds the heading, the lines and the direction buttons (one child for both) too.
const fn child_at(choice: Choice, at: usize) -> usize {
    match choice {
        // The first column brings the heading above it into view.
        Choice::SortBy(_) if at == 0 => 0,
        Choice::SortBy(_)
        | Choice::SortOrder(true)
        | Choice::Submenu(_)
        | Choice::GroupBy(Some(_)) => at + 1,
        Choice::FoldersOwnGroup => at + 2,
        _ => at,
    }
}

/// The open submenu.
#[derive(Clone, Copy)]
struct OpenSubmenu {
    of: SortSubmenu,
    /// It has the keyboard: opened from it, or entered with Right.
    keys: bool,
}

/// The sort flyout's own state: whether it is open, its fade out and its submenu. Only this module
/// changes it; the toolbar and tests ask whether it is open.
pub(crate) struct SortOptions {
    open: bool,
    /// Just closed and fading out.
    closing: Option<crate::motion::Leaving<()>>,
    /// The submenu beside it, kept while the flyout fades out.
    submenu: Option<OpenSubmenu>,
    /// The pointer rests on a row: after a moment its submenu opens, or the open one closes.
    hover: Option<Task<()>>,
    /// Where the flyout's rows are scrolled to, in a window too low for them.
    scroll: ScrollHandle,
    /// The same for the submenu's.
    submenu_scroll: ScrollHandle,
    /// The submenu opened to the left when last drawn: the chevron points there.
    opens_left: Rc<Cell<bool>>,
}

impl SortOptions {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            closing: None,
            submenu: None,
            hover: None,
            scroll: ScrollHandle::new(),
            submenu_scroll: ScrollHandle::new(),
            opens_left: Rc::default(),
        }
    }

    /// The flyout is open.
    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }
}

/// How wide the flyout is and its rows' parts, for the language shown.
struct Widths {
    flyout: Pixels,
    /// The labels of "Group by" and "Folders": as wide as the longer one.
    label: Pixels,
    /// What the values have, between the labels and the chevrons.
    value: Pixels,
}

/// What the flyout's width holds besides the labels and the values: its padding, the row's part
/// left of the names, the gap to the values, and the gap and the chevron after them.
fn around_values() -> Pixels {
    theme::s_8() * 2.
        + names_left()
        + value_gap()
        + theme::s_8()
        + theme::icon() * (1. - CHEVRON_BLANK)
        + theme::s_8()
}

/// The widths for a folder that offers `columns`, from its texts in the language shown: the
/// labels the longer one's, the values the longest any of them can show.
fn widths(columns: &[SortColumn], window: &Window) -> Widths {
    let wide =
        |text: &str| super::details::text_width(window, text, theme::fs_14(), FontWeight::NORMAL);
    let label = wide(&SortSubmenu::Group.label()).max(wide(&SortSubmenu::Folders.label()));
    let label = (label.ceil() + px(1.)).min(theme::width_for_text(LABEL_MAX_W));
    let value = group_picks(columns)
        .into_iter()
        .filter(|pick| *pick != GroupPick::FoldersOwn)
        .map(|pick| wide(&pick.label()))
        .chain(FOLDER_ORDERS.map(|order| wide(&folder_order_label(order))))
        .max()
        .unwrap_or_default();
    let around = around_values();
    let flyout = (around + label + value.ceil() + px(1.)).clamp(
        theme::width_for_text(FLYOUT_W.0),
        theme::width_for_text(FLYOUT_W.1),
    );
    Widths {
        flyout,
        label,
        value: flyout - around - label,
    }
}

/// A choice's row as drawn: its element id, test selector, name and what picking it does.
struct ChoiceRow {
    id: ElementId,
    selector: String,
    label: Cow<'static, str>,
    choice: Choice,
}

impl ChoiceRow {
    fn column(column: SortColumn) -> Self {
        Self {
            id: ("sort-by", column as usize).into(),
            selector: format!("sort-by-{}", column_key(column)),
            label: column_label(column),
            choice: Choice::SortBy(column),
        }
    }

    fn group(pick: GroupPick) -> Self {
        let (id, selector): (ElementId, String) = match pick {
            GroupPick::Off => ("group-off".into(), "group-off".to_owned()),
            GroupPick::BySort => ("group-by-sort".into(), "group-by-sort".to_owned()),
            GroupPick::By(column) => (
                ("group-by", column as usize).into(),
                format!("group-by-{}", column_key(column)),
            ),
            GroupPick::FoldersOwn => ("folders-own-group".into(), "folders-own-group".to_owned()),
        };
        Self {
            id,
            selector,
            label: pick.label(),
            choice: pick.choice(),
        }
    }

    fn folders(order: FolderOrder) -> Self {
        Self {
            id: ("folder-order", order as usize).into(),
            selector: format!("folder-order-{}", folder_order_key(order)),
            label: folder_order_label(order),
            choice: Choice::FolderOrder(order),
        }
    }
}

impl Explorer {
    /// The columns this folder can be sorted and grouped by, in the order of [`SORT_COLUMNS`].
    /// A server and an archive list no created time, no picture sizes, no lengths and no bitrates
    /// (reading those would download or unpack every file), so there they are left out of the
    /// flyout, the menus and the headers.
    pub(crate) fn sort_columns(&self) -> Vec<SortColumn> {
        SORT_COLUMNS
            .into_iter()
            .filter(|column| self.sort_offered(*column))
            .collect()
    }

    /// Whether the folder can be sorted by `column` (see [`Self::sort_columns`]).
    pub(super) fn sort_offered(&self, column: SortColumn) -> bool {
        !(self.off_disk()
            && matches!(
                column,
                SortColumn::Created
                    | SortColumn::Dimensions
                    | SortColumn::Length
                    | SortColumn::Bitrate
            ))
    }

    /// Opens or closes the flyout from the keyboard or a screen reader: open, it takes the focus
    /// on the column sorted by.
    fn toggle_sort_options_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sort_options(cx);
        let at = self
            .sort_columns()
            .iter()
            .position(|c| *c == self.sort.column)
            .unwrap_or(0);
        if self.sort_options.open {
            let child = child_at(Choice::SortBy(self.sort.column), at);
            self.sort_options.scroll.scroll_to_item(child);
        }
        self.flyout_by_key(self.sort_options.open, at, "sort-options", window, cx);
    }

    /// Opens or closes the flyout.
    pub(super) fn toggle_sort_options(&mut self, cx: &mut Context<Self>) {
        if !self.close_sort_options(cx) {
            // One flyout at a time.
            self.close_view_options(cx);
            let options = &mut self.sort_options;
            options.open = true;
            options.closing = None;
            options.submenu = None;
            options.scroll = ScrollHandle::new();
            cx.notify();
        }
    }

    /// Closes the flyout (it fades out); returns whether it was open.
    pub(super) fn close_sort_options(&mut self, cx: &mut Context<Self>) -> bool {
        self.sort_options.hover = None;
        if !std::mem::take(&mut self.sort_options.open) {
            return false;
        }
        crate::motion::Leaving::start(self, (), |this| &mut this.sort_options.closing, cx);
        cx.notify();
        true
    }

    /// Esc: closes the flyout's submenu, or else the flyout; returns whether it closed either.
    pub(super) fn escape_sort_options(&mut self, cx: &mut Context<Self>) -> bool {
        self.close_sort_submenu(cx) || self.close_sort_options(cx)
    }

    /// Closes the flyout's submenu, the keyboard going back to its row if it was in it; returns
    /// whether one was open.
    pub(super) fn close_sort_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.sort_options.open || self.sort_options.submenu.is_none() {
            return false;
        }
        self.show_sort_submenu(None, false, cx);
        true
    }

    /// Opens submenu `of`: with the keyboard in it on its current choice (`keys`), or for the
    /// pointer.
    pub(super) fn open_sort_submenu(
        &mut self,
        of: SortSubmenu,
        keys: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_sort_submenu(Some(of), keys, cx);
    }

    /// Shows submenu `to`, or none. The keyboard leaves a submenu it was in for that submenu's
    /// row, and goes into the new one with `keys`.
    fn show_sort_submenu(&mut self, to: Option<SortSubmenu>, keys: bool, cx: &mut Context<Self>) {
        self.sort_options.hover = None;
        let was = self.sort_options.submenu.take();
        if let Some(was) = was.filter(|was| was.keys) {
            self.flyout.at = self.sort_choice_ix(Choice::Submenu(was.of));
        }
        if let Some(of) = to {
            if was.is_none_or(|was| was.of != of) {
                self.sort_options.submenu_scroll = ScrollHandle::new();
            }
            self.sort_options.submenu = Some(OpenSubmenu { of, keys });
            if keys {
                let choices = submenu_choices(of, &self.sort_columns());
                // On the choice in use; folders as a group of their own is a switch beside it.
                let at = choices
                    .iter()
                    .position(|c| *c != Choice::FoldersOwnGroup && self.sort_choice_on(*c))
                    .unwrap_or(0);
                self.flyout.at = at;
                let child = choices.get(at).map_or(0, |choice| child_at(*choice, at));
                self.sort_options.submenu_scroll.scroll_to_item(child);
            }
        }
        cx.notify();
    }

    /// A screen reader opened or closed submenu `of`: as Enter on its row and Esc in it do. The
    /// flyout takes the keyboard if it hasn't it.
    fn toggle_sort_submenu_by_key(
        &mut self,
        of: SortSubmenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.sort_choice_ix(Choice::Submenu(of));
        if self.flyout_held(window) {
            self.flyout.at = at;
        } else {
            self.flyout_by_key(true, at, "sort-options", window, cx);
        }
        if self.sort_options.submenu.is_some_and(|open| open.of == of) {
            self.close_sort_submenu(cx);
        } else {
            self.open_sort_submenu(of, true, cx);
        }
    }

    /// The pointer came onto a row that opens `want` (`None`: one that opens nothing): after the
    /// context menu's delay its submenu opens, or the open one closes, so moving across to a
    /// submenu over another row doesn't close it (`explorer/menu/keys.rs`).
    fn hover_sort_row(&mut self, want: Option<SortSubmenu>, cx: &mut Context<Self>) {
        let open = self.sort_options.submenu.map(|open| open.of);
        if !self.sort_options.open || want == open {
            self.sort_options.hover = None;
            return;
        }
        self.sort_options.hover = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(super::menu::SUBMENU_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sort_options.open {
                    this.show_sort_submenu(want, false, cx);
                }
            });
        }));
    }

    /// What the pointer coming onto a row that opens `want` does ([`Self::hover_sort_row`]).
    fn hovering(
        want: Option<SortSubmenu>,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.hover_sort_row(want, cx);
            }
        })
    }

    /// The choices the keyboard goes through: the submenu's while it is in one, else the
    /// flyout's.
    pub(super) fn sort_flyout_choices(&self) -> Vec<Choice> {
        let columns = self.sort_columns();
        match self.sort_options.submenu.filter(|open| open.keys) {
            Some(open) => submenu_choices(open.of, &columns),
            None => sort_choices(&columns),
        }
    }

    /// Where `choice` is among the flyout's own choices.
    fn sort_choice_ix(&self, choice: Choice) -> usize {
        sort_choices(&self.sort_columns())
            .iter()
            .position(|c| *c == choice)
            .unwrap_or(0)
    }

    /// Whether `choice` is the one in use (for folders as a group of their own: on).
    fn sort_choice_on(&self, choice: Choice) -> bool {
        let grouping = self.group_choice();
        match choice {
            Choice::SortBy(column) => self.sort.column == column,
            Choice::SortOrder(ascending) => self.sort.ascending == ascending,
            Choice::FolderOrder(order) => self.folder_order() == order,
            Choice::GroupOff => !grouping.on,
            Choice::GroupBy(by) => grouping.on && grouping.by == by,
            Choice::FoldersOwnGroup => grouping.folders_own,
            _ => false,
        }
    }

    /// Whether picking `choice` can change the list: folders as a group of their own only where the
    /// grouping would put them elsewhere (#1814). Greyed out otherwise.
    pub(super) fn sort_choice_usable(&self, choice: Choice) -> bool {
        choice != Choice::FoldersOwnGroup || self.group_choice().folders_own_counts(&self.sort)
    }

    /// What submenu `of`'s row shows as its current choice.
    fn sort_submenu_value(&self, of: SortSubmenu) -> Cow<'static, str> {
        match of {
            SortSubmenu::Group => {
                let grouping = self.group_choice();
                let pick = match (grouping.on, grouping.by) {
                    (false, _) => GroupPick::Off,
                    (true, None) => GroupPick::BySort,
                    (true, Some(column)) => GroupPick::By(column),
                };
                pick.label()
            }
            SortSubmenu::Folders => folder_order_label(self.folder_order()),
        }
    }

    /// Up or Down from choice `at` of `choices`: the two directions are one row, entered on the
    /// one in use. The ends don't wrap round.
    pub(super) fn sort_flyout_step(&self, choices: &[Choice], at: usize, down: bool) -> usize {
        let last = choices.len().saturating_sub(1);
        let next = |ix: usize| {
            if down {
                (ix + 1).min(last)
            } else {
                ix.saturating_sub(1)
            }
        };
        let direction = |ix: usize| matches!(choices.get(ix), Some(Choice::SortOrder(_)));
        let mut to = next(at);
        if direction(at) && direction(to) {
            to = next(to);
        }
        if direction(to) && !direction(at) {
            let in_use = Choice::SortOrder(self.sort.ascending);
            return choices.iter().position(|c| *c == in_use).unwrap_or(to);
        }
        to
    }

    /// Left or Right (`right`) on choice `on`: between the two directions, into a submenu from
    /// its row, and out of a submenu back to its row.
    pub(super) fn sort_flyout_sideways(&mut self, on: Choice, right: bool, cx: &mut Context<Self>) {
        match on {
            Choice::Submenu(of) if right => self.open_sort_submenu(of, true, cx),
            Choice::SortOrder(_) => {
                self.flyout.at = self.sort_choice_ix(Choice::SortOrder(!right));
                cx.notify();
            }
            _ if !right => {
                self.close_sort_submenu(cx);
            }
            _ => {}
        }
    }

    /// The keyboard moved to another of `choices`: a submenu the pointer opened closes as it
    /// moves on in the flyout, and the choice is scrolled into view.
    pub(super) fn sort_flyout_moved(&mut self, choices: &[Choice], cx: &mut Context<Self>) {
        let in_submenu = self.sort_options.submenu.is_some_and(|open| open.keys);
        if !in_submenu {
            self.close_sort_submenu(cx);
        }
        let at = self.flyout.at;
        let Some(&choice) = choices.get(at) else {
            return;
        };
        let scroll = if in_submenu {
            &self.sort_options.submenu_scroll
        } else {
            &self.sort_options.scroll
        };
        scroll.scroll_to_item(child_at(choice, at));
    }

    /// A column picked in the flyout or the background menu: a plain click on its header (it
    /// starts in its own direction, further keys are dropped). The column already sorted by turns
    /// the other way, as in both of File Explorer's Sort menus.
    pub(super) fn pick_sort_column(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        let sort = self.sort.toggled(column);
        self.set_sort(sort, cx);
    }

    /// Ascending or Descending picked: the primary key turns that way; any further keys stay, as
    /// with Shift+click on the primary header.
    pub(super) fn pick_sort_direction(&mut self, ascending: bool, cx: &mut Context<Self>) {
        if self.sort.ascending == ascending {
            return;
        }
        let sort = SortSpec {
            ascending,
            ..self.sort
        };
        self.set_sort(sort, cx);
    }

    /// The Sort button with the open flyout under it. Beside the sort icon, a small arrow shows
    /// the direction, as in the column headers.
    pub(super) fn render_sort_options(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.sort_options.open;
        // Up for ascending, as the header's arrow.
        let turn = if self.sort.ascending {
            -std::f32::consts::FRAC_PI_2
        } else {
            std::f32::consts::FRAC_PI_2
        };
        let arrow = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .flex_none()
            .text_color(if open {
                theme::text()
            } else {
                theme::text_subtle()
            })
            .with_transformation(gpui::Transformation::rotate(gpui::radians(turn)));
        let button = div()
            .id("sort-options")
            .debug_selector(|| "sort-options".to_owned())
            .a11y_button(t!("view.sort"))
            .a11y_open_close(open, cx.entity().downgrade(), |this, window, cx| {
                this.toggle_sort_options_by_key(window, cx);
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(theme::s_2())
            .h(theme::h_ctl_sm())
            .px(theme::s_6())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .child(
                svg()
                    .path(Icon::Sort.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(if open {
                        theme::text()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .child(arrow)
            // Opens on press, like a menu; the scrim closes it again.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_sort_options(cx);
                    this.flyout_return("sort-options", window, cx);
                }),
            )
            .toolbar_menu("sort-options", {
                let this = cx.entity().downgrade();
                move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle_sort_options_by_key(window, cx));
                }
            })
            .when(!open, |d| d.tooltip_below(t!("view.sort")));
        let mut root = div().relative().flex_none().child(button);
        if open {
            let viewport = window.viewport_size();
            let scrim = deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("sort-options-scrim")
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.close_sort_options(cx);
                                this.flyout_return("sort-options", window, cx);
                            }),
                        ),
                ),
            )
            .with_priority(1);
            let panel = crate::motion::appear(
                div().child(self.sort_options_panel(window, cx)),
                "sort-options-appear",
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(scrim).child(Self::view_options_flyout(panel));
        } else if let Some(ghost) = &self.sort_options.closing {
            let panel = crate::motion::leave(
                div().child(self.sort_options_panel(window, cx)),
                ghost.id("sort-options-leave"),
                0.,
                -crate::motion::NUDGE,
            );
            root = root.child(Self::view_options_flyout(panel));
        }
        root.into_any_element()
    }

    /// The flyout, and its submenu when one is open. They are one dialog for screen readers, which
    /// has the keys while the flyout has the keyboard.
    fn sort_options_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let offered = self.sort_columns();
        let choices = sort_choices(&offered);
        let submenu = self.sort_options.submenu;
        // With the keyboard in the submenu, it is on none of the flyout's own rows.
        let keys_here = submenu.is_none_or(|open| !open.keys);
        let mark = |choice: Choice| {
            if keys_here {
                self.flyout_mark(choices.iter().position(|c| *c == choice), window)
            } else {
                (false, false)
            }
        };
        let widths = widths(&offered, window);
        let names_room = widths.flyout - theme::s_8() * 2. - names_left() - theme::s_8();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(offered.len() + 5);
        rows.push(heading(t!("settings.sort_by")));
        for column in offered.iter().copied() {
            let mark = mark(Choice::SortBy(column));
            let row = self.choice_row(ChoiceRow::column(column), mark, names_room, window, cx);
            rows.push(row.on_hover(Self::hovering(None, cx)).into_any_element());
        }
        rows.push(self.direction_buttons(names_room, &mark, window, cx));
        rows.push(separator().into_any_element());
        // Where the row whose submenu is open is drawn, for the submenu to open beside it.
        let opener = Rc::new(Cell::new(Bounds::default()));
        for of in [SortSubmenu::Group, SortSubmenu::Folders] {
            let mark = mark(Choice::Submenu(of));
            rows.push(self.opener_row(of, &widths, mark, &opener, window, cx));
        }
        let drawn_at = Rc::new(Cell::new(Bounds::default()));
        let flyout = surface(
            "sort-flyout",
            widths.flyout,
            &self.sort_options.scroll,
            rows,
            window,
        )
        .child(record_bounds(&drawn_at));
        let submenu = submenu
            .map(|open| self.render_sort_submenu(open, &offered, (drawn_at, opener), window, cx));
        div()
            .id("sort-options-panel")
            .a11y(gpui::Role::Dialog, t!("view.sort"))
            .map(|d| self.flyout_keys(self.sort_options.open, d, window, cx))
            .relative()
            .child(flyout)
            .children(submenu)
    }

    /// A choice in the flyout or a submenu: a check when it is the one in use, then its name,
    /// read as one of a group of choices, or as a check box for folders as a group of their own.
    /// `(claim, ring)`: the keyboard is on it (see `explorer/toolbar.rs`). A name longer than
    /// `room` ends in "…" and shows whole in a tooltip. One that would change nothing is grey
    /// ([`Self::sort_choice_usable`]).
    fn choice_row(
        &self,
        row: ChoiceRow,
        (claim, ring): Mark,
        room: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ChoiceRow {
            id,
            selector,
            label,
            choice,
        } = row;
        let checked = self.sort_choice_on(choice);
        let usable = self.sort_choice_usable(choice);
        // On or off, not one of a group of choices.
        let role = if choice == Choice::FoldersOwnGroup {
            gpui::Role::CheckBox
        } else {
            gpui::Role::RadioButton
        };
        let weight = if checked {
            theme::FW_STRONG
        } else {
            theme::fw_text()
        };
        let cut = super::details::text_width(window, &label, theme::fs_14(), weight) > room;
        let label = label.into_owned();
        let check_id = format!("{selector}-check");
        let text_id = format!("{selector}-text");
        div()
            .id(id)
            .debug_selector(move || selector)
            .a11y(role, label.clone())
            .aria_toggled(crate::a11y::toggled(checked))
            .a11y_disabled(!usable)
            .when(
                claim,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .when(ring, |d| d.shadow(crate::theme::focus_ring()))
            .when(cut, |d| d.tooltip(crate::workspace::tooltip(label.clone())))
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            // A menu row's height and corners: the flyout's choices are rows of a short list.
            .h(theme::h_ctl_md())
            .px(theme::s_8())
            .rounded(theme::r_8())
            .when(!usable, |d| d.text_color(theme::text_disabled()))
            .child(
                div().debug_selector(move || check_id).flex_none().child(
                    svg()
                        .path(Icon::Check.path())
                        .size(theme::icon())
                        .text_color(match (checked, usable) {
                            (true, true) => theme::signal(),
                            (true, false) => theme::text_disabled(),
                            (false, _) => theme::clear(),
                        }),
                ),
            )
            .child(
                div()
                    .debug_selector(move || text_id)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(checked, |d| d.font_weight(theme::FW_STRONG))
                    .child(label),
            )
            .when(usable, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_choice(choice, window, cx);
                    }))
            })
    }

    /// Ascending and Descending side by side, in a segmented control as wide as the names'
    /// `room`; a name too long for its half ends in "…" and shows whole in a tooltip.
    fn direction_buttons(
        &self,
        room: Pixels,
        mark: &dyn Fn(Choice) -> Mark,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Each has half the track, less its padding and the gap between them.
        let half = (room - theme::s_2() * 3.) * 0.5;
        let buttons = [true, false].map(|ascending| {
            let (key, label) = if ascending {
                ("ascending", t!("settings.ascending"))
            } else {
                ("descending", t!("settings.descending"))
            };
            let choice = Choice::SortOrder(ascending);
            let width =
                super::details::text_width(window, &label, theme::fs_12(), FontWeight::NORMAL);
            let tip = (width > half).then(|| label.to_string());
            super::viewopts::text_segment(
                (
                    ("sort-order", usize::from(ascending)).into(),
                    format!("sort-{key}"),
                    label,
                ),
                self.sort_choice_on(choice),
                mark(choice),
                theme::h_ctl_sm(),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_choice(choice, window, cx);
                }),
            )
            .on_hover(Self::hovering(None, cx))
            .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        });
        crate::components::Segmented::new()
            .into_div()
            .debug_selector(|| "sort-direction".to_owned())
            .flex_none()
            .ml(names_left())
            .mr(theme::s_8())
            .mt(theme::s_2())
            .children(buttons)
            .into_any_element()
    }

    /// The row that opens submenu `of`: its label, its current choice in grey and a chevron; read
    /// as a combo box with that choice, open or not. The labels of both rows are as wide, so the
    /// values start together. `opener`: where it is drawn while its submenu is open.
    fn opener_row(
        &self,
        of: SortSubmenu,
        widths: &Widths,
        (claim, ring): Mark,
        opener: &Rc<Cell<Bounds<Pixels>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.sort_options.submenu.is_some_and(|sub| sub.of == of);
        let (label, value) = (of.label(), self.sort_submenu_value(of));
        let cut = |text: &str, room: Pixels| {
            super::details::text_width(window, text, theme::fs_14(), FontWeight::NORMAL) > room
        };
        let tip = if cut(&label, widths.label) {
            Some(label.to_string())
        } else {
            cut(&value, widths.value).then(|| value.to_string())
        };
        let left = open && self.sort_options.opens_left.get();
        let key = of.key();
        let (label, value) = (label.into_owned(), value.into_owned());
        div()
            .id(("sort-submenu-row", of as usize))
            .debug_selector(move || format!("sort-submenu-{key}"))
            .a11y_combo_named(label.clone(), value.clone(), open)
            .a11y_open_close(open, cx.entity().downgrade(), move |this, window, cx| {
                this.toggle_sort_submenu_by_key(of, window, cx);
            })
            .when(
                claim,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .when(ring, |d| d.shadow(crate::theme::focus_ring()))
            .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_ctl_md())
            .pl(names_left())
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            // Lit while its submenu is open, as a menu's row is.
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .on_hover(Self::hovering(Some(of), cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.open_sort_submenu(of, false, cx);
            }))
            .when(open, |d| d.child(record_bounds(opener)))
            .child(
                div()
                    .debug_selector(move || format!("sort-submenu-{key}-label"))
                    .flex_none()
                    .w(widths.label)
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .debug_selector(move || format!("sort-submenu-{key}-value"))
                    .ml(value_gap())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::text_muted())
                    .child(value),
            )
            .child(
                div()
                    .debug_selector(move || format!("sort-submenu-{key}-chevron"))
                    .flex_none()
                    .ml(theme::s_8())
                    .mr(-(theme::icon() * CHEVRON_BLANK))
                    .child(super::menu::submenu_chevron(left)),
            )
            .into_any_element()
    }

    /// The open submenu, beside its row (`opener`) on the side of the flyout (`flyout`) that has
    /// room, its names as far into it as the flyout's are. Placed as it is drawn, once its size
    /// and its row's place are known.
    fn render_sort_submenu(
        &self,
        open: OpenSubmenu,
        offered: &[SortColumn],
        (flyout, opener): DrawnAt,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows_of: Vec<ChoiceRow> = match open.of {
            SortSubmenu::Group => group_picks(offered)
                .into_iter()
                .map(ChoiceRow::group)
                .collect(),
            SortSubmenu::Folders => FOLDER_ORDERS.into_iter().map(ChoiceRow::folders).collect(),
        };
        // As wide as its longest name needs in bold, as a checked one is drawn.
        let widest = rows_of
            .iter()
            .map(|row| {
                super::details::text_width(window, &row.label, theme::fs_14(), theme::FW_STRONG)
            })
            .max()
            .unwrap_or_default();
        let around = theme::s_8() * 2. + names_left() + theme::s_8();
        let width = (around + widest.ceil() + px(1.)).clamp(
            theme::width_for_text(SUBMENU_W.0),
            theme::width_for_text(SUBMENU_W.1),
        );
        let mut rows: Vec<AnyElement> = Vec::with_capacity(rows_of.len() + 2);
        for (ix, row) in rows_of.into_iter().enumerate() {
            let choice = row.choice;
            // Folders as a group of their own, a switch beside the choices.
            if choice == Choice::FoldersOwnGroup {
                rows.push(separator().into_any_element());
            }
            let mark = if open.keys {
                self.flyout_mark(Some(ix), window)
            } else {
                (false, false)
            };
            rows.push(
                self.choice_row(row, mark, width - around, window, cx)
                    .into_any_element(),
            );
            // Not grouped and by the sort's column, then the columns.
            if choice == Choice::GroupBy(None) {
                rows.push(separator().into_any_element());
            }
        }
        let panel = surface(
            "sort-submenu",
            width,
            &self.sort_options.submenu_scroll,
            rows,
            window,
        )
        .a11y(gpui::Role::Group, open.of.label())
        .on_hover(cx.listener(|this, hovered: &bool, _, _| {
            // The pointer made it into the submenu: the rows it crossed on the way don't
            // close it.
            if *hovered {
                this.sort_options.hover = None;
            }
        }));
        let panel = if self.sort_options.open {
            panel
                .with_animation(
                    ("sort-submenu-in", open.of as usize),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element()
        } else {
            // Fading out with the flyout, which `motion::leave` covers but not this.
            crate::motion::inert(panel)
        };
        beside(
            panel,
            (flyout, opener),
            Rc::clone(&self.sort_options.opens_left),
        )
    }
}

/// `panel`, a submenu, placed as it is drawn: beside the panel at `flyout` on the side with room
/// (`crate::popup::place_in_window`, as a context menu's submenu goes), its first row on the row
/// at `opener`, inside the window. Whether it went to the left goes to `opens_left`.
/// Where the flyout and the row a submenu opens from were drawn, as the last frame laid them out.
type DrawnAt = (Rc<Cell<Bounds<Pixels>>>, Rc<Cell<Bounds<Pixels>>>);

fn beside(panel: AnyElement, (flyout, opener): DrawnAt, opens_left: Rc<Cell<bool>>) -> AnyElement {
    canvas(
        move |_, window, cx| {
            let mut panel = panel;
            let viewport = window.viewport_size();
            let size = panel.layout_as_root(
                gpui::size(
                    AvailableSpace::Definite(viewport.width),
                    AvailableSpace::Definite(viewport.height),
                ),
                window,
                cx,
            );
            let room = Bounds::new(gpui::Point::default(), viewport).inset(theme::s_8());
            // Its rows are as far below its top as the flyout's are below its own.
            let top = opener.get().top() - theme::s_8();
            let (at, left) = crate::popup::place_in_window(flyout.get(), top, size, room);
            if opens_left.replace(left) != left {
                // The chevron turns the next frame.
                window.request_animation_frame();
            }
            panel.prepaint_at(at, window, cx);
            panel
        },
        |_, mut panel, window, cx| panel.paint(window, cx),
    )
    .absolute()
    .into_any_element()
}

/// A panel of the flyout or of its submenu, `width` wide. Its rows scroll in `scroll` in a window
/// too low for them.
fn surface(
    id: &'static str,
    width: Pixels,
    scroll: &ScrollHandle,
    rows: Vec<AnyElement>,
    window: &Window,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .occlude()
        .relative()
        .w(width)
        .max_h(window.viewport_size().height - theme::s_8() * 2.)
        .p(theme::s_8())
        .flex()
        .flex_col()
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_3())
        .text_size(theme::fs_14())
        .text_color(theme::text())
        .child(
            div()
                .id("rows")
                .min_h_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(rows),
        )
}

/// Sets `at` to where its parent is drawn, as it is drawn.
fn record_bounds(at: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement + use<> {
    let at = Rc::clone(at);
    canvas(move |bounds, _, _| at.set(bounds), |_, (), _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// The flyout's heading, where the names start.
fn heading(text: Cow<'static, str>) -> AnyElement {
    div()
        .debug_selector(|| "sort-heading".to_owned())
        .flex_none()
        .ml(names_left())
        .pt(theme::s_4())
        .min_w_0()
        .truncate()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(text.into_owned())
        .into_any_element()
}

/// A hairline between the flyout's sections.
fn separator() -> Div {
    div()
        .flex_none()
        .my(theme::s_4())
        .h(px(1.))
        .bg(theme::line())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The "Group by" submenu's choices, in the keyboard's order, are the "Group by" list that
    /// Settings' default grouping offers (#1748, #1749): one list for both.
    #[test]
    fn the_flyout_and_settings_share_the_group_by_list() {
        let picks = group_picks(&SORT_COLUMNS);
        let grouping = submenu_choices(SortSubmenu::Group, &SORT_COLUMNS);
        assert!(
            grouping
                .iter()
                .zip(&picks)
                .all(|(choice, pick)| *choice == pick.choice()),
            "the same entries in the same order"
        );
        assert_eq!(picks.len(), SORT_COLUMNS.len() + 3);
        assert_eq!(grouping.len(), picks.len());
        assert!(grouping[0] == Choice::GroupOff && grouping[1] == Choice::GroupBy(None));
        assert!(grouping[grouping.len() - 1] == Choice::FoldersOwnGroup);
    }

    /// Each choice's row is the child of the scroll area that the keyboard scrolls into view:
    /// counted past the heading, the lines and the direction buttons, which are one child.
    #[test]
    fn the_keyboard_scrolls_to_the_row_it_is_on() {
        let columns = [SortColumn::Name, SortColumn::Size];
        // Heading, Name, Size, the directions, a line, Group by, Folders.
        let flyout: Vec<usize> = sort_choices(&columns)
            .iter()
            .enumerate()
            .map(|(at, choice)| child_at(*choice, at))
            .collect();
        assert_eq!(flyout, [0, 2, 3, 3, 5, 6]);
        // None, Same as sort, a line, Name, Size, a line, folders apart.
        let group: Vec<usize> = submenu_choices(SortSubmenu::Group, &columns)
            .iter()
            .enumerate()
            .map(|(at, choice)| child_at(*choice, at))
            .collect();
        assert_eq!(group, [0, 1, 3, 4, 6]);
    }
}

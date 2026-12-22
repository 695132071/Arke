// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The sidebar's bottom row: Settings, the saved workspaces with "+" to save the tabs as one, the
//! Shelf and the Recycle Bin, as icons. It stays while the places and tabs above it scroll, and
//! is the same with the tabs in the sidebar and on top; the collapsed sidebar stacks the same
//! buttons at its foot (`rail.rs`). The Shelf and the Recycle Bin can be moved up among the
//! sections (`layout::move_foot`), and are drawn there then.
//!
//! A click on another workspace's icon goes to it; on the current one's (or the tabs' heading) it
//! opens the list of them all. A picture, an icon, a program or a shortcut let go on an icon
//! becomes it (`workspace_icon.rs`).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, ElementId, MouseButton, MouseDownEvent,
    Pixels, SharedString, Stateful, canvas, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::menu::MenuAt;
use super::{FileDropTarget as _, Sidebar, SidebarAction, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::Target as DropTarget;
use crate::explorer::{Added, DropPlace, drop_over};
use crate::layout::Item;
use crate::layout::marks::{self, Mark};
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore};
use crate::settings::SettingsStore;
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::pages::PageKind;
use crate::workspace::sidebar_keys::{Expand, NavRow, Open, RowMenu};
use crate::workspace_icon::{self, WorkspaceIcon};

/// Where the buttons are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum Shape {
    /// Side by side at the foot of the full sidebar.
    Row,
    /// One above the other in the collapsed one.
    Rail,
}

impl Shape {
    /// The side of a button.
    fn side(self) -> Pixels {
        match self {
            Self::Row => theme::h_row_side(),
            Self::Rail => px(crate::workspace::rail::BUTTON),
        }
    }

    /// The width of a workspace's button: closer together in the row, where they share the room
    /// beside the other buttons.
    fn workspace_w(self) -> Pixels {
        match self {
            Self::Row => (self.side() - theme::s_4()).max(theme::icon() + theme::s_8()),
            Self::Rail => self.side(),
        }
    }
}

/// Where a control was drawn last, for the list that opens at it.
#[derive(Clone, Default)]
pub(in crate::workspace) struct Place(Rc<Cell<Option<Bounds<Pixels>>>>);

impl Place {
    /// Notes the bounds of the element it is put in (which must be `relative`).
    pub(super) fn noted(&self) -> impl IntoElement + use<> {
        let at = Rc::clone(&self.0);
        canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| {})
            .absolute()
            .top_0()
            .left_0()
            .size_full()
    }

    fn get(&self) -> Option<Bounds<Pixels>> {
        self.0.get()
    }
}

/// What a button is: its element id and test selector, and its name.
struct Button {
    id: ElementId,
    selector: String,
    label: SharedString,
    /// What it stands for is shown now: raised.
    lit: bool,
}

/// The Shelf's or the Recycle Bin's events, wherever their button or row is drawn.
pub(super) fn recycle_events<E: InteractiveElement + StatefulInteractiveElement>(
    el: E,
    sidebar: &Sidebar,
) -> E {
    el.on_click(sidebar.on_window(|this, e: &ClickEvent, window, cx| {
        if !this.ctrl_clicked_page(PageKind::Recycle, e.modifiers(), window, cx) {
            this.open_recycle(false, window, cx);
        }
    }))
    .on_mouse_down(
        MouseButton::Middle,
        sidebar.on_window(|this, e: &MouseDownEvent, window, cx| {
            this.open_page_in_background(PageKind::Recycle, e.modifiers.control, window, cx);
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        sidebar.on_window(|this, e: &MouseDownEvent, _, cx| {
            this.open_sidebar_menu(e.position, super::recycle_menu(cx), cx);
        }),
    )
}

impl Sidebar {
    /// A button of the row, with `icon` in it.
    fn foot_button(button: Button, shape: Shape, icon: AnyElement) -> Stateful<Div> {
        let Button {
            id,
            selector,
            label,
            lit,
        } = button;
        let selector = match shape {
            Shape::Row => selector,
            Shape::Rail => format!("rail {label}"),
        };
        div()
            .id(id)
            .debug_selector(move || selector)
            .a11y_button(label)
            .aria_selected(lit)
            .relative()
            .size(shape.side())
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(lit, |d| {
                d.bg(theme::here_fill()).shadow(theme::elev_thumb())
            })
            .when(!lit, |d| d.hover(|s| s.bg(theme::wash())))
            .child(icon)
    }

    /// `el` for the keyboard and screen readers, in the full sidebar: the collapsed one's column
    /// takes no keys.
    fn foot_keys(
        &self,
        el: Stateful<Div>,
        shape: Shape,
        key: &str,
        open: Open,
        menu: Option<RowMenu>,
    ) -> AnyElement {
        self.foot_keys_folding(el, shape, key, open, menu, None)
    }

    /// The same for a button that opens something over the row: whether it is open, and what
    /// opens and closes it.
    fn foot_keys_folding(
        &self,
        el: Stateful<Div>,
        shape: Shape,
        key: &str,
        open: Open,
        menu: Option<RowMenu>,
        fold: Option<(bool, Expand)>,
    ) -> AnyElement {
        if shape == Shape::Rail {
            return el.into_any_element();
        }
        self.nav_row(
            el,
            SharedString::from(key.to_owned()),
            false,
            move || {
                let (expanded, expand) = fold.unzip();
                NavRow {
                    depth: 0,
                    expanded,
                    open,
                    expand,
                    menu,
                    pin: None,
                    section: None,
                }
            },
            self.workspace.clone(),
        )
        .into_any_element()
    }

    /// How large the icon of the place `key`, which files can be let go on, is drawn, `size` at
    /// rest: it grows while a drag it takes is over it, and springs back.
    pub(super) fn swollen(&self, key: &SharedString, size: Pixels, cx: &App) -> Pixels {
        let (scale, moving) = self.swell.scale(key, drop_over(key, cx));
        if moving {
            self.frame_wanted.set(true);
        }
        size * scale
    }

    /// What is under the lists of the full sidebar, each a child of its column: the open Shelf's
    /// card, which the lists give way to, and the bottom row.
    pub(super) fn render_foot(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let items = Self::foot_items(cx);
        let shelf_here = items.contains(&(Item::Shelf, false));
        let mut out = Vec::with_capacity(2);
        if self.shelf_open && shelf_here {
            out.push(self.render_shelf_panel(cx));
        }
        out.push(self.render_foot_row(items, out.is_empty(), cx));
        out
    }

    /// The bottom row, with its `items`. `alone`: no card over it.
    fn render_foot_row(
        &self,
        items: Vec<(Item, bool)>,
        alone: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let marked = |d: Div| marks::mark(d, Mark::SidebarFoot);
        div()
            .when(alone, gpui::Styled::mt_auto)
            .flex()
            .flex_col()
            .flex_none()
            .gap(theme::s_4())
            // Its bottom lines up with the paper's.
            .pb(theme::paper_gap())
            // A downloaded update waits: its restart, over the row while it does.
            .children(crate::workspace::update_page::restart_badge(cx).map(|badge| {
                div().flex().flex_none().child(badge)
            }))
            .child(
                marked(div())
                    .debug_selector(|| "sidebar-foot".to_owned())
                    .relative()
                    .flex()
                    .items_center()
                    .gap(theme::s_2())
                    .child(self.foot_settings(Shape::Row, cx))
                    .child(self.foot_workspaces_row(cx))
                    .children(items.into_iter().map(|(item, hidden)| {
                        let button = match item {
                            Item::Shelf => self.foot_shelf(Shape::Row, cx),
                            _ => self.foot_recycle(Shape::Row, cx),
                        };
                        // While the layout editor is open a hidden one is drawn where it was.
                        div()
                            .when(hidden, |d| d.opacity(0.4))
                            .child(button)
                            .into_any_element()
                    })),
            )
            .into_any_element()
    }

    /// The Shelf and the Recycle Bin where they have the bottom row, and whether each is hidden
    /// (only drawn while the layout editor is open).
    pub(in crate::workspace) fn foot_items(cx: &App) -> Vec<(Item, bool)> {
        let Some(store) = SettingsStore::try_global(cx) else {
            return Vec::new();
        };
        let s = &store.read(cx).settings;
        crate::layout::foot(s)
            .into_iter()
            .map(|item| (item, crate::layout::is_hidden(item, s)))
            .filter(|(_, hidden)| !hidden || marks::on())
            .collect()
    }

    /// What a resting drag is told of the Shelf, beside its button.
    fn shelf_hint(&self, shape: Shape, cx: &App) -> Option<AnyElement> {
        let hint = self.shelf_drag_hint(cx)?;
        let (place, anchor) = match shape {
            Shape::Row => (div().top_0().right_0(), gpui::Anchor::BottomRight),
            Shape::Rail => (div().top_0().left_full(), gpui::Anchor::TopLeft),
        };
        Some(
            place
                .absolute()
                .child(gpui::deferred(
                    gpui::anchored()
                        .anchor(anchor)
                        .snap_to_window_with_margin(theme::s_8())
                        .child(div().p(theme::s_4()).child(hint)),
                ))
                .into_any_element(),
        )
    }

    /// Settings: a dot on it says there is news of an update.
    pub(in crate::workspace) fn foot_settings(&self, shape: Shape, cx: &App) -> AnyElement {
        let open = self.props.settings_open;
        let title = t!("settings.title").into_owned();
        let label = if crate::update::UpdateState::has_news(cx) {
            crate::a11y::item_label(&title, &[t!("update.badge")])
        } else {
            title
        };
        let tip = crate::commands::with_key(&label, "open_settings", cx);
        let id = match shape {
            Shape::Row => "open-settings",
            Shape::Rail => "rail-settings",
        };
        let toggle =
            move |this: &mut Workspace, window: &mut gpui::Window, cx: &mut Context<Workspace>| {
                use crate::workspace::settings_panel::{CloseSettings, OpenSettings};
                if open {
                    this.close_settings(&CloseSettings, window, cx);
                } else {
                    this.open_settings(&OpenSettings, window, cx);
                }
            };
        let button = Button {
            id: id.into(),
            selector: "open-settings".to_owned(),
            label: label.into(),
            lit: open,
        };
        let el = Self::foot_button(button, shape, glyph(Icon::Settings, open))
            .children(crate::workspace::rail::update_dot(cx))
            .tooltip(crate::workspace::tooltip(tip))
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                // Ctrl: a new tab behind, as for a folder (#591), and never closes it.
                if !this.ctrl_clicked_page(PageKind::Settings, e.modifiers(), window, cx) {
                    toggle(this, window, cx);
                }
            }))
            // Middle click opens it in a new tab behind (#599).
            .on_mouse_down(
                MouseButton::Middle,
                self.on_window(|this, e: &MouseDownEvent, window, cx| {
                    let ctrl = e.modifiers.control;
                    this.open_page_in_background(PageKind::Settings, ctrl, window, cx);
                }),
            );
        self.foot_keys(el, shape, "settings", Rc::new(toggle), None)
    }

    /// The Recycle Bin: what is let go on it is deleted.
    pub(in crate::workspace) fn foot_recycle(&self, shape: Shape, cx: &App) -> AnyElement {
        let open = self.props.recycle_open;
        let bin = crate::recycle_bin::bin_icon(cx);
        let (id, name) = match shape {
            Shape::Row => ("open-recycle", "sidebar-bin"),
            Shape::Rail => ("rail-recycle", "rail-bin"),
        };
        let key = SharedString::from("foot-recycle");
        let icon = div()
            .debug_selector(move || format!("{name} {bin:?}"))
            .child(sized(bin, self.swollen(&key, theme::icon(), cx), open))
            .into_any_element();
        let label = SharedString::from(t!("recycle.title").into_owned());
        let button = Button {
            id: id.into(),
            selector: "open-recycle".to_owned(),
            label: label.clone(),
            lit: open,
        };
        let place = DropPlace::new(
            DropTarget::RecycleBin,
            Workspace::tab_target(&self.workspace),
        )
        .key(key);
        let el = recycle_events(Self::foot_button(button, shape, icon), self)
            .map(|d| marks::mark(d, Mark::Item(Item::RecycleBin)))
            .tooltip(crate::workspace::tooltip(label.to_string()))
            .with_file_drop(place, cx);
        self.foot_keys(
            el,
            shape,
            "recycle",
            Rc::new(|this, window, cx| this.open_recycle(false, window, cx)),
            Some(Rc::new(|_, cx| super::recycle_menu(cx))),
        )
    }

    /// The Shelf, with how many items it holds: a click opens it over the row (from the collapsed
    /// sidebar, in the full one over the content).
    pub(in crate::workspace) fn foot_shelf(&self, shape: Shape, cx: &App) -> AnyElement {
        let held = crate::shelf::ShelfStore::global_ref(cx).map_or(0, |s| s.shelf().len());
        let open = self.shelf_open && shape == Shape::Row;
        let (id, key) = match shape {
            Shape::Row => ("shelf-row", "shelf"),
            Shape::Rail => ("rail-shelf", "rail-shelf"),
        };
        let key = SharedString::from(key);
        let title = t!("shelf.title");
        let label = if held > 0 {
            let count = arke_core::format::format_count(held);
            crate::a11y::item_label(&title, &[count])
        } else {
            title.clone().into_owned()
        };
        let tip = if held > 0 {
            title.clone().into_owned()
        } else {
            crate::workspace::shelf_view::shelf_tip(cx)
        };
        let icon = div()
            // Nothing on it: there, but quiet.
            .when(held == 0 && !open, |d| d.opacity(0.6))
            .debug_selector(|| "shelf-icon".to_owned())
            .child(sized(Icon::Shelf, self.swollen(&key, theme::icon(), cx), open))
            .into_any_element();
        let button = Button {
            id: id.into(),
            selector: "shelf-row".to_owned(),
            // The collapsed sidebar's buttons go by their name alone.
            label: match shape {
                Shape::Row => label.into(),
                Shape::Rail => title.into_owned().into(),
            },
            lit: open,
        };
        let show = move |this: &mut Workspace, cx: &mut Context<Workspace>| {
            if shape == Shape::Row {
                this.toggle_shelf(cx);
            } else {
                this.show_shelf_over(cx);
            }
        };
        let el = Self::foot_button(button, shape, icon)
            .map(|d| marks::mark(d, Mark::Item(Item::Shelf)))
            .aria_expanded(open)
            .when(held > 0, |d| d.child(count_badge(held)))
            .children(self.shelf_hint(shape, cx))
            .tooltip(crate::workspace::tooltip(tip))
            .on_click(self.on_window(move |this, _: &ClickEvent, _, cx| show(this, cx)))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    this.open_shelf_menu(e.position, cx);
                }),
            )
            // Files let go on it join the shelf; nothing is copied or moved.
            .with_file_drop(
                Workspace::shelf_drop_place(&key, self.workspace.clone()),
                cx,
            );
        let fold: Expand = Rc::new(move |this, want, cx| {
            if want != open {
                show(this, cx);
            }
        });
        self.foot_keys_folding(
            el,
            shape,
            crate::workspace::shelf_view::SHELF_ROW,
            Rc::new(move |this, _, cx| show(this, cx)),
            Some(Rc::new(|this, cx| this.shelf_menu(cx))),
            Some((open, fold)),
        )
    }

    /// The room between Settings and the Shelf: the workspaces' icons, which scroll with the
    /// wheel when they don't fit, then "+". Without any, "+" alone in the middle.
    fn foot_workspaces_row(&self, cx: &App) -> AnyElement {
        let icons = self.foot_workspaces(Shape::Row, cx);
        let none = icons.is_empty();
        self.reveal_current_workspace(cx);
        let current = self.current_in_foot(cx);
        let icons = icons.into_iter().enumerate().map(|(ix, icon)| {
            if current != Some(ix) && self.more_beyond(ix) {
                let faint = div().flex_none().opacity(0.5);
                faint.child(icon).into_any_element()
            } else {
                icon
            }
        });
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme::s_2())
            .when(none, gpui::Styled::justify_center)
            .when(!none, |d| {
                d.child(
                    div()
                        .id("foot-workspaces")
                        .debug_selector(|| "foot-workspaces".to_owned())
                        .a11y(gpui::Role::Group, t!("workspaces.title"))
                        .flex_initial()
                        .min_w_0()
                        // The raised one's edge is drawn outside it.
                        .p(px(2.))
                        .m(px(-2.))
                        .flex()
                        .gap(theme::s_2())
                        .overflow_x_scroll()
                        .track_scroll(&self.foot_scroll)
                        .children(icons),
                )
            })
            .children(self.foot_save(Shape::Row, cx))
            .into_any_element()
    }

    /// Whether the icon at `ix` was the last one in view on a side with more to scroll to: it is
    /// drawn fainter, as nothing else tells that there are more.
    fn more_beyond(&self, ix: usize) -> bool {
        let scroll = &self.foot_scroll;
        let room = scroll.bounds();
        // Laid out unscrolled, and the wheel may have pushed past the ends (`fading_list`).
        let offset = scroll.offset().x.clamp(-scroll.max_offset().x, px(0.));
        let hidden = |ix: usize| {
            scroll.bounds_for_item(ix).is_some_and(|b| {
                b.left() + offset < room.left() - px(1.)
                    || b.right() + offset > room.right() + px(1.)
            })
        };
        !hidden(ix) && (hidden(ix + 1) || ix.checked_sub(1).is_some_and(hidden))
    }

    /// The saved workspaces' icons, and the one for tabs that are in none: while the window shows
    /// such tabs or some are kept. Nothing for someone who never saved one.
    pub(in crate::workspace) fn foot_workspaces(&self, shape: Shape, cx: &App) -> Vec<AnyElement> {
        let Some(store) = WorkspaceStore::try_global(cx) else {
            return Vec::new();
        };
        let workspaces = store.read(cx).workspaces();
        let shown = self.props.workspace_name.as_deref();
        let mut icons: Vec<AnyElement> = workspaces
            .list()
            .iter()
            .enumerate()
            .map(|(ix, saved)| {
                let now = shown == Some(saved.name.as_str());
                self.foot_workspace(ix, saved, now, shape, cx)
            })
            .collect();
        let kept = workspaces.unsaved().is_some();
        if kept || (shown.is_none() && !icons.is_empty()) {
            icons.push(self.foot_unsaved(shown.is_none(), shape));
        }
        icons
    }

    fn foot_workspace(
        &self,
        ix: usize,
        saved: &SavedWorkspace,
        now: bool,
        shape: Shape,
        cx: &App,
    ) -> AnyElement {
        let name = saved.name.clone();
        let key = SharedString::from(format!("workspace:{name}"));
        let size = self.swollen(&key, theme::icon(), cx);
        let icon = workspace_icon::draw(&name, saved.icon.as_ref(), size);
        let button = Button {
            id: ("foot-workspace", ix).into(),
            selector: format!("foot-workspace {name}"),
            label: name.clone().into(),
            lit: now,
        };
        let place = {
            let (ws, name) = (self.workspace.clone(), name.clone());
            DropPlace::new(
                DropTarget::Workspace,
                Workspace::tab_target(&self.workspace),
            )
            .key(key.clone())
            .on_add(move |added, _, cx| {
                if let Added::Icon(file) = added {
                    let _ = ws.update(cx, |ws, cx| ws.icon_from_file(&name, file, cx));
                }
            })
        };
        let open: Open = {
            let name = name.clone();
            Rc::new(move |this, window, cx| {
                if now {
                    this.open_workspace_list(ListAt::Icon, cx);
                } else {
                    this.open_saved_workspace(&name, window, cx);
                }
            })
        };
        let menu: RowMenu = {
            let name = name.clone();
            Rc::new(move |this, cx| this.workspace_menu(&name, cx))
        };
        let (click, right) = (Rc::clone(&open), Rc::clone(&menu));
        let el = Self::foot_button(button, shape, icon)
            .w(shape.workspace_w())
            // Readers say nothing of a selected button, only of a pressed one.
            .aria_toggled(crate::a11y::toggled(now))
            .when(now, |d| d.child(self.foot_here.noted()))
            .tooltip(crate::workspace::tooltip(name))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                click(this, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    let items = right(this, cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            )
            .with_file_drop(place, cx);
        self.foot_keys(el, shape, &key, open, Some(menu))
    }

    /// The tabs that are in no workspace: this window's (`now`), or the kept ones.
    fn foot_unsaved(&self, now: bool, shape: Shape) -> AnyElement {
        let label = SharedString::from(t!("workspaces.unsaved").into_owned());
        let button = Button {
            id: "foot-unsaved".into(),
            selector: "foot-unsaved".to_owned(),
            label: label.clone(),
            lit: now,
        };
        let open: Open = Rc::new(move |this, window, cx| {
            if now {
                this.open_workspace_list(ListAt::Icon, cx);
            } else {
                this.open_unsaved_tabs(window, cx);
            }
        });
        let menu: RowMenu = Rc::new(move |_, cx| Workspace::unsaved_menu(now, cx));
        let (click, right) = (Rc::clone(&open), Rc::clone(&menu));
        let el = Self::foot_button(button, shape, workspace_icon::draw_unsaved(theme::icon()))
            .w(shape.workspace_w())
            .aria_toggled(crate::a11y::toggled(now))
            .when(now, |d| d.child(self.foot_here.noted()))
            .tooltip(crate::workspace::tooltip(label.to_string()))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                click(this, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    let items = right(this, cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            );
        self.foot_keys(el, shape, "workspace-unsaved", open, Some(menu))
    }

    /// "+": saves the tabs as a workspace. Quiet until there is one; nothing before the saved
    /// ones are read.
    pub(in crate::workspace) fn foot_save(&self, shape: Shape, cx: &App) -> Option<AnyElement> {
        let store = WorkspaceStore::try_global(cx)?.read(cx);
        if !store.loaded() {
            return None;
        }
        let quiet = store.workspaces().list().is_empty();
        let label = SharedString::from(t!("workspaces.save_these").into_owned());
        let icon = div()
            .when(quiet, |d| d.opacity(0.6))
            .child(glyph(Icon::Plus, false))
            .into_any_element();
        let button = Button {
            id: "foot-save-workspace".into(),
            selector: "foot-save-workspace".to_owned(),
            label: label.clone(),
            lit: false,
        };
        let el = Self::foot_button(button, shape, icon)
            .w(shape.workspace_w())
            .tooltip(crate::workspace::tooltip(label.to_string()))
            .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                this.open_workspaces(window, cx);
            }));
        Some(self.foot_keys(
            el,
            shape,
            "workspace-save",
            Rc::new(Workspace::open_workspaces),
            None,
        ))
    }

    /// Another workspace is shown than when the row was last drawn: its icon comes into view.
    fn reveal_current_workspace(&self, cx: &App) {
        let shown = &self.props.workspace_name;
        if *self.foot_revealed.borrow() == *shown {
            return;
        }
        self.foot_revealed.borrow_mut().clone_from(shown);
        if let Some(ix) = self.current_in_foot(cx) {
            self.foot_scroll.scroll_to_item(ix);
        }
    }

    /// Where the icon of the workspace shown is among the icons: the one for tabs that are in
    /// none is after the others.
    fn current_in_foot(&self, cx: &App) -> Option<usize> {
        let store = WorkspaceStore::try_global(cx)?.read(cx);
        let list = store.workspaces().list();
        match &self.props.workspace_name {
            Some(name) => list.iter().position(|w| w.name == *name),
            None => Some(list.len()),
        }
    }

    /// Scrolls the workspaces' icons so the one drawn at `at` last frame, under the keyboard's
    /// cursor, is in view.
    pub(super) fn reveal_in_foot(&self, at: Bounds<Pixels>) {
        let ix = (0..self.foot_scroll.children_count()).find(|ix| {
            let offset = self.foot_scroll.offset().x;
            self.foot_scroll
                .bounds_for_item(*ix)
                .is_some_and(|b| (b.left() + offset - at.left()).abs() < px(1.))
        });
        if let Some(ix) = ix {
            self.foot_scroll.scroll_to_item(ix);
        }
    }

    /// The workspace shown, in the tabs' heading: its icon and name.
    pub(super) fn heading_workspace(&self, cx: &App) -> Option<AnyElement> {
        let name = self.props.workspace_name.clone()?;
        let store = WorkspaceStore::try_global(cx)?;
        let icon = store
            .read(cx)
            .workspaces()
            .get(&name)
            .and_then(|saved| saved.icon.as_ref());
        Some(
            div()
                .debug_selector(|| "tabs-workspace".to_owned())
                .min_w_0()
                .h(theme::h_row_side())
                .px(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .text_size(theme::fs_14())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .child(workspace_icon::draw(&name, icon, theme::icon()))
                .child(div().min_w_0().truncate().child(name))
                .into_any_element(),
        )
    }
}

/// Which control the list of workspaces opens at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ListAt {
    /// The current one's icon in the bottom row: over it.
    Icon,
    /// The tabs' heading: under it.
    Heading,
}

impl Workspace {
    /// The list of every workspace, with the one shown now checked, and saving these tabs as one.
    pub(in crate::workspace) fn open_workspace_list(&mut self, at: ListAt, cx: &mut Context<Self>) {
        let items = self.workspace_list(cx);
        let place = {
            let sidebar = self.sidebar.read(cx);
            match at {
                ListAt::Icon => sidebar.foot_here.get().map(MenuAt::Above),
                ListAt::Heading => sidebar.heading_at.get().map(MenuAt::Below),
            }
        };
        if let Some(place) = place {
            self.open_sidebar_menu_at(place, items, cx);
        }
    }

    fn workspace_list(&self, cx: &App) -> Vec<SidebarRow> {
        let mut items = self.saved_workspace_rows(usize::MAX, cx);
        items.push(row(
            t!("workspaces.save_tabs"),
            SidebarAction::SaveWorkspace,
        ));
        items
    }

    /// A row for each of the first `most` saved workspaces, then one for the tabs that are in none
    /// when there are any: this window's or the kept ones.
    pub(super) fn saved_workspace_rows(&self, most: usize, cx: &App) -> Vec<SidebarRow> {
        let Some(store) = WorkspaceStore::try_global(cx) else {
            return Vec::new();
        };
        let shown = self.shown_workspace_name(cx);
        let workspaces = store.read(cx).workspaces();
        let mut items: Vec<SidebarRow> = workspaces
            .list()
            .iter()
            .take(most)
            .map(|saved| {
                let now = shown.as_deref() == Some(saved.name.as_str());
                (
                    SharedString::from(saved.name.clone()),
                    SidebarAction::OpenWorkspace {
                        name: saved.name.clone(),
                        // One that doesn't remember its tabs opens with the ones it was saved with.
                        tabs: if now && saved.auto {
                            self.tabs.len()
                        } else {
                            saved.tabs.len()
                        },
                        now,
                    },
                )
            })
            .collect();
        let now = shown.is_none();
        let tabs = if now {
            (!items.is_empty()).then_some(self.tabs.len())
        } else {
            workspaces.unsaved().map(|kept| kept.tabs.len())
        };
        if let Some(tabs) = tabs {
            items.push(row(
                t!("workspaces.unsaved"),
                SidebarAction::OpenUnsavedTabs { tabs, now },
            ));
        }
        items
    }

    /// The menu of the workspace `name`.
    pub(super) fn workspace_menu(&self, name: &str, cx: &App) -> Vec<SidebarRow> {
        let Some(store) = WorkspaceStore::try_global(cx) else {
            return Vec::new();
        };
        let Some(saved) = store.read(cx).workspaces().get(name) else {
            return Vec::new();
        };
        let name = saved.name.clone();
        let now = self.shown_workspace_name(cx).as_ref() == Some(&name);
        let mut items = Vec::new();
        // One that keeps up with its window is open in one only.
        if !(now && saved.auto) {
            items.push(row(
                t!("menu.open_new_window"),
                SidebarAction::WorkspaceWindow(name.clone()),
            ));
        }
        items.push(row(
            t!("workspaces.auto"),
            SidebarAction::WorkspaceAuto {
                name: name.clone(),
                on: saved.auto,
            },
        ));
        if !saved.auto {
            items.push(row(
                t!("workspaces.update"),
                SidebarAction::UpdateWorkspace(name.clone()),
            ));
        }
        items.push(row(
            t!("workspaces.open_first"),
            SidebarAction::WorkspaceFirst {
                name: name.clone(),
                on: crate::workspace::saved::is_start_workspace(&name, cx),
            },
        ));
        items.push(row(
            t!("workspaces.rename"),
            SidebarAction::RenameWorkspace(name.clone()),
        ));
        items.push(row(
            t!("sidebar.change_icon"),
            SidebarAction::WorkspaceIcon(name.clone()),
        ));
        items.push(row(
            t!("workspaces.delete_this"),
            SidebarAction::DeleteWorkspace(name),
        ));
        items
    }

    /// The menu of the tabs that are in no workspace: this window's (`now`) can be saved as one,
    /// the kept ones deleted.
    fn unsaved_menu(now: bool, cx: &App) -> Vec<SidebarRow> {
        let mut items = Vec::new();
        if now {
            items.push(row(
                t!("workspaces.save_tabs"),
                SidebarAction::SaveWorkspace,
            ));
        }
        let kept = WorkspaceStore::try_global(cx)
            .is_some_and(|store| store.read(cx).workspaces().unsaved().is_some());
        if kept {
            items.push(row(
                t!("workspaces.delete_unsaved"),
                SidebarAction::DeleteUnsavedTabs,
            ));
        }
        items
    }

    /// The file `file` was let go on the workspace `name`, or picked for it: its picture is the
    /// workspace's icon from now on. Read on a background thread; the file stays as it is.
    pub(in crate::workspace) fn icon_from_file(
        &self,
        name: &str,
        file: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let (shell, fs) = (
            Arc::clone(&self.services.shell),
            Arc::clone(&self.services.fs),
        );
        let svg = cx.svg_renderer();
        let (tell, told) = flume::bounded(1);
        crate::explorer::spawn_thread("workspace-icon", move || {
            let _ = tell.send(workspace_icon::from_file(&*fs, &*shell, &svg, &file));
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let icon = told.recv_async().await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if icon.is_some() {
                    this.set_workspace_icon(&name, icon, cx);
                } else {
                    this.active_view().update(cx, |e, cx| {
                        e.notice.text = Some(t!("sidebar.icon_unusable").into_owned());
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    /// The workspace `name` has `icon` from now on (`None`: the first letter of its name), with
    /// Undo on the notice.
    pub(in crate::workspace) fn set_workspace_icon(
        &self,
        name: &str,
        icon: Option<WorkspaceIcon>,
        cx: &mut Context<Self>,
    ) {
        let give = |name: &str, icon: Option<WorkspaceIcon>, cx: &mut App| {
            WorkspaceStore::global(cx).update(cx, |store, cx| {
                store.update(|w| w.change(name, |saved| saved.icon = icon), cx);
            });
        };
        let before = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .map(|saved| saved.icon.clone());
        let Some(before) = before.filter(|before| *before != icon) else {
            return;
        };
        give(name, icon, cx);
        let text = t!("workspaces.icon_changed", name = name).into_owned();
        let name = name.to_owned();
        self.offer_undo(text, cx, move |cx| give(&name, before.clone(), cx));
    }
}

/// How many items the Shelf holds, on its button's corner.
fn count_badge(held: usize) -> AnyElement {
    let side = theme::scaled_px(14.);
    div()
        .absolute()
        .top_0()
        .right_0()
        .min_w(side)
        .h(side)
        .px(theme::scaled_px(3.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::R_FULL)
        .bg(theme::signal())
        .text_size(theme::fs_11())
        .text_color(theme::on_signal())
        .child(arke_core::format::format_count(held))
        .into_any_element()
}

fn glyph(icon: Icon, lit: bool) -> AnyElement {
    sized(icon, theme::icon(), lit)
}

fn sized(icon: Icon, size: Pixels, lit: bool) -> AnyElement {
    svg()
        .path(icon.path())
        .size(size)
        .flex_none()
        .text_color(if lit {
            theme::text()
        } else {
            theme::text_muted()
        })
        .into_any_element()
}

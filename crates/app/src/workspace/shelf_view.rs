//! The shelf in the sidebar (`shelf.rs` holds the items).
//!
//! - The Shelf row is there unless hidden (#323): drop files on it (from Arke or Windows) to add them, click it
//!   to show or hide the items. Its menu has "Copy here", "Move here", "Clear shelf" and "Hide".
//! - Each item shows its name and folder; click goes to it, drag copies it out (Shift moves), the
//!   x removes it. Missing items are dimmed.
//! - "Copy here" / "Move here" act on the active tab's folder.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, SharedString,
    Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{Sidebar, SidebarAction, section_menu};
use super::sidebar_keys::NavRow;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{
    DragPreview, DraggedFiles, ShelfDrag, TakesDrops as _, kind_icon, path_icon,
};
use crate::folder_icon::folder_icon;
use crate::media::MediaStore;
use crate::settings::SidebarSection;
use crate::shelf::{ShelfItem, ShelfStore};
use crate::theme;

/// The Shelf row's key among the sidebar's rows (`sidebar_keys.rs`).
const SHELF_ROW: &str = "shelf";

/// The empty shelf's tooltip: what it is for, and the key that adds the selection to it when it
/// has one (it can be changed or cleared in Settings).
fn shelf_tip(cx: &gpui::App) -> String {
    let gap = t!("fail.sentence_gap");
    let tip = t!("shelf.tip");
    match crate::commands::key_now("add_to_shelf", cx) {
        Some(shortcut) => format!("{tip}{gap}{}", t!("shelf.tip_key", shortcut = shortcut)),
        None => format!("{tip}{}", gap.trim_end()),
    }
}

/// Icon kind for a shelf item, from what the shelf recorded (no disk access).
fn item_kind(item: &ShelfItem) -> FileKind {
    if item.is_dir {
        return FileKind::Folder;
    }
    item.path
        .extension()
        .and_then(|e| e.to_str())
        .map_or(FileKind::Other, |e| {
            kind_for_extension(&e.to_ascii_lowercase())
        })
}

fn file_name(path: &Path) -> String {
    arke_core::path::shown_name(path)
}

/// The folder an item is in, by name (a drive root keeps its full name, `D:\`).
fn folder_name(path: &Path) -> String {
    arke_core::path::folder_of(path).map_or_default(|folder| file_name(&folder))
}

impl Workspace {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    pub(super) fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        let view = self.active_view();
        if self.page_title(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).current_path().map(Path::to_path_buf)
    }

    /// Runs a shelf action from the sidebar menu or buttons.
    pub(super) fn run_shelf_action(
        &mut self,
        action: &SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SidebarAction::ShelfToHere { is_move } => {
                if self.shelf_destination(cx).is_none() {
                    return;
                }
                let is_move = *is_move;
                self.active_view()
                    .update(cx, |e, cx| e.shelf_to_here(is_move, cx));
            }
            SidebarAction::ShelfClear => {
                ShelfStore::global(cx).update(cx, ShelfStore::clear);
            }
            SidebarAction::ShelfRemove(path) => {
                ShelfStore::global(cx).update(cx, |s, cx| s.remove(path, cx));
            }
            SidebarAction::ShelfReveal(path) => self.reveal_from_shelf(path.clone(), window, cx),
            _ => {}
        }
    }

    /// "Copy here", "Move here" or "Clear shelf" as a command (#2203): the same as its button, and
    /// says why when there is nothing to do. A copy or move says what it did as any other does.
    pub(super) fn shelf_command(&mut self, action: &SidebarAction, cx: &mut Context<Self>) {
        let store = ShelfStore::global(cx);
        if store.read(cx).shelf().is_empty() {
            self.say(t!("shelf.nothing_held").into_owned(), cx);
            return;
        }
        if let SidebarAction::ShelfToHere { is_move } = *action {
            if self.shelf_destination(cx).is_none() {
                self.say(t!("shelf.no_folder").into_owned(), cx);
                return;
            }
            self.active_view()
                .update(cx, |e, cx| e.shelf_to_here(is_move, cx));
        } else {
            store.update(cx, ShelfStore::clear);
            self.say(t!("shelf.cleared").into_owned(), cx);
        }
    }

    /// Says `text` on the active tab, or over the page that covers it, which has no place for it
    /// but a screen reader's.
    fn say(&mut self, text: String, cx: &mut Context<Self>) {
        if self.page_title(self.active_view().entity_id()).is_some() {
            self.status_said.say(text);
        } else {
            self.active_view().update(cx, |view, cx| {
                view.notice.text = Some(text);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// "Show shelf" (#2203): the shelf opened in the sidebar, with the keyboard on its row; its
    /// items are the rows below. A hidden shelf shows again, and the collapsed sidebar opens over
    /// the content for as long as the keyboard is in it.
    pub(super) fn show_shelf(
        &mut self,
        _: &super::ShowShelf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if super::sidebar::section_hidden(SidebarSection::Shelf, cx) {
            crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| crate::layout::set_hidden(st, crate::layout::Item::Shelf, false),
                    cx,
                );
            });
        }
        if !self.sidebar.read(cx).shelf_open {
            self.toggle_shelf(cx);
        }
        if theme::sidebar_collapsed() {
            self.hold_peek(super::rail::Held::ForKeys, cx);
        }
        self.focus_sidebar_row(SHELF_ROW.into(), window, cx);
    }

    /// Goes to an item's folder in the active tab and selects it.
    fn reveal_from_shelf(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some((parent, name)) = arke_core::path::folder_and_name(&path) else {
            return;
        };
        self.active_view().update(cx, |e, cx| {
            e.navigate_selecting(parent, arke_core::NavKind::New, Some(name.into()), cx);
        });
        self.focus_active(window, cx);
    }

    /// Shows or hides the items; opening rechecks which ones still exist.
    pub(super) fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, _| {
            s.shelf_open = !s.shelf_open;
            s.shelf_cue.fire();
        });
        if self.sidebar.read(cx).shelf_open {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        }
        cx.notify();
    }

    /// Opens the menu of the shelf's row, or of its button in the collapsed sidebar (#2018), at
    /// `position`: its own actions, then Hide and the sections to show again (#323).
    pub(super) fn open_shelf_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let items = self.shelf_menu(cx);
        self.open_sidebar_menu(position, items, cx);
    }

    fn shelf_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        let mut items = self.shelf_own_menu(cx);
        items.extend(section_menu(SidebarSection::Shelf, cx));
        items
    }

    fn shelf_own_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        let store = ShelfStore::global_ref(cx);
        let any = store.is_some_and(|s| !s.shelf().present().is_empty());
        let mut items = Vec::new();
        if any && self.shelf_destination(cx).is_some() {
            items.push((
                t!("shelf.copy_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: false },
            ));
            items.push((
                t!("shelf.move_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: true },
            ));
        }
        if store.is_some_and(|s| !s.shelf().is_empty()) {
            items.push((
                t!("shelf.clear").into_owned().into(),
                SidebarAction::ShelfClear,
            ));
        }
        items
    }

    /// Files dropped on the Shelf row: add them and say so on the active tab.
    pub(super) fn add_to_shelf_from_drop(
        &mut self,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let unknown = items.iter().any(|(_, is_dir)| !is_dir);
        self.active_view()
            .update(cx, |e, cx| e.add_dropped_to_shelf(items, cx));
        if unknown {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        }
        cx.notify();
    }
}

/// The Shelf's rows in the sidebar: what they do to the window's tabs goes through
/// [`Sidebar::on_window`].
impl Sidebar {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        if self.props.page_shown() {
            return None;
        }
        self.props
            .view
            .as_ref()?
            .read(cx)
            .current_path()
            .map(Path::to_path_buf)
    }

    /// The Shelf row and, when open, its items and actions. `indent`: it stands under the
    /// favorites' list, so its icon lines up with theirs, after the tree's chevron box (#1028).
    #[expect(
        clippy::too_many_lines,
        reason = "The row is one element chain (look, drop target, drag source, menu); split up it reads worse"
    )]
    pub(super) fn render_shelf(&self, indent: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let held = ShelfStore::global(cx).read(cx).shelf().clone();
        let present: Vec<PathBuf> = held.present();
        let open = self.shelf_open;
        let Some(source) = self.props.view.as_ref().map(gpui::Entity::downgrade) else {
            return Vec::new();
        };
        // Just clicked: the chevron turns and, opening, the items drop in, as in a section.
        let cue = self.shelf_cue;
        let turning = cue.live_at(std::time::Instant::now()).then(|| cue.serial());
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if open {
                0.25 * t
            } else {
                0.25 * (1. - t)
            }))
        };
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        let glyph = match turning {
            Some(serial) => glyph
                .with_animation(
                    ("shelf-chev", serial),
                    crate::motion::fast(),
                    move |s, t| s.with_transformation(turn(t)),
                )
                .into_any_element(),
            None => glyph.with_transformation(turn(1.)).into_any_element(),
        };
        let (lead, trail) = if indent {
            (Some(glyph), None)
        } else {
            (None, Some(glyph))
        };
        let mut header = div()
            .id("shelf-row")
            .debug_selector(|| "shelf-row".to_owned())
            .a11y(gpui::Role::Button, t!("shelf.title"))
            // Expand and Collapse are the row's own (`nav_row`).
            .aria_expanded(open)
            // Where the layout editor finds the Shelf (`layout/marks.rs`).
            .map(|d| {
                use crate::layout::marks::{Mark, mark};
                mark(d, Mark::Item(crate::layout::Item::Shelf))
            })
            .relative()
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .group("shelf-row")
            .gap(theme::s_4())
            // A section of its own has its icon where the other top-level rows have theirs
            // (Home, the headings: the row's 8 px); under the favorites it keeps the tree's
            // chevron box before the icon, so the icon lines up with the favorites' (#1028).
            .pl(if indent { theme::s_4() } else { theme::s_8() })
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .children(lead.map(|glyph| {
                div()
                    .size(theme::s_20())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(glyph)
            }))
            .child(
                svg()
                    .debug_selector(|| "shelf-icon".to_owned())
                    .path(Icon::Shelf.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .pl(theme::s_4())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(t!("shelf.title").into_owned()),
                    )
                    // The chevron follows the name, as on a heading: seen on hover, and always
                    // while the shelf is closed.
                    .children(trail.map(|glyph| {
                        div()
                            .h(theme::h_row_side())
                            .ml(theme::s_4())
                            .flex()
                            .flex_none()
                            .items_center()
                            .when(open, |d| {
                                d.invisible().group_hover("shelf-row", gpui::Styled::visible)
                            })
                            .child(glyph)
                    })),
            )
            .when(!held.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(arke_core::format::format_count(held.len())),
                )
            })
            // Explains itself until it's in use.
            .when(held.is_empty(), |d| {
                d.tooltip(crate::workspace::tooltip(shelf_tip(cx)))
            })
            .on_click(self.on_window(|this, _: &ClickEvent, _, cx| this.toggle_shelf(cx)))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    this.open_shelf_menu(e.position, cx);
                }),
            )
            // Files dropped here join the shelf; nothing is copied or moved.
            .drop_target(Workspace::shelf_drop_place(
                "shelf-row",
                self.workspace.clone(),
            ));
        header = self.nav_row(
            header,
            SHELF_ROW.into(),
            false,
            || NavRow {
                depth: 0,
                expanded: Some(open),
                open: Rc::new(|this, _, cx| this.toggle_shelf(cx)),
                expand: Some(Rc::new(move |this, want, cx| {
                    if want != open {
                        this.toggle_shelf(cx);
                    }
                })),
                menu: Some(Rc::new(|this, cx| this.shelf_menu(cx))),
                pin: None,
                section: Some(crate::layout::Item::Shelf),
            },
            self.workspace.clone(),
        );
        // The whole shelf drags out from its row.
        if !present.is_empty() {
            let dragged = DraggedFiles::from_shelf(
                source.clone(),
                ShelfDrag {
                    kind: match held.items() {
                        [one] => item_kind(one),
                        _ => FileKind::Other,
                    },
                    paths: Arc::new(present),
                },
            );
            header = header.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            });
        }
        let mut out = vec![header.into_any_element()];
        if !open {
            return out;
        }
        let mut rows = Vec::new();
        if held.is_empty() {
            rows.push(
                div()
                    .h(theme::h_row_side())
                    .flex()
                    .flex_none()
                    .items_center()
                    .pl(theme::s_4() + theme::s_20() + theme::s_4())
                    .pr(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("shelf.empty").into_owned())
                    .into_any_element(),
            );
        } else {
            let media = self.props.view.as_ref().map(|v| v.read(cx).media.clone());
            for (ix, item) in held.items().iter().enumerate() {
                rows.push(self.shelf_item_row(ix, item, &source, media.as_ref()));
            }
            rows.push(self.shelf_actions(&held, cx));
        }
        match self.cue_progress(&self.shelf_cue) {
            Some(t) => out.extend(crate::motion::drop_in(rows, t)),
            None => out.extend(rows),
        }
        out
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One row's look, drag, menu and remove button, kept together like the tree rows"
    )]
    fn shelf_item_row(
        &self,
        ix: usize,
        item: &ShelfItem,
        source: &gpui::WeakEntity<crate::explorer::Explorer>,
        media: Option<&gpui::Entity<MediaStore>>,
    ) -> AnyElement {
        let path = item.path.clone();
        let path_shown = path.clone();
        let name = file_name(&path);
        let folder = folder_name(&path);
        let missing = item.missing;
        let tip = if missing {
            let shown = arke_core::path::shown(&path);
            t!("shelf.missing", path = shown.display()).into_owned()
        } else {
            arke_core::path::shown_text(&path)
        };
        let group: SharedString = format!("shelf-item-{ix}").into();
        let menu = vec![
            (
                t!("shelf.show_in_folder").into_owned().into(),
                SidebarAction::ShelfReveal(path.clone()),
            ),
            (
                t!("shelf.remove").into_owned().into(),
                SidebarAction::ShelfRemove(path.clone()),
            ),
        ];
        let remove = path.clone();
        let (reveal, open_path) = (path.clone(), path.clone());
        let row_menu = menu.clone();
        let spoken = (name.clone(), folder, missing);
        let row = div()
            .id(("shelf-item", ix))
            .a11y_lazy(gpui::Role::ListItem, move || {
                let (name, folder, missing) = &spoken;
                let state = if *missing {
                    t!("shelf.missing_short").into_owned()
                } else {
                    String::new()
                };
                crate::a11y::item_label(name, &[folder.as_str(), state.as_str()])
            })
            .group(group.clone())
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            // Lines up under the Shelf label, like a tree child.
            .pl(item_indent())
            .pr(theme::s_4())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .when(missing, |d| d.opacity(0.5))
            .child(match media {
                // A folder that is gone has nothing to read.
                Some(media) if item.is_dir && !missing => {
                    folder_icon(media, item.path.as_path(), theme::icon()).into_any_element()
                }
                _ if item.is_dir => kind_icon(FileKind::Folder, theme::icon()),
                _ => path_icon(&item.path, theme::icon()),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(theme::s_6())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .when(missing, gpui::Styled::line_through)
                            .child(name),
                    )
                    // Where it is, smaller and fainter than its name; a long path loses its
                    // middle, keeping the drive and the folder it is in. It gives way long
                    // before the name does.
                    .child(
                        div()
                            .flex_shrink(1000.)
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(if missing {
                                t!("shelf.missing_short").into_owned()
                            } else {
                                location(&path_shown)
                            }),
                    ),
            )
            .child(
                crate::components::IconButton::new(
                    ("shelf-remove", ix),
                    Icon::Close,
                    t!("shelf.remove"),
                )
                .size(crate::components::IconButtonSize::Small)
                .into_div()
                .invisible()
                .group_hover(group, gpui::Styled::visible)
                .tooltip(crate::workspace::tooltip(t!("shelf.remove").into_owned()))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    ShelfStore::global(cx).update(cx, |s, cx| s.remove(&remove, cx));
                }),
            )
            .tooltip(crate::workspace::tooltip(tip))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.reveal_from_shelf(reveal.clone(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            );
        // By its path: the cursor stays on it when one before it goes.
        let row = self.nav_row(
            row,
            format!("shelf-item {}", item.path.display()).into(),
            false,
            move || NavRow {
                depth: 1,
                expanded: None,
                open: Rc::new(move |this, window, cx| {
                    this.reveal_from_shelf(open_path.clone(), window, cx);
                }),
                expand: None,
                menu: Some(Rc::new(move |_, _| row_menu.clone())),
                pin: None,
                section: None,
            },
            self.workspace.clone(),
        );
        if missing {
            return row.into_any_element();
        }
        let dragged = DraggedFiles::from_shelf(
            source.clone(),
            ShelfDrag {
                paths: Arc::new(vec![path]),
                kind: item_kind(item),
            },
        );
        row.on_drag(dragged, |dragged, grab, _, cx| {
            let preview = DragPreview::start(dragged, grab, cx);
            cx.new(|_| preview)
        })
        .into_any_element()
    }

    /// "Copy here", "Move here" and "Clear" under the items: small subtle buttons with icons in
    /// one group, their icons lined up with the items' icons above, Clear (just its ×) quieter and
    /// a little apart.
    fn shelf_actions(&self, held: &crate::shelf::Shelf, cx: &App) -> AnyElement {
        use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize};
        let target = self.shelf_destination(cx);
        let can = target.is_some() && !held.present().is_empty();
        let here = target.as_deref().map(file_name);
        let button = |id: &'static str, icon: Icon, label: String, tip: Option<String>| {
            Button::new(id, label)
                .icon(icon)
                .variant(ButtonVariant::Subtle)
                .disabled(!can)
                .into_div()
                .when_some(tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)))
        };
        let to_here = |is_move: bool| match &here {
            Some(name) if is_move => t!("shelf.move_to", name = name).into_owned(),
            Some(name) => t!("shelf.copy_to", name = name).into_owned(),
            None => t!("shelf.no_folder").into_owned(),
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(theme::s_2())
            // The buttons' icons start where the items' icons do.
            .pl(item_indent() - Button::subtle_padding())
            .pb(theme::s_4())
            .child(
                button(
                    "shelf-copy-here",
                    Icon::Copy,
                    t!("shelf.copy_here").into_owned(),
                    Some(to_here(false)),
                )
                .when(can, |d| {
                    d.on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere { is_move: false },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                button(
                    "shelf-move-here",
                    Icon::Cut,
                    t!("shelf.move_here").into_owned(),
                    Some(to_here(true)),
                )
                .when(can, |d| {
                    d.on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere { is_move: true },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                // Just its icon, so the three fit one row of the sidebar; the label is the
                // tooltip and what screen readers say.
                IconButton::new("shelf-clear", Icon::Close, t!("shelf.clear_short").into_owned())
                    .size(IconButtonSize::Small)
                    .icon_color(theme::text_subtle())
                    .into_div()
                    .tooltip(crate::workspace::tooltip(t!("shelf.clear_short").into_owned()))
                // Set a little apart from the two that act on the folder.
                .ml(theme::s_8())
                .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                    this.run_shelf_action(&SidebarAction::ShelfClear, window, cx);
                })),
            )
            .into_any_element()
    }
}

/// How far in the shelf's items start, under the Shelf label like a tree child: the row's
/// padding, the chevron's box and the gap after it.
fn item_indent() -> gpui::Pixels {
    theme::s_4() + theme::s_20() + theme::s_4()
}

/// The folder an item is in, as a path (a drive root keeps its full name, `D:\`).
fn location(path: &Path) -> String {
    arke_core::path::folder_of(path).map_or_default(|parent| arke_core::path::shown_text(&parent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn names_and_folders() {
        assert_eq!(file_name(Path::new(r"C:\a\b.txt")), "b.txt");
        assert_eq!(folder_name(Path::new(r"C:\a\b.txt")), "a");
        assert_eq!(folder_name(Path::new(r"D:\b.txt")), r"D:\");
        assert_eq!(location(Path::new(r"C:\a\b\c.txt")), r"C:\a\b");
        assert_eq!(location(Path::new(r"D:\b.txt")), r"D:\");
        let item = ShelfItem {
            path: PathBuf::from(r"C:\a\photo.JPG"),
            is_dir: false,
            missing: false,
        };
        assert_eq!(item_kind(&item), FileKind::Image);
        let dir = ShelfItem {
            is_dir: true,
            ..item
        };
        assert_eq!(item_kind(&dir), FileKind::Folder);
    }
}

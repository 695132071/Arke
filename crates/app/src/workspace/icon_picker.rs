// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Change icon…" of a saved workspace: a small dialog with its name's first letter, the glyphs
//! Arke has for it, and a button that chooses a file. The window gives the workspace the icon, so
//! Undo is on its notice (`Workspace::set_workspace_icon`).

use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    MouseDownEvent, SharedString, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::components::{Button, Dialog, DialogButtons};
use crate::keynav::KeyStop as _;
use crate::theme;
use crate::workspace_icon::{self, GLYPHS, WorkspaceIcon};

actions!(icon_picker, [IconPickerCancel]);

const CONTEXT: &str = "IconPicker";

/// How many icons are side by side: with the letter, the glyphs make a square.
const COLUMNS: usize = 5;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", IconPickerCancel, Some(CONTEXT))]);
}

/// What the dialog asks the window to do; it closes with either.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum IconPickerEvent {
    /// This icon (`None`: the first letter of the name).
    Pick(Option<WorkspaceIcon>),
    /// A file chosen in Windows' dialog.
    File,
    Closed,
}

pub(super) struct IconPicker {
    /// The workspace's name.
    name: String,
    /// The icon it has.
    now: Option<WorkspaceIcon>,
    focus: FocusHandle,
    /// The choices' focus: one Tab stop, the arrows go from one to another.
    choices: FocusHandle,
    /// The choice the keyboard is on, the letter first.
    at: usize,
    /// Closed without a choice, and fading out until the window drops it.
    leaving: bool,
}

impl EventEmitter<IconPickerEvent> for IconPicker {}

impl Focusable for IconPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl IconPicker {
    pub(super) fn new(
        name: String,
        now: Option<WorkspaceIcon>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let choices = cx.focus_handle().tab_index(0).tab_stop(true);
        window.focus(&choices, cx);
        Self {
            name,
            // The letter for a picture of its own, which none of them is.
            at: Self::position(now.as_ref()).unwrap_or(0),
            now,
            focus: cx.focus_handle(),
            choices,
            leaving: false,
        }
    }

    /// The choice that is `icon`.
    fn position(icon: Option<&WorkspaceIcon>) -> Option<usize> {
        match icon {
            None => Some(0),
            Some(WorkspaceIcon::Glyph(now)) => GLYPHS
                .iter()
                .position(|(name, _)| name == now)
                .map(|ix| ix + 1),
            Some(WorkspaceIcon::Picture(_)) => None,
        }
    }

    fn icon_at(ix: usize) -> Option<WorkspaceIcon> {
        let (name, _) = GLYPHS.get(ix.checked_sub(1)?)?;
        Some(WorkspaceIcon::Glyph((*name).to_owned()))
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.leaving, true) {
            cx.emit(IconPickerEvent::Closed);
        }
    }

    /// The arrows, Home and End on the choices.
    fn move_along(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        if e.keystroke.modifiers.modified() {
            return;
        }
        let (at, last) = (self.at, GLYPHS.len());
        self.at = match e.keystroke.key.as_str() {
            "left" => at.saturating_sub(1),
            "right" => (at + 1).min(last),
            "up" => at.checked_sub(COLUMNS).unwrap_or(at),
            "down" if at + COLUMNS <= last => at + COLUMNS,
            "down" => at,
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        cx.notify();
    }

    /// The choice `ix`; `held`: the keyboard is on it, and a ring shows it (`ring`).
    fn render_choice(
        &self,
        ix: usize,
        (held, ring): (bool, bool),
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = Self::icon_at(ix);
        let label = match &icon {
            Some(WorkspaceIcon::Glyph(name)) => workspace_icon::glyph_label(name),
            _ => t!("workspaces.icon_letter").into_owned(),
        };
        let picked = Self::position(self.now.as_ref()) == Some(ix);
        let drawn = workspace_icon::draw(&self.name, icon.as_ref(), theme::s_20());
        div()
            .id(("icon-choice", ix))
            .debug_selector(move || format!("icon-choice-{ix}"))
            .a11y(gpui::Role::RadioButton, SharedString::from(label.clone()))
            .aria_toggled(crate::a11y::toggled(picked))
            .when(
                held,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .when(ring, |d| d.shadow(theme::focus_ring()))
            .tooltip(crate::workspace::tooltip(label))
            .flex_1()
            .h(theme::h_ctl())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(picked, |d| d.bg(theme::selection()))
            .when(!picked, |d| d.hover(|s| s.bg(theme::wash())))
            .child(drawn)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(IconPickerEvent::Pick(icon.clone()));
            }))
    }
}

impl Render for IconPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        let held = self.choices.is_focused(window);
        let ring = held && window.last_input_was_keyboard();
        let count = GLYPHS.len() + 1;
        let rows: Vec<_> = (0..count)
            .step_by(COLUMNS)
            .map(|start| {
                div()
                    .flex()
                    .gap(theme::s_4())
                    .children((start..(start + COLUMNS).min(count)).map(|ix| {
                        let at = ix == self.at;
                        self.render_choice(ix, (at && held, at && ring), cx)
                    }))
            })
            .collect();
        let title = t!("workspaces.icon_title", name = self.name.as_str()).into_owned();
        Dialog::new("icon-picker", title)
            .key_context(CONTEXT)
            .leaving(self.leaving.then(|| "icon-picker-leave".into()))
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &IconPickerCancel, _, cx| this.close(cx)))
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| this.close(cx)))
            .child(
                div()
                    .id("icon-choices")
                    .a11y(gpui::Role::RadioGroup, t!("sidebar.change_icon"))
                    .track_focus(&self.choices)
                    .key_stop_plain()
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        this.move_along(e, cx);
                    }))
                    // Enter and Space; a click is the choice's own.
                    .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                        if e.is_keyboard() {
                            cx.emit(IconPickerEvent::Pick(Self::icon_at(this.at)));
                        }
                    }))
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .children(rows),
            )
            .buttons(DialogButtons::new(
                Button::new("icon-picker-cancel", t!("confirm.cancel").into_owned())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
                Button::new("icon-picker-file", t!("workspaces.icon_file").into_owned()).on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(IconPickerEvent::File)),
                ),
            ))
    }
}

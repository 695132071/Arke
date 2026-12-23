// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The highlights of a feature release, over the whole window: shown once after an update to a
//! version whose highlights have steps (`arke_notes::Step`), and again from their cards on What's
//! new. Each highlight is a page: its name and what it is for, its steps on the left, and on the
//! right the picture or the clip of the step chosen (`clip.rs`), over soft lights of its own
//! (`backdrop.rs`). The row at the bottom goes from one to the next, or to everything else that
//! changed, which is What's new in a tab.
//!
//! It takes the place of the window's contents while it is open: nothing under it is drawn or
//! read, and it goes as soon as something else in the window has the keyboard or another tab is
//! shown (a folder opened from another program).
//!
//! The arrow keys go through the steps of all the highlights in turn, Tab through the controls,
//! Escape and Ctrl+W close it.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, Context, Corners, Div, Entity, EventEmitter,
    FocusHandle, MouseButton, MouseDownEvent, NavigationDirection, Pixels, Rgba, ScrollHandle,
    Size, Stateful, Subscription, WeakEntity, Window, canvas, div, point, prelude::*, px, size,
};
use rust_i18n::t;

mod backdrop;
mod clip;

use backdrop::Backdrops;
use clip::Clip;

use super::Workspace;
use super::whats_new_page::Mode;
use crate::a11y::A11yExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::keynav::KeyStop as _;
use crate::theme::{self, OverLights};
use crate::whats_new::{self, Highlight, Media};

/// A step's picture is drawn for this much of a page 1200 by 720 px, at one and a half times.
const STAGE: Size<f32> = Size {
    width: 816.,
    height: 608.,
};
const STAGE_TEXELS: f32 = 1224.;
/// The left column: its width, and the room beside it.
const TEXT_W: f32 = 318.;
const TEXT_LEFT: f32 = 56.;
/// How far under the top of the picture the text starts.
const TEXT_TOP: f32 = 64.;
/// The row at the bottom.
const FOOT_H: f32 = 64.;
/// A window narrower than this has the picture under the text.
const BESIDE_MIN: f32 = 900.;

/// One highlight as the page shows it.
struct Item {
    title: String,
    lead: String,
    steps: Vec<ItemStep>,
    /// Its picture's name, which says what "Try it" does.
    media: String,
}

struct ItemStep {
    title: String,
    text: String,
    media: Media,
}

impl Item {
    /// `None` for a highlight without steps, or whose pictures this build doesn't have.
    fn of(highlight: &Highlight) -> Option<Self> {
        let media = highlight.media.clone()?;
        let names = arke_notes::pictures(&media, highlight.steps.len());
        let steps: Vec<ItemStep> = highlight
            .steps
            .iter()
            .zip(&names)
            .map(|(step, name)| {
                Some(ItemStep {
                    title: whats_new::plain(&step.title),
                    text: whats_new::plain(&step.text),
                    media: whats_new::media(name)?,
                })
            })
            .collect::<Option<_>>()?;
        (!steps.is_empty()).then(|| Self {
            title: whats_new::plain(&highlight.title),
            lead: whats_new::card_text(&highlight.text),
            steps,
            media,
        })
    }
}

/// Whether `highlight` can be shown here: it has steps, and this build their pictures.
pub(super) fn has_page(highlight: &Highlight) -> bool {
    Item::of(highlight).is_some()
}

/// What a "Try it" button does, once the page is closed.
type TryIt = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);

/// What to try right away for the highlight whose picture is `media`.
fn try_it(media: &str) -> Option<TryIt> {
    Some(match media {
        "tags" => Workspace::try_tags,
        "workspaces" => |ws, window, cx| ws.toggle_new_workspace(window, cx),
        "favorites" => |ws, window, cx| ws.show_shelf(&super::ShowShelf, window, cx),
        "own-menu" => Workspace::open_settings_for_menu,
        _ => return None,
    })
}

pub(crate) struct HighlightsPage {
    /// The version's number, "0.15".
    version: String,
    items: Vec<Item>,
    /// The highlight and its step shown.
    at: (usize, usize),
    /// What "Everything else" opens; `None` when What's new is what opened this.
    rest: Option<Mode>,
    workspace: WeakEntity<Workspace>,
    /// The step's picture, and the one before it until this one has something to show.
    clip: Entity<Clip>,
    before: Option<Entity<Clip>>,
    /// The theme the picture is for.
    dark: bool,
    /// Counts the steps shown, so each one's picture fades in.
    turn: usize,
    /// The highlight shown before this one, whose lights fade into this one's.
    from: usize,
    backdrops: Backdrops,
    focus: FocusHandle,
    /// The steps', by their place.
    step_focus: Vec<FocusHandle>,
    scroll: ScrollHandle,
    /// The window is too narrow for the picture beside the text.
    narrow: bool,
    _events: [Subscription; 2],
}

pub(crate) enum HighlightsEvent {
    Close,
    /// Close, and open What's new.
    Rest,
    /// Close, and try the highlight shown.
    Try(TryIt),
}

impl EventEmitter<HighlightsEvent> for HighlightsPage {}

impl HighlightsPage {
    /// `items` can't be empty.
    fn new(
        version: String,
        items: Vec<Item>,
        at: usize,
        rest: Option<Mode>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let at = at.min(items.len() - 1);
        let dark = theme::is_dark();
        let clip = Self::clip_of(&items[at].steps[0], dark, cx);
        let most = items.iter().map(|item| item.steps.len()).max().unwrap_or(1);
        let step_focus: Vec<FocusHandle> = (0..most).map(|_| cx.focus_handle()).collect();
        // Nothing plays in a window nobody is at.
        let active = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.clip.update(cx, Clip::play);
            } else {
                this.clip.update(cx, |clip, _| clip.pause());
            }
        });
        let release = cx.on_release(|this, cx| {
            for image in this.backdrops.take() {
                crate::media::drop_image_later(image, cx);
            }
        });
        Self {
            version,
            items,
            at: (at, 0),
            rest,
            workspace,
            clip,
            before: None,
            dark,
            turn: 0,
            from: at,
            backdrops: Backdrops::default(),
            focus: cx.focus_handle(),
            step_focus,
            scroll: ScrollHandle::new(),
            narrow: false,
            _events: [active, release],
        }
    }

    fn clip_of(step: &ItemStep, dark: bool, cx: &mut Context<Self>) -> Entity<Clip> {
        let bytes = step.media.of(dark);
        let clip = cx.new(|cx| {
            let mut clip = Clip::new(bytes, cx);
            clip.play(cx);
            clip
        });
        cx.observe(&clip, |_, _, cx| cx.notify()).detach();
        clip
    }

    /// Whether the keyboard is on the page.
    fn has_keys(&self, window: &Window, cx: &App) -> bool {
        // A control that isn't drawn yet isn't known to be inside the page.
        self.focus.contains_focused(window, cx)
            || self.step_focus.iter().any(|step| step.is_focused(window))
    }

    fn step_handle(&self) -> &FocusHandle {
        &self.step_focus[self.at.1]
    }

    /// Shows step `at`; the picture shown stays until the new one is there.
    fn show(&mut self, at: (usize, usize), cx: &mut Context<Self>) {
        if at == self.at {
            return;
        }
        if at.0 != self.at.0 {
            self.from = self.at.0;
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.at = at;
        self.change_clip(cx);
        cx.notify();
    }

    fn change_clip(&mut self, cx: &mut Context<Self>) {
        self.turn += 1;
        let step = &self.items[self.at.0].steps[self.at.1];
        let clip = Self::clip_of(step, self.dark, cx);
        let old = std::mem::replace(&mut self.clip, clip);
        old.update(cx, |clip, _| clip.pause());
        // One that never got to show anything has nothing to leave behind.
        if old.read(cx).shown().is_some() {
            self.before = Some(old);
        }
    }

    /// The step after the one shown, or before it, on into the next highlight; `None` at the ends.
    fn beside(&self, forward: bool) -> Option<(usize, usize)> {
        let (item, step) = self.at;
        if forward {
            if step + 1 < self.items[item].steps.len() {
                Some((item, step + 1))
            } else {
                (item + 1 < self.items.len()).then_some((item + 1, 0))
            }
        } else if step > 0 {
            Some((item, step - 1))
        } else {
            let item = item.checked_sub(1)?;
            Some((item, self.items[item].steps.len() - 1))
        }
    }

    /// Another highlight, from its first step.
    fn turn_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let item = if forward {
            Some(self.at.0 + 1).filter(|item| *item < self.items.len())
        } else {
            self.at.0.checked_sub(1)
        };
        if let Some(item) = item {
            self.show((item, 0), cx);
        }
    }

    fn on_key(&mut self, e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        let forward = match e.keystroke.key.as_str() {
            "escape" => {
                cx.emit(HighlightsEvent::Close);
                cx.stop_propagation();
                return;
            }
            "tab" => {
                if m.shift {
                    crate::keynav::prev_within(&self.focus, window, cx);
                } else {
                    crate::keynav::next_within(&self.focus, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            "down" | "right" => true,
            "up" | "left" => false,
            _ => return,
        };
        if let Some(at) = self.beside(forward) {
            self.show(at, cx);
        }
        let step = self.step_handle().clone();
        crate::keynav::focus(&step, window, cx);
        cx.stop_propagation();
    }

    /// The lights of the highlight shown, over those of the one before while they fade in.
    fn backdrop(&self) -> AnyElement {
        let dark = self.dark;
        let layer = |ix: usize| {
            let lights = self.backdrops.lights(ix, dark);
            let grain = self.backdrops.grain();
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    window.paint_quad(gpui::fill(bounds, backdrop::plain(ix, dark)));
                    if let Some(lights) = lights {
                        backdrop::stretch(bounds, lights, window);
                    }
                    if let Some(grain) = grain {
                        super::grain::cover(bounds, &grain, window);
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full()
        };
        let shown = self.at.0;
        let lights = div().absolute().inset_0();
        if self.from == shown || !crate::motion::enabled() {
            return lights.child(layer(shown)).into_any_element();
        }
        lights
            .child(layer(self.from))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(layer(shown))
                    .with_animation(
                        ("highlights-lights", self.from * 16 + shown),
                        crate::motion::enter().with_easing(|t| t),
                        crate::motion::fade_in,
                    ),
            )
            .into_any_element()
    }

    /// The picture of the step shown, `size` large.
    fn stage(&mut self, size: Size<Pixels>, cx: &mut Context<Self>) -> Div {
        let shown = self.clip.read(cx).shown().cloned();
        if shown.is_some() && self.before.is_some() {
            // The new one fades in over it; then it goes.
            let turn = self.turn;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FADE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.turn == turn && this.before.take().is_some() {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let before = self
            .before
            .as_ref()
            .and_then(|clip| clip.read(cx).shown().cloned());
        let fades = before.is_some();
        let picture = |image: Arc<gpui::RenderImage>| {
            div().absolute().inset_0().child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        paint(bounds, image, window);
                    },
                )
                .size_full(),
            )
        };
        div()
            .debug_selector(|| "highlights-stage".to_owned())
            .relative()
            .flex_none()
            .w(size.width)
            .h(size.height)
            .children(before.map(|image| {
                let el = picture(image);
                if shown.is_none() {
                    return el.into_any_element();
                }
                el.with_animation(
                    ("highlights-leaves", self.turn),
                    gpui::Animation::new(FADE),
                    |el, t| el.opacity(1. - t),
                )
                .into_any_element()
            }))
            .children(shown.map(|image| {
                let el = picture(image);
                if !fades && self.turn > 0 {
                    return el.into_any_element();
                }
                el.with_animation(
                    ("highlights-enters", self.turn),
                    gpui::Animation::new(FADE),
                    crate::motion::fade_in,
                )
                .into_any_element()
            }))
    }

    /// Step `n` of the highlight shown: its number, its name, and what it says once chosen.
    fn step(&self, n: usize, ink: &OverLights, cx: &mut Context<Self>) -> Stateful<Div> {
        let steps = &self.items[self.at.0].steps;
        let (step, many) = (&steps[n], steps.len());
        let on = n == self.at.1;
        let at = (self.at.0, n);
        let spoken = step.title.clone();
        let described = step.text.clone();
        div()
            // One of its own on every page: a screen reader would hear the step it is on renamed
            // before it hears the one the page opens at.
            .id(gpui::SharedString::from(format!(
                "highlights-step-{}-{n}",
                at.0
            )))
            .debug_selector(move || format!("highlights-step-{n}"))
            .a11y(gpui::Role::Tab, spoken)
            .aria_selected(on)
            .a11y_node(move |node| {
                node.set_description(described);
                node.set_position_in_set(n + 1);
                node.set_size_of_set(many);
            })
            .track_focus(&self.step_focus[n].clone().tab_stop(on))
            .key_stop()
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .items_start()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .map(|d| {
                if on {
                    d.bg(ink.on).border_color(ink.line)
                } else {
                    d.hover(|s| {
                        s.bg(Rgba {
                            a: ink.on.a * 0.5,
                            ..ink.on
                        })
                    })
                }
            })
            .child(
                div()
                    .flex_none()
                    // Grows with the text, so it stays level with the title beside it.
                    .size(theme::width_for_text(24.))
                    .rounded(theme::R_FULL)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::fs_12())
                    .font_weight(theme::FW_STRONG)
                    .map(|d| {
                        if on {
                            d.bg(theme::signal()).text_color(theme::on_signal())
                        } else {
                            d.bg(ink.line).text_color(ink.soft)
                        }
                    })
                    .child((n + 1).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        div()
                            .font_weight(theme::FW_STRONG)
                            .text_color(if on { ink.text } else { ink.soft })
                            .child(step.title.clone()),
                    )
                    .when(on, |d| {
                        d.child(
                            div()
                                .text_size(theme::fs_13())
                                .text_color(ink.soft)
                                .child(step.text.clone()),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(at, cx);
                let step = this.step_handle().clone();
                window.focus(&step, cx);
            }))
    }

    /// The highlight's name, what it is for, its steps and its "Try it" button.
    fn words(&self, ink: &OverLights, cx: &mut Context<Self>) -> Div {
        let item = &self.items[self.at.0];
        let steps: Vec<_> = (0..item.steps.len())
            .map(|n| self.step(n, ink, cx))
            .collect();
        let try_it = try_it(&item.media).map(|act| {
            div().flex().pt(theme::s_12()).child(
                Button::new("highlights-try", t!("whats_new.try").into_owned())
                    .size(ButtonSize::Regular)
                    .key_stop()
                    .bg(ink.on)
                    .border_color(ink.line)
                    .text_color(ink.text)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(HighlightsEvent::Try(act)))),
            )
        });
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("highlights-title")
                    .a11y(gpui::Role::Heading, item.title.clone())
                    .aria_level(1)
                    .text_size(theme::fs_30())
                    .font_weight(theme::FW_STRONG)
                    .text_color(ink.text)
                    .child(item.title.clone()),
            )
            .child(
                div()
                    .id("highlights-lead")
                    .a11y_text(|| item.lead.clone())
                    .pt(theme::s_8())
                    .pb(theme::s_20())
                    .text_color(ink.soft)
                    .child(item.lead.clone()),
            )
            .child(
                div()
                    .id("highlights-steps")
                    .a11y(gpui::Role::TabList, item.title.clone())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .children(steps),
            )
            .children(try_it)
    }

    /// The row at the bottom: the highlights by name, then the ways on.
    fn foot(&self, ink: &OverLights, narrow: bool, cx: &mut Context<Self>) -> Div {
        let last = self.at.0 + 1 == self.items.len();
        let names = self.items.iter().enumerate().map(|(ix, item)| {
            let on = ix == self.at.0;
            div()
                .id(("highlights-name", ix))
                .debug_selector(move || format!("highlights-name-{ix}"))
                .a11y(gpui::Role::Tab, item.title.clone())
                .aria_selected(on)
                .key_stop()
                .flex_none()
                .px(theme::s_12())
                .py(theme::s_6())
                .rounded(theme::r_8())
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(theme::fs_13())
                .text_color(ink.soft)
                .cursor_pointer()
                .map(|d| {
                    if on {
                        d.bg(ink.on)
                            .border_color(ink.line)
                            .text_color(ink.text)
                            .font_weight(theme::FW_STRONG)
                    } else {
                        d.hover(|s| s.text_color(ink.text))
                    }
                })
                .child(item.title.clone())
                .on_click(cx.listener(move |this, _, _, cx| this.show((ix, 0), cx)))
        });
        // In a narrow window the names have no room; the buttons and the arrow keys go on.
        let names = (!narrow).then(|| {
            div()
                .id("highlights-names")
                .a11y(gpui::Role::TabList, self.heading())
                .flex()
                .gap(theme::s_4())
                .children(names)
        });
        let quiet = |id: &'static str, label: String| {
            Button::new(id, label)
                .variant(ButtonVariant::Quiet)
                .size(ButtonSize::Regular)
                .key_stop()
                .text_color(ink.soft)
        };
        // One control to the end: the keyboard stays on it when its name changes.
        let on = if last {
            Button::new("highlights-next", t!("welcome.start").into_owned())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Close)))
        } else {
            Button::new("highlights-next", t!("whats_new.next").into_owned())
                .on_click(cx.listener(|this, _, _, cx| this.turn_page(true, cx)))
        };
        div()
            .relative()
            .flex_none()
            .h(theme::scaled_px(FOOT_H))
            .px(theme::scaled_px(if narrow { 24. } else { TEXT_LEFT }))
            .flex()
            .items_center()
            .gap(theme::s_8())
            .border_t_1()
            .border_color(ink.line)
            .children(names)
            .child(div().flex_1())
            .child(
                quiet("highlights-rest", t!("whats_new.rest").into_owned())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Rest))),
            )
            .when(!last, |d| {
                d.child(
                    quiet("highlights-skip", t!("conflict.skip").into_owned())
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(HighlightsEvent::Close))),
                )
            })
            .child(
                on.variant(ButtonVariant::Primary)
                    .size(ButtonSize::Regular)
                    .key_stop(),
            )
    }

    /// Everything between the title row and the bottom one: the words, and the picture beside or
    /// under them.
    fn middle(
        &mut self,
        ink: &OverLights,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let view = window.viewport_size();
        let scale = window.scale_factor();
        crate::keynav::set_view(Some(self.scroll.clone()));
        let middle = div()
            .id("highlights-middle")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        if self.narrow {
            let margin = theme::s_24();
            let room = size(view.width - margin * 2., Pixels::MAX);
            let stage = stage_size(room, scale);
            middle.child(
                div()
                    .w_full()
                    .px(margin)
                    .pt(theme::s_8())
                    .pb(theme::s_16())
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(self.words(ink, cx))
                    .child(div().flex().justify_center().child(self.stage(stage, cx))),
            )
        } else {
            let side = theme::scaled_px(TEXT_LEFT);
            let text_w = theme::width_for_text(TEXT_W);
            let height = view.height - theme::h_bar() - theme::scaled_px(FOOT_H);
            let room = size(view.width - side - text_w - theme::s_8(), height);
            let stage = stage_size(room, scale);
            // The text starts beside the top of the picture's window, wherever that is.
            let top = (height - stage.height).max(px(0.)) / 2.
                + (stage.height * (TEXT_TOP / STAGE.height)).min(theme::scaled_px(TEXT_TOP));
            middle.child(
                div()
                    .w_full()
                    .min_h_full()
                    .pl(side)
                    .flex()
                    .child(
                        div()
                            .flex_none()
                            .w(text_w)
                            .pt(top)
                            .pb(theme::s_16())
                            .child(self.words(ink, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(height)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(self.stage(stage, cx)),
                    ),
            )
        }
    }

    /// The window's title row: the page's name, which drags the window, and its buttons.
    fn title_row(&self, ink: &OverLights, window: &Window) -> Div {
        div()
            .relative()
            .flex_none()
            .h(theme::h_bar())
            .pr(theme::s_8())
            .flex()
            .items_center()
            .child(
                super::drag_area_of("highlights-drag", self.workspace.clone())
                    .flex_1()
                    .h_full()
                    .pl(if self.narrow {
                        theme::s_24()
                    } else {
                        theme::scaled_px(TEXT_LEFT)
                    })
                    .flex()
                    .items_center()
                    .text_size(theme::fs_13())
                    .text_color(ink.soft)
                    .child(self.heading()),
            )
            .child(crate::explorer::caption_buttons(window))
    }

    fn heading(&self) -> String {
        t!("whats_new.in_version", version = self.version).into_owned()
    }
}

/// How long one step's picture takes to give way to the next one's.
const FADE: Duration = Duration::from_millis(180);

/// Draws `image` over the whole of `bounds`.
fn paint(bounds: Bounds<Pixels>, image: Arc<gpui::RenderImage>, window: &mut Window) {
    if let Err(err) = window.paint_image(bounds, bounds, Corners::default(), image, 0, false) {
        log::debug!("highlight picture not drawn: {err}");
    }
}

/// How large the step's picture is drawn in `room`: as in the design at least where it fits, and
/// in a larger window up to a little over its own pixels, so it stays sharp.
fn stage_size(room: Size<Pixels>, scale_factor: f32) -> Size<Pixels> {
    let most = (STAGE_TEXELS * 1.15 / scale_factor).max(STAGE.width);
    let own = STAGE_TEXELS / scale_factor;
    let fits = (room.width / px(STAGE.width))
        .min(room.height / px(STAGE.height))
        .max(0.)
        * STAGE.width;
    let width = fits.min(most);
    // Close to its own size: exactly that, pixel for pixel.
    let width = if width >= own && width < own * 1.04 {
        own
    } else {
        width
    };
    size(px(width), px(width * STAGE.height / STAGE.width))
}

impl gpui::Render for HighlightsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if theme::is_dark() != self.dark {
            self.dark = theme::is_dark();
            self.from = self.at.0;
            self.change_clip(cx);
        }
        let ink = theme::over_lights();
        let view = window.viewport_size();
        let narrow = view.width < theme::width_for_text(BESIDE_MIN);
        if narrow != self.narrow {
            self.narrow = narrow;
            // A name in the bottom row goes with the row's names.
            if self.has_keys(window, cx) {
                let step = self.step_handle().clone();
                window.focus(&step, cx);
            }
        }
        let middle = self.middle(&ink, window, cx);
        let heading = self.heading();
        let item = &self.items[self.at.0];
        let said = format!("{}. {}", item.title, item.lead);
        let title_row = self.title_row(&ink, window);
        let turned = |forward| {
            cx.listener(move |this: &mut Self, _: &gpui::MouseUpEvent, _, cx| {
                this.turn_page(forward, cx);
                cx.stop_propagation();
            })
        };
        let (back, on) = (turned(false), turned(true));
        div()
            .id("highlights")
            .debug_selector(|| "highlights".to_owned())
            .key_context("HighlightsPage")
            .relative()
            .size_full()
            .overflow_hidden()
            .occlude()
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|_, _: &super::CloseTab, _, cx| {
                cx.emit(HighlightsEvent::Close);
            }))
            // A click beside the controls leaves the keyboard on the page.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !this.has_keys(window, cx) {
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .on_mouse_up(MouseButton::Navigate(NavigationDirection::Back), back)
            .on_mouse_up(MouseButton::Navigate(NavigationDirection::Forward), on)
            .child(self.backdrop())
            .child(crate::motion::appear(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .text_size(theme::fs_14())
                    .child(title_row)
                    // Without the title row: the window's buttons are the window's, as ever.
                    .child(
                        div()
                            .id("highlights-page")
                            .track_focus(&self.focus)
                            .a11y(gpui::Role::Dialog, heading)
                            .a11y_announce(move || Some(said))
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(middle)
                            .child(self.foot(&ink, narrow, cx)),
                    ),
                "highlights-appear",
                0.,
                0.,
            ))
    }
}

/// The open page, and the tab that was shown when it opened.
pub(super) struct HighlightsView {
    view: Entity<HighlightsPage>,
    /// The active tab then: another one shown closes the page.
    tab: u64,
    _events: Subscription,
}

impl Workspace {
    /// The pages of `highlights` that have one, opened on highlight `at` of them; `false` when
    /// none has. `rest`: what "Everything else" opens, `None` from What's new itself.
    pub(super) fn open_highlights(
        &mut self,
        version: &str,
        highlights: &[Highlight],
        at: usize,
        rest: Option<Mode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let items: Vec<Item> = highlights.iter().filter_map(Item::of).collect();
        if items.is_empty() {
            return false;
        }
        let at = highlights.iter().take(at).filter(|h| has_page(h)).count();
        let version = whats_new::short_version(version);
        let workspace = cx.weak_entity();
        let view =
            cx.new(|cx| HighlightsPage::new(version, items, at, rest, workspace, window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_highlights_event);
        let first = view.read(cx).step_handle().clone();
        self.pages.highlights = Some(HighlightsView {
            view,
            tab: self.tabs[self.active].id,
            _events: events,
        });
        window.focus(&first, cx);
        cx.notify();
        true
    }

    fn on_highlights_event(
        &mut self,
        view: &Entity<HighlightsPage>,
        event: &HighlightsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pages.highlights = None;
        self.focus_active(window, cx);
        cx.notify();
        match event {
            HighlightsEvent::Close => {}
            HighlightsEvent::Rest => {
                let rest = view.read(cx).rest.clone();
                if let Some(mode) = rest {
                    self.open_whats_new(mode, window, cx);
                }
            }
            HighlightsEvent::Try(act) => act(self, window, cx),
        }
    }

    /// Called before the window draws: the page goes once another tab is shown, or something else
    /// in the window has the keyboard.
    pub(super) fn highlights_follow(&mut self, window: &Window, cx: &App) {
        let Some(page) = &self.pages.highlights else {
            return;
        };
        let elsewhere = self.menu.is_none()
            && window.focused(cx).is_some()
            && !page.view.read(cx).has_keys(window, cx);
        if elsewhere || self.tabs[self.active].id != page.tab {
            self.pages.highlights = None;
        }
    }

    /// Closes the page for something asked for under it (a folder another program opens, in the
    /// tab already on it); whether it was open. The caller gives the keyboard its next place.
    pub(super) fn leave_highlights(&mut self) -> bool {
        self.pages.highlights.take().is_some()
    }

    /// The page in place of the window's contents, while it is open.
    pub(super) fn render_highlights(&self) -> Option<AnyElement> {
        let page = self.pages.highlights.as_ref()?;
        Some(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(page.view.clone())
                .into_any_element(),
        )
    }

    /// The keyboard's place on the page, while it is open.
    pub(super) fn highlights_focus(&self, cx: &App) -> Option<FocusHandle> {
        let page = self.pages.highlights.as_ref()?;
        Some(page.view.read(cx).step_handle().clone())
    }

    /// The tags' list, over the folder the tab shows, or over the user's own folder in a new tab
    /// when it shows a page.
    fn try_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_shows_page() {
            self.open_child_tab(self.active, super::home(), true, window, cx);
        }
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.hold_tag_list(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_fits_and_stays_sharp() {
        let width = |w: f32, h: f32, scale| f32::from(stage_size(size(px(w), px(h)), scale).width);
        // The design's window at 150%: pixel for pixel.
        assert_eq!(width(818., 608., 1.5), 816.);
        // A larger one: a little larger at 150%, and no more; at 100% up to its own pixels.
        assert!((930. ..945.).contains(&width(1500., 1200., 1.5)));
        assert!(width(1500., 1200., 1.) > 1224.);
        // A smaller one: all of it in the room there is.
        let small = stage_size(size(px(500.), px(600.)), 1.);
        assert_eq!(small.width, px(500.));
        let low = stage_size(size(px(900.), px(304.)), 1.);
        assert_eq!((low.width, low.height), (px(408.), px(304.)));
    }

    #[test]
    fn every_try_it_names_a_picture() {
        for media in ["tags", "workspaces", "favorites", "own-menu"] {
            assert!(try_it(media).is_some(), "{media}");
        }
        assert!(try_it("cards").is_none());
    }
}

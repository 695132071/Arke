// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs mark the items shown with (#743): a sync client's check, the lock of a
//! program that encrypts files. File Explorer draws these over an icon's corner; here they stand
//! after the name, with Git's and the cloud's.
//!
//! - Only the items on screen are asked about, on a background thread for each program, so one
//!   that takes its time holds up nothing but its own marks (`overlay_host.rs`).
//! - They are asked again when the listing changes, when a program tells the shell that an item
//!   looks different, and when the window is come back to. What was known stays until then.
//! - Marks for Git and Subversion are not asked for in a working copy: Arke reads those itself
//!   (`version_marks.rs`).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::Entry;
use gpui::{Context, RenderImage, SharedString, Task};

use super::{Explorer, spawn_thread};
use crate::shell::MarkSource;
use crate::theme;

/// Shortest time between two rounds of questions while a folder keeps changing.
const ASK_GAP: Duration = Duration::from_millis(500);

/// A program's mark on an item.
#[derive(Clone)]
pub(in crate::explorer) struct ProgramMark {
    pub(super) program: SharedString,
    pub(super) picture: Arc<RenderImage>,
}

/// This tab's marks.
#[derive(Default)]
pub(crate) struct ProgramMarks {
    /// The programs that have any; `None` until that is known.
    programs: Option<Vec<Program>>,
    /// They are being looked up.
    finding: bool,
    /// The folder the marks are of, and the listing's version when they were last asked for.
    dir: Option<PathBuf>,
    version: Option<u64>,
    /// Answers of an earlier round are asked for again.
    round: u64,
    /// The programs are asked at the end of this frame.
    due: bool,
    /// When this round began.
    began: Option<Instant>,
    /// The next round waits for this.
    wait: Option<Task<()>>,
    /// Hears what programs tell the shell of the folder.
    following: Option<Following>,
}

struct Following {
    _notices: Box<dyn Send>,
    _heard: Task<()>,
}

/// What one program was asked.
struct Program {
    source: MarkSource,
    /// It hung or crashed: it is asked nothing more.
    off: bool,
    /// The items a question is out about, and the round it was asked in.
    out: Vec<Arc<str>>,
    out_round: u64,
    /// The items drawn this frame it is to be asked about.
    next: Vec<(Arc<str>, u32)>,
    /// The answers by row name, with the round they are of.
    marks: HashMap<Arc<str>, (u64, Option<Arc<RenderImage>>)>,
    /// How long the last answer took.
    took: Duration,
}

impl ProgramMarks {
    /// The marks of the row `name`.
    pub(super) fn of(&self, name: &str) -> Vec<ProgramMark> {
        self.programs
            .iter()
            .flatten()
            .filter(|program| !program.off)
            .filter_map(|program| {
                Some(ProgramMark {
                    program: program.source.name.clone(),
                    picture: Arc::clone(program.marks.get(name)?.1.as_ref()?),
                })
            })
            .collect()
    }

    /// Whether any program is asked: else nothing is looked up for each item drawn.
    fn any(&self) -> bool {
        self.programs
            .as_ref()
            .is_some_and(|programs| programs.iter().any(|program| !program.off))
    }
}

impl Explorer {
    /// The marks of the rows `names`, in their order; none when no program has any.
    pub(super) fn program_marks_of(&self, names: &[Arc<str>]) -> Vec<Vec<ProgramMark>> {
        if !self.program_marks.any() {
            return Vec::new();
        }
        names
            .iter()
            .map(|name| self.program_marks.of(name))
            .collect()
    }

    /// Before each render: follows the folder shown.
    pub(super) fn sync_program_marks(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .model
            .as_ref()
            .filter(|_| self.display.status_marks && !self.off_disk());
        let Some(model) = shown else {
            if self.program_marks.dir.is_some() {
                // The programs known are found again at no cost.
                self.program_marks = ProgramMarks::default();
            }
            return;
        };
        let (path, version) = (&model.path, model.version);
        if self.program_marks.programs.is_none() {
            if !self.program_marks.finding {
                self.program_marks.finding = true;
                self.find_mark_programs(cx);
            }
            return;
        }
        if self.program_marks.dir.as_deref() != Some(path.as_path()) {
            let marks = &mut self.program_marks;
            marks.dir = Some(path.clone());
            marks.version = Some(version);
            marks.round += 1;
            marks.wait = None;
            marks.following = None;
            for program in marks.programs.iter_mut().flatten() {
                program.marks.clear();
                program.next.clear();
            }
            if marks.any() {
                self.follow_marks(path.clone(), cx);
            }
        } else if self.program_marks.version != Some(version) {
            self.program_marks.version = Some(version);
            self.ask_marks_again(cx);
        }
    }

    fn find_mark_programs(&self, cx: &Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("program-marks-find", move || {
            let _ = tx.send(shell.mark_sources());
        });
        cx.spawn(async move |this, cx| {
            let Ok(sources) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let programs = sources.into_iter().map(|source| Program {
                    source,
                    off: false,
                    out: Vec::new(),
                    out_round: 0,
                    next: Vec::new(),
                    marks: HashMap::new(),
                    took: Duration::ZERO,
                });
                this.program_marks.programs = Some(programs.collect());
                cx.notify();
            });
        })
        .detach();
    }

    /// Hears what programs tell the shell of the items in `dir`.
    fn follow_marks(&self, dir: PathBuf, cx: &Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded(1);
        let (notice_tx, notice_rx) = flume::bounded(1);
        let asked = dir.clone();
        spawn_thread("program-marks-follow", move || {
            let heard = Box::new(move || {
                // One waiting to be heard says as much as ten.
                let _ = notice_tx.try_send(());
            });
            let _ = tx.send(shell.follow_marks(&asked, heard));
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(notices)) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.program_marks.dir.as_deref() != Some(dir.as_path()) {
                    return;
                }
                let heard = cx.spawn(async move |this, cx| {
                    while notice_rx.recv_async().await.is_ok() {
                        if this.update(cx, Self::ask_marks_again).is_err() {
                            break;
                        }
                    }
                });
                this.program_marks.following = Some(Following {
                    _notices: notices,
                    _heard: heard,
                });
            });
        })
        .detach();
    }

    /// The items on screen are asked about again, once the last round is a moment ago: as long as
    /// the slowest program took for it, at least.
    pub(super) fn ask_marks_again(&mut self, cx: &mut Context<Self>) {
        let marks = &mut self.program_marks;
        if !marks.any() || marks.wait.is_some() {
            return;
        }
        let programs = marks.programs.iter().flatten();
        let gap = programs
            .map(|program| program.took)
            .fold(ASK_GAP, Duration::max);
        let left = marks
            .began
            .map_or(Duration::ZERO, |began| gap.saturating_sub(began.elapsed()));
        if left.is_zero() {
            marks.round += 1;
            cx.notify();
            return;
        }
        marks.wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, |this, cx| {
                this.program_marks.wait = None;
                this.program_marks.round += 1;
                cx.notify();
            });
        }));
    }

    /// The items `range` of `entries` are on screen: asks the programs about those they weren't
    /// asked about in this round.
    pub(super) fn marked_items_shown(
        &mut self,
        entries: &[Entry],
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.program_marks.any() {
            return;
        }
        let Some(dir) = self.program_marks.dir.clone() else {
            return;
        };
        if self.current_path() != Some(dir.as_path()) || !self.media_ok(&dir, cx) {
            return;
        }
        // Known only once Arke has looked for one.
        let in_working_copy = self.version_marks.is_working_copy();
        let round = self.program_marks.round;
        // The list may ask for rows past the end.
        let end = range.end.min(entries.len());
        let shown = entries.get(range.start.min(end)..end).unwrap_or_default();
        let mut any = false;
        for program in self.program_marks.programs.iter_mut().flatten() {
            if program.off || (program.source.versions && in_working_copy != Some(false)) {
                continue;
            }
            for entry in shown {
                let known = program.marks.get(&entry.name);
                let asked = program.out_round == round && program.out.contains(&entry.name);
                if known.is_none_or(|(known, _)| *known != round)
                    && !asked
                    && program.next.iter().all(|(name, _)| *name != entry.name)
                {
                    let name = Arc::clone(&entry.name);
                    program.next.push((name, entry.attributes));
                }
            }
            any |= !program.next.is_empty();
        }
        // A frame draws the list in parts (its first row alone, to measure it): asked at its end.
        if any && !std::mem::replace(&mut self.program_marks.due, true) {
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, Self::ask_mark_programs));
        }
    }

    /// Asks each program about the items it wasn't asked about yet ([`Program::next`]); one that
    /// is still asked about others, once it answered.
    fn ask_mark_programs(&mut self, cx: &mut Context<Self>) {
        self.program_marks.due = false;
        let Some(dir) = self.program_marks.dir.clone() else {
            return;
        };
        let round = self.program_marks.round;
        let px = crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        let mut asked = false;
        for (at, program) in self.program_marks.programs.iter_mut().flatten().enumerate() {
            if program.off || !program.out.is_empty() || program.next.is_empty() {
                continue;
            }
            let items = std::mem::take(&mut program.next);
            program.out = items.iter().map(|(name, _)| Arc::clone(name)).collect();
            program.out_round = round;
            asked = true;
            let shell = Arc::clone(&self.services.shell);
            let (tx, rx) = flume::bounded(1);
            let folder = dir.clone();
            let names: Vec<Arc<str>> = items.iter().map(|(name, _)| Arc::clone(name)).collect();
            spawn_thread("program-marks", move || {
                let started = Instant::now();
                let marks = shell.marks_from(at, &folder, &items, px);
                let _ = tx.send((marks, started.elapsed()));
            });
            let dir = dir.clone();
            cx.spawn(async move |this, cx| {
                let Ok((marks, took)) = rx.recv_async().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let here = this.program_marks.dir.as_deref() == Some(dir.as_path());
                    let programs = this.program_marks.programs.as_mut();
                    let Some(program) = programs.and_then(|programs| programs.get_mut(at)) else {
                        return;
                    };
                    program.out.clear();
                    program.took = took;
                    match marks {
                        Some(marks) if here => {
                            let known = names.into_iter().zip(marks);
                            program
                                .marks
                                .extend(known.map(|(name, mark)| (name, (round, mark))));
                        }
                        Some(_) => {}
                        None => program.off = true,
                    }
                    this.ask_mark_programs(cx);
                    cx.notify();
                });
            })
            .detach();
        }
        if asked {
            self.program_marks.began = Some(Instant::now());
        }
    }
}

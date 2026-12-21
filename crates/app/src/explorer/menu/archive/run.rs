//! What a compression or an extraction does on its thread, as the user or for an administrator's
//! folder ([`super::admin`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::archive::{
    self, ArchiveError, ArchiveKind, CompressSummary, ExtractOptions, ExtractSummary,
};

use super::admin::{Admin, Bench, Placed, contents, refused};
use super::{ArchiveProgress, archive_workers};
use crate::explorer::AppEvent;
use crate::explorer::extract_undo::{self, ExtractUndo};
use crate::shell::{OpProgress, Shell};

/// What a job's thread works with.
#[derive(Clone, Copy)]
pub(super) struct On<'a> {
    pub(super) shell: &'a dyn Shell,
    pub(super) progress: &'a ArchiveProgress<'a>,
    pub(super) ops: &'a Arc<OpProgress>,
}

pub(super) struct ExtractRun {
    pub(super) job: u64,
    pub(super) archive: PathBuf,
    pub(super) kind: ArchiveKind,
    pub(super) password: Option<String>,
    pub(super) parent: PathBuf,
    /// The new folder in `parent`; `None` to extract into `parent` itself.
    pub(super) folder: Option<String>,
    pub(super) admin: Option<Admin>,
}

impl ExtractRun {
    pub(super) fn run(mut self, on: On<'_>) -> AppEvent {
        let made = self
            .folder
            .as_ref()
            .and_then(|_| extract_undo::new_folder(&self.dest_in(&self.parent)));
        let (result, placed) = match self.make(on) {
            Ok((summary, placed)) => (Ok(summary), placed),
            Err(e) => (Err(e), Placed::There),
        };
        if let Placed::AsAdmin(names) = &placed
            && let (Some(folder), Some(name)) = (self.folder.as_mut(), names.first())
        {
            *folder = name.to_string();
        }
        AppEvent::ExtractDone {
            job: self.job,
            result,
            folder: self.folder,
            placed,
            // What is moved as administrator isn't undone, as for any other operation.
            undo: if self.admin.is_some() {
                ExtractUndo::Nothing
            } else {
                ExtractUndo::of(made)
            },
        }
    }

    /// Where it extracts to when it works in `place`.
    fn dest_in(&self, place: &Path) -> PathBuf {
        match &self.folder {
            Some(folder) => place.join(folder),
            None => place.to_path_buf(),
        }
    }

    fn make(&mut self, on: On<'_>) -> Result<(ExtractSummary, Placed), ArchiveError> {
        // Into a new folder, only folders are made in `parent`: the top of the system drive takes
        // those from anybody.
        let files = self.folder.is_none();
        let there = self.dest_in(&self.parent);
        if self.admin.is_none()
            && let Some(e) = refused(on.shell, &self.parent, &there, files, true)
        {
            return Err(e);
        }
        let bench = Bench::new(&self.parent, self.admin.is_some())?;
        let dest = self.dest_in(bench.folder());
        let mut summary = self
            .extract_to(&dest, bench.folder(), on)
            .map_err(|e| bench.told(e))?;
        if self.admin.is_none() {
            return Ok((summary, Placed::There));
        }
        let mut placed = Placed::Stopped;
        if !summary.cancelled {
            let items = if self.folder.is_some() {
                vec![dest]
            } else {
                contents(&dest)
            };
            placed = bench.place(items, self.admin.as_ref(), on.ops)?;
        }
        if placed == Placed::Stopped {
            summary.cancelled = true;
            // What there was of it is gone with the folder it was in.
            summary.files = 0;
        }
        Ok((summary, placed))
    }

    fn extract_to(
        &mut self,
        dest: &Path,
        place: &Path,
        on: On<'_>,
    ) -> Result<ExtractSummary, ArchiveError> {
        let decode = |bytes: &[u8]| on.shell.decode_ansi(bytes);
        let local_time = |t: std::time::SystemTime| on.shell.local_parts(t);
        let password = self.password.take();
        let result = archive::extract(
            &self.archive,
            dest,
            self.kind,
            &ExtractOptions {
                cancel: &on.ops.cancel,
                progress: on.progress,
                decode_legacy: &decode,
                local_time: &local_time,
                password: password.as_deref(),
                workers: archive_workers(on.shell, &self.archive, place),
            },
        );
        drop(password);
        // An archive that is one folder doesn't get a second one around it (#450): its
        // contents go straight into the new folder. Several items stay as they are.
        if self.folder.is_some()
            && result.as_ref().is_ok_and(|s| !s.cancelled)
            && let Err(e) = archive::flatten_single_folder(dest)
        {
            log::warn!("extract: could not flatten {}: {e}", dest.display());
        }
        // Stopped before writing anything (a password to ask for, a method Arke can't
        // read): the new folder goes. Only while it is empty, so nothing extracted is lost.
        if self.folder.is_some() && result.is_err() {
            let _ = std::fs::remove_dir(dest);
        }
        result
    }
}

pub(super) struct CompressRun {
    pub(super) job: u64,
    pub(super) sources: Vec<PathBuf>,
    pub(super) parent: PathBuf,
    /// The zip's name in `parent`.
    pub(super) name: String,
    pub(super) admin: Option<Admin>,
}

impl CompressRun {
    pub(super) fn run(mut self, on: On<'_>) -> AppEvent {
        let (result, placed) = match self.make(on) {
            Ok((summary, placed)) => (Ok(summary), placed),
            Err(e) => (Err(e), Placed::There),
        };
        if let Placed::AsAdmin(names) = &placed
            && let Some(name) = names.first()
        {
            self.name = name.to_string();
        }
        AppEvent::CompressDone {
            job: self.job,
            result,
            dest: self.parent.join(&self.name),
            name: self.name,
            placed,
        }
    }

    fn make(&self, on: On<'_>) -> Result<(CompressSummary, Placed), ArchiveError> {
        let there = self.parent.join(&self.name);
        if self.admin.is_none()
            && let Some(e) = refused(on.shell, &self.parent, &there, true, false)
        {
            return Err(e);
        }
        let bench = Bench::new(&self.parent, self.admin.is_some())?;
        let dest = bench.folder().join(&self.name);
        let mut summary = self.compress_to(&dest, on).map_err(|e| bench.told(e))?;
        if summary.cancelled || self.admin.is_none() {
            return Ok((summary, Placed::There));
        }
        let placed = bench.place(vec![dest], self.admin.as_ref(), on.ops)?;
        summary.cancelled = placed == Placed::Stopped;
        Ok((summary, placed))
    }

    fn compress_to(&self, dest: &Path, on: On<'_>) -> Result<CompressSummary, ArchiveError> {
        let local_time = |t: std::time::SystemTime| on.shell.local_parts(t);
        // What is unpacked for it goes when it is done.
        match on.shell.staged_copies(&self.sources, on.ops) {
            Ok(copies) => archive::compress(
                &copies.paths,
                dest,
                &archive::CompressOptions {
                    cancel: &on.ops.cancel,
                    progress: on.progress,
                    local_time: &local_time,
                },
            ),
            Err(error) if error.is_cancelled() => Ok(CompressSummary {
                cancelled: true,
                ..CompressSummary::default()
            }),
            Err(error) => Err(ArchiveError::ReadSource {
                path: self.parent.clone(),
                source: std::io::Error::other(error.to_string()),
            }),
        }
    }
}

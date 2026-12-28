//! Deleting the current file (Delete / Shift+Delete).
//!
//! A request is planned on the UI thread from the open book alone, without
//! touching the disk, so the confirmation dialog can check it again cheaply;
//! paths are compared by spelling there, never canonicalized. The parts that
//! do touch the disk — listing the folder for the book or image to open next,
//! and the delete itself — run once, on a short-lived thread; the result
//! comes back to the UI thread, which opens the next book or restores the
//! current one. Background workers are asked to let go of the book's file
//! all at once; the UI thread waits for them only briefly, and the delete
//! thread waits for the rest before it touches the file. While it runs, the
//! viewer takes no input and defers forwarded opens and folder refreshes, so
//! nothing else acts on the book being deleted.

use super::{
    commands::DeleteMode, opening::OpenViewFallback, perf, sibling_books::is_sibling_book_entry,
    OpenOrigin, PendingDeleteDialog, SuiSuiViewApp,
};
use crate::core::formats::is_image_page_name;
use crate::core::natural::cmp_natural;
use crate::core::source::{classify_path, BookSource, SourceKind};
use crate::core::worker::NavigationDirection;
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, TryRecvError};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long closing the app waits for a delete still running, so a quit does
/// not cut it off.
const DELETE_EXIT_WAIT: Duration = Duration::from_secs(2);
/// How long the UI thread waits, in all, for background workers to let go of
/// the file being deleted. Idle workers answer at once; a busy one gets the
/// rest of `DELETE_HANDLE_RELEASE_WAIT` on the delete thread.
const DELETE_RELEASE_UI_WAIT: Duration = Duration::from_millis(100);
/// How long the delete thread waits for workers that had not let go of the
/// file within the UI thread's wait, before it deletes anyway.
const DELETE_HANDLE_RELEASE_WAIT: Duration = Duration::from_secs(1);

/// Workers asked to drop their handles on the file being deleted, each
/// confirming on its receiver (or disconnecting when it has gone away).
#[derive(Default)]
pub(in crate::app) struct PendingHandleRelease(Vec<Receiver<()>>);

impl PendingHandleRelease {
    fn push(&mut self, ack: Option<Receiver<()>>) {
        self.0.extend(ack);
    }

    /// Waits for the outstanding confirmations until `deadline`; the ones
    /// still missing then stay for a later wait.
    fn wait_until(&mut self, deadline: Instant) {
        self.0
            .retain(|ack| matches!(ack.recv_deadline(deadline), Err(RecvTimeoutError::Timeout)));
    }

    #[cfg(test)]
    pub(in crate::app) fn outstanding(&self) -> usize {
        self.0.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct DeleteAfterPlan {
    pub(in crate::app) target: PathBuf,
    subject: DeleteSubject,
    successor: DeleteSuccessor,
    restore: DeleteOpenPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeleteSubject {
    origin: OpenOrigin,
    book_id: String,
    source_instance_id: u64,
}

/// What to open after a successful delete.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DeleteSuccessor {
    /// Known from the open book: the same folder at the shifted page, or
    /// nothing when its only page went.
    Known(Option<DeleteOpenPlan>),
    /// The archive or folder beside the deleted one.
    AdjacentBook,
    /// The image beside the deleted one.
    AdjacentImage,
}

impl DeleteSuccessor {
    /// Lists the target's folder for the adjacent kinds, so it runs on the
    /// delete thread, before the target is gone.
    fn resolve(self, target: &Path) -> Option<DeleteOpenPlan> {
        match self {
            Self::Known(plan) => plan,
            Self::AdjacentBook => adjacent_book_after_delete(target),
            Self::AdjacentImage => adjacent_image_after_delete(target),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct DeleteOpenPlan {
    path: PathBuf,
    direction: NavigationDirection,
    explicit_page: Option<usize>,
}

/// A delete running on its own thread, with what applying its result needs.
pub(in crate::app) struct DeleteJob {
    receiver: Receiver<DeleteOutcome>,
    mode: DeleteMode,
    target: PathBuf,
    restore: DeleteOpenPlan,
    view_fallback: OpenViewFallback,
}

#[derive(Debug, PartialEq, Eq)]
struct DeleteOutcome {
    result: Result<(), String>,
    successor: Option<DeleteOpenPlan>,
}

impl DeleteOpenPlan {
    fn open(self, app: &mut SuiSuiViewApp, view_fallback: OpenViewFallback) {
        app.open_path_with_explicit_page(
            self.path,
            self.direction,
            self.explicit_page,
            Some(view_fallback),
        );
    }

    fn open_after_successful_delete(
        self,
        app: &mut SuiSuiViewApp,
        deleted: &Path,
        view_fallback: OpenViewFallback,
    ) {
        if self.can_use_adjacent_seed() {
            if let Some(cache) = app.take_adjacent_seed_for_successor(
                deleted,
                &self.path,
                self.direction,
                self.explicit_page,
            ) {
                app.install_adjacent_seed_cache(
                    cache,
                    self.direction,
                    view_fallback,
                    self.explicit_page,
                    super::opening::OpenFailureAction::ClearCurrent,
                );
                return;
            }
            perf::record_adjacent_seed_prefetch_hit(false, app.session.target_long_edge);
        }

        app.open_path_after_successful_delete(
            self.path,
            self.direction,
            self.explicit_page,
            Some(view_fallback),
        );
    }

    fn can_use_adjacent_seed(&self) -> bool {
        self.explicit_page.is_none()
            && matches!(
                classify_path(&self.path),
                SourceKind::Folder | SourceKind::ZipCbz | SourceKind::PluginFile
            )
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn delete_current_file(&mut self, mode: DeleteMode) {
        if self.delete_in_progress() {
            return;
        }
        if self.print_dialog_open() {
            self.notify(self.i18n().text("status.delete_busy"));
            return;
        }
        if !can_begin_delete(self.loader_pending) {
            self.notify(self.i18n().text("status.delete_opening"));
            return;
        }
        let Some(plan) = self.current_delete_after_plan() else {
            self.notify(self.i18n().text("status.delete_no_file"));
            return;
        };

        if should_confirm_delete(mode, self.settings.confirm_delete) {
            self.session.edge_prompt = None;
            self.close_bookmark_popover();
            self.clear_pending_page_turns();
            self.clear_pending_sibling_book_turns();
            self.session.pending_delete_dialog = Some(PendingDeleteDialog::new(mode, plan));
            return;
        }

        self.start_delete(mode, plan);
    }

    /// Runs a delete the confirmation dialog accepted, if the book and file are
    /// still the ones it named.
    pub(in crate::app) fn execute_delete_plan(&mut self, mode: DeleteMode, plan: DeleteAfterPlan) {
        let Some(live_plan) = self.current_delete_after_plan() else {
            self.notify(self.i18n().text("status.delete_target_changed"));
            return;
        };
        if !same_delete_subject(&plan, &live_plan) {
            self.notify(self.i18n().text("status.delete_target_changed"));
            return;
        }
        // The target is unchanged, but the page shown may have changed while
        // the dialog was open: restore to the live one. The successor is looked
        // up when the delete runs, so recovery never follows stale navigation.
        self.start_delete(mode, live_plan);
    }

    pub(in crate::app) fn delete_in_progress(&self) -> bool {
        self.delete_job.is_some()
    }

    #[cfg(test)]
    pub(in crate::app) fn set_pending_delete_job_for_test(&mut self, target: PathBuf) {
        let (_sender, receiver) = bounded(1);
        self.delete_job = Some(DeleteJob {
            receiver,
            mode: DeleteMode::Permanent,
            target: target.clone(),
            restore: DeleteOpenPlan {
                path: target,
                direction: NavigationDirection::Forward,
                explicit_page: Some(0),
            },
            view_fallback: self.open_view_fallback(),
        });
    }

    fn start_delete(&mut self, mode: DeleteMode, plan: DeleteAfterPlan) {
        // Nothing may act on the book while it is deleted: drop what was
        // waiting to, and `delete_in_progress` holds off the rest.
        self.session.edge_prompt = None;
        self.close_bookmark_popover();
        self.clear_pending_page_turns();
        self.clear_pending_sibling_book_turns();
        if !self.worker.clear_book_blocking() {
            // ClearBook is still queued after a timeout. Restore the source
            // behind it so later SetPage commands can resume normal reading.
            self.reload_current_book_after_delete_failure();
            self.notify(self.i18n().text("status.delete_busy"));
            return;
        }
        // Release any background worker handles (prescan, overview, bookmark
        // thumbnail cache, adjacent seed) and, for archive deletes, the open
        // session source itself so Windows does not hold an open file handle
        // against the target while Recycle Bin or remove_file runs.
        let mut handles = self.release_handles_for_delete(&plan.target, plan.subject.origin);

        let DeleteAfterPlan {
            target,
            successor,
            restore,
            ..
        } = plan;
        let (sender, receiver) = bounded(1);
        let ctx = self.egui_ctx.clone();
        let thread_target = target.clone();
        let spawned = std::thread::Builder::new()
            .name("suisuiview-delete".to_owned())
            .spawn(move || {
                run_delete_thread_body(sender, ctx, || {
                    handles.wait_until(Instant::now() + DELETE_HANDLE_RELEASE_WAIT);
                    run_delete(mode, &thread_target, successor)
                });
            });
        let job = DeleteJob {
            receiver,
            mode,
            target,
            restore,
            view_fallback: self.open_view_fallback(),
        };
        match spawned {
            Ok(_) => self.delete_job = Some(job),
            Err(error) => {
                let outcome = DeleteOutcome {
                    result: Err(error.to_string()),
                    successor: None,
                };
                self.finish_delete(job, outcome);
            }
        }
    }

    /// Asks every background worker at once to drop what it holds of
    /// `target`, then waits for them together, at most
    /// `DELETE_RELEASE_UI_WAIT` (plus the animation worker's own wait), so a
    /// busy worker cannot stall the UI thread. Workers that have not
    /// confirmed by then are returned for the delete thread to wait on.
    pub(in crate::app) fn release_handles_for_delete(
        &mut self,
        target: &Path,
        origin: OpenOrigin,
    ) -> PendingHandleRelease {
        let deadline = Instant::now() + DELETE_RELEASE_UI_WAIT;
        let mut pending = PendingHandleRelease::default();
        if let Some(worker) = self.debug_compare_worker.as_ref() {
            pending.push(worker.begin_release());
        }
        self.session.debug_compare_inflight.clear();
        self.close_overview();
        if let Some(worker) = self.overview_worker.as_ref() {
            pending.push(worker.begin_release());
        }
        if let Some(thumbnails) = self.bookmark_thumbnails.as_ref() {
            pending.push(thumbnails.begin_evict_source(target));
        }
        self.image_info.clear();
        self.drop_adjacent_seed_matching_path(target);
        if matches!(origin, OpenOrigin::ZipCbz | OpenOrigin::PluginFile) {
            self.session.source = None;
        }
        pending.push(self.cancel_strip_dim_scan());
        // Waits on its own; the workers above release meanwhile.
        self.cancel_animation_worker_blocking();
        pending.wait_until(deadline);
        pending
    }

    /// Applies a finished delete: open what comes next, or put the book back.
    pub(in crate::app) fn poll_delete_job(&mut self) {
        let Some(job) = self.delete_job.as_ref() else {
            return;
        };
        let outcome = match job.receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            // The thread ended without a word; nothing says the file went.
            Err(TryRecvError::Disconnected) => DeleteOutcome {
                result: Err(self.i18n().text("state.unknown")),
                successor: None,
            },
        };
        if let Some(job) = self.delete_job.take() {
            self.finish_delete(job, outcome);
        }
    }

    /// On exit, give a running delete a moment to finish instead of cutting it
    /// off with the process.
    pub(in crate::app) fn wait_for_delete_before_exit(&mut self) {
        if let Some(job) = self.delete_job.take() {
            let _ = job.receiver.recv_timeout(DELETE_EXIT_WAIT);
        }
    }

    fn finish_delete(&mut self, job: DeleteJob, outcome: DeleteOutcome) {
        let message = delete_result_message(self.i18n(), job.mode, &job.target, &outcome.result);
        match outcome.result {
            Ok(()) => {
                super::sibling_books::invalidate_sibling_book_cache();
                if let Some(next) = outcome.successor {
                    next.open_after_successful_delete(self, &job.target, job.view_fallback);
                    self.notify(message);
                } else {
                    self.clear_local_book_state(message);
                }
            }
            Err(_) => {
                if !self.reload_current_book_after_delete_failure() {
                    job.restore.open(self, job.view_fallback);
                }
                self.notify(message);
            }
        }
        // Forwarded opens and folder refreshes held back meanwhile go next.
        self.egui_ctx.request_repaint();
    }

    pub(in crate::app) fn current_delete_after_plan(&self) -> Option<DeleteAfterPlan> {
        let source = self.session.source.as_ref()?;
        delete_after_plan_for(
            self.session.open_origin?,
            source.as_ref(),
            self.session.current_page,
        )
    }

    pub(in crate::app) fn reload_current_book_after_delete_failure(&mut self) -> bool {
        let Some(source) = self.session.source.clone() else {
            return false;
        };
        // The delete made the animation worker drop its streams and its
        // unanswered decodes. Entries still waiting for them would freeze, or
        // never start; without an entry the next paint asks again.
        self.session.animations.clear_entries();
        self.worker.load_book(
            source,
            self.worker_center_page(),
            self.session.last_nav_direction,
            self.session.target_long_edge,
            self.visible_page_count(),
            self.worker_options(),
        );
        // The delete cancelled the strip's prescan of this book.
        self.kick_strip_dim_scan();
        true
    }
}

fn can_begin_delete(loader_pending: bool) -> bool {
    !loader_pending
}

/// Runs the delete closure on the background thread and guarantees a UI repaint
/// even if the delete implementation panics, so `delete_in_progress_blocker`
/// never stays stuck until unrelated input arrives.
fn run_delete_thread_body(
    sender: crossbeam_channel::Sender<DeleteOutcome>,
    ctx: egui::Context,
    work: impl FnOnce() -> DeleteOutcome,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    if let Ok(outcome) = result {
        let _ = sender.send(outcome);
    }
    drop(sender);
    ctx.request_repaint();
}

/// The delete thread's work: find what to open next while the target is still
/// listed beside its siblings, then delete it.
fn run_delete(mode: DeleteMode, target: &Path, successor: DeleteSuccessor) -> DeleteOutcome {
    let successor = successor.resolve(target);
    DeleteOutcome {
        result: delete_file(mode, target),
        successor,
    }
}

pub(in crate::app) fn delete_target_for(
    origin: OpenOrigin,
    source: &dyn BookSource,
    current_page: usize,
) -> Option<PathBuf> {
    match origin {
        OpenOrigin::ZipCbz | OpenOrigin::PluginFile => Some(source.source_path().to_path_buf()),
        OpenOrigin::Folder | OpenOrigin::SingleImage => source.page_file_path(current_page),
        // A remote book has no file of its own to delete.
        OpenOrigin::PluginRemote => None,
    }
}

/// Plans a delete from the open book alone; nothing here reads the disk.
fn delete_after_plan_for(
    origin: OpenOrigin,
    source: &dyn BookSource,
    current_page: usize,
) -> Option<DeleteAfterPlan> {
    let target = delete_target_for(origin, source, current_page)?;
    let restore = restore_plan_for(origin, source, current_page, &target);
    let successor = match origin {
        OpenOrigin::ZipCbz | OpenOrigin::PluginFile => DeleteSuccessor::AdjacentBook,
        OpenOrigin::Folder => {
            DeleteSuccessor::Known(folder_after_page_delete(source, current_page))
        }
        OpenOrigin::SingleImage => DeleteSuccessor::AdjacentImage,
        OpenOrigin::PluginRemote => DeleteSuccessor::Known(None),
    };
    Some(DeleteAfterPlan {
        subject: DeleteSubject {
            origin,
            book_id: source.book_id().to_owned(),
            source_instance_id: source.source_instance_id(),
        },
        target,
        successor,
        restore,
    })
}

fn same_delete_subject(confirmed: &DeleteAfterPlan, live: &DeleteAfterPlan) -> bool {
    confirmed.subject.origin == live.subject.origin
        && confirmed.subject.book_id == live.subject.book_id
        && confirmed.subject.source_instance_id == live.subject.source_instance_id
        && same_path(&confirmed.target, &live.target)
}

fn restore_plan_for(
    origin: OpenOrigin,
    source: &dyn BookSource,
    current_page: usize,
    target: &Path,
) -> DeleteOpenPlan {
    let direction = NavigationDirection::Forward;
    match origin {
        OpenOrigin::ZipCbz | OpenOrigin::PluginFile | OpenOrigin::PluginRemote => DeleteOpenPlan {
            path: source.source_path().to_path_buf(),
            direction,
            explicit_page: Some(current_page),
        },
        OpenOrigin::Folder => DeleteOpenPlan {
            path: source.source_path().to_path_buf(),
            direction,
            explicit_page: Some(current_page),
        },
        OpenOrigin::SingleImage => DeleteOpenPlan {
            path: target.to_path_buf(),
            direction,
            explicit_page: None,
        },
    }
}

fn folder_after_page_delete(
    source: &dyn BookSource,
    current_page: usize,
) -> Option<DeleteOpenPlan> {
    let remaining_pages = source.page_count().checked_sub(1)?;
    if remaining_pages == 0 {
        return None;
    }
    let explicit_page = current_page.min(remaining_pages.saturating_sub(1));
    let direction = if explicit_page < current_page {
        NavigationDirection::Backward
    } else {
        NavigationDirection::Forward
    };
    Some(DeleteOpenPlan {
        path: source.source_path().to_path_buf(),
        direction,
        explicit_page: Some(explicit_page),
    })
}

fn adjacent_book_after_delete(target: &Path) -> Option<DeleteOpenPlan> {
    let entries = sorted_sibling_entries(target, is_sibling_book_entry)?;
    adjacent_entry_after_delete(&entries, target).map(|(path, direction)| DeleteOpenPlan {
        path,
        direction,
        explicit_page: None,
    })
}

fn adjacent_image_after_delete(target: &Path) -> Option<DeleteOpenPlan> {
    let entries = sorted_sibling_entries(target, is_sibling_image_entry)?;
    adjacent_entry_after_delete(&entries, target).map(|(path, direction)| DeleteOpenPlan {
        path,
        direction,
        explicit_page: None,
    })
}

/// The listing already tells files from folders, so plain entries need no disk
/// query of their own; only links and other unusual entries do.
fn is_sibling_image_entry(entry: &fs::DirEntry, path: &Path) -> bool {
    match entry.file_type() {
        Ok(file_type) if file_type.is_dir() => false,
        Ok(file_type) if file_type.is_file() => path
            .file_name()
            .is_some_and(|name| is_image_page_name(&name.to_string_lossy())),
        _ => classify_path(path) == SourceKind::SingleImage,
    }
}

/// Input waits while this runs, and it needs a fresh listing: `keep` should
/// not ask the disk about every entry of a big or remote folder.
fn sorted_sibling_entries(
    current: &Path,
    keep: impl Fn(&fs::DirEntry, &Path) -> bool,
) -> Option<Vec<PathBuf>> {
    let parent = current.parent()?;
    let mut entries = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            keep(&entry, &path).then_some(path)
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        let left_name = left
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let right_name = right
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        cmp_natural(&left_name, &right_name)
    });
    Some(entries)
}

fn adjacent_entry_after_delete(
    entries: &[PathBuf],
    current: &Path,
) -> Option<(PathBuf, NavigationDirection)> {
    if entries.len() <= 1 {
        return None;
    }
    let current_index = current_index(entries, current)?;
    if let Some(next) = entries.get(current_index + 1) {
        return Some((next.clone(), NavigationDirection::Forward));
    }
    current_index
        .checked_sub(1)
        .and_then(|index| entries.get(index))
        .cloned()
        .map(|path| (path, NavigationDirection::Backward))
}

/// The listing joins each name onto the target's own parent, so the target
/// usually matches verbatim; canonicalizing (a file open per entry) is only
/// the fallback for another spelling of the same path.
fn current_index(entries: &[PathBuf], current: &Path) -> Option<usize> {
    entries
        .iter()
        .position(|path| path == current)
        .or_else(|| {
            let current = current.canonicalize().ok()?;
            entries
                .iter()
                .position(|path| path.canonicalize().is_ok_and(|path| path == current))
        })
        .or_else(|| {
            let current_name = current.file_name()?;
            entries
                .iter()
                .position(|path| path.file_name().is_some_and(|name| name == current_name))
        })
}

fn same_path(left: &Path, right: &Path) -> bool {
    same_path_lexically(left, right)
}

/// Whether two paths spell the same location. Nothing touches the disk, so
/// it is safe on the UI thread (a network share or a sleeping disk would
/// stall a canonicalization): separators, `.` and `..` components and the
/// `\\?\` prefix are normalized and, on Windows, letter case is ignored.
/// Links, junctions and 8.3 short names are not resolved.
pub(in crate::app) fn same_path_lexically(left: &Path, right: &Path) -> bool {
    left == right || lexical_path_key(left) == lexical_path_key(right)
}

fn lexical_path_key(path: &Path) -> Vec<String> {
    use std::path::{Component, Prefix};

    let fold = |text: &std::ffi::OsStr| {
        let text = text.to_string_lossy();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text.into_owned()
        }
    };
    let mut parts = Vec::new();
    // Trailing `Normal` components a `..` may remove.
    let mut names = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => parts.push(match prefix.kind() {
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                    format!("{}:", char::from(drive).to_ascii_lowercase())
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    format!(r"\\{}\{}", fold(server), fold(share))
                }
                Prefix::Verbatim(name) => format!(r"\\?\{}", fold(name)),
                Prefix::DeviceNS(name) => format!(r"\\.\{}", fold(name)),
            }),
            Component::RootDir => parts.push(String::from(r"\")),
            Component::CurDir => {}
            Component::ParentDir if names > 0 => {
                parts.pop();
                names -= 1;
            }
            Component::ParentDir => parts.push(String::from("..")),
            Component::Normal(name) => {
                parts.push(fold(name));
                names += 1;
            }
        }
    }
    parts
}

fn should_confirm_delete(mode: DeleteMode, confirm_delete: bool) -> bool {
    mode == DeleteMode::Permanent || confirm_delete
}

fn delete_file(mode: DeleteMode, target: &Path) -> Result<(), String> {
    match mode {
        DeleteMode::Recycle => trash::delete(target).map_err(|error| error.to_string()),
        DeleteMode::Permanent => fs::remove_file(target).map_err(|error| error.to_string()),
    }
}

fn delete_result_message(
    i18n: crate::core::i18n::I18n,
    mode: DeleteMode,
    target: &Path,
    result: &Result<(), String>,
) -> String {
    let path = target.display().to_string();
    match result {
        Ok(()) => i18n.with_vars(
            match mode {
                DeleteMode::Recycle => "status.delete_recycled",
                DeleteMode::Permanent => "status.delete_permanent",
            },
            &[("path", path)],
        ),
        Err(error) => i18n.with_vars(
            "status.delete_failed",
            &[("path", path), ("error", error.clone())],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        adjacent_book_after_delete, adjacent_entry_after_delete, adjacent_image_after_delete,
        can_begin_delete, current_index, delete_after_plan_for, delete_target_for, run_delete,
        same_delete_subject, should_confirm_delete, DeleteOpenPlan, DeleteOutcome, DeleteSuccessor,
    };
    use crate::app::runtime::{AppRuntime, StartupReveal};
    use crate::app::test_app::strip_test_app;
    use crate::app::{commands::DeleteMode, ui, OpenOrigin, SuiSuiViewApp};
    use crate::core::source::{BookSource, SourceError};
    use crate::core::state::StateStore;
    use crate::core::worker::NavigationDirection;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[test]
    fn adjacent_entry_after_delete_picks_next_without_wrap() {
        let entries = vec![path("001.jpg"), path("002.jpg"), path("003.jpg")];

        assert_eq!(
            adjacent_entry_after_delete(&entries, Path::new("002.jpg")),
            Some((path("003.jpg"), NavigationDirection::Forward))
        );
    }

    #[test]
    fn adjacent_entry_after_delete_picks_previous_for_last() {
        let entries = vec![path("001.jpg"), path("002.jpg"), path("003.jpg")];

        assert_eq!(
            adjacent_entry_after_delete(&entries, Path::new("003.jpg")),
            Some((path("002.jpg"), NavigationDirection::Backward))
        );
    }

    #[test]
    fn adjacent_entry_after_delete_does_not_wrap_single_entry() {
        let entries = vec![path("001.jpg")];

        assert_eq!(
            adjacent_entry_after_delete(&entries, Path::new("001.jpg")),
            None
        );
    }

    #[test]
    fn recycle_delete_can_skip_confirmation() {
        assert!(!should_confirm_delete(DeleteMode::Recycle, false));
        assert!(should_confirm_delete(DeleteMode::Recycle, true));
    }

    #[test]
    fn permanent_delete_always_confirms() {
        assert!(should_confirm_delete(DeleteMode::Permanent, false));
        assert!(should_confirm_delete(DeleteMode::Permanent, true));
    }

    #[test]
    fn delete_successor_seed_candidates_are_book_siblings_only() {
        let archive = DeleteOpenPlan {
            path: path("next.cbz"),
            direction: NavigationDirection::Forward,
            explicit_page: None,
        };
        let shifted_folder_page = DeleteOpenPlan {
            path: path("folder"),
            direction: NavigationDirection::Forward,
            explicit_page: Some(1),
        };
        let image = DeleteOpenPlan {
            path: path("next.jpg"),
            direction: NavigationDirection::Forward,
            explicit_page: None,
        };

        assert!(archive.can_use_adjacent_seed());
        assert!(!shifted_folder_page.can_use_adjacent_seed());
        assert!(!image.can_use_adjacent_seed());
    }

    #[test]
    fn adjacent_image_after_delete_uses_natural_sort() {
        let dir = temp_test_dir("delete-images-natural");
        fs::write(dir.join("image-1.jpg"), b"").unwrap();
        fs::write(dir.join("image-3.jpg"), b"").unwrap();
        fs::write(dir.join("image-10.jpg"), b"").unwrap();
        // Neither is a picture to go on to, whatever its name.
        fs::create_dir_all(dir.join("image-2.jpg")).unwrap();
        fs::write(dir.join("image-2.txt"), b"").unwrap();

        let plan = adjacent_image_after_delete(&dir.join("image-1.jpg")).unwrap();

        assert_eq!(plan.path, dir.join("image-3.jpg"));
        assert_eq!(plan.direction, NavigationDirection::Forward);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adjacent_book_after_delete_uses_natural_sort_without_wrap() {
        let dir = temp_test_dir("delete-books-natural");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::write(dir.join("book-10.cbz"), b"").unwrap();

        let middle = adjacent_book_after_delete(&dir.join("book-2")).unwrap();
        let last = adjacent_book_after_delete(&dir.join("book-10.cbz")).unwrap();

        assert_eq!(middle.path, dir.join("book-10.cbz"));
        assert_eq!(middle.direction, NavigationDirection::Forward);
        assert_eq!(last.path, dir.join("book-2"));
        assert_eq!(last.direction, NavigationDirection::Backward);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn folder_delete_reopens_same_folder_at_shifted_page() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg"), path("003.jpg")],
        };

        let plan = delete_after_plan_for(OpenOrigin::Folder, &source, 1).unwrap();

        assert_eq!(plan.target, path("002.jpg"));
        assert_eq!(
            plan.successor,
            DeleteSuccessor::Known(Some(DeleteOpenPlan {
                path: path("folder"),
                direction: NavigationDirection::Forward,
                explicit_page: Some(1),
            }))
        );
    }

    #[test]
    fn folder_delete_last_page_reopens_previous_page() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg"), path("003.jpg")],
        };

        let plan = delete_after_plan_for(OpenOrigin::Folder, &source, 2).unwrap();

        assert_eq!(
            plan.successor,
            DeleteSuccessor::Known(Some(DeleteOpenPlan {
                path: path("folder"),
                direction: NavigationDirection::Backward,
                explicit_page: Some(1),
            }))
        );
    }

    #[test]
    fn folder_delete_only_page_has_no_successor() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg")],
        };

        let plan = delete_after_plan_for(OpenOrigin::Folder, &source, 0).unwrap();

        assert_eq!(plan.successor, DeleteSuccessor::Known(None));
    }

    #[test]
    fn delete_failure_restore_plan_reopens_original_target() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg"), path("003.jpg")],
        };

        let folder = delete_after_plan_for(OpenOrigin::Folder, &source, 2).unwrap();
        let single_image = delete_after_plan_for(OpenOrigin::SingleImage, &source, 1).unwrap();
        let archive = delete_after_plan_for(OpenOrigin::ZipCbz, &source, 0).unwrap();

        assert_eq!(
            folder.restore,
            DeleteOpenPlan {
                path: path("folder"),
                direction: NavigationDirection::Forward,
                explicit_page: Some(2),
            }
        );
        assert_eq!(
            single_image.restore,
            DeleteOpenPlan {
                path: path("002.jpg"),
                direction: NavigationDirection::Forward,
                explicit_page: None,
            }
        );
        assert_eq!(
            archive.restore,
            DeleteOpenPlan {
                path: path("folder"),
                direction: NavigationDirection::Forward,
                explicit_page: Some(0),
            }
        );
    }

    #[test]
    fn delete_target_tracks_origin() {
        let source = FakeSource {
            source_path: path("book.cbz"),
            page_files: vec![path("page-001.jpg")],
        };

        assert_eq!(
            delete_target_for(OpenOrigin::ZipCbz, &source, 0),
            Some(path("book.cbz"))
        );
        assert_eq!(
            delete_target_for(OpenOrigin::Folder, &source, 0),
            Some(path("page-001.jpg"))
        );
        assert_eq!(
            delete_target_for(OpenOrigin::SingleImage, &source, 0),
            Some(path("page-001.jpg"))
        );
    }

    #[test]
    fn delete_confirmation_subject_rejects_a_changed_page_or_source() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg")],
        };
        let confirmed = delete_after_plan_for(OpenOrigin::Folder, &source, 0).unwrap();
        let changed_page = delete_after_plan_for(OpenOrigin::Folder, &source, 1).unwrap();
        let mut changed_source = confirmed.clone();
        changed_source.subject.source_instance_id = 99;

        assert!(same_delete_subject(&confirmed, &confirmed));
        assert!(!same_delete_subject(&confirmed, &changed_page));
        assert!(!same_delete_subject(&confirmed, &changed_source));
    }

    #[test]
    fn delete_confirmation_can_refresh_successor_navigation() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg")],
        };
        let confirmed = delete_after_plan_for(OpenOrigin::Folder, &source, 0).unwrap();
        let mut live = confirmed.clone();
        live.successor = DeleteSuccessor::Known(None);

        assert!(same_delete_subject(&confirmed, &live));
        assert_ne!(confirmed.successor, live.successor);
    }

    #[test]
    fn delete_plan_leaves_sibling_lookups_to_the_delete_thread() {
        let source = FakeSource {
            source_path: path("folder"),
            page_files: vec![path("001.jpg"), path("002.jpg")],
        };

        assert_eq!(
            delete_after_plan_for(OpenOrigin::ZipCbz, &source, 0)
                .unwrap()
                .successor,
            DeleteSuccessor::AdjacentBook
        );
        assert_eq!(
            delete_after_plan_for(OpenOrigin::SingleImage, &source, 0)
                .unwrap()
                .successor,
            DeleteSuccessor::AdjacentImage
        );
    }

    #[test]
    fn delete_thread_finds_the_next_book_before_deleting_the_target() {
        let dir = temp_test_dir("delete-thread-next-book");
        for name in ["book-1.cbz", "book-2.cbz", "book-10.cbz"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let target = dir.join("book-2.cbz");

        let outcome = run_delete(
            DeleteMode::Permanent,
            &target,
            DeleteSuccessor::AdjacentBook,
        );

        assert_eq!(
            outcome,
            DeleteOutcome {
                result: Ok(()),
                successor: Some(DeleteOpenPlan {
                    path: dir.join("book-10.cbz"),
                    direction: NavigationDirection::Forward,
                    explicit_page: None,
                }),
            }
        );
        assert!(!target.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_delete_thread_reports_the_error_and_keeps_the_file() {
        let dir = temp_test_dir("delete-thread-failure");
        let missing = dir.join("gone.cbz");

        let outcome = run_delete(
            DeleteMode::Permanent,
            &missing,
            DeleteSuccessor::Known(None),
        );

        assert!(outcome.result.is_err());
        assert_eq!(outcome.successor, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn current_index_matches_verbatim_first_and_falls_back_to_canonical_paths() {
        let dir = temp_test_dir("delete-current-index");
        for folder in ["a", "b"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join("002.jpg"), b"").unwrap();
        }
        let entries = vec![dir.join("a").join("002.jpg"), dir.join("b").join("002.jpg")];

        assert_eq!(current_index(&entries, &entries[1]), Some(1));
        // Another spelling of the second file: only canonicalizing tells it
        // from the first, which has the same name.
        let respelled = dir.join("a").join("..").join("b").join("002.jpg");
        assert_eq!(current_index(&entries, &respelled), Some(1));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn paths_compare_by_spelling_without_the_disk() {
        use super::same_path_lexically;

        let base = Path::new(r"C:\Books\Series\Vol 1.cbz");
        for same in [
            r"C:\Books\Series\Vol 1.cbz",
            r"C:/Books/Series/Vol 1.cbz",
            r"C:\Books\.\Other\..\Series\Vol 1.cbz",
            r"\\?\C:\Books\Series\Vol 1.cbz",
        ] {
            assert!(same_path_lexically(base, Path::new(same)), "{same}");
        }
        for other in [
            r"C:\Books\Series\Vol 2.cbz",
            r"D:\Books\Series\Vol 1.cbz",
            r"C:\Books\Vol 1.cbz",
            r"C:\Books\Series\..\Vol 1.cbz",
        ] {
            assert!(!same_path_lexically(base, Path::new(other)), "{other}");
        }
        #[cfg(windows)]
        {
            assert!(same_path_lexically(
                base,
                Path::new(r"c:\books\SERIES\vol 1.CBZ")
            ));
            assert!(same_path_lexically(
                Path::new(r"\\Server\Share\Books\a.cbz"),
                Path::new(r"\\?\UNC\server\share\books\A.cbz")
            ));
        }
    }

    #[test]
    fn handle_release_waits_until_the_deadline_and_keeps_late_workers() {
        use super::PendingHandleRelease;
        use std::time::{Duration, Instant};

        let (answered_tx, answered_rx) = crossbeam_channel::bounded(1);
        let (gone_tx, gone_rx) = crossbeam_channel::bounded::<()>(1);
        let (late_tx, late_rx) = crossbeam_channel::bounded(1);
        let mut pending = PendingHandleRelease::default();
        pending.push(Some(answered_rx));
        pending.push(Some(gone_rx));
        pending.push(Some(late_rx));
        pending.push(None);
        answered_tx.send(()).unwrap();
        drop(gone_tx);

        let started = Instant::now();
        pending.wait_until(started + Duration::from_millis(30));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Only the worker that has not answered is left for the delete thread.
        assert_eq!(pending.outstanding(), 1);

        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            late_tx.send(()).unwrap();
        });
        pending.wait_until(Instant::now() + Duration::from_secs(5));
        assert_eq!(pending.outstanding(), 0);
        answer.join().unwrap();
    }

    #[test]
    fn delete_confirmation_is_not_started_while_another_book_is_loading() {
        assert!(!can_begin_delete(true));
        assert!(can_begin_delete(false));
    }

    #[test]
    fn delete_thread_panic_still_requests_repaint_and_disconnects() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let ctx = egui::Context::default();
        let repaints = Arc::new(AtomicUsize::new(0));
        let repaints_cb = repaints.clone();
        ctx.set_request_repaint_callback(move |_| {
            repaints_cb.fetch_add(1, Ordering::Relaxed);
        });
        let (sender, receiver) = crossbeam_channel::bounded(1);
        super::run_delete_thread_body(sender, ctx, || {
            panic!("simulated delete panic");
        });

        assert_eq!(
            receiver.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        );
        assert!(
            repaints.load(Ordering::Relaxed) >= 1,
            "panicking delete thread must still request a UI repaint"
        );
    }

    fn write_synthetic_cbz(path: &Path, page_names: &[&str]) {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = fs::File::create(path).expect("create synthetic cbz");
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (index, name) in page_names.iter().enumerate() {
            let width = 16 + index as u32 * 4;
            let pixels = vec![120u8; width as usize * 16 * 3];
            let mut bytes = Vec::new();
            PngEncoder::new(&mut bytes)
                .write_image(&pixels, width, 16, ColorType::Rgb8.into())
                .expect("encode synthetic png");
            zip.start_file(*name, options).expect("zip start_file");
            zip.write_all(&bytes).expect("zip write");
        }
        zip.finish().expect("zip finish");
    }

    #[test]
    fn delete_archive_releases_open_handles_without_leaving_ghost_entry() {
        let dir = temp_test_dir("delete-archive-handles");
        let books_dir = dir.join("books");
        fs::create_dir_all(&books_dir).expect("create books_dir");
        let book1 = books_dir.join("book-1.cbz");
        let book2 = books_dir.join("book-2.cbz");
        write_synthetic_cbz(&book1, &["001.png"]);
        write_synthetic_cbz(&book2, &["001.png"]);

        let ctx = egui::Context::default();
        let store = StateStore::open_in(&dir);
        let mut app = SuiSuiViewApp::new(
            AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
            store,
            None,
            None,
            None,
        );
        let source: crate::core::source::SharedSource =
            Arc::new(crate::core::source::ZipCbzSource::open(&book1).expect("open book1"));
        let source_weak = Arc::downgrade(&source);
        let book_id = source.book_id().to_owned();
        app.session.book_id = Some(book_id.clone());
        app.session.open_origin = Some(OpenOrigin::ZipCbz);
        app.session.opened_path = Some(book1.clone());
        app.session.source = Some(source);

        // Cache book1's archive handle in the bookmark thumbnail worker too.
        let mut thumbs = ui::BookmarkThumbnails::new(ctx.clone());
        let book1_str = book1.to_string_lossy().to_string();
        let _ = thumbs.thumbnail(
            None,
            &book_id,
            Some(&book1_str),
            0,
            Some("001.png"),
            crate::core::worker::DecodeOptions::default(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut thumb_ready = false;
        while std::time::Instant::now() < deadline {
            thumbs.drain(&ctx);
            if matches!(
                thumbs.thumbnail(
                    None,
                    &book_id,
                    Some(&book1_str),
                    0,
                    Some("001.png"),
                    crate::core::worker::DecodeOptions::default(),
                ),
                ui::BookmarkThumbnailState::Ready { .. }
            ) {
                thumb_ready = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            thumb_ready,
            "bookmark thumbnail should load and cache source"
        );
        app.bookmark_thumbnails = Some(thumbs);

        // On Windows, verify open OS handles currently block exclusive access
        // (the same lock that breaks Recycle Bin moves and folder cleanup).
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive_before = fs::OpenOptions::new().read(true).share_mode(0).open(&book1);
            assert!(
                exclusive_before.is_err(),
                "book1 should have open archive handles before delete"
            );
        }

        // Releasing handles before delete must immediately drop both session
        // and bookmark-thumbnail handles so exclusive OS access succeeds.
        app.release_handles_for_delete(&book1, OpenOrigin::ZipCbz);
        assert!(
            source_weak.upgrade().is_none(),
            "open archive SharedSource handle must be dropped before delete runs"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive_after = fs::OpenOptions::new().read(true).share_mode(0).open(&book1);
            assert!(
                exclusive_after.is_ok(),
                "after releasing handles, exclusive access to book1 must succeed: {exclusive_after:?}"
            );
        }

        // Reinstall book1 and run the full end-to-end delete path as well.
        let source2: crate::core::source::SharedSource =
            Arc::new(crate::core::source::ZipCbzSource::open(&book1).expect("reopen book1"));
        let source2_weak = Arc::downgrade(&source2);
        app.session.source = Some(source2);
        app.settings.confirm_delete = false;
        let plan = app
            .current_delete_after_plan()
            .expect("delete plan for open cbz");
        app.execute_delete_plan(DeleteMode::Permanent, plan);
        let delete_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.delete_in_progress() && std::time::Instant::now() < delete_deadline {
            app.poll_delete_job();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.delete_in_progress(), "delete job should finish");
        assert!(
            source2_weak.upgrade().is_none(),
            "execute_delete_plan must drop open archive SharedSource handle"
        );
        assert!(!book1.exists(), "deleted archive must be gone");

        // Removing book2 and the parent directory must succeed immediately.
        fs::remove_file(&book2).expect("remove book2");
        let remove_dir_res = fs::remove_dir(&books_dir);
        assert!(
            remove_dir_res.is_ok(),
            "parent directory removal must succeed immediately once archive handles are released: {remove_dir_res:?}"
        );
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A folder book of synthetic pages whose reads wait until `open` is set
    /// (up to a few seconds), so a test can hold background workers busy.
    /// Prefix reads return a tiny PNG; whole-page reads fail, so a thumbnail
    /// worker never writes to the shared disk cache.
    struct GatedFolderBook {
        dir: PathBuf,
        names: Vec<String>,
        open: Arc<std::sync::atomic::AtomicBool>,
        reads: Arc<std::sync::atomic::AtomicUsize>,
        prefix_reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl GatedFolderBook {
        fn new(dir: &Path, pages: usize, open: bool) -> Arc<Self> {
            Arc::new(Self {
                dir: dir.to_path_buf(),
                names: (0..pages).map(|page| format!("{page:03}.png")).collect(),
                open: Arc::new(std::sync::atomic::AtomicBool::new(open)),
                reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                prefix_reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            })
        }

        fn wait_open(&self) {
            use std::sync::atomic::Ordering;
            self.reads.fetch_add(1, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !self.open.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// Page reads of any kind, counted when they start.
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Header reads, which only the strip prescan makes here.
        fn prefix_reads(&self) -> usize {
            self.prefix_reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl BookSource for GatedFolderBook {
        fn title(&self) -> &str {
            "gated"
        }
        fn source_path(&self) -> &Path {
            &self.dir
        }
        fn book_id(&self) -> &str {
            "gated-folder"
        }
        fn page_count(&self) -> usize {
            self.names.len()
        }
        fn page_name(&self, index: usize) -> Option<&str> {
            self.names.get(index).map(String::as_str)
        }
        fn page_file_path(&self, index: usize) -> Option<PathBuf> {
            Some(self.dir.join(self.names.get(index)?))
        }
        fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
            self.wait_open();
            Err(crate::core::source::SourceError::Unsupported(
                "synthetic".to_owned(),
            ))
        }
        fn read_page_prefix(
            &self,
            _index: usize,
            _max_bytes: usize,
        ) -> Result<Vec<u8>, crate::core::source::SourceError> {
            self.prefix_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.wait_open();
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(2, 3)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            Ok(png.into_inner())
        }
        fn reads_page_prefix_cheaply(&self) -> bool {
            true
        }
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        condition()
    }

    #[test]
    fn delete_handle_release_waits_for_busy_workers_together_and_briefly() {
        use std::time::{Duration, Instant};

        let dir = temp_test_dir("delete-release-bounded");
        let (mut app, ctx, _) = strip_test_app(&dir, "release-bounded", 4, false);
        let book = GatedFolderBook::new(&dir, 4, false);
        app.session.source = Some(book.clone());
        app.session.open_origin = Some(OpenOrigin::Folder);
        // Two workers busy on the book: the strip prescan and the bookmark
        // thumbnail worker each wait inside a page read.
        app.kick_strip_dim_scan();
        assert!(wait_until(|| book.reads() >= 1));
        let mut thumbnails = ui::BookmarkThumbnails::new(ctx.clone());
        thumbnails.prewarm(
            Some(book.clone()),
            "gated-folder",
            None,
            0,
            Some("000.png"),
            crate::core::worker::DecodeOptions::default(),
        );
        assert!(wait_until(|| book.reads() >= 2));
        app.bookmark_thumbnails = Some(thumbnails);

        let started = Instant::now();
        let pending = app.release_handles_for_delete(&dir.join("000.png"), OpenOrigin::Folder);
        let waited = started.elapsed();

        // Each worker used to get its own 200 ms in turn.
        assert!(waited < Duration::from_millis(300), "UI waited {waited:?}");
        assert_eq!(
            pending.outstanding(),
            2,
            "busy workers are left to the delete thread"
        );
        book.open.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_page_delete_restarts_the_strip_prescan() {
        let dir = temp_test_dir("delete-failure-prescan");
        let (mut app, _ctx, _) = strip_test_app(&dir, "failure-prescan", 4, false);
        let book = GatedFolderBook::new(&dir, 4, true);
        app.session.source = Some(book.clone());
        app.session.open_origin = Some(OpenOrigin::Folder);
        app.session.current_page = 1;
        app.kick_strip_dim_scan();
        assert!(wait_until(|| book.prefix_reads() == 4));

        // The page file was never written, so the delete fails and the book
        // stays open.
        let plan = app.current_delete_after_plan().expect("delete plan");
        assert!(!plan.target.exists());
        app.execute_delete_plan(DeleteMode::Permanent, plan);
        assert!(wait_until(|| {
            app.poll_delete_job();
            !app.delete_in_progress()
        }));
        assert!(app.session.source.is_some());

        assert!(
            wait_until(|| book.prefix_reads() == 8),
            "the strip must prescan the book again, read {} page headers",
            book.prefix_reads()
        );
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    struct FakeSource {
        source_path: PathBuf,
        page_files: Vec<PathBuf>,
    }

    impl BookSource for FakeSource {
        fn title(&self) -> &str {
            "fake"
        }

        fn source_path(&self) -> &Path {
            &self.source_path
        }

        fn book_id(&self) -> &str {
            "fake"
        }

        fn page_count(&self) -> usize {
            self.page_files.len()
        }

        fn page_name(&self, _index: usize) -> Option<&str> {
            None
        }

        fn page_file_path(&self, index: usize) -> Option<PathBuf> {
            self.page_files.get(index).cloned()
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            unreachable!("delete planning tests do not read pages")
        }
    }

    fn path(value: &str) -> PathBuf {
        PathBuf::from(value)
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}

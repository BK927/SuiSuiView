use super::*;
use crate::app::sibling_books::{invalidate_sibling_book_cache, same_path, sibling_book_path};
use crate::core::formats::{
    is_image_page_name, unsupported_format_for_extension, UnsupportedFormat,
};
use crate::core::i18n::I18n;
use crate::core::source::{ArchiveProblem, SourceError};
use std::io::ErrorKind;
use zip::result::ZipError;

const SIBLING_OPEN_RETRY_LIMIT: usize = 16;

/// Why a book could not be opened, in the UI language. The usual reasons are
/// translated and leave out the path, which the message around them names;
/// any other error stays as its reader wrote it.
pub(super) fn source_error_text(error: &SourceError, i18n: I18n) -> String {
    let key = match error {
        SourceError::NoPages(_) => "status.open_error.no_pages",
        SourceError::Io(error) if error.kind() == ErrorKind::NotFound => {
            "status.open_error.not_found"
        }
        SourceError::Io(error) if error.kind() == ErrorKind::PermissionDenied => {
            "status.open_error.no_access"
        }
        SourceError::Zip(ZipError::InvalidArchive(_)) => "status.open_error.damaged",
        SourceError::Archive { problem, .. } => match problem {
            ArchiveProblem::Encrypted => "status.open_error.encrypted",
            ArchiveProblem::Damaged => "status.open_error.damaged",
            ArchiveProblem::MultiVolume => "status.open_error.multi_volume",
            ArchiveProblem::SolidRar4 => "status.open_error.solid_rar4",
        },
        _ => return error.to_string(),
    };
    i18n.text(key)
}

/// The open-failure text for a path whose kind has no open origin.
fn unsupported_open_message(i18n: I18n, kind: SourceKind, path: &Path) -> String {
    if kind == SourceKind::UnsupportedRar {
        return i18n.text("status.unsupported.rar");
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let Some((descriptor, reason)) = unsupported_format_for_extension(extension) else {
        return i18n.with_vars(
            "status.unsupported.file_type",
            &[("path", path.display().to_string())],
        );
    };
    let key = match reason {
        UnsupportedFormat::SystemCodecOnly => "status.unsupported.system_codec",
        UnsupportedFormat::RestrictedReadOnly => "status.unsupported.restricted",
        UnsupportedFormat::Blocked => "status.unsupported.blocked",
        UnsupportedFormat::NoValidatedDecoder => "status.unsupported.no_decoder",
    };
    i18n.with_vars(key, &[("format", descriptor.name.to_owned())])
}

/// The open-failure text for a bookmark whose file is gone. It names the
/// file, not its folders, and the bookmark itself stays as it is: the owner's
/// rule is to say plainly that the file is missing, never to quietly rewrite
/// the reader's bookmarks.
fn bookmark_file_missing_message(i18n: I18n, path: &Path) -> String {
    i18n.with_vars("bookmark.file_missing", &[("name", file_name_text(path))])
}

fn file_name_text(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// True when a bookmark jump's path is not on disk at all (a deleted image,
/// archive or folder). Other failures, such as a denied read, still report
/// the open error. Runs on the open thread; plugin virtual paths have no file.
fn bookmark_file_is_missing(path: &Path) -> bool {
    !crate::core::plugin::locator::is_virtual_book_path(path)
        && std::fs::metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// The image a bookmark made while viewing single images names, with its page
/// name. Such a bookmark is stored under the image the folder was opened
/// with, which can go while the bookmarked one stays.
fn bookmarked_single_image(jump: &PendingBookmarkJump) -> Option<(PathBuf, &str)> {
    let page_name = jump.page_name.as_deref()?;
    let stored_name = jump.path.file_name()?.to_string_lossy();
    if !is_image_page_name(&stored_name) {
        return None;
    }
    Some((jump.path.parent()?.join(page_name), page_name))
}

pub(in crate::app) struct SourceTaskOutput {
    generation: u64,
    result: Result<Option<LoaderEvent>, String>,
    failure_action: OpenFailureAction,
    /// A bookmark jump found its file gone; the list marks the bookmark.
    missing_bookmark_file: Option<PathBuf>,
    /// A bookmark jump found its book but not its page (bookmark path, page
    /// name); the list marks the bookmark and the current book stays.
    missing_bookmark_page: Option<(String, String)>,
    /// File names of the books passed over because they would not open.
    skipped: Vec<String>,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn open_sibling_async(&mut self, current: PathBuf, direction: isize) {
        self.pending_bookmark_jump = None;
        let fallback = Some(self.open_view_fallback());
        self.clear_adjacent_seed_cache();
        self.start_source_task(
            current,
            if direction >= 0 {
                NavigationDirection::Forward
            } else {
                NavigationDirection::Backward
            },
            fallback,
            None,
            OpenFailureAction::KeepCurrent,
            Some(direction),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_source_task(
        &mut self,
        path: PathBuf,
        initial_direction: NavigationDirection,
        view_fallback: Option<OpenViewFallback>,
        explicit_page: Option<usize>,
        failure_action: OpenFailureAction,
        sibling_direction: Option<isize>,
    ) {
        // At the start, not when the book is there: a list opened again while a
        // slow book loads is wanted.
        self.leave_catalog();
        self.source_task_failure_action = failure_action;
        self.open_failure = None;
        self.open_notice = None;
        self.session.pending_delete_dialog = None;
        self.loader_generation = self.loader_generation.wrapping_add(1);
        let generation = self.loader_generation;
        // Their results would be stale now; drop what they hold at once.
        self.retry_loader.cancel();
        self.seeded_loader.cancel();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        {
            self.open_to_first_visible_trace =
                Some(perf::OpenToFirstVisibleTrace::new("async_open"));
        }
        let i18n = self.i18n();
        let store = self.store.fork_for_background();
        let settings = self.settings.clone();
        let seed_target_long_edge = open_seed_target_long_edge(self.session.target_long_edge);
        let seed_plan = self.open_seed_plan();
        let seed_adjustment = self.seed_adjustment();
        let pending_jump = self.pending_bookmark_jump.clone();
        self.loader_pending = true;
        self.refresh_worker_prefetch();
        self.set_status(self.i18n().text("status.opening"));
        self.source_task.request_cancellable(&self.egui_ctx, move |cancellation| {
            let mut path = path;
            let gone = pending_jump.as_ref().filter(|jump| {
                sibling_direction.is_none() && jump.path == path && bookmark_file_is_missing(&path)
            });
            if let Some(jump) = gone {
                let failed = |message| SourceTaskOutput { generation, result: Err(message), failure_action, missing_bookmark_file: None, missing_bookmark_page: None, skipped: Vec::new() };
                match bookmarked_single_image(jump) {
                    Some((image, _)) if !bookmark_file_is_missing(&image) => path = image,
                    // Only this page is marked: other bookmarks stored under
                    // the same image may still have theirs.
                    Some((_, page_name)) => {
                        let message = crate::app::ui::page_missing_message(i18n, page_name);
                        let missing = (path.to_string_lossy().into_owned(), page_name.to_owned());
                        return SourceTaskOutput { missing_bookmark_page: Some(missing), ..failed(message) };
                    }
                    None => {
                        let message = bookmark_file_missing_message(i18n, &path);
                        return SourceTaskOutput { missing_bookmark_file: Some(path), ..failed(message) };
                    }
                }
            }
            let mut missing_bookmark_page = None;
            let mut skipped = Vec::new();
            let result = (|| {
                let _stall_scope = crate::core::stall_trace::scope(crate::core::stall_trace::Stage::OpenPath);
                let origin_path = path.clone();
                let mut path = path;
                let mut last_failure = None;
                for attempt in 0..=SIBLING_OPEN_RETRY_LIMIT {
                    if cancellation.cancelled() { return Ok(None); }
                    if let Some(direction) = sibling_direction {
                        let _stall_scope = crate::core::stall_trace::scope(crate::core::stall_trace::Stage::SiblingNavigation);
                        let Some(next) = sibling_book_path(&path, direction) else { return last_failure.map_or(Ok(None), Err); };
                        // The first candidate may legitimately wrap to the only
                        // book. After a failed attempt, stop when we circle back.
                        if attempt > 0 && same_path(&next, &origin_path) { return last_failure.map_or(Ok(None), Err); }
                        path = next;
                    }
                    if cancellation.cancelled() { return Ok(None); }
                    let kind = classify_path(&path);
                    if cancellation.cancelled() { return Ok(None); }
                    let Some(origin) = open_origin_for_source_kind(kind) else {
                        return Err(unsupported_open_message(i18n, kind, &path));
                    };
                    let started = Instant::now();
                    let source_result = open_source_from_path(&path);
                    if cancellation.cancelled() { return Ok(None); }
                    perf::record_open_source(started, origin.perf_label(), source_result.is_ok());
                    let result = match source_result {
                        Ok((source, forced_page)) => Ok(prepare_source_open(&store, source, forced_page, origin, &path, settings.resume_by_file_identity)),
                        Err(error) => Err(LoaderFailure::Source(error)),
                    };
                    if sibling_direction.is_some() && attempt < SIBLING_OPEN_RETRY_LIMIT {
                        if let Err(failure) = &result {
                            invalidate_sibling_book_cache();
                            last_failure = Some(i18n.with_vars("status.open_failed", &[("path", path.display().to_string()), ("error", failure.text(i18n))]));
                            // A folder without pages is no book, just a folder.
                            let plain_folder = origin == OpenOrigin::Folder && matches!(failure, LoaderFailure::Source(SourceError::NoPages(_)));
                            if !plain_folder {
                                skipped.push(file_name_text(&path));
                            }
                            continue;
                        }
                    }
                    if cancellation.cancelled() { return Ok(None); }
                    // A bookmark whose page file is gone has nowhere to go:
                    // say so and keep the current book, rather than open this
                    // one somewhere the reader did not ask for.
                    if let Some(page_name) = result.as_ref().ok().and_then(|prepared| bookmark_page_missing_on_open(prepared.source.as_ref(), pending_jump.as_ref(), &path)) {
                        missing_bookmark_page = Some((path.to_string_lossy().into_owned(), page_name.to_owned()));
                        return Err(crate::app::ui::page_missing_message(i18n, page_name));
                    }
                    let seeded_page = result.as_ref().ok().and_then(|prepared| {
                        let (decode, seed_target_view) = seed_plan.resolve(&settings, prepared.speculative_reading_position.as_ref(), view_fallback);
                        let pending_page = pending_jump.as_ref().and_then(|pending| pending_bookmark_page(prepared.source.as_ref(), pending));
                        let page_index = selected_open_page(prepared.source.as_ref(), explicit_page, prepared.forced_page, prepared.speculative_reading_position.as_ref(), pending_page);
                        let started = Instant::now();
                        let seeded = prepare_seeded_first_page(prepared.source.as_ref(), page_index, seed_target_long_edge, decode, false, seed_target_view);
                        perf::record_startup_seed_prepare(started, origin.perf_label(), page_index, seed_target_long_edge, seeded.is_some());
                        seeded
                    });
                    if cancellation.cancelled() { return Ok(None); }
                    let seeded_page = seeded_page.map(|seed| seed.adjusted_by(seed_adjustment));
                    if cancellation.cancelled() { return Ok(None); }
                    return Ok(Some(LoaderEvent { generation, path, origin, initial_direction, view_fallback, explicit_page, failure_action, result, seeded_page, seeded_followup_page: None, discovery_attempt: 1 }));
                }
                unreachable!("the last attempt always returns its loader result")
            })();
            SourceTaskOutput { generation, result, failure_action, missing_bookmark_file: None, missing_bookmark_page, skipped }
        });
    }

    pub(in crate::app) fn drain_source_task(&mut self) {
        let Some(result) = self.source_task.poll() else {
            return;
        };
        let output = match result {
            Ok(output) if output.generation == self.loader_generation => output,
            Ok(_) => return,
            Err(error) => SourceTaskOutput {
                generation: self.loader_generation,
                result: Err(error),
                failure_action: self.source_task_failure_action,
                missing_bookmark_file: None,
                missing_bookmark_page: None,
                skipped: Vec::new(),
            },
        };
        let SourceTaskOutput {
            result,
            failure_action,
            missing_bookmark_file,
            missing_bookmark_page,
            skipped,
            ..
        } = output;
        if let Some(path) = missing_bookmark_file {
            self.missing_bookmark_files
                .insert(path.to_string_lossy().into_owned());
        }
        if let Some((path, page_name)) = missing_bookmark_page {
            self.missing_bookmark_pages.insert(path, page_name);
        }
        match result {
            Ok(Some(event)) => {
                // The file is back (or never went): drop a missing mark.
                if !self.missing_bookmark_files.is_empty() {
                    self.missing_bookmark_files
                        .remove(event.path.to_string_lossy().as_ref());
                }
                if !skipped.is_empty() {
                    self.open_notice = Some(self.i18n().with_vars(
                        "status.sibling_book_skipped",
                        &[("name", skipped.join(", "))],
                    ));
                }
                self.handle_loader_event(event);
            }
            result => {
                self.loader_pending = false;
                self.pending_bookmark_jump = None;
                self.sibling_book_visual_pending = false;
                #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
                {
                    self.open_to_first_visible_trace = None;
                }
                match result {
                    Ok(None) => {
                        self.refresh_worker_prefetch();
                        if !self.slideshow_found_no_next_book() {
                            self.notify(self.i18n().text("status.no_sibling_book"));
                        }
                    }
                    Err(error) => {
                        self.clear_pending_sibling_book_turns();
                        self.handle_open_failure(error, failure_action);
                    }
                    Ok(Some(_)) => unreachable!(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{bookmark_file_is_missing, bookmark_file_missing_message, source_error_text};
    use crate::core::i18n::{I18n, ResolvedLanguage};
    use crate::core::source::{ArchiveProblem, SourceError};
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use zip::result::ZipError;

    #[test]
    fn usual_open_failures_are_translated_and_repeat_no_path() {
        let korean = I18n::resolved(ResolvedLanguage::KoKr);
        let archive = |problem| SourceError::Archive {
            problem,
            detail: "English detail".to_owned(),
        };
        for error in [
            SourceError::NoPages(PathBuf::from("C:/books/private folder")),
            SourceError::Io(ErrorKind::NotFound.into()),
            SourceError::Io(ErrorKind::PermissionDenied.into()),
            SourceError::Zip(ZipError::InvalidArchive("no end of directory".into())),
            archive(ArchiveProblem::Encrypted),
            archive(ArchiveProblem::Damaged),
            archive(ArchiveProblem::MultiVolume),
            archive(ArchiveProblem::SolidRar4),
        ] {
            let text = source_error_text(&error, korean);
            assert_ne!(text, error.to_string());
            // A missing catalog entry would show its key.
            assert!(!text.starts_with("status."), "{text}");
            assert!(!text.contains("private folder"), "{text}");
        }

        let other = SourceError::Unsupported("Not a 7Z archive".to_owned());
        assert_eq!(source_error_text(&other, korean), "Not a 7Z archive");
    }

    #[test]
    fn a_bookmark_file_is_missing_only_when_it_is_not_on_disk() {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-bookmark-missing-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("002.jpg");
        fs::write(&image, b"x").unwrap();

        assert!(!bookmark_file_is_missing(&image));
        assert!(!bookmark_file_is_missing(&dir));
        fs::remove_file(&image).unwrap();
        assert!(bookmark_file_is_missing(&image));
        assert!(bookmark_file_is_missing(&dir.join("gone")));
        // A plugin's virtual book has no file to look for.
        let virtual_book = Path::new("suisui-plugin:demo/book");
        assert!(!bookmark_file_is_missing(virtual_book));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_bookmark_message_names_the_file_not_its_folders() {
        let path = Path::new("C:/books/private folder/002.jpg");
        let english = bookmark_file_missing_message(I18n::resolved(ResolvedLanguage::EnUs), path);
        let korean = bookmark_file_missing_message(I18n::resolved(ResolvedLanguage::KoKr), path);

        assert_eq!(english, "This bookmark's file no longer exists: 002.jpg");
        assert_eq!(korean, "이 책갈피의 파일을 찾을 수 없습니다: 002.jpg");
    }
}

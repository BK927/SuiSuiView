//! Cross-process transactions for book records and the app state.
//!
//! A `BookRecord` contains several independently owned domains: automatic
//! reading position, manual page bookmarks, and the upscaler probe. Writers
//! must therefore re-read the latest record inside their write transaction
//! and change only the domain they own. Writing a cached whole record would
//! silently erase another app instance's newer fields.

use super::open_prepare::book_record_path_scope_changed;
use super::storage::{records, TxError};
use super::tolerant::parse_persisted_state;
use super::{BookRecord, FitMode, PersistedState, ReadingDirection, ReadingPosition, StateStore};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use suisuiview_foundation::perf_trace::{self, PerfField};

/// A whole-file lock, released on drop or when the process ends. The
/// database has its own locking; this one serializes creating it.
pub(super) struct ExclusiveFileLock(File);

impl ExclusiveFileLock {
    pub(super) fn acquire_waiting(path: &Path, limit: Duration) -> io::Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(TryLockError::WouldBlock) if started.elapsed() < limit => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "saved data is being prepared by another app instance",
                    ));
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }
}

impl Drop for ExclusiveFileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Write `record` over `latest` (both read in this transaction) and move the
/// catalog revision when the record's set of stored paths changed.
pub(super) fn write_record_locked(
    tx: &rusqlite::Transaction<'_>,
    record: &BookRecord,
    latest: Option<&BookRecord>,
) -> Result<(), TxError> {
    records::write_record(tx, record, latest)?;
    if book_record_path_scope_changed(latest, Some(record)) {
        records::bump_catalog_revision(tx)?;
    }
    Ok(())
}

impl StateStore {
    pub(super) fn mutate_state_file<R>(
        &self,
        mutate: impl FnOnce(&mut PersistedState) -> (R, bool),
    ) -> io::Result<R> {
        let started = Instant::now();
        let result = self.db.write(|tx| {
            let mut latest = match records::read_app_state(tx)? {
                Some(text) => parse_persisted_state(&text).map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid app state: {error}"),
                    )
                })?,
                None => PersistedState::default(),
            };
            latest.settings.normalize_product_choices();
            let (value, changed) = mutate(&mut latest);
            if changed {
                latest.version = 4;
                records::write_app_state(tx, &serde_json::to_string(&latest)?)?;
            }
            Ok(value)
        });
        perf_trace::record_duration_if_at_least(
            "state_save",
            started.elapsed(),
            Duration::from_millis(20),
            &[PerfField::Bool("success", result.is_ok())],
        );
        result
    }

    /// Persist an automatic-reading-position snapshot without replacing manual
    /// bookmarks or the upscaler probe written by another app instance.
    pub(super) fn persist_reading_record(&mut self, update: &BookRecord) -> io::Result<()> {
        let merged = self.db.write(|tx| {
            if records::read_redirect(tx, &update.book_id)?.is_some() {
                // Another instance migrated this identity while this process still
                // had an automatic resume write buffered. Dropping the stale write
                // is safer than recreating the retired record.
                return Ok(None);
            }
            let latest = records::read_record(tx, &update.book_id)?;
            let merged = merge_reading_record(latest.clone(), update);
            write_record_locked(tx, &merged, latest.as_ref())?;
            Ok(Some(merged))
        })?;
        let mut books = self.books.borrow_mut();
        match merged {
            Some(merged) => {
                books.records.insert(merged.book_id.clone(), merged);
            }
            None => {
                books.records.remove(&update.book_id);
            }
        }
        Ok(())
    }

    /// Mutate a non-reading-position domain against the newest stored record.
    /// If an automatic position is buffered for this book, fold it in first so
    /// the one transaction can safely persist both independent updates.
    pub(super) fn mutate_book_record<R>(
        &mut self,
        book_id: &str,
        mutate: impl FnOnce(&mut BookRecord) -> (R, bool),
    ) -> io::Result<Option<R>> {
        let pending = self.pending_books.get(book_id).cloned();
        let pending_was_merged = pending.is_some();
        let outcome = self.db.write(|tx| {
            if records::read_redirect(tx, book_id)?.is_some() {
                // Manual actions from a stale window must not resurrect the old id.
                // Returning None surfaces the existing "record no longer exists"
                // result to actions that require a record.
                return Ok(Err(true));
            }
            let latest = records::read_record(tx, book_id)?;
            let record = match pending {
                Some(pending) => Some(merge_reading_record(latest.clone(), &pending)),
                None => latest.clone(),
            };
            let Some(mut record) = record else {
                return Ok(Err(false));
            };
            let (result, changed) = mutate(&mut record);
            if changed || pending_was_merged {
                write_record_locked(tx, &record, latest.as_ref())?;
            }
            Ok(Ok((result, record)))
        })?;
        match outcome {
            Ok((result, record)) => {
                self.books
                    .borrow_mut()
                    .records
                    .insert(record.book_id.clone(), record);
                if pending_was_merged {
                    self.pending_books.remove(book_id);
                }
                Ok(Some(result))
            }
            Err(redirected) => {
                if redirected {
                    self.books.borrow_mut().records.remove(book_id);
                }
                Ok(None)
            }
        }
    }

    pub(super) fn ensure_book_record_shell_transaction(
        &mut self,
        book_id: &str,
        title: &str,
        total_pages: usize,
    ) -> io::Result<()> {
        let pending = self.pending_books.get(book_id).cloned();
        let record = self.db.write(|tx| {
            if records::read_redirect(tx, book_id)?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "book record identity was retired",
                )
                .into());
            }
            let latest = records::read_record(tx, book_id)?;
            let should_write = pending.is_some() || latest.is_none();
            let record = match &pending {
                Some(pending) => merge_reading_record(latest.clone(), pending),
                None => match latest.clone() {
                    Some(record) => record,
                    None => manual_record_shell(book_id, title, total_pages),
                },
            };
            if should_write {
                write_record_locked(tx, &record, latest.as_ref())?;
            }
            Ok(record)
        })?;
        self.books
            .borrow_mut()
            .records
            .insert(book_id.to_owned(), record);
        self.pending_books.remove(book_id);
        Ok(())
    }
}

fn manual_record_shell(book_id: &str, title: &str, total_pages: usize) -> BookRecord {
    BookRecord {
        book_id: book_id.to_owned(),
        title: title.to_owned(),
        last_page: 0,
        last_page_name: None,
        total_pages,
        known_paths: Vec::new(),
        reading_direction: ReadingDirection::default(),
        fit_mode: FitMode::default(),
        manual_zoom: None,
        view_mode: None,
        strip_offset_frac: None,
        smart_spread_phase: 0,
        path_positions: Default::default(),
        page_bookmarks: Vec::new(),
        updated_at: 0,
    }
}

pub(super) fn merge_reading_record(latest: Option<BookRecord>, update: &BookRecord) -> BookRecord {
    let Some(mut merged) = latest else {
        return update.clone();
    };

    let latest_position_time = newest_position(&merged).map(|position| position.updated_at);
    let update_position_time = newest_position(update).map(|position| position.updated_at);

    merged.title = update.title.clone();
    merged.total_pages = update.total_pages;
    for path in &update.known_paths {
        if !merged.known_paths.contains(path) {
            merged.known_paths.push(path.clone());
        }
    }
    if merged.known_paths.len() > 8 {
        let extra = merged.known_paths.len() - 8;
        merged.known_paths.drain(0..extra);
    }
    for (path, position) in &update.path_positions {
        let replace = merged
            .path_positions
            .get(path)
            .is_none_or(|current| position.updated_at >= current.updated_at);
        if replace {
            merged.path_positions.insert(path.clone(), position.clone());
        }
    }

    if update_position_time >= latest_position_time {
        apply_global_reading_record(&mut merged, update);
    } else if let Some(position) = newest_position(&merged) {
        apply_global_reading_position(&mut merged, &position);
    } else if update.updated_at >= merged.updated_at {
        apply_global_reading_record(&mut merged, update);
    }
    merged.updated_at = merged.updated_at.max(update.updated_at);
    merged
}

pub(super) fn newest_position(record: &BookRecord) -> Option<ReadingPosition> {
    record
        .path_positions
        .values()
        .max_by_key(|position| position.updated_at)
        .cloned()
}

pub(super) fn apply_global_reading_position(record: &mut BookRecord, position: &ReadingPosition) {
    record.last_page = position.last_page.min(record.total_pages.saturating_sub(1));
    record.last_page_name = position.last_page_name.clone();
    record.reading_direction = position.reading_direction;
    record.fit_mode = position.fit_mode;
    record.manual_zoom = position.manual_zoom;
    record.view_mode = position.view_mode.clone();
    record.strip_offset_frac = position.strip_offset_frac;
    record.smart_spread_phase = position.smart_spread_phase;
}

fn apply_global_reading_record(record: &mut BookRecord, update: &BookRecord) {
    record.last_page = update.last_page.min(record.total_pages.saturating_sub(1));
    record.last_page_name = update.last_page_name.clone();
    record.reading_direction = update.reading_direction;
    record.fit_mode = update.fit_mode;
    record.manual_zoom = update.manual_zoom;
    record.view_mode = update.view_mode.clone();
    record.strip_offset_frac = update.strip_offset_frac;
    record.smart_spread_phase = update.smart_spread_phase;
}

#[cfg(test)]
mod tests {
    use super::merge_reading_record;
    use crate::state::storage::records;
    use crate::state::{
        AppSettings, BookRecord, FastStartFailureNotice, FitMode, PageBookmark, PersistedState,
        ReadingDirection, ReadingPosition, RendererMode, StateStore, WindowPlacement,
    };
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn reading_merge_keeps_manual_bookmarks_and_uses_newest_position() {
        let mut latest = record_at(7, 20);
        latest.page_bookmarks.push(PageBookmark {
            page: 3,
            source_path: "book.cbz".into(),
            title: "Manual mark".into(),
            page_name: Some("004.jpg".into()),
            pinned: false,
            created_at: 19,
            updated_at: 20,
        });
        let update = record_at(2, 10);

        let merged = merge_reading_record(Some(latest), &update);

        assert_eq!(merged.last_page, 7);
        assert_eq!(merged.page_bookmarks.len(), 1);
        assert_eq!(merged.page_bookmarks[0].title, "Manual mark");
    }

    #[test]
    fn equally_recent_reading_positions_use_the_last_serialized_update() {
        let latest = record_at(7, 20);
        let update = record_at(2, 20);

        let merged = merge_reading_record(Some(latest), &update);

        assert_eq!(merged.last_page, 2);
        assert_eq!(merged.last_page_name.as_deref(), Some("002.jpg"));
    }

    #[test]
    fn stale_window_flush_preserves_settings_written_by_another_store() {
        let base = unique_base("state-window-settings");
        let mut window_store = store_at(&base);
        let mut settings_store = store_at(&base);
        let placement = WindowPlacement {
            inner_size: Some([1111.0, 777.0]),
            outer_position: Some([20.0, 30.0]),
            outer_position_px: Some([20, 30]),
            normal_rect_px: Some([20, 30, 1131, 807]),
            maximized: false,
        };
        assert!(window_store.update_window_placement_deferred(placement.clone()));
        let mut settings = settings_store.settings().clone();
        settings.show_status_bar = true;
        settings_store.update_settings(settings).unwrap();

        window_store.flush().unwrap();

        let reopened = store_at(&base);
        assert!(reopened.settings().show_status_bar);
        assert_eq!(reopened.window_placement(), &placement);
    }

    #[test]
    fn settings_three_way_merge_preserves_independent_changes_and_rejects_conflicts() {
        let base = unique_base("state-settings-merge");
        let mut first = store_at(&base);
        first.update_settings(AppSettings::default()).unwrap();
        let mut second = store_at(&base);

        let mut first_settings = first.settings().clone();
        first_settings.show_status_bar = true;
        first.update_settings(first_settings).unwrap();

        let mut second_settings = second.settings().clone();
        second_settings.show_filename_overlay = true;
        let merged = second.update_settings(second_settings).unwrap();
        assert!(merged.show_status_bar);
        assert!(merged.show_filename_overlay);

        let mut third = store_at(&base);
        let mut fourth = store_at(&base);
        let mut third_settings = third.settings().clone();
        third_settings.pixel_grid_min_zoom_pct = 900;
        third.update_settings(third_settings).unwrap();
        let mut fourth_settings = fourth.settings().clone();
        fourth_settings.pixel_grid_min_zoom_pct = 1000;
        let error = fourth
            .update_settings(fourth_settings)
            .expect_err("the same setting changed differently");
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(fourth.settings().pixel_grid_min_zoom_pct, 900);
        assert_eq!(store_at(&base).settings().pixel_grid_min_zoom_pct, 900);
    }

    /// Both windows add a tool; keys of a map are settings of their own.
    #[test]
    fn tools_added_and_removed_in_two_windows_are_merged() {
        use super::super::ToolConnection;
        let tool = |id: &str| {
            let text = format!(
                r#"{{"connection":1,"id":"{id}","name":"{id}","kind":"upscale","network":false,
                "homepage":"https://example.com","program":"x.exe","run":["{{in}}","{{out}}"]}}"#
            );
            ToolConnection::parse(text.as_bytes()).unwrap()
        };
        let ids = |settings: &AppSettings| -> Vec<String> {
            settings.tool_connections.keys().cloned().collect()
        };
        let base = unique_base("state-tools-merge");
        let mut first = store_at(&base);
        let mut settings = first.settings().clone();
        settings.add_tool_connection(tool("old"));
        first.update_settings(settings).unwrap();
        let mut second = store_at(&base);

        let mut settings = first.settings().clone();
        settings.add_tool_connection(tool("one"));
        settings.remove_tool_connection("old");
        first.update_settings(settings).unwrap();
        let mut settings = second.settings().clone();
        settings.add_tool_connection(tool("two"));
        let merged = second.update_settings(settings).unwrap();
        assert_eq!(ids(&merged), ["one", "two"]);
        assert_eq!(ids(store_at(&base).settings()), ["one", "two"]);
    }

    #[test]
    fn stale_notice_dismiss_does_not_hide_a_new_failure() {
        let base = unique_base("state-notice-identity");
        let mut first = store_at(&base);
        first
            .record_fast_start_failure(notice("first", false))
            .unwrap();
        let mut stale = store_at(&base);
        first
            .record_fast_start_failure(notice("second", false))
            .unwrap();

        assert!(!stale.mark_fast_start_failure_notice_shown().unwrap());

        let reopened = store_at(&base);
        let latest = reopened.fast_start_failure_notice().unwrap();
        assert_eq!(latest.stage, "second");
        assert!(!latest.shown);
    }

    #[test]
    fn single_setting_update_preserves_notice() {
        let base = unique_base("state-domain-preservation");
        let state = PersistedState {
            fast_start_failure: Some(notice("existing", false)),
            ..PersistedState::default()
        };
        fs::create_dir_all(&base).unwrap();
        // A 1.0 state.json carries the notice into the new database.
        fs::write(
            base.join("state.json"),
            serde_json::to_string_pretty(&state).unwrap(),
        )
        .unwrap();
        let mut store = store_at(&base);

        store.update_top_bar_pinned(false).unwrap();

        let persisted = stored_state(&base);
        assert!(!persisted.settings.top_bar_pinned);
        assert_eq!(persisted.fast_start_failure.unwrap().stage, "existing");
    }

    #[test]
    fn corrupt_state_is_not_overwritten_by_a_settings_update() {
        let base = unique_base("state-corrupt");
        let mut store = store_at(&base);
        let original = "{ corrupt state";
        write_raw_app_state(&base, original);

        let error = store
            .update_top_bar_pinned(false)
            .expect_err("malformed state must not be replaced");

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(raw_app_state(&base), original);
    }

    #[test]
    fn settings_update_succeeds_over_a_value_from_another_build() {
        let base = unique_base("state-unknown-value");
        let mut store = store_at(&base);
        let mut settings = serde_json::to_value(AppSettings::default()).unwrap();
        settings["top_bar_wgpu_upscale_methods"] =
            serde_json::json!(["Auto", "RemovedInThisBuild"]);
        let text = serde_json::json!({ "version": 4, "settings": settings }).to_string();
        write_raw_app_state(&base, &text);

        store.update_top_bar_pinned(false).unwrap();

        assert!(!stored_state(&base).settings.top_bar_pinned);
    }

    #[test]
    fn gpu_demotion_commits_renderer_and_notice_together_or_not_at_all() {
        let base = unique_base("state-gpu-demotion");
        let mut store = store_at(&base);
        let mut settings = store.settings().clone();
        settings.renderer_mode = RendererMode::Wgpu;
        store.update_settings(settings).unwrap();
        let before = raw_app_state(&base);
        // Another instance in the middle of a write holds the write lock.
        let mut other = rusqlite::Connection::open(store.path()).unwrap();
        let holding = other
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();

        let error = store
            .record_fast_start_failure_and_disable_gpu(notice("wgpu_prewarm", false))
            .expect_err("a held write lock must reject the whole transaction");
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        holding.rollback().unwrap();
        drop(other);
        assert_eq!(raw_app_state(&base), before);

        store
            .record_fast_start_failure_and_disable_gpu(notice("wgpu_prewarm", false))
            .unwrap();
        let reopened = store_at(&base);
        assert_eq!(
            reopened.settings().renderer_mode,
            RendererMode::LowMemoryGlow
        );
        assert_eq!(
            reopened.fast_start_failure_notice().unwrap().stage,
            "wgpu_prewarm"
        );
    }

    fn notice(stage: &str, shown: bool) -> FastStartFailureNotice {
        FastStartFailureNotice {
            id: format!("id-{stage}"),
            generated_at: format!("time-{stage}"),
            stage: stage.to_owned(),
            error: format!("error-{stage}"),
            shown,
            ..Default::default()
        }
    }

    fn store_at(base: &Path) -> StateStore {
        StateStore::open_in(base)
    }

    fn database_path(base: &Path) -> PathBuf {
        base.join(suisuiview_source::profile::STATE_DATABASE_FILE)
    }

    fn raw_app_state(base: &Path) -> String {
        let conn = rusqlite::Connection::open(database_path(base)).unwrap();
        records::read_app_state(&conn).unwrap().unwrap()
    }

    fn write_raw_app_state(base: &Path, text: &str) {
        let conn = rusqlite::Connection::open(database_path(base)).unwrap();
        records::write_app_state(&conn, text).unwrap();
    }

    fn stored_state(base: &Path) -> PersistedState {
        serde_json::from_str(&raw_app_state(base)).unwrap()
    }

    fn unique_base(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join("suisuiview-tests").join(format!(
            "{label}-{stamp}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn record_at(page: usize, updated_at: u64) -> BookRecord {
        let position = ReadingPosition {
            last_page: page,
            last_page_name: Some(format!("{page:03}.jpg")),
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            updated_at,
        };
        BookRecord {
            book_id: "zip:test".into(),
            title: "Test".into(),
            last_page: page,
            last_page_name: position.last_page_name.clone(),
            total_pages: 10,
            known_paths: vec!["book.cbz".into()],
            reading_direction: ReadingDirection::LeftToRight,
            fit_mode: FitMode::FitPage,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            path_positions: BTreeMap::from([("book.cbz".into(), position)]),
            page_bookmarks: Vec::new(),
            updated_at,
        }
    }
}

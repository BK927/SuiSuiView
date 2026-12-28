//! `StateStore` behavior: load, in-memory mutation, and the save/flush path.
//!
//! The struct and the persisted types live in the parent module; the other
//! `impl StateStore` blocks are `book_cache.rs`, `persistence.rs` and
//! `bookmarks.rs`.

use super::bookmarks::path_key;
use super::now_unix_nanos;
use super::persistence::write_record_locked;
use super::storage::{self, records, startup, Db, Layout};
use super::{
    AppSettings, BookRecord, BookRecordInput, FastStartFailureNotice, PersistedState,
    ReadingPosition, RendererMode, StartupProblem, StateStore, WindowPlacement,
};
use std::collections::BTreeMap;
use std::path::Path;

impl StateStore {
    /// Open this profile's database, creating it on the first start (from the
    /// 1.0 JSON files when they exist). Runs before the window exists, where
    /// `state.json` was read before.
    ///
    /// If the database cannot be opened at all (another build's newer schema,
    /// a damaged file another instance still holds, a failed first import),
    /// the session runs on defaults and every save reports the error; nothing
    /// is created or moved, so the next start tries again.
    pub fn load() -> Self {
        Self::load_layout(&Layout::current())
    }

    fn load_layout(layout: &Layout) -> Self {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::StateLoad,
        );
        let (db, mut state, problem) =
            match startup::open_for_startup(layout, storage::BACKGROUND_BUSY_TIMEOUT) {
                Ok(opened) => (
                    Db::with_connection(
                        layout.database.clone(),
                        storage::UI_BUSY_TIMEOUT,
                        opened.conn,
                    ),
                    opened.state,
                    opened.problem,
                ),
                Err(error) => return Self::on_defaults(layout, &error),
            };
        state.settings.normalize_product_choices();
        Self::with_state(layout, db, state, problem)
    }

    /// The store of a session that must not create a database: the profile it
    /// belongs to could not be copied yet, and the next start tries again only
    /// while the data folder is empty.
    pub fn without_profile(error: &std::io::Error) -> Self {
        Self::on_defaults(&Layout::current(), error)
    }

    fn on_defaults(layout: &Layout, error: &std::io::Error) -> Self {
        eprintln!("SuiSuiView could not open its saved data: {error}");
        let mut state = PersistedState::default();
        state.settings.normalize_product_choices();
        let db = Db::lazy(layout.database.clone(), storage::UI_BUSY_TIMEOUT);
        let problem = StartupProblem::Unavailable {
            error: error.to_string(),
        };
        Self::with_state(layout, db, state, Some(problem))
    }

    fn with_state(
        layout: &Layout,
        db: Db,
        state: PersistedState,
        startup_problem: Option<StartupProblem>,
    ) -> Self {
        Self {
            path: layout.database.clone(),
            db,
            state,
            pending_books: BTreeMap::new(),
            state_dirty: false,
            books: Default::default(),
            startup_problem,
        }
    }

    /// What this start could not use of the saved data. Release builds have no
    /// console, so the caller of `load` has to show it.
    pub fn startup_problem(&self) -> Option<&StartupProblem> {
        self.startup_problem.as_ref()
    }

    /// A store on the profile whose data folder is `data_dir`, opened like
    /// `load` opens the current one.
    pub fn open_in(data_dir: &Path) -> Self {
        Self::load_layout(&Layout::in_data_dir(data_dir))
    }

    /// The identity a re-key retired `book_id` in favour of.
    #[cfg(test)]
    pub(super) fn stored_redirect(&self, book_id: &str) -> Option<String> {
        self.db
            .read(|tx| Ok(super::storage::records::read_redirect(tx, book_id)?))
            .unwrap()
    }

    pub fn book_record(&self, book_id: &str) -> Option<BookRecord> {
        self.read_book_record(book_id)
    }

    pub fn reading_position(
        &self,
        book_id: &str,
        path: &Path,
        allow_identity_match: bool,
    ) -> Option<ReadingPosition> {
        let record = self.read_book_record(book_id)?;
        if allow_identity_match {
            return record
                .path_positions
                .values()
                .max_by_key(|position| position.updated_at)
                .cloned();
        }
        record.path_positions.get(path_key(path).as_str()).cloned()
    }

    pub fn settings(&self) -> &AppSettings {
        &self.state.settings
    }

    pub fn fast_start_failure_notice(&self) -> Option<&FastStartFailureNotice> {
        self.state.fast_start_failure.as_ref()
    }

    pub fn update_settings(&mut self, mut settings: AppSettings) -> std::io::Result<AppSettings> {
        settings.normalize_product_choices();
        let base = self.state.settings.clone();
        let outcome = self.mutate_state_file(|state| {
            match merge_settings(&base, &settings, &state.settings) {
                Ok(merged) => {
                    let changed = state.settings != merged;
                    state.settings = merged.clone();
                    (Ok(merged), changed)
                }
                Err(error) => (Err((error, state.settings.clone())), false),
            }
        })?;
        let merged = match outcome {
            Ok(merged) => merged,
            Err((error, latest)) => {
                self.state.settings = latest;
                return Err(error);
            }
        };
        self.state.settings = merged.clone();
        self.state.version = 4;
        Ok(merged)
    }

    pub fn update_top_bar_pinned(&mut self, pinned: bool) -> std::io::Result<()> {
        self.mutate_state_file(|state| {
            let changed = state.settings.top_bar_pinned != pinned;
            state.settings.top_bar_pinned = pinned;
            ((), changed)
        })?;
        self.state.settings.top_bar_pinned = pinned;
        self.state.version = 4;
        Ok(())
    }

    pub fn update_confirm_delete(&mut self, confirm_delete: bool) -> std::io::Result<()> {
        self.mutate_state_file(|state| {
            let changed = state.settings.confirm_delete != confirm_delete;
            state.settings.confirm_delete = confirm_delete;
            ((), changed)
        })?;
        self.state.settings.confirm_delete = confirm_delete;
        self.state.version = 4;
        Ok(())
    }

    pub fn record_fast_start_failure(
        &mut self,
        notice: FastStartFailureNotice,
    ) -> std::io::Result<()> {
        self.mutate_state_file(|state| {
            let changed = state.fast_start_failure.as_ref() != Some(&notice);
            state.fast_start_failure = Some(notice.clone());
            ((), changed)
        })?;
        self.state.fast_start_failure = Some(notice);
        self.state.version = 4;
        Ok(())
    }

    pub fn record_fast_start_failure_and_disable_gpu(
        &mut self,
        notice: FastStartFailureNotice,
    ) -> std::io::Result<()> {
        self.mutate_state_file(|state| {
            let changed = state.settings.renderer_mode != RendererMode::LowMemoryGlow
                || state.fast_start_failure.as_ref() != Some(&notice);
            state.settings.renderer_mode = RendererMode::LowMemoryGlow;
            state.fast_start_failure = Some(notice.clone());
            ((), changed)
        })?;
        self.state.settings.renderer_mode = RendererMode::LowMemoryGlow;
        self.state.fast_start_failure = Some(notice);
        self.state.version = 4;
        Ok(())
    }

    pub fn mark_fast_start_failure_notice_shown(&mut self) -> std::io::Result<bool> {
        let Some(notice) = self.state.fast_start_failure.clone() else {
            return Ok(false);
        };
        if notice.shown {
            return Ok(false);
        }
        let changed = self.mutate_state_file(|state| {
            let Some(latest) = state.fast_start_failure.as_mut() else {
                return (false, false);
            };
            if !same_fast_start_notice(latest, &notice) || latest.shown {
                return (false, false);
            }
            latest.shown = true;
            (true, true)
        })?;
        if changed {
            if let Some(local) = self.state.fast_start_failure.as_mut() {
                local.shown = true;
            }
        }
        self.state.version = 4;
        Ok(changed)
    }

    pub fn clear_fast_start_failure_notice(&mut self) -> std::io::Result<bool> {
        let Some(notice) = self.state.fast_start_failure.clone() else {
            return Ok(false);
        };
        let changed = self.mutate_state_file(|state| {
            let matches = state
                .fast_start_failure
                .as_ref()
                .is_some_and(|latest| same_fast_start_notice(latest, &notice));
            if matches {
                state.fast_start_failure = None;
            }
            (matches, matches)
        })?;
        if changed {
            self.state.fast_start_failure = None;
            self.state.version = 4;
        }
        Ok(changed)
    }

    pub fn hide_fast_start_failure_notice_for_session(&mut self) {
        self.state.fast_start_failure = None;
    }

    pub fn window_placement(&self) -> &WindowPlacement {
        &self.state.window
    }

    pub fn update_window_placement_deferred(&mut self, placement: WindowPlacement) -> bool {
        if self.state.window == placement {
            return false;
        }
        self.state.window = placement;
        self.state.version = 4;
        self.state_dirty = true;
        true
    }

    pub fn upsert_book_record(&mut self, input: BookRecordInput<'_>) -> std::io::Result<()> {
        let (record, _changed) = self.compute_record_update(input, true);
        let book_id = record.book_id.clone();
        self.pending_books.insert(book_id.clone(), record);
        self.flush_pending_book(&book_id)
    }

    pub fn upsert_book_record_deferred(&mut self, input: BookRecordInput<'_>) -> bool {
        let (record, changed) = self.compute_record_update(input, false);
        if changed {
            self.pending_books.insert(record.book_id.clone(), record);
        }
        changed
    }

    pub fn clear_archive_page_names(&mut self) -> std::io::Result<usize> {
        self.flush_pending_books()?;
        // One transaction for the whole library: a write per book would stall
        // the caller, the settings window, once per archive ever read.
        let (cleared, changed) = self.db.write(|tx| {
            let mut cleared = 0;
            let mut changed = Vec::new();
            for before in records::read_all_records(tx)? {
                if !looks_like_archive_book(&before) {
                    continue;
                }
                let mut record = before.clone();
                let mut count = usize::from(record.last_page_name.take().is_some());
                for position in record.path_positions.values_mut() {
                    count += usize::from(position.last_page_name.take().is_some());
                }
                if count > 0 {
                    // `updated_at` stays: it orders the recent books, and
                    // forgetting a name is not reading the book.
                    write_record_locked(tx, &record, Some(&before))?;
                    cleared += count;
                    changed.push(record);
                }
            }
            Ok((cleared, changed))
        })?;
        let mut books = self.books.borrow_mut();
        for record in changed {
            books.records.insert(record.book_id.clone(), record);
        }
        Ok(cleared)
    }

    fn compute_record_update(&self, input: BookRecordInput<'_>, touch: bool) -> (BookRecord, bool) {
        let path_text = input.path.to_string_lossy().to_string();
        let existing = self.read_book_record(input.book_id);
        let now = stamp_after(existing.as_ref().map_or(0, |record| {
            let positions = record.path_positions.values();
            positions
                .map(|position| position.updated_at)
                .fold(record.updated_at, u64::max)
        }));
        let is_new = existing.is_none();
        let mut record = existing.unwrap_or_else(|| BookRecord {
            book_id: input.book_id.to_owned(),
            title: input.title.to_owned(),
            last_page: 0,
            last_page_name: None,
            total_pages: input.total_pages,
            known_paths: Vec::new(),
            reading_direction: input.reading_direction,
            fit_mode: input.fit_mode,
            manual_zoom: None,
            view_mode: None,
            strip_offset_frac: None,
            smart_spread_phase: 0,
            path_positions: BTreeMap::new(),
            page_bookmarks: Vec::new(),
            updated_at: now,
        });

        let title = input.title.to_owned();
        let last_page = input.last_page.min(input.total_pages.saturating_sub(1));
        let last_page_name = input.last_page_name.map(ToOwned::to_owned);
        let path_position_changed = record
            .path_positions
            .get(path_text.as_str())
            .is_none_or(|position| !position.matches_input(&input));
        let mut changed = is_new
            || record.title != title
            || record.last_page != last_page
            || record.last_page_name != last_page_name
            || record.total_pages != input.total_pages
            || record.reading_direction != input.reading_direction
            || record.fit_mode != input.fit_mode
            || record.manual_zoom != input.manual_zoom
            || record.view_mode.as_deref() != input.view_mode
            || record.strip_offset_frac != input.strip_offset_frac
            || record.smart_spread_phase != input.smart_spread_phase
            || path_position_changed;

        record.title = title;
        record.last_page = last_page;
        record.last_page_name = last_page_name;
        record.total_pages = input.total_pages;
        record.reading_direction = input.reading_direction;
        record.fit_mode = input.fit_mode;
        record.manual_zoom = input.manual_zoom;
        record.view_mode = input.view_mode.map(ToOwned::to_owned);
        record.strip_offset_frac = input.strip_offset_frac;
        record.smart_spread_phase = input.smart_spread_phase;
        if path_position_changed || touch {
            record
                .path_positions
                .insert(path_text.clone(), ReadingPosition::from_input(&input, now));
        }

        // "Remember recent locations" used to hide the list while still writing
        // every path to disk, so unchecking it stopped nothing and re-checking it
        // brought the whole history back. Honour it at the point of recording.
        if self.state.settings.remember_recent_locations {
            // The last path is the one the recent list offers, so an explicit
            // open moves a known path there.
            let known = record.known_paths.contains(&path_text);
            if !known || (touch && record.known_paths.last() != Some(&path_text)) {
                record.known_paths.retain(|path| *path != path_text);
                record.known_paths.push(path_text);
                changed = true;
            }
        }
        if record.known_paths.len() > 8 {
            let extra = record.known_paths.len() - 8;
            record.known_paths.drain(0..extra);
            changed = true;
        }

        if changed || touch {
            record.updated_at = now;
        }
        (record, changed || touch)
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        let mut result = self.flush_pending_books();
        if self.state_dirty {
            let placement = self.state.window.clone();
            let state_result = self
                .mutate_state_file(|state| {
                    let changed = state.window != placement;
                    state.window = placement;
                    ((), changed)
                })
                .map(|()| self.state_dirty = false);
            if result.is_ok() {
                result = state_result;
            }
        }
        result
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The time to save something with that replaces what was saved at `previous`.
/// The newer of two positions wins, so after the clock was set back the time
/// alone would let every new position lose.
fn stamp_after(previous: u64) -> u64 {
    now_unix_nanos().max(previous.saturating_add(1))
}

fn same_fast_start_notice(left: &FastStartFailureNotice, right: &FastStartFailureNotice) -> bool {
    if !left.id.is_empty() || !right.id.is_empty() {
        return left.id == right.id;
    }
    left.generated_at == right.generated_at
        && left.stage == right.stage
        && left.error == right.error
        && left.gpu_name == right.gpu_name
        && left.backend == right.backend
        && left.device_type == right.device_type
        && left.diagnostic_path == right.diagnostic_path
}

fn merge_settings(
    base: &AppSettings,
    proposed: &AppSettings,
    latest: &AppSettings,
) -> std::io::Result<AppSettings> {
    let base = serde_json::to_value(base)?;
    let proposed = serde_json::to_value(proposed)?;
    let latest = serde_json::to_value(latest)?;
    let merged = merge_setting_values(&base, &proposed, &latest, "settings")?;
    serde_json::from_value(merged).map_err(Into::into)
}

fn merge_setting_values(
    base: &serde_json::Value,
    proposed: &serde_json::Value,
    latest: &serde_json::Value,
    path: &str,
) -> std::io::Result<serde_json::Value> {
    if proposed == base {
        return Ok(latest.clone());
    }
    if latest == base || latest == proposed {
        return Ok(proposed.clone());
    }
    if let (
        serde_json::Value::Object(base),
        serde_json::Value::Object(proposed),
        serde_json::Value::Object(latest),
    ) = (base, proposed, latest)
    {
        let mut merged = serde_json::Map::new();
        // Maps such as `tool_programs` gain and lose keys, so a key may be
        // missing on any side. JSON null stands for a missing one.
        let keys: std::collections::BTreeSet<_> = base
            .keys()
            .chain(proposed.keys())
            .chain(latest.keys())
            .collect();
        for key in keys {
            let side = |object: &serde_json::Map<String, serde_json::Value>| {
                object.get(key).cloned().unwrap_or_default()
            };
            let value = merge_setting_values(
                &side(base),
                &side(proposed),
                &side(latest),
                &format!("{path}.{key}"),
            )?;
            let on_every_side = [base, proposed, latest]
                .iter()
                .all(|object| object.contains_key(key));
            if on_every_side || !value.is_null() {
                merged.insert(key.clone(), value);
            }
        }
        return Ok(serde_json::Value::Object(merged));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::WouldBlock,
        format!("{path} changed in another app window"),
    ))
}

fn looks_like_archive_book(record: &BookRecord) -> bool {
    record
        .known_paths
        .iter()
        .chain(record.path_positions.keys())
        .any(|path| path_looks_like_archive(path))
}

/// Archive books whose resume position may hold an internal page name:
/// ZIP/CBZ, 7Z/CB7 and RAR/CBR (read by the app or, in builds without the 7z
/// or RAR reader, a plugin).
fn path_looks_like_archive(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "zip" | "cbz" | "7z" | "cb7" | "rar" | "cbr"
            )
        })
}

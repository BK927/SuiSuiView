use super::storage::records;
use super::{now_unix_nanos, FitMode, ReadingDirection, StateStore};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookRecord {
    pub book_id: String,
    pub title: String,
    pub last_page: usize,
    #[serde(default)]
    pub last_page_name: Option<String>,
    pub total_pages: usize,
    pub known_paths: Vec<String>,
    pub reading_direction: ReadingDirection,
    pub fit_mode: FitMode,
    #[serde(default)]
    pub manual_zoom: Option<f32>,
    /// Opaque view-mode token (see `ViewMode::token` in the app layer). Core
    /// stores it verbatim; `None` on legacy records restores session behavior.
    #[serde(default)]
    pub view_mode: Option<String>,
    /// Anchor scroll offset for `view_mode == "vertical_strip"`; ignored in
    /// paged modes.
    #[serde(default)]
    pub strip_offset_frac: Option<f32>,
    /// Which index the Smart two-page pairing grid starts on (0 or 1); 0 on
    /// legacy records, which is the behavior they were saved with.
    #[serde(default)]
    pub smart_spread_phase: u8,
    #[serde(default)]
    pub path_positions: BTreeMap<String, ReadingPosition>,
    #[serde(default)]
    pub page_bookmarks: Vec<PageBookmark>,
    #[serde(default, deserialize_with = "deserialize_optional_upscale_probe")]
    pub upscale_probe: Option<UpscaleProbeRecord>,
    pub updated_at: u64,
}

/// Persisted outcome of the per-book AUTO upscaler round-trip probe. `winner` stores a
/// [`WgpuUpscaleMethod::token`]; `version` guards against reusing a decision made by an
/// older probe algorithm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpscaleProbeRecord {
    pub winner: String,
    pub neural_score: f32,
    pub fsr_score: f32,
    pub pages: u8,
    pub version: u32,
}

/// Probe metadata is a regenerable cache; an incompatible payload must never
/// reject the surrounding `BookRecord` (bookmarks and reading position).
fn deserialize_optional_upscale_probe<'de, D>(
    deserializer: D,
) -> Result<Option<UpscaleProbeRecord>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|raw| serde_json::from_value::<UpscaleProbeRecord>(raw).ok()))
}

pub const UPSCALE_PROBE_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadingPosition {
    pub last_page: usize,
    #[serde(default)]
    pub last_page_name: Option<String>,
    pub reading_direction: ReadingDirection,
    pub fit_mode: FitMode,
    #[serde(default)]
    pub manual_zoom: Option<f32>,
    #[serde(default)]
    pub view_mode: Option<String>,
    #[serde(default)]
    pub strip_offset_frac: Option<f32>,
    #[serde(default)]
    pub smart_spread_phase: u8,
    pub updated_at: u64,
}

impl ReadingPosition {
    pub(super) fn from_input(input: &BookRecordInput<'_>, now: u64) -> Self {
        Self {
            last_page: input.last_page.min(input.total_pages.saturating_sub(1)),
            last_page_name: input.last_page_name.map(ToOwned::to_owned),
            reading_direction: input.reading_direction,
            fit_mode: input.fit_mode,
            manual_zoom: input.manual_zoom,
            view_mode: input.view_mode.map(ToOwned::to_owned),
            strip_offset_frac: input.strip_offset_frac,
            smart_spread_phase: input.smart_spread_phase,
            updated_at: now,
        }
    }

    pub(super) fn matches_input(&self, input: &BookRecordInput<'_>) -> bool {
        self.last_page == input.last_page.min(input.total_pages.saturating_sub(1))
            && self.last_page_name.as_deref() == input.last_page_name
            && self.reading_direction == input.reading_direction
            && self.fit_mode == input.fit_mode
            && self.manual_zoom == input.manual_zoom
            && self.view_mode.as_deref() == input.view_mode
            && self.strip_offset_frac == input.strip_offset_frac
            && self.smart_spread_phase == input.smart_spread_phase
    }
}

pub struct BookRecordInput<'a> {
    pub book_id: &'a str,
    pub title: &'a str,
    pub last_page: usize,
    pub last_page_name: Option<&'a str>,
    pub total_pages: usize,
    pub path: &'a Path,
    pub reading_direction: ReadingDirection,
    pub fit_mode: FitMode,
    pub manual_zoom: Option<f32>,
    pub view_mode: Option<&'a str>,
    pub strip_offset_frac: Option<f32>,
    pub smart_spread_phase: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBookmark {
    pub page: usize,
    #[serde(default)]
    pub source_path: String,
    pub title: String,
    #[serde(default)]
    pub page_name: Option<String>,
    pub pinned: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

impl PageBookmark {
    /// Whether this bookmark marks the page at `page` whose name is
    /// `page_name`. A bookmark that remembers its page's name matches by that
    /// name only: when its file is gone it keeps its old index, and the page
    /// that slid into that index must not read as bookmarked (or be unmarked
    /// by a toggle). Index matching is only for legacy bookmarks saved
    /// without a name.
    pub fn marks_page(&self, page: usize, page_name: Option<&str>) -> bool {
        match self.page_name.as_deref() {
            Some(name) => page_name == Some(name),
            None => self.page == page,
        }
    }

    /// Whether this is the bookmark a list row shows as `page`/`page_name`:
    /// by name when the row has one, by index only among unnamed bookmarks.
    fn is_listed_as(&self, page: usize, page_name: Option<&str>) -> bool {
        match page_name {
            Some(name) => self.page_name.as_deref() == Some(name),
            None => self.page_name.is_none() && self.page == page,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBookmarkEntry {
    pub book_id: String,
    pub book_title: String,
    pub known_path: Option<String>,
    pub bookmark: PageBookmark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageBookmarkChange {
    Added,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageBookmarkPathRebase {
    Rebased(usize),
    NotNeeded,
    Ambiguous,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookRecordAdoption {
    Adopted,
    NotNeeded,
    Ambiguous,
    Conflict,
}

pub(super) fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

impl StateStore {
    /// Ensure non-reading metadata (manual bookmarks or an upscaler probe) has
    /// a record to attach to without inventing an automatic resume position.
    pub fn ensure_book_record_shell(
        &mut self,
        book_id: &str,
        title: &str,
        total_pages: usize,
    ) -> std::io::Result<()> {
        self.ensure_book_record_shell_transaction(book_id, title, total_pages)
    }

    pub fn recent_books(&self, limit: usize) -> Vec<BookRecord> {
        if limit == 0 {
            return Vec::new();
        }
        {
            // Pending records can displace stored ones, so ask for enough
            // stored candidates to fill `limit` whatever the pending set does.
            let stored = self.db.read(|tx| {
                Ok(records::recent_book_ids(
                    tx,
                    limit.saturating_add(self.pending_books.len()),
                )?)
            });
            if let Ok(slots) = stored {
                let mut candidates: BTreeMap<String, u64> = slots.into_iter().collect();
                for pending in self.pending_books.values() {
                    if pending
                        .known_paths
                        .last()
                        .is_some_and(|path| !path.is_empty())
                    {
                        candidates.insert(pending.book_id.clone(), pending.updated_at);
                    } else {
                        candidates.remove(&pending.book_id);
                    }
                }
                let mut ordered: Vec<(String, u64)> = candidates.into_iter().collect();
                ordered.sort_by_key(|entry| std::cmp::Reverse(entry.1));
                let mut records = Vec::with_capacity(limit.min(ordered.len()));
                for (book_id, _) in ordered {
                    if records.len() >= limit {
                        break;
                    }
                    if let Some(record) = self.read_book_record(&book_id) {
                        if record
                            .known_paths
                            .last()
                            .is_some_and(|path| !path.is_empty())
                        {
                            records.push(record);
                        }
                    }
                }
                records.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
                records.truncate(limit);
                return records;
            }
        }
        let mut records = self.load_all_book_records();
        // Automatic resume records continue to exist while recent locations
        // are disabled, but they are not recent-menu entries. Filter them
        // before applying the limit so pathless records cannot crowd out older
        // locations the user deliberately kept.
        records.retain(|record| {
            record
                .known_paths
                .last()
                .is_some_and(|path| !path.is_empty())
        });
        records.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
        records.truncate(limit);
        records
    }

    pub fn page_bookmarks(&self, book_id: &str) -> Vec<PageBookmark> {
        self.read_book_record(book_id)
            .map(|record| record.page_bookmarks)
            .unwrap_or_default()
    }

    pub fn try_all_page_bookmarks(&self) -> std::io::Result<Vec<PageBookmarkEntry>> {
        let mut entries = self.db.read(|tx| Ok(records::all_bookmark_entries(tx)?))?;
        if !self.pending_books.is_empty() {
            for pending in self.pending_books.values() {
                if pending.page_bookmarks.is_empty() {
                    continue;
                }
                entries.retain(|entry| entry.book_id != pending.book_id);
                entries.extend(page_bookmark_entries_for_book(pending));
            }
        }
        Ok(entries)
    }

    pub fn try_page_bookmark_entries(
        &self,
        book_id: &str,
        source_path: &Path,
    ) -> std::io::Result<Vec<PageBookmarkEntry>> {
        Ok(self
            .read_book_record_for_bookmarks(book_id)?
            .map(|record| page_bookmark_entries_for_path(&record, &path_key(source_path)))
            .unwrap_or_default())
    }

    pub fn all_page_bookmarks(&self) -> Vec<PageBookmarkEntry> {
        self.try_all_page_bookmarks().unwrap_or_default()
    }

    pub fn page_bookmark_entries(
        &self,
        book_id: &str,
        source_path: &Path,
    ) -> Vec<PageBookmarkEntry> {
        self.read_book_record(book_id)
            .map(|record| page_bookmark_entries_for_path(&record, path_key(source_path).as_str()))
            .unwrap_or_default()
    }

    /// Counts without materializing the library: one indexed count when no
    /// pending edits overlay it.
    pub fn all_page_bookmark_count(&self) -> usize {
        if self.pending_books.is_empty() {
            return self
                .db
                .read(|tx| Ok(records::bookmark_count(tx)?))
                .unwrap_or(0);
        }
        self.try_all_page_bookmarks()
            .map(|entries| entries.len())
            .unwrap_or(0)
    }

    /// Display-only snapshot of the current book, loaded by open preparation or
    /// updated by a local mutation. Does not check disk redirects every frame.
    /// `page_name` is the page's name in the open snapshot; see
    /// [`PageBookmark::marks_page`].
    pub fn cached_page_is_bookmarked(
        &self,
        book_id: &str,
        source_path: &Path,
        page: usize,
        page_name: Option<&str>,
    ) -> bool {
        let source_path = path_key(source_path);
        let cache = self.books.borrow();
        self.pending_books
            .get(book_id)
            .or_else(|| cache.records.get(book_id))
            .is_some_and(|record| {
                record.page_bookmarks.iter().any(|bookmark| {
                    bookmark.source_path == source_path && bookmark.marks_page(page, page_name)
                })
            })
    }

    pub fn has_page_bookmark(
        &self,
        book_id: &str,
        source_path: &Path,
        page: usize,
        page_name: Option<&str>,
    ) -> bool {
        let source_path = path_key(source_path);
        self.read_book_record(book_id).is_some_and(|record| {
            record.page_bookmarks.iter().any(|bookmark| {
                bookmark.source_path == source_path && bookmark.marks_page(page, page_name)
            })
        })
    }

    pub fn upsert_page_bookmark(
        &mut self,
        book_id: &str,
        source_path: &Path,
        page: usize,
        title: impl Into<String>,
        page_name: Option<String>,
    ) -> std::io::Result<()> {
        let now = now_unix_nanos();
        let title = title.into();
        let source_path = path_key(source_path);
        let result = self.mutate_book_record(book_id, move |record| {
            if let Some(existing) = record.page_bookmarks.iter_mut().find(|bookmark| {
                bookmark.source_path == source_path
                    && bookmark.marks_page(page, page_name.as_deref())
            }) {
                existing.title = title;
                existing.page_name = page_name;
                existing.updated_at = now;
            } else {
                record.page_bookmarks.push(PageBookmark {
                    page,
                    source_path,
                    title,
                    page_name,
                    pinned: false,
                    created_at: now,
                    updated_at: now,
                });
            }
            record.page_bookmarks.sort_by(page_bookmark_order);
            record.updated_at = now;
            ((), true)
        })?;
        result.ok_or_else(missing_book_record_error)
    }

    pub fn toggle_page_bookmark(
        &mut self,
        book_id: &str,
        source_path: &Path,
        page: usize,
        title: impl Into<String>,
        page_name: Option<String>,
    ) -> std::io::Result<PageBookmarkChange> {
        let now = now_unix_nanos();
        let title = title.into();
        let source_path = path_key(source_path);
        let result = self.mutate_book_record(book_id, move |record| {
            if let Some(index) = record.page_bookmarks.iter().position(|bookmark| {
                bookmark.source_path == source_path
                    && bookmark.marks_page(page, page_name.as_deref())
            }) {
                record.page_bookmarks.remove(index);
                record.updated_at = now;
                return (PageBookmarkChange::Removed, true);
            }
            record.page_bookmarks.push(PageBookmark {
                page,
                source_path,
                title,
                page_name,
                pinned: false,
                created_at: now,
                updated_at: now,
            });
            record.page_bookmarks.sort_by(page_bookmark_order);
            record.updated_at = now;
            (PageBookmarkChange::Added, true)
        })?;
        result.ok_or_else(missing_book_record_error)
    }

    /// Move the manual-bookmark scope from one vanished archive location to the
    /// newly opened location without touching automatic reading history.
    ///
    /// A live, distinct old path means the archive was copied, not moved. More
    /// than one vanished old path is ambiguous, and an already-bookmarked
    /// destination is a conflict; all three cases deliberately remain unchanged.
    /// Candidate discovery and mutation run in `mutate_book_record`, so they see
    /// the newest cross-process record under the books lock.
    pub fn rebase_moved_archive_page_bookmarks(
        &mut self,
        book_id: &str,
        new_path: &Path,
    ) -> std::io::Result<PageBookmarkPathRebase> {
        let metadata = fs::metadata(new_path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "archive bookmark destination is not a file",
            ));
        }
        let new_canonical = fs::canonicalize(new_path)?;
        let new_path = path_key(new_path);
        let now = now_unix_nanos();
        // Look at the old files before taking the write lock: a sleeping
        // network drive can take seconds to answer, and every other window
        // would wait for the lock that long.
        let Some(record) = self.read_book_record_for_bookmarks(book_id)? else {
            return Ok(PageBookmarkPathRebase::NotNeeded);
        };
        let old_files: BTreeMap<String, Option<bool>> = record
            .page_bookmarks
            .iter()
            .map(|bookmark| &bookmark.source_path)
            .filter(|path| !path.is_empty() && **path != new_path)
            .map(|path| {
                (
                    path.clone(),
                    bookmark_path_rebase_candidate(path, &new_canonical),
                )
            })
            .collect();
        let result = self.mutate_book_record(book_id, move |record| {
            let source_paths: BTreeSet<String> = record
                .page_bookmarks
                .iter()
                .map(|bookmark| bookmark.source_path.clone())
                .filter(|path| !path.is_empty() && path != &new_path)
                .collect();
            let mut candidates = Vec::new();
            for path in source_paths {
                match old_files.get(&path) {
                    Some(Some(true)) => candidates.push(path),
                    Some(Some(false)) => {}
                    // Uninspectable, or added by another window just now.
                    Some(None) | None => return (PageBookmarkPathRebase::Ambiguous, false),
                }
            }

            let old_path = match candidates.as_slice() {
                [] => return (PageBookmarkPathRebase::NotNeeded, false),
                [old_path] => old_path,
                _ => return (PageBookmarkPathRebase::Ambiguous, false),
            };
            if record
                .page_bookmarks
                .iter()
                .any(|bookmark| bookmark.source_path == new_path)
            {
                return (PageBookmarkPathRebase::Conflict, false);
            }

            let mut rebased = 0;
            for bookmark in &mut record.page_bookmarks {
                if bookmark.source_path == *old_path {
                    bookmark.source_path.clone_from(&new_path);
                    bookmark.updated_at = now;
                    rebased += 1;
                }
            }
            debug_assert!(rebased > 0);
            record.page_bookmarks.sort_by(page_bookmark_order);
            record.updated_at = now;
            (PageBookmarkPathRebase::Rebased(rebased), true)
        })?;
        Ok(result.unwrap_or(PageBookmarkPathRebase::NotNeeded))
    }

    /// Re-point this book's bookmarks at their pages after the page set changed
    /// underneath them (a folder snapshot refresh, or a folder or archive
    /// opened with different contents). `resolve` maps a remembered
    /// `page_name` to its index in the new snapshot. Bookmarks for other
    /// source paths, and legacy bookmarks with no `page_name`, are left exactly
    /// as they are — there is nothing to re-resolve them by.
    ///
    /// A bookmark whose name no longer resolves marks a file that is gone. It
    /// stays exactly as it was (owner decision, 2026-12-11: when a file
    /// disappears the app says so and never deletes the reader's bookmark),
    /// and the list shows it as missing. Its old index is harmless because
    /// every page match goes by name ([`PageBookmark::marks_page`]), so it
    /// cannot star, or be toggled off from, the page that slid into that
    /// index. If the file comes back, the next remap re-resolves it.
    ///
    /// Without this the current page is remapped by identity while the bookmarks
    /// keep pointing at stale indices: every bookmark past a deleted file lands
    /// one image off.
    pub fn remap_page_bookmarks(
        &mut self,
        book_id: &str,
        source_path: &Path,
        resolve: impl Fn(&str) -> Option<usize>,
    ) -> std::io::Result<bool> {
        let source_path = path_key(source_path);
        let result = self.mutate_book_record(book_id, move |record| {
            let mut changed = false;
            for bookmark in &mut record.page_bookmarks {
                if bookmark.source_path != source_path {
                    continue;
                }
                let Some(page_name) = bookmark.page_name.as_deref() else {
                    continue;
                };
                if let Some(page) = resolve(page_name) {
                    if bookmark.page != page {
                        bookmark.page = page;
                        changed = true;
                    }
                }
            }
            if changed {
                record.page_bookmarks.sort_by(page_bookmark_order);
                record.updated_at = now_unix_nanos();
            }
            (changed, changed)
        })?;
        Ok(result.unwrap_or(false))
    }

    /// Attach the AUTO upscaler probe outcome to an existing book record. Mirrors the
    /// bookmark read-modify-write path so a buffered pending record stays consistent; a
    /// no-op if the record does not exist yet (callers persist it first) or is unchanged.
    pub fn set_book_upscale_probe(
        &mut self,
        book_id: &str,
        probe: UpscaleProbeRecord,
    ) -> std::io::Result<bool> {
        let result = self.mutate_book_record(book_id, move |record| {
            if record.upscale_probe.as_ref() == Some(&probe) {
                return (false, false);
            }
            record.upscale_probe = Some(probe);
            record.updated_at = now_unix_nanos();
            (true, true)
        })?;
        Ok(result.unwrap_or(false))
    }

    /// Remove the bookmark a list row shows: the one named `page_name`, or
    /// for a legacy row without a name, the unnamed one at `page`. A named
    /// bookmark that happens to sit at the same index (for example one whose
    /// file is gone) is a different bookmark and stays.
    pub fn remove_page_bookmark(
        &mut self,
        book_id: &str,
        source_path: &Path,
        page: usize,
        page_name: Option<&str>,
    ) -> std::io::Result<bool> {
        let source_path = path_key(source_path);
        let result = self.mutate_book_record(book_id, move |record| {
            let previous_len = record.page_bookmarks.len();
            record.page_bookmarks.retain(|page_bookmark| {
                page_bookmark.source_path != source_path
                    || !page_bookmark.is_listed_as(page, page_name)
            });
            let changed = record.page_bookmarks.len() != previous_len;
            if changed {
                record.updated_at = now_unix_nanos();
            }
            (changed, changed)
        })?;
        Ok(result.unwrap_or(false))
    }

    pub fn clear_page_bookmarks(
        &mut self,
        book_id: &str,
        source_path: &Path,
    ) -> std::io::Result<usize> {
        let source_path = path_key(source_path);
        let result = self.mutate_book_record(book_id, move |record| {
            let previous_len = record.page_bookmarks.len();
            record
                .page_bookmarks
                .retain(|page_bookmark| page_bookmark.source_path != source_path);
            let removed = previous_len - record.page_bookmarks.len();
            if removed > 0 {
                record.updated_at = now_unix_nanos();
            }
            (removed, removed > 0)
        })?;
        Ok(result.unwrap_or(0))
    }

    pub fn clear_all_page_bookmarks(&mut self) -> std::io::Result<usize> {
        self.flush_pending_books()?;
        let mut removed = 0;
        let now = now_unix_nanos();
        let book_ids: BTreeSet<String> = self
            .try_all_page_bookmarks()?
            .into_iter()
            .map(|entry| entry.book_id)
            .collect();
        for book_id in book_ids {
            if let Some(count) = self.mutate_book_record(&book_id, |record| {
                let previous_len = record.page_bookmarks.len();
                record
                    .page_bookmarks
                    .retain(|page_bookmark| page_bookmark.source_path.is_empty());
                let count = previous_len - record.page_bookmarks.len();
                if count > 0 {
                    record.updated_at = now;
                }
                (count, count > 0)
            })? {
                removed += count;
            }
        }
        Ok(removed)
    }
}

fn missing_book_record_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "book record does not exist yet",
    )
}

/// `Some(true)` is the same file (for example Windows case aliases) or a
/// vanished path; `Some(false)` is a live, distinct copy. An uninspectable path
/// is `None` so callers conservatively leave every bookmark untouched.
fn bookmark_path_rebase_candidate(old_path: &str, new_canonical: &Path) -> Option<bool> {
    match fs::canonicalize(old_path) {
        Ok(old_canonical) => Some(old_canonical == new_canonical),
        // Windows also reports "not found" for an unplugged drive and an
        // offline share. Their files are away, not moved.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            volume_is_present(Path::new(old_path)).then_some(true)
        }
        Err(_) => None,
    }
}

/// Whether the drive or share that holds `path` can be reached. A path
/// without one (relative) counts as present.
fn volume_is_present(path: &Path) -> bool {
    use std::path::Component;
    let root: std::path::PathBuf = path
        .components()
        .take_while(|part| matches!(part, Component::Prefix(_) | Component::RootDir))
        .collect();
    root.as_os_str().is_empty() || fs::metadata(&root).is_ok()
}

pub(super) fn page_bookmark_entries_for_book(book: &BookRecord) -> Vec<PageBookmarkEntry> {
    book.page_bookmarks
        .iter()
        .filter(|bookmark| !bookmark.source_path.is_empty())
        .map(|bookmark| PageBookmarkEntry {
            book_id: book.book_id.clone(),
            book_title: book.title.clone(),
            known_path: Some(bookmark.source_path.clone()),
            bookmark: bookmark.clone(),
        })
        .collect()
}

fn page_bookmark_entries_for_path(book: &BookRecord, source_path: &str) -> Vec<PageBookmarkEntry> {
    book.page_bookmarks
        .iter()
        .filter(|bookmark| bookmark.source_path == source_path)
        .map(|bookmark| PageBookmarkEntry {
            book_id: book.book_id.clone(),
            book_title: book.title.clone(),
            known_path: Some(bookmark.source_path.clone()),
            bookmark: bookmark.clone(),
        })
        .collect()
}

pub(super) fn page_bookmark_order(left: &PageBookmark, right: &PageBookmark) -> std::cmp::Ordering {
    right
        .pinned
        .cmp(&left.pinned)
        .then_with(|| right.updated_at.cmp(&left.updated_at))
        .then_with(|| left.page.cmp(&right.page))
}

#[cfg(test)]
mod tests;

//! Lightweight revisioned indexes for `books/` so bookmark listing, adoption
//! path discovery, and recent-book menus avoid scanning every book JSON file.
//!
//! Index files live beside `books/` (`books_dir.with_file_name(...)`) so they
//! never appear inside `read_dir(&books_dir)` and cannot interfere with older
//! builds or raw JSON scans. Every index is strictly derived data: if missing,
//! corrupt, or behind its revision counter, it rebuilds automatically from
//! `books/*.json`.

use super::book_files;
use super::bookmarks::page_bookmark_entries_for_book;
use super::open_prepare::record_path_scope_owned;
use super::{BookRecord, PageBookmarkEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const INDEX_VERSION: u32 = 1;
pub(super) const RECENT_INDEX_LIMIT: usize = 64;

#[derive(Debug, Default)]
pub(super) struct SharedBookCatalogIndex {
    inner: Mutex<IndexInner>,
}

#[derive(Debug, Default)]
struct IndexInner {
    bookmarks: Option<BookmarkIndexState>,
    paths: Option<PathIndexState>,
    recent: Option<RecentIndexState>,
}

#[derive(Debug, Clone)]
struct BookmarkIndexState {
    bookmark_revision: u64,
    entries: Vec<PageBookmarkEntry>,
}

#[derive(Debug, Clone)]
struct PathIndexState {
    catalog_revision: u64,
    by_path: HashMap<String, Vec<String>>,
    by_book: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
struct RecentIndexState {
    recent_revision: u64,
    entries: Vec<RecentBookSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RecentBookSlot {
    pub(super) book_id: String,
    pub(super) updated_at: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct BookmarkIndexDisk {
    version: u32,
    bookmark_revision: u64,
    entries: Vec<PageBookmarkEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PathIndexDisk {
    version: u32,
    catalog_revision: u64,
    by_book: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RecentIndexDisk {
    version: u32,
    recent_revision: u64,
    entries: Vec<RecentBookSlot>,
}

#[derive(Deserialize)]
struct PathScopeScanRecord {
    book_id: String,
    #[serde(default)]
    known_paths: Vec<String>,
    #[serde(default)]
    path_positions: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default)]
    page_bookmarks: Vec<PathScopeScanBookmark>,
}

#[derive(Deserialize)]
struct PathScopeScanBookmark {
    #[serde(default)]
    source_path: String,
}

#[derive(Deserialize)]
struct RecentScanRecord {
    book_id: String,
    #[serde(default)]
    known_paths: Vec<String>,
    #[serde(default)]
    updated_at: u64,
}

fn bookmark_index_path(books_dir: &Path) -> PathBuf {
    books_dir.with_file_name("bookmark-index.json")
}

fn path_index_path(books_dir: &Path) -> PathBuf {
    books_dir.with_file_name("book-path-index.json")
}

fn recent_index_path(books_dir: &Path) -> PathBuf {
    books_dir.with_file_name("recent-books-index.json")
}

fn bookmark_revision_path(books_dir: &Path) -> PathBuf {
    books_dir.join(".bookmark-revision")
}

fn recent_revision_path(books_dir: &Path) -> PathBuf {
    books_dir.join(".recent-revision")
}

fn read_revision_file(path: &Path) -> io::Result<u64> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text.trim().parse::<u64>().unwrap_or(0)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn write_revision_file(path: &Path, revision: u64) -> io::Result<()> {
    book_files::write_atomic(path, &revision.to_string())
}

pub(super) fn bump_bookmark_revision(books_dir: &Path) -> io::Result<u64> {
    let next = read_revision_file(&bookmark_revision_path(books_dir))?.saturating_add(1);
    write_revision_file(&bookmark_revision_path(books_dir), next)?;
    Ok(next)
}

pub(super) fn bump_recent_revision(books_dir: &Path) -> io::Result<u64> {
    let next = read_revision_file(&recent_revision_path(books_dir))?.saturating_add(1);
    write_revision_file(&recent_revision_path(books_dir), next)?;
    Ok(next)
}

/// Validate `books_dir` and collect all active (non-redirected) book `.json`
/// paths in a single `read_dir` pass with zero per-file `stat` calls.
pub(super) fn collect_active_book_json_paths(books_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(books_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut redirects = HashSet::new();
    let mut json_paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        if ext == "redirect" {
            if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
                redirects.insert(stem.to_owned());
            }
        } else if ext == "json" {
            // Skip internal dot-files such as `.identity-migration.json`.
            if path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|name| name.starts_with('.'))
            {
                continue;
            }
            json_paths.push(path);
        }
    }
    if !redirects.is_empty() {
        json_paths.retain(|path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .is_none_or(|stem| !redirects.contains(stem))
        });
    }
    Ok(json_paths)
}

fn ensure_books_dir_readable(books_dir: &Path) -> io::Result<bool> {
    match fs::metadata(books_dir) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "books directory path is not a directory: {}",
            books_dir.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn text_may_contain_page_bookmarks(text: &str) -> bool {
    let Some(pos) = text.find("\"page_bookmarks\"") else {
        return false;
    };
    let rest = &text[pos + "\"page_bookmarks\"".len()..];
    let after_colon = rest.trim_start().strip_prefix(':').unwrap_or(rest).trim_start();
    // Skip records with empty `"page_bookmarks": []` without full serde parsing.
    if let Some(after_bracket) = after_colon.strip_prefix('[') {
        if after_bracket.trim_start().starts_with(']') {
            return false;
        }
    }
    true
}

fn build_bookmark_index_from_disk(books_dir: &Path) -> io::Result<Vec<PageBookmarkEntry>> {
    let paths = collect_active_book_json_paths(books_dir)?;
    let mut entries = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !text_may_contain_page_bookmarks(&text) {
            continue;
        }
        let Ok(record) = serde_json::from_str::<BookRecord>(&text) else {
            continue;
        };
        entries.extend(page_bookmark_entries_for_book(&record));
    }
    Ok(entries)
}

fn read_bookmark_index_disk(books_dir: &Path, expected_rev: u64) -> Option<Vec<PageBookmarkEntry>> {
    let text = fs::read_to_string(bookmark_index_path(books_dir)).ok()?;
    let disk: BookmarkIndexDisk = serde_json::from_str(&text).ok()?;
    (disk.version == INDEX_VERSION && disk.bookmark_revision == expected_rev)
        .then_some(disk.entries)
}

fn write_bookmark_index_disk(
    books_dir: &Path,
    bookmark_revision: u64,
    entries: &[PageBookmarkEntry],
) {
    let disk = BookmarkIndexDisk {
        version: INDEX_VERSION,
        bookmark_revision,
        entries: entries.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&disk) {
        let _ = book_files::write_atomic(&bookmark_index_path(books_dir), &text);
    }
}

fn build_path_index_from_disk(books_dir: &Path) -> io::Result<HashMap<String, Vec<String>>> {
    let paths = collect_active_book_json_paths(books_dir)?;
    let mut by_book = HashMap::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<PathScopeScanRecord>(&text) else {
            continue;
        };
        let mut book_paths: Vec<String> = record
            .known_paths
            .into_iter()
            .chain(record.path_positions.into_keys())
            .chain(
                record
                    .page_bookmarks
                    .into_iter()
                    .map(|b| b.source_path)
                    .filter(|p| !p.is_empty()),
            )
            .collect();
        book_paths.sort_unstable();
        book_paths.dedup();
        if !book_paths.is_empty() {
            by_book.insert(record.book_id, book_paths);
        }
    }
    Ok(by_book)
}

fn invert_path_index(by_book: &HashMap<String, Vec<String>>) -> HashMap<String, Vec<String>> {
    let mut by_path: HashMap<String, Vec<String>> = HashMap::new();
    for (book_id, paths) in by_book {
        for path in paths {
            by_path
                .entry(path.clone())
                .or_default()
                .push(book_id.clone());
        }
    }
    by_path
}

fn read_path_index_disk(books_dir: &Path, expected_rev: u64) -> Option<PathIndexState> {
    let text = fs::read_to_string(path_index_path(books_dir)).ok()?;
    let disk: PathIndexDisk = serde_json::from_str(&text).ok()?;
    if disk.version != INDEX_VERSION || disk.catalog_revision != expected_rev {
        return None;
    }
    let by_book: HashMap<String, Vec<String>> = disk.by_book.into_iter().collect();
    let by_path = invert_path_index(&by_book);
    Some(PathIndexState {
        catalog_revision: expected_rev,
        by_path,
        by_book,
    })
}

fn write_path_index_disk(books_dir: &Path, state: &PathIndexState) {
    let by_book: BTreeMap<String, Vec<String>> = state
        .by_book
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let disk = PathIndexDisk {
        version: INDEX_VERSION,
        catalog_revision: state.catalog_revision,
        by_book,
    };
    if let Ok(text) = serde_json::to_string(&disk) {
        let _ = book_files::write_atomic(&path_index_path(books_dir), &text);
    }
}

fn apply_path_index_book_update(
    state: &mut PathIndexState,
    book_id: &str,
    new_paths: Vec<String>,
) {
    if let Some(old_paths) = state.by_book.remove(book_id) {
        for path in old_paths {
            if let Some(ids) = state.by_path.get_mut(&path) {
                ids.retain(|id| id != book_id);
                if ids.is_empty() {
                    state.by_path.remove(&path);
                }
            }
        }
    }
    if !new_paths.is_empty() {
        for path in &new_paths {
            let ids = state.by_path.entry(path.clone()).or_default();
            if !ids.iter().any(|id| id == book_id) {
                ids.push(book_id.to_owned());
            }
        }
        state.by_book.insert(book_id.to_owned(), new_paths);
    }
}

fn build_recent_index_from_disk(books_dir: &Path) -> io::Result<Vec<RecentBookSlot>> {
    let paths = collect_active_book_json_paths(books_dir)?;
    let mut entries = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<RecentScanRecord>(&text) else {
            continue;
        };
        if record
            .known_paths
            .last()
            .is_some_and(|known| !known.is_empty())
        {
            entries.push(RecentBookSlot {
                book_id: record.book_id,
                updated_at: record.updated_at,
            });
        }
    }
    entries.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    entries.truncate(RECENT_INDEX_LIMIT);
    Ok(entries)
}

fn read_recent_index_disk(books_dir: &Path, expected_rev: u64) -> Option<Vec<RecentBookSlot>> {
    let text = fs::read_to_string(recent_index_path(books_dir)).ok()?;
    let disk: RecentIndexDisk = serde_json::from_str(&text).ok()?;
    (disk.version == INDEX_VERSION && disk.recent_revision == expected_rev)
        .then_some(disk.entries)
}

fn write_recent_index_disk(
    books_dir: &Path,
    recent_revision: u64,
    entries: &[RecentBookSlot],
) {
    let disk = RecentIndexDisk {
        version: INDEX_VERSION,
        recent_revision,
        entries: entries.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&disk) {
        let _ = book_files::write_atomic(&recent_index_path(books_dir), &text);
    }
}

pub(super) fn bookmarks_changed(before: Option<&BookRecord>, after: Option<&BookRecord>) -> bool {
    let before_entries = before.map(page_bookmark_entries_for_book).unwrap_or_default();
    let after_entries = after.map(page_bookmark_entries_for_book).unwrap_or_default();
    before_entries != after_entries
}

impl SharedBookCatalogIndex {
    pub(super) fn all_page_bookmarks(
        &self,
        books_dir: &Path,
    ) -> io::Result<Vec<PageBookmarkEntry>> {
        if !ensure_books_dir_readable(books_dir)? {
            return Ok(Vec::new());
        }
        let rev = read_revision_file(&bookmark_revision_path(books_dir))?;
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.bookmarks.as_ref() {
                if cached.bookmark_revision == rev {
                    return Ok(cached.entries.clone());
                }
            }
        }
        let entries = match read_bookmark_index_disk(books_dir, rev) {
            Some(entries) => entries,
            None => {
                let rebuilt = build_bookmark_index_from_disk(books_dir)?;
                write_bookmark_index_disk(books_dir, rev, &rebuilt);
                rebuilt
            }
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.bookmarks = Some(BookmarkIndexState {
            bookmark_revision: rev,
            entries: entries.clone(),
        });
        Ok(entries)
    }

    pub(super) fn all_page_bookmark_count(&self, books_dir: &Path) -> io::Result<usize> {
        if !ensure_books_dir_readable(books_dir)? {
            return Ok(0);
        }
        let rev = read_revision_file(&bookmark_revision_path(books_dir))?;
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.bookmarks.as_ref() {
                if cached.bookmark_revision == rev {
                    return Ok(cached.entries.len());
                }
            }
        }
        let entries = match read_bookmark_index_disk(books_dir, rev) {
            Some(entries) => entries,
            None => {
                let rebuilt = build_bookmark_index_from_disk(books_dir)?;
                write_bookmark_index_disk(books_dir, rev, &rebuilt);
                rebuilt
            }
        };
        let count = entries.len();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.bookmarks = Some(BookmarkIndexState {
            bookmark_revision: rev,
            entries,
        });
        Ok(count)
    }

    pub(super) fn path_candidates(
        &self,
        books_dir: &Path,
        catalog_revision: u64,
        wanted: &str,
    ) -> io::Result<Vec<String>> {
        if !ensure_books_dir_readable(books_dir)? {
            return Ok(Vec::new());
        }
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.paths.as_ref() {
                if cached.catalog_revision == catalog_revision {
                    return Ok(cached.by_path.get(wanted).cloned().unwrap_or_default());
                }
            }
        }
        let loaded = match read_path_index_disk(books_dir, catalog_revision) {
            Some(disk) => disk,
            None => {
                let by_book = build_path_index_from_disk(books_dir)?;
                let by_path = invert_path_index(&by_book);
                let state = PathIndexState {
                    catalog_revision,
                    by_path,
                    by_book,
                };
                write_path_index_disk(books_dir, &state);
                state
            }
        };
        let result = loaded.by_path.get(wanted).cloned().unwrap_or_default();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.paths = Some(loaded);
        Ok(result)
    }

    pub(super) fn recent_book_slots(
        &self,
        books_dir: &Path,
    ) -> io::Result<Vec<RecentBookSlot>> {
        if !ensure_books_dir_readable(books_dir)? {
            return Ok(Vec::new());
        }
        let rev = read_revision_file(&recent_revision_path(books_dir))?;
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.recent.as_ref() {
                if cached.recent_revision == rev {
                    return Ok(cached.entries.clone());
                }
            }
        }
        let entries = match read_recent_index_disk(books_dir, rev) {
            Some(entries) => entries,
            None => {
                let rebuilt = build_recent_index_from_disk(books_dir)?;
                write_recent_index_disk(books_dir, rev, &rebuilt);
                rebuilt
            }
        };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.recent = Some(RecentIndexState {
            recent_revision: rev,
            entries: entries.clone(),
        });
        Ok(entries)
    }

    /// Incrementally update bookmark index after a persisted book write under
    /// `ExclusiveFileLock`.
    pub(super) fn record_bookmark_mutation_locked(
        &self,
        books_dir: &Path,
        book_id: &str,
        updated: Option<&BookRecord>,
        retired_book_id: Option<&str>,
    ) {
        let prev_rev = read_revision_file(&bookmark_revision_path(books_dir)).unwrap_or(0);
        let Ok(next_rev) = bump_bookmark_revision(books_dir) else {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).bookmarks = None;
            return;
        };
        let entries = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .bookmarks
                .as_ref()
                .filter(|cached| cached.bookmark_revision == prev_rev)
                .map(|cached| cached.entries.clone())
        }
        .or_else(|| read_bookmark_index_disk(books_dir, prev_rev));

        let next_state = entries.map(|mut entries| {
            entries.retain(|entry| {
                entry.book_id != book_id
                    && retired_book_id.is_none_or(|retired| entry.book_id != retired)
            });
            if let Some(record) = updated {
                entries.extend(page_bookmark_entries_for_book(record));
            }
            write_bookmark_index_disk(books_dir, next_rev, &entries);
            BookmarkIndexState {
                bookmark_revision: next_rev,
                entries,
            }
        });
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).bookmarks = next_state;
    }

    /// Incrementally update path index after a `run_book_catalog_mutation_locked`
    /// transition from `prev_catalog_revision` to `new_catalog_revision`.
    pub(super) fn record_path_scope_mutation_locked(
        &self,
        books_dir: &Path,
        prev_catalog_revision: u64,
        new_catalog_revision: u64,
        book_id: &str,
        updated: Option<&BookRecord>,
        retired_book_id: Option<&str>,
    ) {
        let state = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard
                .paths
                .as_ref()
                .is_some_and(|cached| cached.catalog_revision == prev_catalog_revision)
            {
                guard.paths.take()
            } else {
                None
            }
        }
        .or_else(|| read_path_index_disk(books_dir, prev_catalog_revision));

        let next_state = state.map(|mut state| {
            if let Some(retired) = retired_book_id {
                apply_path_index_book_update(&mut state, retired, Vec::new());
            }
            let new_paths = updated.map(record_path_scope_owned).unwrap_or_default();
            apply_path_index_book_update(&mut state, book_id, new_paths);
            state.catalog_revision = new_catalog_revision;
            write_path_index_disk(books_dir, &state);
            state
        });
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).paths = next_state;
    }

    /// Incrementally update recent index after a persisted book write under
    /// `ExclusiveFileLock`.
    pub(super) fn record_recent_mutation_locked(
        &self,
        books_dir: &Path,
        book_id: &str,
        updated: Option<&BookRecord>,
        retired_book_id: Option<&str>,
    ) {
        let prev_rev = read_revision_file(&recent_revision_path(books_dir)).unwrap_or(0);
        let Ok(next_rev) = bump_recent_revision(books_dir) else {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).recent = None;
            return;
        };
        let entries = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .recent
                .as_ref()
                .filter(|cached| cached.recent_revision == prev_rev)
                .map(|cached| cached.entries.clone())
        }
        .or_else(|| read_recent_index_disk(books_dir, prev_rev));

        let next_state = entries.and_then(|mut entries| {
            let had_entry = entries.iter().any(|slot| {
                slot.book_id == book_id
                    || retired_book_id.is_some_and(|retired| slot.book_id == retired)
            });
            entries.retain(|slot| {
                slot.book_id != book_id
                    && retired_book_id.is_none_or(|retired| slot.book_id != retired)
            });
            let has_path = updated.is_some_and(|record| {
                record
                    .known_paths
                    .last()
                    .is_some_and(|known| !known.is_empty())
            });
            if let Some(record) = updated.filter(|_| has_path) {
                entries.push(RecentBookSlot {
                    book_id: record.book_id.clone(),
                    updated_at: record.updated_at,
                });
                entries.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
                entries.truncate(RECENT_INDEX_LIMIT);
                write_recent_index_disk(books_dir, next_rev, &entries);
                Some(RecentIndexState {
                    recent_revision: next_rev,
                    entries,
                })
            } else if had_entry && entries.len() < RECENT_INDEX_LIMIT {
                None
            } else {
                write_recent_index_disk(books_dir, next_rev, &entries);
                Some(RecentIndexState {
                    recent_revision: next_rev,
                    entries,
                })
            }
        });
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).recent = next_state;
    }
}

pub(super) fn invalidate_disk_indexes_after_recovery(books_dir: &Path) {
    let _ = bump_bookmark_revision(books_dir);
    let _ = bump_recent_revision(books_dir);
    let _ = fs::remove_file(bookmark_index_path(books_dir));
    let _ = fs::remove_file(path_index_path(books_dir));
    let _ = fs::remove_file(recent_index_path(books_dir));
}

#[cfg(test)]
mod tests;

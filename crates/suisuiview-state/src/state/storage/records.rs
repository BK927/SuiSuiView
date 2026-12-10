//! Book records, redirects and the catalog revision as rows.
//!
//! A `BookRecord` is read and written whole, inside the caller's transaction;
//! the merge rules that keep automatic resume, manual bookmarks and the
//! upscaler probe independent stay in `persistence`, unchanged from the JSON
//! files. Child rows keep their order (`ordinal`) so a record reads back
//! exactly as it was written.

use crate::state::{
    BookRecord, FitMode, PageBookmark, PageBookmarkEntry, ReadingDirection, ReadingPosition,
    UpscaleProbeRecord,
};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

/// Timestamps are `u64` nanoseconds; SQLite integers are `i64`. The bit
/// pattern is kept, so every value reads back exactly and order holds for
/// every time before the year 2262.
fn to_sql_u64(value: u64) -> i64 {
    value as i64
}

fn from_sql_u64(value: i64) -> u64 {
    value as u64
}

fn to_sql_usize(value: usize) -> i64 {
    value.min(i64::MAX as usize) as i64
}

fn from_sql_usize(value: i64) -> usize {
    usize::try_from(value).unwrap_or(0)
}

/// Enum fields keep their serde names (`"RightToLeft"`), the same text the
/// JSON files used. A name a later build added reads as the default.
fn enum_token<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(token)) => token,
        _ => String::new(),
    }
}

fn enum_from_token<T: DeserializeOwned + Default>(token: &str) -> T {
    serde_json::from_value(serde_json::Value::String(token.to_owned())).unwrap_or_default()
}

/// The upscaler probe is a regenerable cache: a payload this build cannot
/// read is dropped, as the JSON reader did.
fn probe_from_text(text: Option<String>) -> Option<UpscaleProbeRecord> {
    text.and_then(|text| serde_json::from_str(&text).ok())
}

fn recent_path(record: &BookRecord) -> Option<&str> {
    record
        .known_paths
        .last()
        .map(String::as_str)
        .filter(|path| !path.is_empty())
}

const BOOK_COLUMNS: &str = "book_id, title, last_page, last_page_name, total_pages, \
     reading_direction, fit_mode, manual_zoom, view_mode, strip_offset_frac, \
     smart_spread_phase, upscale_probe, updated_at";

fn book_from_row(row: &Row<'_>) -> rusqlite::Result<BookRecord> {
    let reading_direction: String = row.get(5)?;
    let fit_mode: String = row.get(6)?;
    let manual_zoom: Option<f64> = row.get(7)?;
    let strip_offset_frac: Option<f64> = row.get(9)?;
    let smart_spread_phase: i64 = row.get(10)?;
    Ok(BookRecord {
        book_id: row.get(0)?,
        title: row.get(1)?,
        last_page: from_sql_usize(row.get(2)?),
        last_page_name: row.get(3)?,
        total_pages: from_sql_usize(row.get(4)?),
        known_paths: Vec::new(),
        reading_direction: enum_from_token::<ReadingDirection>(&reading_direction),
        fit_mode: enum_from_token::<FitMode>(&fit_mode),
        manual_zoom: manual_zoom.map(|value| value as f32),
        view_mode: row.get(8)?,
        strip_offset_frac: strip_offset_frac.map(|value| value as f32),
        smart_spread_phase: u8::try_from(smart_spread_phase).unwrap_or(0),
        path_positions: BTreeMap::new(),
        page_bookmarks: Vec::new(),
        upscale_probe: probe_from_text(row.get(11)?),
        updated_at: from_sql_u64(row.get(12)?),
    })
}

const POSITION_COLUMNS: &str = "path, last_page, last_page_name, reading_direction, fit_mode, \
     manual_zoom, view_mode, strip_offset_frac, smart_spread_phase, updated_at";

fn position_from_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<(String, ReadingPosition)> {
    let reading_direction: String = row.get(offset + 3)?;
    let fit_mode: String = row.get(offset + 4)?;
    let manual_zoom: Option<f64> = row.get(offset + 5)?;
    let strip_offset_frac: Option<f64> = row.get(offset + 7)?;
    let smart_spread_phase: i64 = row.get(offset + 8)?;
    Ok((
        row.get(offset)?,
        ReadingPosition {
            last_page: from_sql_usize(row.get(offset + 1)?),
            last_page_name: row.get(offset + 2)?,
            reading_direction: enum_from_token::<ReadingDirection>(&reading_direction),
            fit_mode: enum_from_token::<FitMode>(&fit_mode),
            manual_zoom: manual_zoom.map(|value| value as f32),
            view_mode: row.get(offset + 6)?,
            strip_offset_frac: strip_offset_frac.map(|value| value as f32),
            smart_spread_phase: u8::try_from(smart_spread_phase).unwrap_or(0),
            updated_at: from_sql_u64(row.get(offset + 9)?),
        },
    ))
}

const BOOKMARK_COLUMNS: &str =
    "page, source_path, title, page_name, pinned, created_at, updated_at";

fn bookmark_from_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<PageBookmark> {
    Ok(PageBookmark {
        page: from_sql_usize(row.get(offset)?),
        source_path: row.get(offset + 1)?,
        title: row.get(offset + 2)?,
        page_name: row.get(offset + 3)?,
        pinned: row.get(offset + 4)?,
        created_at: from_sql_u64(row.get(offset + 5)?),
        updated_at: from_sql_u64(row.get(offset + 6)?),
    })
}

/// A stored value of the wrong type or range: the row is unreadable, the
/// database itself is fine.
pub(in crate::state) fn is_row_decode_error(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::InvalidColumnType(..)
            | rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
    )
}

/// The record stored under `book_id`, redirect or not. Callers that must not
/// see a retired identity check `read_redirect` first.
pub(in crate::state) fn read_record(
    conn: &Connection,
    book_id: &str,
) -> rusqlite::Result<Option<BookRecord>> {
    let Some(mut record) = conn
        .prepare_cached(&format!(
            "SELECT {BOOK_COLUMNS} FROM books WHERE book_id = ?1"
        ))?
        .query_row([book_id], book_from_row)
        .optional()?
    else {
        return Ok(None);
    };
    let mut known = conn
        .prepare_cached("SELECT path FROM book_known_paths WHERE book_id = ?1 ORDER BY ordinal")?;
    record.known_paths = known
        .query_map([book_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut positions = conn.prepare_cached(&format!(
        "SELECT {POSITION_COLUMNS} FROM book_positions WHERE book_id = ?1"
    ))?;
    record.path_positions = positions
        .query_map([book_id], |row| position_from_row(row, 0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut bookmarks = conn.prepare_cached(&format!(
        "SELECT {BOOKMARK_COLUMNS} FROM page_bookmarks WHERE book_id = ?1 ORDER BY ordinal"
    ))?;
    record.page_bookmarks = bookmarks
        .query_map([book_id], |row| bookmark_from_row(row, 0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(record))
}

/// Every active (not redirected) record, in book-id order.
pub(in crate::state) fn read_all_records(conn: &Connection) -> rusqlite::Result<Vec<BookRecord>> {
    let mut books = conn.prepare(&format!(
        "SELECT {BOOK_COLUMNS} FROM books
         WHERE book_id NOT IN (SELECT old_book_id FROM book_redirects)
         ORDER BY book_id"
    ))?;
    let mut records: Vec<BookRecord> = books
        .query_map([], book_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    let index: HashMap<String, usize> = records
        .iter()
        .enumerate()
        .map(|(slot, record)| (record.book_id.clone(), slot))
        .collect();

    let mut known =
        conn.prepare("SELECT book_id, path FROM book_known_paths ORDER BY book_id, ordinal")?;
    let mut rows = known.query([])?;
    while let Some(row) = rows.next()? {
        let book_id: String = row.get(0)?;
        if let Some(&slot) = index.get(&book_id) {
            records[slot].known_paths.push(row.get(1)?);
        }
    }
    let mut positions = conn.prepare(&format!(
        "SELECT book_id, {POSITION_COLUMNS} FROM book_positions"
    ))?;
    let mut rows = positions.query([])?;
    while let Some(row) = rows.next()? {
        let book_id: String = row.get(0)?;
        if let Some(&slot) = index.get(&book_id) {
            let (path, position) = position_from_row(row, 1)?;
            records[slot].path_positions.insert(path, position);
        }
    }
    let mut bookmarks = conn.prepare(&format!(
        "SELECT book_id, {BOOKMARK_COLUMNS} FROM page_bookmarks ORDER BY book_id, ordinal"
    ))?;
    let mut rows = bookmarks.query([])?;
    while let Some(row) = rows.next()? {
        let book_id: String = row.get(0)?;
        if let Some(&slot) = index.get(&book_id) {
            records[slot]
                .page_bookmarks
                .push(bookmark_from_row(row, 1)?);
        }
    }
    Ok(records)
}

/// Store `record`, replacing what is stored under its id. `previous` is what
/// the caller read in the same transaction; child rows that did not change
/// are left alone, so a page turn writes one book row and one position.
pub(in crate::state) fn write_record(
    conn: &Connection,
    record: &BookRecord,
    previous: Option<&BookRecord>,
) -> rusqlite::Result<()> {
    let probe = record
        .upscale_probe
        .as_ref()
        .and_then(|probe| serde_json::to_string(probe).ok());
    conn.prepare_cached(
        "INSERT INTO books (book_id, title, last_page, last_page_name, total_pages,
             reading_direction, fit_mode, manual_zoom, view_mode, strip_offset_frac,
             smart_spread_phase, upscale_probe, updated_at, recent_path)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT (book_id) DO UPDATE SET
             title = excluded.title, last_page = excluded.last_page,
             last_page_name = excluded.last_page_name, total_pages = excluded.total_pages,
             reading_direction = excluded.reading_direction, fit_mode = excluded.fit_mode,
             manual_zoom = excluded.manual_zoom, view_mode = excluded.view_mode,
             strip_offset_frac = excluded.strip_offset_frac,
             smart_spread_phase = excluded.smart_spread_phase,
             upscale_probe = excluded.upscale_probe, updated_at = excluded.updated_at,
             recent_path = excluded.recent_path",
    )?
    .execute(params![
        record.book_id,
        record.title,
        to_sql_usize(record.last_page),
        record.last_page_name,
        to_sql_usize(record.total_pages),
        enum_token(&record.reading_direction),
        enum_token(&record.fit_mode),
        record.manual_zoom.map(f64::from),
        record.view_mode,
        record.strip_offset_frac.map(f64::from),
        i64::from(record.smart_spread_phase),
        probe,
        to_sql_u64(record.updated_at),
        recent_path(record),
    ])?;

    let book_id = record.book_id.as_str();
    if previous.is_none_or(|previous| previous.known_paths != record.known_paths) {
        if previous.is_some() {
            conn.prepare_cached("DELETE FROM book_known_paths WHERE book_id = ?1")?
                .execute([book_id])?;
        }
        let mut insert = conn.prepare_cached(
            "INSERT INTO book_known_paths (book_id, ordinal, path) VALUES (?1, ?2, ?3)",
        )?;
        for (ordinal, path) in record.known_paths.iter().enumerate() {
            insert.execute(params![book_id, ordinal as i64, path])?;
        }
    }

    let empty = BTreeMap::new();
    let previous_positions = previous.map_or(&empty, |previous| &previous.path_positions);
    for path in previous_positions.keys() {
        if !record.path_positions.contains_key(path) {
            conn.prepare_cached("DELETE FROM book_positions WHERE book_id = ?1 AND path = ?2")?
                .execute([book_id, path.as_str()])?;
        }
    }
    let mut upsert = conn.prepare_cached(
        "INSERT INTO book_positions (book_id, path, last_page, last_page_name,
             reading_direction, fit_mode, manual_zoom, view_mode, strip_offset_frac,
             smart_spread_phase, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (book_id, path) DO UPDATE SET
             last_page = excluded.last_page, last_page_name = excluded.last_page_name,
             reading_direction = excluded.reading_direction, fit_mode = excluded.fit_mode,
             manual_zoom = excluded.manual_zoom, view_mode = excluded.view_mode,
             strip_offset_frac = excluded.strip_offset_frac,
             smart_spread_phase = excluded.smart_spread_phase,
             updated_at = excluded.updated_at",
    )?;
    for (path, position) in &record.path_positions {
        if previous_positions.get(path) == Some(position) {
            continue;
        }
        upsert.execute(params![
            book_id,
            path,
            to_sql_usize(position.last_page),
            position.last_page_name,
            enum_token(&position.reading_direction),
            enum_token(&position.fit_mode),
            position.manual_zoom.map(f64::from),
            position.view_mode,
            position.strip_offset_frac.map(f64::from),
            i64::from(position.smart_spread_phase),
            to_sql_u64(position.updated_at),
        ])?;
    }

    if previous.is_none_or(|previous| previous.page_bookmarks != record.page_bookmarks) {
        if previous.is_some() {
            conn.prepare_cached("DELETE FROM page_bookmarks WHERE book_id = ?1")?
                .execute([book_id])?;
        }
        let mut insert = conn.prepare_cached(
            "INSERT INTO page_bookmarks (book_id, ordinal, page, source_path, title,
                 page_name, pinned, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for (ordinal, bookmark) in record.page_bookmarks.iter().enumerate() {
            insert.execute(params![
                book_id,
                ordinal as i64,
                to_sql_usize(bookmark.page),
                bookmark.source_path,
                bookmark.title,
                bookmark.page_name,
                bookmark.pinned,
                to_sql_u64(bookmark.created_at),
                to_sql_u64(bookmark.updated_at),
            ])?;
        }
    }
    Ok(())
}

/// Remove a record and, through the foreign keys, its paths, positions and
/// bookmarks.
pub(in crate::state) fn delete_record(conn: &Connection, book_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM books WHERE book_id = ?1")?
        .execute([book_id])?;
    Ok(())
}

pub(in crate::state) fn read_redirect(
    conn: &Connection,
    book_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached("SELECT new_book_id FROM book_redirects WHERE old_book_id = ?1")?
        .query_row([book_id], |row| row.get(0))
        .optional()
}

pub(in crate::state) fn write_redirect(
    conn: &Connection,
    old_book_id: &str,
    new_book_id: &str,
) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO book_redirects (old_book_id, new_book_id) VALUES (?1, ?2)
         ON CONFLICT (old_book_id) DO UPDATE SET new_book_id = excluded.new_book_id",
    )?
    .execute([old_book_id, new_book_id])?;
    Ok(())
}

pub(in crate::state) fn redirected_book_ids(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut statement = conn.prepare_cached("SELECT old_book_id FROM book_redirects")?;
    let ids = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

pub(in crate::state) fn remove_redirect(conn: &Connection, book_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM book_redirects WHERE old_book_id = ?1")?
        .execute([book_id])?;
    Ok(())
}

/// Changes whenever a record's set of stored paths changes or an identity is
/// re-keyed. Background adoption discovery hands it to the UI store, which
/// acts on the discovery only while the revision is unchanged.
pub(in crate::state) fn catalog_revision(conn: &Connection) -> rusqlite::Result<u64> {
    let value: Option<String> = conn
        .prepare_cached("SELECT value FROM meta WHERE key = 'catalog_revision'")?
        .query_row([], |row| row.get(0))
        .optional()?;
    Ok(value.and_then(|value| value.parse().ok()).unwrap_or(0))
}

pub(in crate::state) fn bump_catalog_revision(conn: &Connection) -> rusqlite::Result<u64> {
    let next = catalog_revision(conn)?.saturating_add(1);
    conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES ('catalog_revision', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute([next.to_string()])?;
    Ok(next)
}

/// Books whose known paths, resume positions or bookmark sources contain
/// `path` exactly (redirected identities included; callers re-check).
pub(in crate::state) fn books_referencing_path(
    conn: &Connection,
    path: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare_cached(
        "SELECT book_id FROM book_known_paths WHERE path = ?1
         UNION SELECT book_id FROM book_positions WHERE path = ?1
         UNION SELECT book_id FROM page_bookmarks WHERE source_path = ?1 AND source_path <> ''",
    )?;
    let ids = statement
        .query_map([path], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// The most recently updated books that have a location, newest first.
pub(in crate::state) fn recent_book_ids(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<Vec<(String, u64)>> {
    let mut statement = conn.prepare_cached(
        "SELECT book_id, updated_at FROM books
         WHERE recent_path IS NOT NULL
           AND book_id NOT IN (SELECT old_book_id FROM book_redirects)
         ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let rows = statement
        .query_map([to_sql_usize(limit)], |row| {
            Ok((row.get(0)?, from_sql_u64(row.get(1)?)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Bookmarks the catalog lists: with a source path, on an active identity.
/// The foreign key guarantees each one's book row exists.
const LISTED_BOOKMARKS: &str = "FROM page_bookmarks AS mark
     WHERE mark.source_path <> ''
       AND mark.book_id NOT IN (SELECT old_book_id FROM book_redirects)";

/// Every bookmark with a source path, as the bookmark list shows them.
pub(in crate::state) fn all_bookmark_entries(
    conn: &Connection,
) -> rusqlite::Result<Vec<PageBookmarkEntry>> {
    let mut statement = conn.prepare_cached(
        "SELECT book.book_id, book.title, mark.page, mark.source_path, mark.title,
             mark.page_name, mark.pinned, mark.created_at, mark.updated_at
         FROM page_bookmarks AS mark JOIN books AS book USING (book_id)
         WHERE mark.source_path <> ''
           AND mark.book_id NOT IN (SELECT old_book_id FROM book_redirects)
         -- By the bookmark key, so the scan runs over bookmarks and looks
         -- each book up, not over every book.
         ORDER BY mark.book_id, mark.ordinal",
    )?;
    let entries = statement
        .query_map([], |row| {
            let bookmark = bookmark_from_row(row, 2)?;
            Ok(PageBookmarkEntry {
                book_id: row.get(0)?,
                book_title: row.get(1)?,
                known_path: Some(bookmark.source_path.clone()),
                bookmark,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(entries)
}

pub(in crate::state) fn bookmark_count(conn: &Connection) -> rusqlite::Result<usize> {
    let count: i64 = conn
        .prepare_cached(&format!("SELECT COUNT(*) {LISTED_BOOKMARKS}"))?
        .query_row([], |row| row.get(0))?;
    Ok(from_sql_usize(count))
}

pub(in crate::state) fn read_app_state(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached("SELECT document FROM app_state WHERE id = 1")?
        .query_row([], |row| row.get(0))
        .optional()
}

pub(in crate::state) fn write_app_state(conn: &Connection, document: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO app_state (id, document) VALUES (1, ?1)
         ON CONFLICT (id) DO UPDATE SET document = excluded.document",
    )?
    .execute([document])?;
    Ok(())
}

pub(in crate::state) fn read_meta(
    conn: &Connection,
    key: &str,
) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()
}

pub(in crate::state) fn write_meta(
    conn: &Connection,
    key: &str,
    value: &str,
) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?
    .execute([key, value])?;
    Ok(())
}

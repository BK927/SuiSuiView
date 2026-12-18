//! Clip Studio Paint (`.clip`) embedded flattened preview decoder.
//!
//! A `.clip` file is a `CSFCHUNK` container carrying an embedded SQLite 3
//! database in its `CHNKSQLi` chunk. The `CanvasPreview` table stores a
//! flattened PNG preview in `ImageData`. We deserialize that SQLite chunk
//! read-only in memory via the already-bundled `rusqlite` SQLite library (no
//! `%TEMP%` staging files) and decode the PNG with ICC/EXIF support; layers,
//! vector data, and 3D assets are never rendered.

use super::image_crate::prepare_image_with_image_crate_and_icc;
use super::metadata::{apply_exif_orientation_to_page, read_image_metadata};
use super::selection::prepare_decoded_rgba;
use super::{
    prepare_image_with_image_crate, DecodeBackend, DecodeOptions, PageError, PageNotice,
    PreparedPage,
};
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, ErrorCode, MAIN_DB};
use std::borrow::Cow;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use suisuiview_foundation::decoder_backend;
use suisuiview_foundation::limits::MAX_EMBEDDED_PREVIEW_BYTES;

const CLIP_SIGNATURE: &[u8; 8] = b"CSFCHUNK";
const CLIP_HEADER_LEN: usize = 24;
const CLIP_SQLITE_TAG: &[u8; 8] = b"CHNKSQLi";
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Cap the embedded SQLite chunk size to avoid unbounded memory usage on
/// malformed or hostile files.
const MAX_CLIP_SQLITE_BYTES: usize = 128 * 1024 * 1024;
/// SQLite's own cap on any value or row it builds for the embedded database:
/// the preview cap plus room for the row's other columns. Enforced while the
/// value is produced, so a generated `zeroblob(…)` column fails before it
/// allocates.
const CLIP_SQLITE_LENGTH_LIMIT: usize = MAX_EMBEDDED_PREVIEW_BYTES + 1024 * 1024;
/// The preview lookup runs on the single page worker: a real file answers in
/// microseconds, and nothing in a crafted schema may hold every book's pages
/// for longer than this.
const CLIP_QUERY_DEADLINE: Duration = Duration::from_secs(2);
/// SQLite virtual-machine steps between deadline checks.
const CLIP_PROGRESS_CHECK_OPS: i32 = 1000;

pub(super) fn prepare_clip_preview(
    bytes: &[u8],
    target_long_edge: u32,
    options: DecodeOptions,
) -> Result<PreparedPage, PageError> {
    let preview_bytes = extract_clip_preview_bytes(bytes).map_err(PageError::Detail)?;
    let metadata = if options.apply_embedded_icc || options.apply_exif_orientation {
        read_image_metadata(
            &preview_bytes,
            options.apply_embedded_icc,
            options.apply_exif_orientation,
        )
    } else {
        Default::default()
    };
    let icc_profile = metadata.icc_profile.as_ref().ok().cloned().flatten();

    let mut page = if options.apply_embedded_icc && icc_profile.is_some() {
        prepare_image_with_image_crate_and_icc(
            &preview_bytes,
            target_long_edge,
            options,
            options.allow_display_upscale,
            icc_profile.as_deref(),
        )?
    } else if preview_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if let Ok(decoded) = decoder_backend::decode_zune_png(&preview_bytes) {
            prepare_decoded_rgba(
                decoded,
                target_long_edge,
                options,
                DecodeBackend::ClipPreview,
                bytes.len(),
            )?
        } else {
            prepare_image_with_image_crate(&preview_bytes, target_long_edge, options)?
        }
    } else {
        prepare_image_with_image_crate(&preview_bytes, target_long_edge, options)?
    };
    page.decode_backend = DecodeBackend::ClipPreview;
    if let Err(error) = metadata.icc_profile {
        page.notice = Some(PageNotice::IccProfileUnreadable { error });
    }
    if let Some(orientation) = metadata.orientation {
        page = apply_exif_orientation_to_page(page, orientation);
    }
    Ok(page)
}

/// Locate the embedded `CHNKSQLi` SQLite database inside a `CSFCHUNK` `.clip`
/// container and read the flattened `CanvasPreview.ImageData` blob entirely in
/// memory without touching the filesystem.
///
/// The database is untrusted: it opens read-only and defensive, with schema
/// functions untrusted, values capped near the preview limit, `CanvasPreview`
/// required to be an ordinary table (not a view), and the lookup interrupted
/// after [`CLIP_QUERY_DEADLINE`].
pub fn extract_clip_preview_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    extract_clip_preview_bytes_within(bytes, CLIP_QUERY_DEADLINE)
}

fn extract_clip_preview_bytes_within(bytes: &[u8], deadline: Duration) -> Result<Vec<u8>, String> {
    let sqlite_slice = find_clip_sqlite_chunk(bytes)?;
    if sqlite_slice.len() > MAX_CLIP_SQLITE_BYTES {
        return Err(format!(
            "CLIP embedded database exceeds {} MiB limit",
            MAX_CLIP_SQLITE_BYTES / (1024 * 1024)
        ));
    }
    if !sqlite_slice.starts_with(SQLITE_HEADER) {
        return Err("CLIP CHNKSQLi chunk does not start with a valid SQLite header".to_owned());
    }

    // SQLite's `memdb` VFS used by `sqlite3_deserialize` does not support WAL
    // format version bytes (2, 2). Normalize those two header bytes to rollback
    // mode (1, 1) on an owned copy only when needed.
    let sqlite_bytes: Cow<'_, [u8]> =
        if sqlite_slice.len() >= 20 && (sqlite_slice[18] == 2 || sqlite_slice[19] == 2) {
            let mut copy = sqlite_slice.to_vec();
            copy[18] = 1;
            copy[19] = 1;
            Cow::Owned(copy)
        } else {
            Cow::Borrowed(sqlite_slice)
        };

    let mut conn = open_clip_database(&sqlite_bytes)?;
    let timed_out = Arc::new(AtomicBool::new(false));
    let handler_timed_out = Arc::clone(&timed_out);
    let stop_at = Instant::now() + deadline;
    conn.progress_handler(
        CLIP_PROGRESS_CHECK_OPS,
        Some(move || {
            let expired = Instant::now() >= stop_at;
            if expired {
                handler_timed_out.store(true, Ordering::Relaxed);
            }
            expired
        }),
    )
    .map_err(|error| format!("failed to guard CLIP embedded database: {error}"))?;
    let query_error = |context: &str, error: rusqlite::Error| {
        if timed_out.load(Ordering::Relaxed) {
            format!(
                "CLIP embedded database did not answer within {} s",
                deadline.as_secs_f32()
            )
        } else if error.sqlite_error_code() == Some(ErrorCode::TooBig) {
            format!(
                "CLIP CanvasPreview exceeds {} MiB limit",
                MAX_EMBEDDED_PREVIEW_BYTES / (1024 * 1024)
            )
        } else {
            format!("{context}: {error}")
        }
    };

    // A view (or a virtual table) named CanvasPreview could run arbitrary
    // queries, such as an endless recursive CTE; real files store a table.
    // Triggers have names of their own and may share this one.
    let kind: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT type, sql FROM main.sqlite_schema \
             WHERE type IN ('table', 'view') \
             AND name = 'CanvasPreview' COLLATE NOCASE LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            error => Err(query_error("failed to read CLIP database schema", error)),
        })?;
    let Some((kind, sql)) = kind else {
        return Err("CLIP file does not contain a CanvasPreview table".to_owned());
    };
    let is_virtual = sql.as_deref().is_none_or(sql_creates_virtual_table);
    if kind != "table" || is_virtual {
        return Err("CLIP CanvasPreview is not an ordinary table".to_owned());
    }

    let preview: Vec<u8> = conn
        .query_row(
            "SELECT ImageData FROM main.CanvasPreview WHERE ImageData IS NOT NULL LIMIT 1",
            [],
            |row| row.get(0),
        )
        .map_err(|error| {
            query_error(
                "CLIP file does not contain an embedded canvas preview",
                error,
            )
        })?;
    if preview.is_empty() {
        return Err("CLIP CanvasPreview image is empty".to_owned());
    }
    if preview.len() > MAX_EMBEDDED_PREVIEW_BYTES {
        return Err(format!(
            "CLIP CanvasPreview exceeds {} MiB limit",
            MAX_EMBEDDED_PREVIEW_BYTES / (1024 * 1024)
        ));
    }
    Ok(preview)
}

/// Whether a stored schema statement begins `CREATE VIRTUAL` as SQLite's
/// tokenizer reads it: keywords in any case, separated by any whitespace or
/// comments. SQLite re-parses the stored text, so a crafted file can write
/// `CREATE/**/VIRTUAL` or `create  virtual` and still get a virtual table.
///
/// SQLite's own `pragma_table_list` would report the type, but it prepares a
/// query on every view and virtual table to count their columns, which
/// connects the virtual-table modules this check keeps away.
fn sql_creates_virtual_table(sql: &str) -> bool {
    let mut rest = sql;
    let mut keywords = std::iter::from_fn(|| {
        rest = skip_sql_space(rest);
        let end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        rest = tail;
        (!word.is_empty()).then_some(word)
    });
    keywords
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("CREATE"))
        && keywords
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("VIRTUAL"))
}

/// Skips whitespace, `--` line comments and `/* */` block comments, as
/// SQLite's tokenizer does between tokens. An unclosed comment runs to the
/// end, as in SQLite.
fn skip_sql_space(mut sql: &str) -> &str {
    loop {
        let trimmed = sql.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '\u{b}');
        if let Some(comment) = trimmed.strip_prefix("--") {
            sql = comment.find('\n').map_or("", |end| &comment[end + 1..]);
        } else if let Some(comment) = trimmed.strip_prefix("/*") {
            sql = comment.find("*/").map_or("", |end| &comment[end + 2..]);
        } else {
            return trimmed;
        }
    }
}

/// Deserialize the embedded database read-only into a connection configured
/// for untrusted content.
fn open_clip_database(sqlite_bytes: &[u8]) -> Result<Connection, String> {
    let mut conn = Connection::open_in_memory()
        .map_err(|error| format!("failed to open in-memory CLIP database: {error}"))?;
    let harden = |conn: &Connection| -> rusqlite::Result<()> {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        let length_limit = i32::try_from(CLIP_SQLITE_LENGTH_LIMIT).unwrap_or(i32::MAX);
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, length_limit)?;
        Ok(())
    };
    harden(&conn).map_err(|error| format!("failed to harden CLIP database: {error}"))?;
    conn.deserialize_read_exact(MAIN_DB, Cursor::new(sqlite_bytes), sqlite_bytes.len(), true)
        .map_err(|error| format!("failed to deserialize CLIP embedded database: {error}"))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    Ok(conn)
}

fn find_clip_sqlite_chunk(bytes: &[u8]) -> Result<&[u8], String> {
    if bytes.len() < CLIP_HEADER_LEN || &bytes[0..8] != CLIP_SIGNATURE {
        return Err("Not a valid Clip Studio Paint (.clip) CSFCHUNK container".to_owned());
    }
    let mut pos = CLIP_HEADER_LEN;
    while pos + 16 <= bytes.len() {
        let tag = &bytes[pos..pos + 8];
        let payload_len = u64::from_be_bytes([
            bytes[pos + 8],
            bytes[pos + 9],
            bytes[pos + 10],
            bytes[pos + 11],
            bytes[pos + 12],
            bytes[pos + 13],
            bytes[pos + 14],
            bytes[pos + 15],
        ]);
        let data_start = pos + 16;
        let payload_len = usize::try_from(payload_len)
            .map_err(|_| "CLIP chunk length overflows address space".to_owned())?;
        let Some(data_end) = data_start.checked_add(payload_len) else {
            return Err("CLIP chunk length overflows file bounds".to_owned());
        };
        if data_end > bytes.len() {
            return Err("CLIP chunk extends past end of file".to_owned());
        }
        if tag == CLIP_SQLITE_TAG {
            return Ok(&bytes[data_start..data_end]);
        }
        if tag == b"CHNKFoot" {
            break;
        }
        pos = data_end;
    }
    Err("CLIP container does not include a CHNKSQLi database chunk".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{prepare_image_with_options, DecodeOptions};

    fn build_synthetic_clip_with_header(preview_png: Option<&[u8]>, wal_flagged: bool) -> Vec<u8> {
        let mut conn = Connection::open_in_memory().expect("create test sqlite");
        conn.execute_batch(
            "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, ImageData BLOB);",
        )
        .unwrap();
        if let Some(png) = preview_png {
            conn.execute("INSERT INTO CanvasPreview (ImageData) VALUES (?1)", [png])
                .unwrap();
        }
        let mut sqlite_bytes = conn
            .serialize(MAIN_DB)
            .expect("serialize test sqlite")
            .to_vec();
        if wal_flagged && sqlite_bytes.len() >= 20 {
            sqlite_bytes[18] = 2;
            sqlite_bytes[19] = 2;
        }
        clip_container(&sqlite_bytes)
    }

    fn clip_container(sqlite_bytes: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        // CHNKHead (empty synthetic header chunk)
        body.extend_from_slice(b"CHNKHead");
        body.extend_from_slice(&4u64.to_be_bytes());
        body.extend_from_slice(&[0, 0, 0, 0]);
        // CHNKSQLi
        body.extend_from_slice(CLIP_SQLITE_TAG);
        body.extend_from_slice(&(sqlite_bytes.len() as u64).to_be_bytes());
        body.extend_from_slice(sqlite_bytes);
        // CHNKFoot
        body.extend_from_slice(b"CHNKFoot");
        body.extend_from_slice(&0u64.to_be_bytes());

        let total_len = (CLIP_HEADER_LEN + body.len()) as u64;
        let mut out = Vec::with_capacity(CLIP_HEADER_LEN + body.len());
        out.extend_from_slice(CLIP_SIGNATURE);
        out.extend_from_slice(&total_len.to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn build_synthetic_clip(preview_png: Option<&[u8]>) -> Vec<u8> {
        build_synthetic_clip_with_header(preview_png, false)
    }

    fn sqlite_with_schema(sql: &str) -> Vec<u8> {
        let mut conn = Connection::open_in_memory().expect("create test sqlite");
        conn.execute_batch(sql)
            .expect("build crafted test database");
        conn.serialize(MAIN_DB)
            .expect("serialize test sqlite")
            .to_vec()
    }

    /// Runs the extraction on its own thread so a regression fails the test
    /// instead of hanging the suite.
    fn extract_with_watchdog(
        clip: Vec<u8>,
        deadline: Duration,
    ) -> (Result<Vec<u8>, String>, Duration) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = extract_clip_preview_bytes_within(&clip, deadline);
            let _ = tx.send((result, started.elapsed()));
        });
        rx.recv_timeout(Duration::from_secs(60))
            .expect("CLIP preview extraction hung")
    }

    #[test]
    fn recursive_view_named_canvas_preview_fails_fast() {
        let clip = clip_container(&sqlite_with_schema(
            "CREATE VIEW CanvasPreview AS \
             WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
             SELECT CASE WHEN x < 0 THEN zeroblob(1) END AS ImageData FROM c;",
        ));
        let (result, elapsed) = extract_with_watchdog(clip, CLIP_QUERY_DEADLINE);
        let err = result.unwrap_err();
        assert!(
            err.contains("not an ordinary table"),
            "unexpected error: {err}"
        );
        assert!(elapsed < CLIP_QUERY_DEADLINE, "took {elapsed:?}");
    }

    /// An ordinary CanvasPreview table whose stored schema text is then
    /// replaced, as a crafted file can do.
    fn sqlite_with_rewritten_canvas_preview(stored_sql: &str) -> Vec<u8> {
        let mut conn = Connection::open_in_memory().expect("create test sqlite");
        conn.execute_batch(
            "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, ImageData BLOB); \
             INSERT INTO CanvasPreview (ImageData) VALUES (x'89504E47'); \
             PRAGMA writable_schema = ON;",
        )
        .unwrap();
        conn.execute(
            "UPDATE sqlite_schema SET sql = ?1, rootpage = 0 \
             WHERE type = 'table' AND name = 'CanvasPreview'",
            [stored_sql],
        )
        .unwrap();
        conn.execute_batch("PRAGMA writable_schema = OFF;").unwrap();
        conn.serialize(MAIN_DB)
            .expect("serialize test sqlite")
            .to_vec()
    }

    #[test]
    fn virtual_canvas_preview_is_refused_however_its_keywords_are_spaced() {
        for stored_sql in [
            "CREATE VIRTUAL TABLE CanvasPreview USING fts5(ImageData)",
            "CREATE/**/VIRTUAL TABLE CanvasPreview USING fts5(ImageData)",
            "CREATE  VIRTUAL TABLE CanvasPreview USING fts5(ImageData)",
            "create\t\nvirtual table CanvasPreview using fts5(ImageData)",
            "CREATE -- note\nVIRTUAL TABLE CanvasPreview USING fts5(ImageData)",
            "CREATE /* a */ /* b */ VIRTUAL TABLE CanvasPreview USING fts5(ImageData)",
        ] {
            let clip = clip_container(&sqlite_with_rewritten_canvas_preview(stored_sql));
            let err = extract_clip_preview_bytes(&clip).unwrap_err();
            assert!(
                err.contains("not an ordinary table"),
                "{stored_sql:?}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn virtual_table_check_reads_keywords_like_sqlite() {
        for sql in [
            "CREATE VIRTUAL TABLE t USING m",
            "create/*x*/virtual table t using m",
            "CREATE\u{b}VIRTUAL TABLE t USING m",
            "CREATE --\n  VIRTUAL TABLE t USING m",
        ] {
            assert!(sql_creates_virtual_table(sql), "{sql:?}");
        }
        for sql in [
            "CREATE TABLE CanvasPreview (ImageData BLOB)",
            "CREATE TABLE \"VIRTUAL\" (ImageData BLOB)",
            "CREATE TABLE t (x) /* VIRTUAL */",
            "CREATE -- VIRTUAL\nTABLE t (x)",
        ] {
            assert!(!sql_creates_virtual_table(sql), "{sql:?}");
        }
    }

    #[test]
    fn trigger_sharing_the_canvas_preview_name_is_ignored() {
        // The trigger's schema row comes first; the table is what is read.
        let clip = clip_container(&sqlite_with_schema(
            "CREATE TABLE Other (x); \
             CREATE TRIGGER CanvasPreview AFTER INSERT ON Other BEGIN SELECT 1; END; \
             CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, ImageData BLOB); \
             INSERT INTO CanvasPreview (ImageData) VALUES (x'89504E47');",
        ));
        assert_eq!(
            extract_clip_preview_bytes(&clip).unwrap(),
            b"\x89PNG".to_vec()
        );
    }

    #[test]
    fn huge_generated_preview_column_is_refused_before_allocating() {
        let sqlite = sqlite_with_schema(
            "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY, \
             ImageData BLOB GENERATED ALWAYS AS (zeroblob(999999999)) VIRTUAL); \
             INSERT INTO CanvasPreview (MainId) VALUES (1);",
        );
        // SQLite itself refuses to build the value, so the ~1 GB blob is never
        // allocated (the byte-count check after the query would come too late).
        let conn = open_clip_database(&sqlite).expect("open crafted database");
        let refused = conn
            .query_row("SELECT ImageData FROM CanvasPreview", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .unwrap_err();
        assert_eq!(refused.sqlite_error_code(), Some(ErrorCode::TooBig));
        drop(conn);

        let (result, _) = extract_with_watchdog(clip_container(&sqlite), CLIP_QUERY_DEADLINE);
        let err = result.unwrap_err();
        assert!(err.contains("64 MiB"), "unexpected error: {err}");
    }

    #[test]
    fn slow_preview_query_is_interrupted_at_the_deadline() {
        // An ordinary table whose generated column does needless work per row
        // (depending on MainId so SQLite cannot hoist it out of the scan).
        // The column is added after the rows so building the fixture stays fast.
        let clip = clip_container(&sqlite_with_schema(
            "CREATE TABLE CanvasPreview (MainId INTEGER PRIMARY KEY); \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000) \
             INSERT INTO CanvasPreview (MainId) SELECT i FROM n; \
             ALTER TABLE CanvasPreview ADD COLUMN ImageData BLOB GENERATED ALWAYS AS \
             (CASE WHEN length(hex(zeroblob(200000 + MainId % 2))) < 0 THEN x'00' END) \
             VIRTUAL;",
        ));
        let (result, elapsed) = extract_with_watchdog(clip, Duration::from_millis(100));
        let err = result.unwrap_err();
        assert!(err.contains("did not answer"), "unexpected error: {err}");
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
    }

    #[test]
    fn decodes_synthetic_clip_flattened_preview() {
        use image::{codecs::png::PngEncoder, ColorType, ImageEncoder};

        let mut png = Vec::new();
        let pixels: Vec<u8> = std::iter::repeat_n([40u8, 120, 220, 255], 32 * 24)
            .flatten()
            .collect();
        PngEncoder::new(&mut png)
            .write_image(&pixels, 32, 24, ColorType::Rgba8.into())
            .unwrap();
        let clip_bytes = build_synthetic_clip(Some(&png));

        let page = prepare_image_with_options(&clip_bytes, 1024, DecodeOptions::default())
            .expect("decode clip preview");
        assert_eq!(page.decode_backend, DecodeBackend::ClipPreview);
        assert_eq!((page.original_width, page.original_height), (32, 24));
        assert_eq!((page.display_width, page.display_height), (32, 24));
    }

    #[test]
    fn clip_without_preview_returns_clear_error() {
        let clip_bytes = build_synthetic_clip(None);
        let err = extract_clip_preview_bytes(&clip_bytes).unwrap_err();
        assert!(err.contains("preview"), "unexpected error: {err}");
    }

    #[test]
    fn truncated_clip_container_is_rejected() {
        let mut bad = b"CSFCHUNK".to_vec();
        bad.extend_from_slice(&[0u8; 16]);
        bad.extend_from_slice(b"CHNKSQLi");
        bad.extend_from_slice(&9999u64.to_be_bytes());
        let err = extract_clip_preview_bytes(&bad).unwrap_err();
        assert!(err.contains("end of file"), "unexpected error: {err}");
    }

    #[test]
    fn wal_flagged_clip_sqlite_deserializes_in_memory() {
        let clip_bytes = build_synthetic_clip_with_header(Some(b"\x89PNG\r\n\x1a\nTEST"), true);
        let extracted = extract_clip_preview_bytes(&clip_bytes).expect("extract from WAL header");
        assert_eq!(extracted, b"\x89PNG\r\n\x1a\nTEST");
    }
}

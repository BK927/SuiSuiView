//! The database schema and its forward migrations.
//!
//! `schema_version` holds one row: the schema this database was last migrated
//! to and the oldest schema whose code can still read and write it. A later
//! build that only adds tables or columns keeps `compatible_with` where it is,
//! so an older build keeps working on the same database after a downgrade; a
//! build that changes meaning raises it, and older builds then refuse the
//! database instead of misreading it.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::io;

/// The schema this build creates and migrates to.
pub(in crate::state) const SCHEMA_VERSION: u32 = 1;

pub(in crate::state) struct Migration {
    /// The version the database has after this step.
    pub to: u32,
    /// The oldest schema version that can still use the database afterwards.
    pub compatible_with: u32,
    pub apply: fn(&Transaction<'_>) -> rusqlite::Result<()>,
}

pub(in crate::state) const MIGRATIONS: &[Migration] = &[Migration {
    to: 1,
    compatible_with: 1,
    apply: create_version_1,
}];

/// Version 1: the 1.0 JSON profile as tables.
///
/// - `app_state` keeps settings, window placement and the fast-start notice
///   as one serde JSON document, so settings keep evolving through serde
///   defaults and the tolerant reader instead of schema migrations.
/// - A book record is one `books` row plus its ordered `book_known_paths`,
///   its per-path `book_positions` (automatic resume) and its ordered
///   `page_bookmarks` (manual). Child rows go with their book.
/// - `book_redirects` retires an identity after a re-key, so a stale writer
///   in another instance drops its update instead of recreating the record.
/// - `meta` holds the catalog revision and the record of the 1.0 import.
///
/// The indexes serve the three questions that must not scan every record:
/// which books reference an exact path (opening), the most recently updated
/// books with a location (recent menu), and every bookmark (catalog).
fn create_version_1(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        ) WITHOUT ROWID;

        CREATE TABLE app_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            document TEXT NOT NULL
        );

        CREATE TABLE books (
            book_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            last_page INTEGER NOT NULL,
            last_page_name TEXT,
            total_pages INTEGER NOT NULL,
            reading_direction TEXT NOT NULL,
            fit_mode TEXT NOT NULL,
            manual_zoom REAL,
            view_mode TEXT,
            strip_offset_frac REAL,
            smart_spread_phase INTEGER NOT NULL,
            -- Not used since 1.2.6; kept so that older versions can read the file.
            upscale_probe TEXT,
            updated_at INTEGER NOT NULL,
            -- The last known path when it is not empty: what makes a book a
            -- recent-menu entry. Derived from book_known_paths on every write.
            recent_path TEXT
        ) WITHOUT ROWID;
        CREATE INDEX books_recent ON books (updated_at) WHERE recent_path IS NOT NULL;

        CREATE TABLE book_known_paths (
            book_id TEXT NOT NULL REFERENCES books (book_id) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            path TEXT NOT NULL,
            PRIMARY KEY (book_id, ordinal)
        ) WITHOUT ROWID;
        CREATE INDEX book_known_paths_path ON book_known_paths (path);

        CREATE TABLE book_positions (
            book_id TEXT NOT NULL REFERENCES books (book_id) ON DELETE CASCADE,
            path TEXT NOT NULL,
            last_page INTEGER NOT NULL,
            last_page_name TEXT,
            reading_direction TEXT NOT NULL,
            fit_mode TEXT NOT NULL,
            manual_zoom REAL,
            view_mode TEXT,
            strip_offset_frac REAL,
            smart_spread_phase INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (book_id, path)
        ) WITHOUT ROWID;
        CREATE INDEX book_positions_path ON book_positions (path);

        CREATE TABLE page_bookmarks (
            book_id TEXT NOT NULL REFERENCES books (book_id) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            page INTEGER NOT NULL,
            source_path TEXT NOT NULL,
            title TEXT NOT NULL,
            page_name TEXT,
            pinned INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (book_id, ordinal)
        ) WITHOUT ROWID;
        CREATE INDEX page_bookmarks_source_path ON page_bookmarks (source_path);

        CREATE TABLE book_redirects (
            old_book_id TEXT PRIMARY KEY,
            new_book_id TEXT NOT NULL
        ) WITHOUT ROWID;
        ",
    )
}

/// The `(version, compatible_with)` the database records; `None` for a new,
/// empty database.
pub(in crate::state) fn read_version(conn: &Connection) -> rusqlite::Result<Option<(u32, u32)>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'schema_version')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    conn.query_row(
        "SELECT version, compatible_with FROM schema_version WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

/// Bring the database to this build's schema. A database from a newer build
/// is used as it is when that build declared it compatible.
pub(in crate::state) fn migrate(conn: &mut Connection) -> io::Result<()> {
    migrate_with(conn, MIGRATIONS, SCHEMA_VERSION)
}

pub(in crate::state) fn migrate_with(
    conn: &mut Connection,
    migrations: &[Migration],
    supported: u32,
) -> io::Result<()> {
    if let Some((version, compatible_with)) = read_version(conn).map_err(super::sql_error)? {
        check_compatible(version, compatible_with, supported)?;
        if version >= supported {
            return Ok(());
        }
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(super::sql_error)?;
    // Another process may have migrated while this one waited for the lock.
    let current = read_version(&tx).map_err(super::sql_error)?;
    if let Some((version, compatible_with)) = current {
        check_compatible(version, compatible_with, supported)?;
    }
    let version = current.map_or(0, |(version, _)| version);
    if current.is_none() {
        tx.execute_batch(
            "CREATE TABLE schema_version (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                version INTEGER NOT NULL,
                compatible_with INTEGER NOT NULL
            );",
        )
        .map_err(super::sql_error)?;
    }
    for migration in migrations
        .iter()
        .filter(|migration| migration.to > version && migration.to <= supported)
    {
        (migration.apply)(&tx).map_err(super::sql_error)?;
        tx.execute(
            "INSERT INTO schema_version (id, version, compatible_with) VALUES (1, ?1, ?2)
             ON CONFLICT (id) DO UPDATE SET version = excluded.version,
                 compatible_with = excluded.compatible_with",
            (migration.to, migration.compatible_with),
        )
        .map_err(super::sql_error)?;
    }
    tx.commit().map_err(super::sql_error)
}

fn check_compatible(version: u32, compatible_with: u32, supported: u32) -> io::Result<()> {
    if compatible_with > supported {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the saved data uses schema {version}, which needs a newer SuiSuiView (this build reads schema {supported})"
            ),
        ));
    }
    Ok(())
}

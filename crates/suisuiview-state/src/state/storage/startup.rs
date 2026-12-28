//! Opening the database at startup, creating it the first time.
//!
//! The database only ever appears complete. It is built under a temporary
//! name (`suisuiview.db.import-<pid>`), filled in one transaction, checked,
//! closed and then renamed into place, all while holding
//! `suisuiview.db.write.lock`. A second instance starting meanwhile waits on
//! that lock and then opens the finished database; nothing can read a
//! half-built one, and the import runs once.
//!
//! The first database of a profile starts from, in order:
//!
//! 1. a database the Store edition's first start copied from a ZIP or MSI
//!    profile (`suisuiview.db.store-import`), once it passes an integrity check;
//! 2. the 1.0 JSON files (`state.json`, `books\`), which are only read: a
//!    downgrade, or a failed import, still finds them as they were;
//! 3. nothing: an empty profile.
//!
//! A database that turns out to be damaged is renamed
//! `suisuiview.db.unreadable-<secs>` (with its `-wal`), like an unreadable
//! `state.json` was, and the profile starts over from step 1.

use super::legacy::{self, LegacyProfile};
use super::{configure, open_existing, records, schema, sql_error, OpenFailure};
use crate::state::persistence::ExclusiveFileLock;
use crate::state::tolerant::parse_persisted_state;
use crate::state::PersistedState;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use suisuiview_source::profile::STATE_DATABASE_FILE;

/// Where one profile keeps its data.
#[derive(Debug, Clone)]
pub(in crate::state) struct Layout {
    pub database: PathBuf,
    pub legacy_state: PathBuf,
    pub legacy_books: PathBuf,
}

impl Layout {
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self {
            database: data_dir.join(STATE_DATABASE_FILE),
            legacy_state: data_dir.join("state.json"),
            legacy_books: data_dir.join("books"),
        }
    }

    /// The profile this process uses. Windows always reports user folders in
    /// practice; without them the files go to the working directory, as the
    /// 1.0 files did.
    pub fn current() -> Self {
        match suisuiview_source::profile::dirs()
            .expect("invalid isolated profile; refusing to load the normal user profile")
        {
            Some(dirs) => Self::in_data_dir(&dirs.data),
            None => Self {
                database: PathBuf::from("SuiSuiView-state.db"),
                legacy_state: PathBuf::from("SuiSuiView-state.json"),
                legacy_books: PathBuf::from("SuiSuiView-books"),
            },
        }
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let mut name = self
            .database
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_default();
        name.push(suffix);
        self.database.with_file_name(name)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.sibling(".write.lock")
    }

    fn wal_path(&self) -> PathBuf {
        self.sibling("-wal")
    }

    fn shm_path(&self) -> PathBuf {
        self.sibling("-shm")
    }

    /// Where the Store edition's first start puts a copied database.
    pub fn store_candidate(&self) -> PathBuf {
        self.sibling(".store-import")
    }

    fn staging_prefix(&self) -> String {
        format!(
            "{}.import-",
            self.database
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        )
    }
}

/// Saved data this start could not use. The reader is told once, at that start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupProblem {
    /// The damaged database was kept under this file name and a new one made.
    DatabaseReplaced { kept_as: String },
    /// The settings were unreadable and start from their defaults.
    SettingsReset,
    /// No database could be opened; the session runs on defaults.
    Unavailable { error: String },
}

/// What startup produced: the open connection and the app state it holds.
pub(in crate::state) struct Opened {
    pub conn: Connection,
    pub state: PersistedState,
    pub problem: Option<StartupProblem>,
}

/// How long startup waits for another instance's import before giving up on
/// this session. Imports of very large libraries on slow disks take seconds.
const IMPORT_LOCK_WAIT: Duration = Duration::from_secs(120);

pub(in crate::state) fn open_for_startup(
    layout: &Layout,
    busy_timeout: Duration,
) -> io::Result<Opened> {
    match open_and_read(layout, busy_timeout) {
        Ok(opened) => return Ok(opened),
        Err(OpenFailure::Missing | OpenFailure::Damaged(_)) => {}
        Err(failure) => return Err(failure.into()),
    }
    if let Some(parent) = layout
        .database
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let _lock = ExclusiveFileLock::acquire_waiting(&layout.lock_path(), IMPORT_LOCK_WAIT)?;
    // Another instance may have created or repaired it while this one waited.
    let kept_as = match open_and_read(layout, busy_timeout) {
        Ok(opened) => return Ok(opened),
        Err(OpenFailure::Missing) => None,
        Err(OpenFailure::Damaged(_)) => Some(set_aside_damaged(layout)?),
        Err(failure) => return Err(failure.into()),
    };
    remove_stale_staging(layout);
    let rebuilt = set_aside_orphan_wal(layout)
        .and_then(|()| create_database(layout, kept_as.is_some()))
        .and_then(|()| open_and_read(layout, busy_timeout).map_err(Into::into));
    match (rebuilt, kept_as) {
        (Ok(mut opened), Some(kept_as)) => {
            opened.problem = Some(StartupProblem::DatabaseReplaced { kept_as });
            Ok(opened)
        }
        (Err(error), Some(kept_as)) => {
            put_back_damaged(layout, &kept_as);
            Err(error)
        }
        (rebuilt, None) => rebuilt,
    }
}

/// Open the database and read the app state, migrating an older schema. A
/// damaged file shows here: SQLite reads the header, the schema and the app
/// state row before this returns.
fn open_and_read(layout: &Layout, busy_timeout: Duration) -> Result<Opened, OpenFailure> {
    let mut conn = open_existing(&layout.database, busy_timeout)?;
    schema::migrate(&mut conn).map_err(classify)?;
    let (state, problem) = read_app_state(&conn).map_err(classify)?;
    Ok(Opened {
        conn,
        state,
        problem,
    })
}

fn classify(error: io::Error) -> OpenFailure {
    if super::is_damaged_database(&error) {
        OpenFailure::Damaged(error)
    } else {
        OpenFailure::Other(error)
    }
}

/// The app state document. One that is not JSON at all is kept in `meta`
/// under `app_state.unreadable-<secs>` and replaced with defaults, as an
/// unreadable `state.json` was renamed aside; later saves would otherwise
/// fail on it forever.
fn read_app_state(conn: &Connection) -> io::Result<(PersistedState, Option<StartupProblem>)> {
    let Some(text) = records::read_app_state(conn).map_err(sql_error)? else {
        return Ok((PersistedState::default(), None));
    };
    if let Ok(state) = parse_persisted_state(&text) {
        return Ok((state, None));
    }
    let tx = conn.unchecked_transaction().map_err(sql_error)?;
    let stamp = unix_seconds();
    records::write_meta(&tx, &format!("app_state.unreadable-{stamp}"), &text).map_err(sql_error)?;
    let state = PersistedState::default();
    records::write_app_state(&tx, &serde_json::to_string(&state)?).map_err(sql_error)?;
    tx.commit().map_err(sql_error)?;
    Ok((state, Some(StartupProblem::SettingsReset)))
}

/// Rename a damaged database and its WAL aside, keeping the bytes for
/// inspection, and return its new file name. The shared-memory index is
/// derived data and is removed. This fails while another instance has the file
/// open, which is right: the database is in use and this session goes without
/// it.
fn set_aside_damaged(layout: &Layout) -> io::Result<String> {
    let destination = layout.sibling(&format!(".unreadable-{}", unix_seconds()));
    fs::rename(&layout.database, &destination)?;
    let name = destination.file_name().unwrap_or_default();
    let mut wal_name = name.to_os_string();
    wal_name.push("-wal");
    let _ = fs::rename(layout.wal_path(), destination.with_file_name(wal_name));
    let _ = fs::remove_file(layout.shm_path());
    Ok(name.to_string_lossy().into_owned())
}

/// Undo `set_aside_damaged` when no new database could be made (a full disk,
/// say), so that the next start finds the damaged one again and reports it.
fn put_back_damaged(layout: &Layout, kept_as: &str) {
    if layout.database.exists() {
        return;
    }
    let kept = layout.database.with_file_name(kept_as);
    let kept_wal = layout.database.with_file_name(format!("{kept_as}-wal"));
    if fs::rename(kept, &layout.database).is_ok() {
        let _ = fs::rename(kept_wal, layout.wal_path());
    }
}

/// A WAL with no database next to it belongs to a file that is gone. SQLite
/// would replay it into the new database, so it is renamed out of the way.
fn set_aside_orphan_wal(layout: &Layout) -> io::Result<()> {
    if layout.wal_path().try_exists()? {
        let destination = layout.sibling(&format!("-wal.orphan-{}", unix_seconds()));
        fs::rename(layout.wal_path(), destination)?;
    }
    let _ = fs::remove_file(layout.shm_path());
    Ok(())
}

/// Builds left behind by a crashed start; only an instance holding the lock
/// calls this, so none of them is in use.
fn remove_stale_staging(layout: &Layout) {
    let Some(parent) = layout.database.parent() else {
        return;
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let prefix = layout.staging_prefix();
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// What the database records about how it started.
#[derive(Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
pub(in crate::state) struct ImportRecord {
    /// `json-1.0`, `store-copy` or `empty`.
    pub source: String,
    /// Unique per build of a database: `<unix nanos>-<process id>`.
    #[serde(default)]
    pub import_id: String,
    pub imported_at_unix: u64,
    /// Set when an earlier database was set aside as unreadable first.
    #[serde(default)]
    pub recovered_from_unreadable: bool,
    pub settings: bool,
    pub books: usize,
    pub positions: usize,
    pub known_paths: usize,
    pub bookmarks: usize,
    pub redirects: usize,
    /// Files that were skipped or repaired, by file name only.
    pub notes: Vec<String>,
}

pub(in crate::state) const IMPORT_RECORD_KEY: &str = "legacy_import";

fn create_database(layout: &Layout, recovered: bool) -> io::Result<()> {
    if layout.store_candidate().try_exists()? {
        match adopt_store_candidate(layout) {
            Ok(()) => return Ok(()),
            // The copy may be fine: leave everything for the next start.
            Err(error) if is_temporary(&error) => return Err(error),
            Err(_) => {
                let destination =
                    layout.sibling(&format!(".store-import.unreadable-{}", unix_seconds()));
                let _ = fs::rename(layout.store_candidate(), destination);
            }
        }
    }
    let legacy = if legacy::exists(&layout.legacy_state, &layout.legacy_books) {
        legacy::read_profile(&layout.legacy_state, &layout.legacy_books)?
    } else {
        LegacyProfile::default()
    };
    let staging = layout.sibling(&format!(".import-{}", std::process::id()));
    let result = build_from_legacy(&staging, &legacy, recovered)
        .and_then(|()| rename_into_place(&staging, &layout.database));
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}

/// Fill a new database at `staging` from `legacy` in one transaction, check
/// that every row arrived, and close it with everything on disk.
pub(in crate::state) fn build_from_legacy(
    staging: &Path,
    legacy: &LegacyProfile,
    recovered_from_unreadable: bool,
) -> io::Result<()> {
    let _ = fs::remove_file(staging);
    let mut conn = Connection::open_with_flags(
        staging,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql_error)?;
    // Nothing reads this file until it is renamed, so its rollback journal
    // can stay in memory; the commit itself is still flushed to disk.
    conn.execute_batch(
        "PRAGMA journal_mode = MEMORY;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(sql_error)?;
    schema::migrate(&mut conn)?;

    let state = legacy.state.clone().unwrap_or_default();
    let mut record = ImportRecord {
        source: if legacy.is_empty() {
            "empty"
        } else {
            "json-1.0"
        }
        .to_owned(),
        import_id: import_id(),
        imported_at_unix: unix_seconds(),
        recovered_from_unreadable,
        settings: legacy.state.is_some(),
        notes: legacy.notes.clone(),
        ..ImportRecord::default()
    };
    for book in legacy.records.values() {
        record.books += 1;
        record.positions += book.path_positions.len();
        record.known_paths += book.known_paths.len();
        record.bookmarks += book.page_bookmarks.len();
    }
    record.redirects = legacy.redirects.len();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    let document = serde_json::to_string(&state)?;
    records::write_app_state(&tx, &document).map_err(sql_error)?;
    for book in legacy.records.values() {
        records::write_record(&tx, book, None).map_err(sql_error)?;
    }
    for (old_book_id, new_book_id) in &legacy.redirects {
        records::write_redirect(&tx, old_book_id, new_book_id).map_err(sql_error)?;
    }
    verify_counts(&tx, &record, &document)?;
    records::write_meta(&tx, IMPORT_RECORD_KEY, &serde_json::to_string(&record)?)
        .map_err(sql_error)?;
    tx.commit().map_err(sql_error)?;
    // The header switch to WAL is the last write; closing the only connection
    // leaves a single, complete file to rename.
    conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
        row.get::<_, String>(0)
    })
    .map_err(sql_error)?;
    conn.close().map_err(|(_, error)| sql_error(error))?;
    Ok(())
}

fn verify_counts(conn: &Connection, expected: &ImportRecord, document: &str) -> io::Result<()> {
    let count = |sql: &str| -> io::Result<usize> {
        conn.query_row(sql, [], |row| row.get::<_, i64>(0))
            .map(|value| value as usize)
            .map_err(sql_error)
    };
    let actual = [
        count("SELECT COUNT(*) FROM books")?,
        count("SELECT COUNT(*) FROM book_positions")?,
        count("SELECT COUNT(*) FROM book_known_paths")?,
        count("SELECT COUNT(*) FROM page_bookmarks")?,
        count("SELECT COUNT(*) FROM book_redirects")?,
    ];
    let wanted = [
        expected.books,
        expected.positions,
        expected.known_paths,
        expected.bookmarks,
        expected.redirects,
    ];
    let stored_document = records::read_app_state(conn).map_err(sql_error)?;
    if actual != wanted || stored_document.as_deref() != Some(document) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("import check failed: stored {actual:?}, expected {wanted:?}"),
        ));
    }
    Ok(())
}

/// Use the database the Store edition copied from a ZIP or MSI profile. The
/// copy was taken without SQLite, so it is checked before it counts; its WAL
/// is folded in and the result renamed into place.
fn adopt_store_candidate(layout: &Layout) -> io::Result<()> {
    let candidate = layout.store_candidate();
    let staging = layout.sibling(&format!(".import-{}", std::process::id()));
    let _ = fs::remove_file(&staging);
    {
        let mut conn = Connection::open_with_flags(
            &candidate,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(sql_error)?;
        let check: String = conn
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(sql_error)?;
        if check != "ok" {
            return Err(super::damaged_database(check));
        }
        schema::migrate(&mut conn)?;
        let mut record: ImportRecord = records::read_meta(&conn, IMPORT_RECORD_KEY)
            .map_err(sql_error)?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        record.source = "store-copy".to_owned();
        record.import_id = import_id();
        record.imported_at_unix = unix_seconds();
        records::write_meta(&conn, IMPORT_RECORD_KEY, &serde_json::to_string(&record)?)
            .map_err(sql_error)?;
        // VACUUM INTO writes one consistent, self-contained file.
        conn.execute("VACUUM INTO ?1", [staging.to_string_lossy()])
            .map_err(sql_error)?;
        conn.close().map_err(|(_, error)| sql_error(error))?;
    }
    {
        let conn = Connection::open_with_flags(
            &staging,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(sql_error)?;
        configure(&conn, Duration::from_secs(1))?;
        conn.close().map_err(|(_, error)| sql_error(error))?;
    }
    rename_into_place(&staging, &layout.database)?;
    let _ = fs::remove_file(&candidate);
    let mut candidate_wal = candidate.as_os_str().to_os_string();
    candidate_wal.push("-wal");
    let _ = fs::remove_file(PathBuf::from(candidate_wal));
    Ok(())
}

/// A failure that says nothing about the data itself: a full disk, or a file
/// another program holds right now. The first start happens once, so setting
/// data aside for one of these would lose it for good.
pub(in crate::state) fn is_temporary(error: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_DISK_FULL
    matches!(error.raw_os_error(), Some(32 | 33 | 112))
        || matches!(
            error.kind(),
            io::ErrorKind::WouldBlock
                | io::ErrorKind::Interrupted
                | io::ErrorKind::TimedOut
                | io::ErrorKind::StorageFull
                | io::ErrorKind::PermissionDenied
                // SQLite's "unable to open" for a file that is there but held.
                | io::ErrorKind::NotFound
        )
}

/// Scanners briefly hold newly written files open, and a rename fails while
/// they do.
fn rename_into_place(staging: &Path, database: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        if database.try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the database appeared while it was being created",
            ));
        }
        match fs::rename(staging, database) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < 10 && error.kind() == io::ErrorKind::PermissionDenied => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt));
            }
            Err(error) => return Err(error),
        }
    }
}

fn import_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{nanos}-{}", std::process::id())
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

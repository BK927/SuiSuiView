//! The SQLite database behind `StateStore`.
//!
//! One file per profile (`suisuiview.db` in the profile's data folder) in WAL
//! mode, so another app instance can read while one writes. Every change is
//! one transaction that re-reads what it changes, the way the 1.0 JSON files
//! were re-read under their lock files. Each store uses its own connection,
//! taken on first use: `fork_for_background` and `clone` do no I/O, and a
//! background fork never shares a connection, or its lock, with the UI store.
//!
//! The 1.0 JSON files (`state.json`, `books\`) are read once, on the first
//! start of a build with this database, and are never changed (`startup`).

pub(super) mod legacy;
pub(super) mod records;
pub(super) mod schema;
pub(super) mod startup;

#[cfg(test)]
mod bench_tests;
#[cfg(test)]
mod tests;

use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) use startup::Layout;

/// How long the UI store waits for another instance's write before it
/// reports the data as busy. The 1.0 lock files waited 25 ms; SQLite's busy
/// handler retries at 1, 2 and 5 ms steps first, so this keeps the same order.
pub(super) const UI_BUSY_TIMEOUT: Duration = Duration::from_millis(50);
/// Background stores (loader threads, bookmark lists) can afford to wait.
pub(super) const BACKGROUND_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// Idle connections kept for the next background store. A book open forks a
/// few stores; opening and configuring a connection for each cost about a
/// millisecond, reusing one (with its statement cache) almost nothing.
const POOL_LIMIT: usize = 4;

/// Idle connections shared by a store and everything forked or cloned from
/// it. When the last of them is dropped the connections close, so SQLite
/// checkpoints and removes the WAL when the app exits.
#[derive(Default)]
struct Pool(Mutex<Vec<Connection>>);

/// A lazily opened connection. Cloning gives an unopened handle to the same
/// database, which takes its own connection on first use.
pub(super) struct Db {
    path: PathBuf,
    busy_timeout: Duration,
    conn: RefCell<Option<Connection>>,
    pool: Arc<Pool>,
}

impl Clone for Db {
    fn clone(&self) -> Self {
        self.fork(self.busy_timeout)
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let Some(conn) = self.conn.get_mut().take() else {
            return;
        };
        // A connection is only reused between transactions.
        if !conn.is_autocommit() {
            return;
        }
        let mut idle = self
            .pool
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if idle.len() < POOL_LIMIT {
            idle.push(conn);
        }
    }
}

impl std::fmt::Debug for Db {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Db")
            .field("path", &self.path)
            .field("open", &self.conn.borrow().is_some())
            .finish()
    }
}

impl Db {
    pub(super) fn lazy(path: PathBuf, busy_timeout: Duration) -> Self {
        Self {
            path,
            busy_timeout,
            conn: RefCell::new(None),
            pool: Arc::default(),
        }
    }

    pub(super) fn with_connection(path: PathBuf, busy_timeout: Duration, conn: Connection) -> Self {
        let _ = conn.busy_timeout(busy_timeout);
        Self {
            path,
            busy_timeout,
            conn: RefCell::new(Some(conn)),
            pool: Arc::default(),
        }
    }

    /// A handle for another thread: same database, its own connection.
    pub(super) fn fork(&self, busy_timeout: Duration) -> Self {
        Self {
            path: self.path.clone(),
            busy_timeout,
            conn: RefCell::new(None),
            pool: Arc::clone(&self.pool),
        }
    }

    fn connection(&self) -> io::Result<std::cell::RefMut<'_, Connection>> {
        let mut slot = self.conn.borrow_mut();
        if slot.is_none() {
            let idle = self
                .pool
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pop();
            *slot = Some(match idle {
                Some(conn) => {
                    conn.busy_timeout(self.busy_timeout).map_err(sql_error)?;
                    conn
                }
                None => open_existing(&self.path, self.busy_timeout)?,
            });
        }
        Ok(std::cell::RefMut::map(slot, |slot| {
            slot.as_mut().expect("connection opened above")
        }))
    }

    /// Run `read` in one read transaction, so every query in it sees the same
    /// snapshot even while another instance writes.
    pub(super) fn read<R>(
        &self,
        read: impl FnOnce(&Transaction<'_>) -> Result<R, TxError>,
    ) -> io::Result<R> {
        let mut conn = self.connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(sql_error)?;
        let value = read(&tx).map_err(TxError::into_io)?;
        tx.commit().map_err(sql_error)?;
        Ok(value)
    }

    /// Run `write` in one write transaction. The write lock is taken up front,
    /// so what `write` reads is still current when it commits; an error rolls
    /// everything back.
    pub(super) fn write<R>(
        &self,
        write: impl FnOnce(&Transaction<'_>) -> Result<R, TxError>,
    ) -> io::Result<R> {
        let mut conn = self.connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let value = write(&tx).map_err(TxError::into_io)?;
        tx.commit().map_err(sql_error)?;
        Ok(value)
    }
}

/// Why an existing database could not be opened. Only `Damaged` files are
/// moved aside: a busy, locked or newer database is left exactly as it is.
#[derive(Debug)]
pub(super) enum OpenFailure {
    Missing,
    Damaged(io::Error),
    Newer(io::Error),
    Other(io::Error),
}

impl From<OpenFailure> for io::Error {
    fn from(failure: OpenFailure) -> Self {
        match failure {
            OpenFailure::Missing => io::Error::new(
                io::ErrorKind::NotFound,
                "the saved data has not been created",
            ),
            OpenFailure::Damaged(error) | OpenFailure::Newer(error) | OpenFailure::Other(error) => {
                error
            }
        }
    }
}

/// Opens a database that must already exist. Creating one is `startup`'s job:
/// it alone imports the 1.0 files, so a plain open never creates an empty
/// database that would hide them.
pub(super) fn open_existing(
    path: &Path,
    busy_timeout: Duration,
) -> Result<Connection, OpenFailure> {
    if !path.try_exists().map_err(OpenFailure::Other)? {
        return Err(OpenFailure::Missing);
    }
    let classify = |error: rusqlite::Error| {
        let error = sql_error(error);
        if is_damaged_database(&error) {
            OpenFailure::Damaged(error)
        } else if error.kind() == io::ErrorKind::NotFound && !path.exists() {
            OpenFailure::Missing
        } else {
            OpenFailure::Other(error)
        }
    };
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(classify)?;
    configure(&conn, busy_timeout).map_err(|error| match error {
        error if is_damaged_database(&error) => OpenFailure::Damaged(error),
        error => OpenFailure::Other(error),
    })?;
    match schema::read_version(&conn).map_err(classify)? {
        // A newer build's database is used as it is when that build declared
        // it compatible; an older one is migrated by `startup`.
        Some((_, compatible_with)) if compatible_with <= schema::SCHEMA_VERSION => Ok(conn),
        Some((version, _)) => Err(OpenFailure::Newer(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the saved data uses schema {version}, which needs a newer SuiSuiView"),
        ))),
        // Every database this app makes is created with its schema before it
        // gets its name, so an empty one is not ours to use.
        None => Err(OpenFailure::Damaged(damaged_database("no schema"))),
    }
}

/// Per-connection settings. WAL lets readers run beside one writer, and full
/// synchronous commits keep the 1.0 files' durability: each of their writes
/// was flushed to disk before it counted as saved.
pub(super) fn configure(conn: &Connection, busy_timeout: Duration) -> io::Result<()> {
    conn.busy_timeout(busy_timeout).map_err(sql_error)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA journal_size_limit = 8388608;",
    )
    .map_err(sql_error)?;
    // Returns the mode in effect; a database another connection holds in a
    // different mode keeps it, which is correct, only less concurrent.
    let _mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(sql_error)?;
    Ok(())
}

/// An error inside a transaction closure: SQL, I/O or JSON.
#[derive(Debug)]
pub(super) enum TxError {
    Sql(rusqlite::Error),
    Io(io::Error),
}

impl TxError {
    pub(super) fn into_io(self) -> io::Error {
        match self {
            Self::Sql(error) => sql_error(error),
            Self::Io(error) => error,
        }
    }
}

impl From<rusqlite::Error> for TxError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl From<io::Error> for TxError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for TxError {
    fn from(error: serde_json::Error) -> Self {
        Self::Io(io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

/// Map SQLite failures onto the error kinds the app already explains: another
/// instance holding the data is `WouldBlock`, damaged data is `InvalidData`.
pub(super) fn sql_error(error: rusqlite::Error) -> io::Error {
    let code = match &error {
        rusqlite::Error::SqliteFailure(failure, _) => Some(failure.code),
        _ => None,
    };
    match code {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => io::Error::new(
            io::ErrorKind::WouldBlock,
            "saved data is busy in another app instance",
        ),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            damaged_database(error.to_string())
        }
        Some(ErrorCode::DiskFull) => disk_full_error(),
        Some(ErrorCode::CannotOpen) => io::Error::new(io::ErrorKind::NotFound, error),
        Some(ErrorCode::PermissionDenied | ErrorCode::ReadOnly) => {
            io::Error::new(io::ErrorKind::PermissionDenied, error)
        }
        // A stored value of the wrong type: that row is unreadable, as a
        // record file that did not parse was.
        None if records::is_row_decode_error(&error) => {
            io::Error::new(io::ErrorKind::InvalidData, error)
        }
        _ => io::Error::other(error),
    }
}

/// The database file itself is damaged (not a row in it, and not busy or
/// unreachable): the only failure that moves a database aside.
#[derive(Debug)]
struct DamagedDatabase(String);

impl std::fmt::Display for DamagedDatabase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the saved data is damaged: {}", self.0)
    }
}

impl std::error::Error for DamagedDatabase {}

pub(super) fn damaged_database(detail: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, DamagedDatabase(detail.into()))
}

pub(super) fn is_damaged_database(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<DamagedDatabase>())
}

/// The OS error for a full disk, so the app shows Windows' own message as it
/// did when a JSON write failed for the same reason.
fn disk_full_error() -> io::Error {
    #[cfg(windows)]
    {
        // ERROR_DISK_FULL
        io::Error::from_raw_os_error(112)
    }
    #[cfg(not(windows))]
    {
        io::Error::other("the disk is full")
    }
}

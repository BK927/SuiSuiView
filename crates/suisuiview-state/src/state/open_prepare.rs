//! Background book-record discovery and short UI-side open finalization.
//!
//! Discovery reads one database snapshot on a background store and returns a
//! revision-bound hint. The UI store later revalidates that hint inside a
//! write transaction before it can migrate an identity or resolve automatic
//! resume state.
//!
//! Adoption proof deliberately uses exact stored path text. Filesystem
//! canonicalization can change without a catalog write (for example when a
//! symlink is retargeted), so treating canonical aliases as proof would let an
//! otherwise current revision miss a newly ambiguous candidate.

use super::bookmarks::{page_bookmark_order, path_key};
use super::persistence::{apply_global_reading_position, merge_reading_record, newest_position};
use super::storage::{self, records, TxError};
use super::{
    BookRecord, BookRecordAdoption, FitMode, PageBookmark, PersistedState, ReadingDirection,
    StateStore,
};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// State finalized by the UI store after it revalidates a background adoption
/// hint inside a write transaction.
///
/// `reading_position` is derived only from the automatic `path_positions`
/// domain. Manual page bookmarks stay behind the normal `StateStore` APIs.
#[derive(Debug, Clone)]
pub struct PreparedBookState {
    pub adoption: BookRecordAdoption,
    pub reading_position: Option<super::ReadingPosition>,
    /// True when the finalized book record (freshly read in the transaction)
    /// carries at least one manual page bookmark, so open-time rebase/remap
    /// can skip a write transaction entirely for unbookmarked books.
    pub has_page_bookmarks: bool,
    /// The stored record could not be read, so nothing is known about where
    /// the reader was. The book still opens, but its automatic position must
    /// not be saved: it would replace the real one with this session's start.
    pub record_unavailable: bool,
}

impl PreparedBookState {
    /// Opening a book must not depend on the saved data being readable.
    pub fn unavailable() -> Self {
        Self {
            adoption: BookRecordAdoption::NotNeeded,
            reading_position: None,
            has_page_bookmarks: false,
            record_unavailable: true,
        }
    }
}

/// Best-effort read-only discovery produced away from the UI thread. The
/// catalog revision is rechecked before the UI store acts on the hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookRecordAdoptionHint {
    Candidate { book_id: String, revision: u64 },
    DestinationExact { revision: u64 },
    NotFound { revision: u64 },
    Ambiguous { revision: u64 },
    /// A candidate exists, but this open does not take its record over
    /// (`AppSettings::continue_replaced_archive`).
    Declined {
        revision: u64,
    },
}

impl BookRecordAdoptionHint {
    fn revision(&self) -> u64 {
        match self {
            Self::Candidate { revision, .. }
            | Self::DestinationExact { revision, .. }
            | Self::NotFound { revision }
            | Self::Ambiguous { revision }
            | Self::Declined { revision } => *revision,
        }
    }

    /// The same discovery without taking another book's record over.
    pub fn declined(self) -> Self {
        match self {
            Self::Candidate { revision, .. } => Self::Declined { revision },
            other => other,
        }
    }
}

#[derive(Debug)]
pub enum PrepareBookForOpenError {
    StaleHint,
    Io(io::Error),
}

impl std::fmt::Display for PrepareBookForOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleHint => formatter.write_str("book record discovery changed while opening"),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for PrepareBookForOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::StaleHint => None,
            Self::Io(error) => Some(error),
        }
    }
}

impl From<io::Error> for PrepareBookForOpenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl StateStore {
    /// Copy immutable app state and buffered automatic positions for a loader
    /// thread without carrying the UI store's parsed whole-library cache. The
    /// copy opens its own connection on first use, on whichever thread uses it.
    pub fn fork_for_background(&self) -> Self {
        let state = PersistedState {
            version: self.state.version,
            settings: self.state.settings.clone(),
            window: self.state.window.clone(),
            fast_start_failure: self.state.fast_start_failure.clone(),
        };
        Self {
            path: self.path.clone(),
            db: self.db.fork(storage::BACKGROUND_BUSY_TIMEOUT),
            state,
            pending_books: self.pending_books.clone(),
            state_dirty: self.state_dirty,
            books: Default::default(),
        }
    }

    /// Look for a possible adoption without taking the write lock or changing
    /// persistent state. Call this on `fork_for_background()`.
    pub fn discover_book_record_adoption(
        &self,
        book_id: &str,
        path: &Path,
    ) -> io::Result<BookRecordAdoptionHint> {
        let wanted = path_key(path);
        let pending = &self.pending_books;
        // One read transaction: the revision and every record read belong to
        // the same snapshot, whatever other instances write meanwhile.
        self.db.read(|tx| {
            let revision = records::catalog_revision(tx)?;
            discover_at_revision(tx, pending, book_id, &wanted, revision)
        })
    }

    /// Revalidate a background hint and resolve the latest automatic resume in
    /// a short write transaction on the UI store.
    pub fn prepare_book_for_open_from_hint(
        &mut self,
        book_id: &str,
        path: &Path,
        allow_identity_match: bool,
        hint: BookRecordAdoptionHint,
    ) -> Result<PreparedBookState, PrepareBookForOpenError> {
        self.prepare_book_for_open_from_hint_transaction(book_id, path, allow_identity_match, hint)
    }

    /// Move a single-path record onto `book_id` when the current filesystem
    /// location proves which record owns it.
    ///
    /// A book's identity is its content fingerprint, which survives moving and
    /// renaming — but not editing. Adding, removing, or re-saving a single image
    /// changes a folder's `book_id`, and the reading position and every bookmark
    /// become unreachable under an id nothing will ask for again. The app causes
    /// this itself: deleting one page from a folder book re-opens the same folder
    /// with a fresh fingerprint.
    pub fn adopt_record_for_path(
        &mut self,
        book_id: &str,
        path: &Path,
    ) -> io::Result<BookRecordAdoption> {
        // Synchronous wrapper for callers outside the loader. A stale catalog
        // simply retries discovery; loader integration can retry asynchronously.
        for _ in 0..3 {
            let background = self.fork_for_background();
            let hint = background.discover_book_record_adoption(book_id, path)?;
            match self.prepare_book_for_open_from_hint(book_id, path, false, hint) {
                Ok(prepared) => return Ok(prepared.adoption),
                Err(PrepareBookForOpenError::StaleHint) => continue,
                Err(PrepareBookForOpenError::Io(error)) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "book records kept changing during adoption",
        ))
    }

    pub(super) fn prepare_book_for_open_from_hint_transaction(
        &mut self,
        book_id: &str,
        path: &Path,
        allow_identity_match: bool,
        hint: BookRecordAdoptionHint,
    ) -> Result<PreparedBookState, PrepareBookForOpenError> {
        let wanted = path_key(path);
        let pending = &self.pending_books;
        let outcome = self.db.write(|tx| {
            let revision = records::catalog_revision(tx)?;
            if hint.revision() != revision {
                return Ok(None);
            }
            let mut pending_candidates = Vec::new();
            for record in pending.values() {
                if record.book_id == book_id
                    || !record_references_exact_path(record, &wanted)
                    || records::read_redirect(tx, &record.book_id)?.is_some()
                {
                    continue;
                }
                pending_candidates.push(record.book_id.as_str());
            }
            let pending_hint_matches = match &hint {
                BookRecordAdoptionHint::Candidate {
                    book_id: candidate, ..
                } => pending_candidates
                    .iter()
                    .all(|pending| *pending == candidate),
                BookRecordAdoptionHint::DestinationExact { .. } => true,
                BookRecordAdoptionHint::NotFound { .. } => pending_candidates.is_empty(),
                // An already-ambiguous hint cannot become unsafe through another
                // pending candidate because it never triggers a re-key. Neither
                // does a declined one.
                BookRecordAdoptionHint::Ambiguous { .. }
                | BookRecordAdoptionHint::Declined { .. } => true,
            };
            if !pending_hint_matches {
                return Ok(None);
            }
            // All hint kinds re-read the destination/candidate inside the
            // transaction. Revision equality protects the stored catalog; these
            // checks also cover the UI store's newer in-memory pending scope.
            let destination = active_record_with_pending(tx, pending, book_id)?;
            let hint_still_matches = match &hint {
                BookRecordAdoptionHint::Candidate {
                    book_id: candidate, ..
                } => {
                    let candidate_is_exact = active_record_with_pending(tx, pending, candidate)?
                        .is_some_and(|record| record_references_exact_path(&record, &wanted));
                    let destination_is_exact = destination
                        .as_ref()
                        .is_some_and(|record| record_references_exact_path(record, &wanted));
                    candidate_is_exact && !destination_is_exact
                }
                BookRecordAdoptionHint::DestinationExact { .. } => destination
                    .as_ref()
                    .is_some_and(|record| record_references_exact_path(record, &wanted)),
                BookRecordAdoptionHint::NotFound { .. } => destination
                    .as_ref()
                    .is_none_or(|record| !record_references_exact_path(record, &wanted)),
                BookRecordAdoptionHint::Ambiguous { .. }
                | BookRecordAdoptionHint::Declined { .. } => true,
            };
            if !hint_still_matches {
                return Ok(None);
            }
            let (adoption, retired) = match &hint {
                BookRecordAdoptionHint::Candidate {
                    book_id: candidate, ..
                } => {
                    let adoption = rekey_book_record_for_path_locked(
                        tx, pending, candidate, book_id, &wanted,
                    )?;
                    let retired =
                        (adoption == BookRecordAdoption::Adopted).then(|| candidate.clone());
                    (adoption, retired)
                }
                BookRecordAdoptionHint::DestinationExact { .. }
                | BookRecordAdoptionHint::NotFound { .. }
                | BookRecordAdoptionHint::Declined { .. } => (BookRecordAdoption::NotNeeded, None),
                BookRecordAdoptionHint::Ambiguous { .. } => (BookRecordAdoption::Ambiguous, None),
            };
            // A redirect makes late writers for a retired identity drop their
            // update. Here that content itself is open, found at another path
            // (a backup copy, or an archive moved before its old path was
            // reused), so the identity is live again. Left in place, the
            // redirect would silently drop every position and refuse every
            // bookmark of this book for good.
            if retired.is_none() && records::read_redirect(tx, book_id)?.is_some() {
                records::remove_redirect(tx, book_id)?;
                records::bump_catalog_revision(tx)?;
            }
            // After a re-key both identities' buffered positions are part of the
            // committed destination; merging them again would be redundant.
            let record = if retired.is_some() {
                records::read_record(tx, book_id)?
            } else {
                active_record_with_pending(tx, pending, book_id)?
            };
            Ok(Some((adoption, retired, record)))
        })?;
        let Some((adoption, retired, record)) = outcome else {
            return Err(PrepareBookForOpenError::StaleHint);
        };

        if let Some(retired) = retired.as_deref() {
            // The re-key folded both identities' buffered positions into the
            // committed destination.
            self.books.borrow_mut().records.remove(retired);
            self.pending_books.remove(retired);
            self.pending_books.remove(book_id);
        }
        let has_page_bookmarks = record
            .as_ref()
            .is_some_and(|record| !record.page_bookmarks.is_empty());
        let reading_position = record.as_ref().and_then(|record| {
            if allow_identity_match {
                record
                    .path_positions
                    .values()
                    .max_by_key(|position| position.updated_at)
                    .cloned()
            } else {
                record.path_positions.get(&wanted).cloned()
            }
        });
        let mut books = self.books.borrow_mut();
        match record.as_ref() {
            Some(record) => {
                books.records.insert(book_id.to_owned(), record.clone());
            }
            None => {
                books.records.remove(book_id);
            }
        }
        drop(books);
        if self.pending_books.contains_key(book_id) {
            // `read_book_record` intentionally prefers pending automatic state.
            // Refresh that snapshot with the latest manual/probe domains too,
            // otherwise it would hide the fresh transaction cache until flush.
            if let Some(record) = record.as_ref() {
                self.pending_books
                    .insert(book_id.to_owned(), record.clone());
            }
        }

        Ok(PreparedBookState {
            adoption,
            reading_position,
            has_page_bookmarks,
            record_unavailable: false,
        })
    }
}

fn discover_at_revision(
    conn: &Connection,
    pending: &BTreeMap<String, BookRecord>,
    book_id: &str,
    wanted: &str,
    revision: u64,
) -> Result<BookRecordAdoptionHint, TxError> {
    let destination = active_record_with_pending(conn, pending, book_id)?;
    let destination_has_exact_path = destination
        .as_ref()
        .is_some_and(|record| record_references_exact_path(record, wanted));
    if destination_has_exact_path {
        return Ok(BookRecordAdoptionHint::DestinationExact { revision });
    }

    let mut candidate_ids = records::books_referencing_path(conn, wanted)?;
    for pending in pending.values() {
        if pending.book_id != book_id
            && record_references_exact_path(pending, wanted)
            && !candidate_ids.iter().any(|id| id == &pending.book_id)
        {
            candidate_ids.push(pending.book_id.clone());
        }
    }
    candidate_ids.retain(|id| id != book_id);
    candidate_ids.sort_unstable();
    candidate_ids.dedup();

    let mut exact = Vec::new();
    for candidate_id in candidate_ids {
        // A candidate whose stored row cannot be decoded is skipped, as 1.0
        // skipped a record file it could not parse: it is never re-keyed,
        // merged or rewritten. Database failures still propagate.
        let candidate = match active_record_with_pending(conn, pending, &candidate_id) {
            Err(TxError::Sql(error)) if records::is_row_decode_error(&error) => None,
            other => other?,
        };
        if let Some(record) = candidate {
            if record_references_exact_path(&record, wanted) {
                exact.push(record.book_id);
                if exact.len() > 1 {
                    break;
                }
            }
        }
    }
    Ok(match exact.as_slice() {
        [] => BookRecordAdoptionHint::NotFound { revision },
        [candidate] => BookRecordAdoptionHint::Candidate {
            book_id: candidate.clone(),
            revision,
        },
        _ => BookRecordAdoptionHint::Ambiguous { revision },
    })
}

fn active_record_with_pending(
    conn: &Connection,
    pending: &BTreeMap<String, BookRecord>,
    book_id: &str,
) -> Result<Option<BookRecord>, TxError> {
    if records::read_redirect(conn, book_id)?.is_some() {
        return Ok(None);
    }
    let latest = records::read_record(conn, book_id)?;
    Ok(match pending.get(book_id) {
        Some(pending) => Some(merge_reading_record(latest, pending)),
        None => latest,
    })
}

/// Re-key a path-proven, single-scope record in the caller's transaction.
/// Automatic resume and manual bookmarks are copied through separate helpers
/// so neither domain can overwrite the other. The whole move — destination
/// written, old identity redirected, old record removed — commits or rolls
/// back as one.
fn rekey_book_record_for_path_locked(
    tx: &rusqlite::Transaction<'_>,
    pending: &BTreeMap<String, BookRecord>,
    old_book_id: &str,
    new_book_id: &str,
    expected_path: &str,
) -> Result<BookRecordAdoption, TxError> {
    if old_book_id == new_book_id {
        return Ok(BookRecordAdoption::NotNeeded);
    }
    if records::read_redirect(tx, old_book_id)?.is_some() {
        return Ok(BookRecordAdoption::NotNeeded);
    }
    let source_before = records::read_record(tx, old_book_id)?;
    let mut source = source_before.clone();
    if let Some(pending) = pending.get(old_book_id) {
        source = Some(merge_reading_record(source, pending));
    }
    let Some(source) = source else {
        return Ok(BookRecordAdoption::NotNeeded);
    };
    if !record_references_exact_path(&source, expected_path) {
        return Ok(BookRecordAdoption::NotNeeded);
    }
    // A single content identity can have several copies. Moving the entire
    // record after proving only one path would steal the other copies'
    // automatic positions and manual bookmarks, so fail closed here.
    if record_has_other_path_scope(&source, expected_path) {
        return Ok(BookRecordAdoption::Conflict);
    }

    let destination_before = records::read_record(tx, new_book_id)?;
    let mut destination = destination_before.clone();
    if let Some(pending) = pending.get(new_book_id) {
        destination = Some(merge_reading_record(destination, pending));
    }
    let destination_had_scope = destination
        .as_ref()
        .is_some_and(|record| record_references_exact_path(record, expected_path));
    if destination_had_scope
        && !manual_scope_already_present(
            destination.as_ref().expect("scope requires a record"),
            &source,
            expected_path,
        )
    {
        return Ok(BookRecordAdoption::Conflict);
    }

    let mut destination = destination.unwrap_or_else(|| {
        let mut record = source.clone();
        record.book_id = new_book_id.to_owned();
        record.known_paths.clear();
        record.path_positions.clear();
        record.page_bookmarks.clear();
        record.upscale_probe = None;
        reset_global_reading_position(&mut record);
        record
    });
    migrate_automatic_scope(
        &source,
        &mut destination,
        expected_path,
        destination_had_scope,
    );
    if !destination_had_scope {
        migrate_manual_scope(&source, &mut destination, expected_path);
    }
    destination.updated_at = destination.updated_at.max(source.updated_at);

    records::write_record(tx, &destination, destination_before.as_ref())?;
    // Returning to an identity that was retired earlier reactivates it.
    records::remove_redirect(tx, new_book_id)?;
    // A process that opened the old identity before this transaction can
    // still hold a deferred automatic position or accept a manual bookmark.
    // The redirect makes those stale writers drop their update instead of
    // recreating the old record.
    records::write_redirect(tx, old_book_id, new_book_id)?;
    records::delete_record(tx, old_book_id)?;
    records::bump_catalog_revision(tx)?;
    Ok(BookRecordAdoption::Adopted)
}

fn record_references_exact_path(record: &BookRecord, expected_path: &str) -> bool {
    record.known_paths.iter().any(|path| path == expected_path)
        || record.path_positions.contains_key(expected_path)
        || record
            .page_bookmarks
            .iter()
            .any(|bookmark| bookmark.source_path == expected_path)
}

/// Raw stored paths that can make a record enter or leave adoption candidate
/// discovery. Page numbers, bookmark labels, probe data, and other metadata do
/// not affect this fingerprint, so ordinary page-turn saves avoid revision I/O.
fn record_path_scope_fingerprint(record: &BookRecord) -> Vec<&str> {
    let mut paths = record
        .known_paths
        .iter()
        .map(String::as_str)
        .chain(record.path_positions.keys().map(String::as_str))
        .chain(
            record
                .page_bookmarks
                .iter()
                .map(|bookmark| bookmark.source_path.as_str())
                .filter(|path| !path.is_empty()),
        )
        .collect::<Vec<_>>();
    paths.sort_unstable();
    paths.dedup();
    paths
}

pub(super) fn book_record_path_scope_changed(
    before: Option<&BookRecord>,
    after: Option<&BookRecord>,
) -> bool {
    let before = before
        .map(record_path_scope_fingerprint)
        .unwrap_or_default();
    let after = after.map(record_path_scope_fingerprint).unwrap_or_default();
    before != after
}

fn record_has_other_path_scope(record: &BookRecord, expected_path: &str) -> bool {
    record.known_paths.iter().any(|path| path != expected_path)
        || record
            .path_positions
            .keys()
            .any(|path| path != expected_path)
        || record.page_bookmarks.iter().any(|bookmark| {
            bookmark.source_path.is_empty() || bookmark.source_path != expected_path
        })
}

fn migrate_automatic_scope(
    source: &BookRecord,
    destination: &mut BookRecord,
    expected_path: &str,
    destination_had_scope: bool,
) {
    let source_position = source
        .path_positions
        .iter()
        .filter(|(path, _)| *path == expected_path)
        .map(|(_, position)| position)
        .max_by_key(|position| position.updated_at)
        .cloned();
    let destination_position = destination
        .path_positions
        .iter()
        .filter(|(path, _)| *path == expected_path)
        .map(|(_, position)| position)
        .max_by_key(|position| position.updated_at)
        .cloned();
    let selected = match (source_position, destination_position) {
        (Some(source), Some(destination)) if destination.updated_at > source.updated_at => {
            Some(destination)
        }
        (Some(source), _) => Some(source),
        (None, destination) => destination,
    };

    destination
        .path_positions
        .retain(|path, _| path != expected_path);
    if let Some(position) = selected {
        destination
            .path_positions
            .insert(expected_path.to_owned(), position);
    }

    let source_was_recent = source.known_paths.iter().any(|path| path == expected_path);
    if source_was_recent && !destination_had_scope {
        destination.known_paths.push(expected_path.to_owned());
        if destination.known_paths.len() > 8 {
            let extra = destination.known_paths.len() - 8;
            destination.known_paths.drain(0..extra);
        }
    }
    if let Some(position) = newest_position(destination) {
        apply_global_reading_position(destination, &position);
    }
}

fn reset_global_reading_position(record: &mut BookRecord) {
    record.last_page = 0;
    record.last_page_name = None;
    record.reading_direction = ReadingDirection::default();
    record.fit_mode = FitMode::default();
    record.manual_zoom = None;
    record.view_mode = None;
    record.strip_offset_frac = None;
    record.smart_spread_phase = 0;
}

fn migrate_manual_scope(source: &BookRecord, destination: &mut BookRecord, expected_path: &str) {
    destination
        .page_bookmarks
        .extend(source.page_bookmarks.iter().filter(|&bookmark| bookmark.source_path == expected_path).map(|bookmark| {
                let mut bookmark = bookmark.clone();
                bookmark.source_path = expected_path.to_owned();
                bookmark
            }));
    destination.page_bookmarks.sort_by(page_bookmark_order);
}

fn manual_scope_already_present(
    destination: &BookRecord,
    source: &BookRecord,
    expected_path: &str,
) -> bool {
    source
        .page_bookmarks
        .iter()
        .filter(|bookmark| bookmark.source_path == expected_path)
        .all(|source_bookmark| {
            destination
                .page_bookmarks
                .iter()
                .any(|destination_bookmark| {
                    destination_bookmark.source_path == expected_path
                        && same_manual_bookmark_except_path(destination_bookmark, source_bookmark)
                })
        })
}

fn same_manual_bookmark_except_path(left: &PageBookmark, right: &PageBookmark) -> bool {
    left.page == right.page
        && left.title == right.title
        && left.page_name == right.page_name
        && left.pinned == right.pinned
        && left.created_at == right.created_at
        && left.updated_at == right.updated_at
}

#[cfg(test)]
mod tests;

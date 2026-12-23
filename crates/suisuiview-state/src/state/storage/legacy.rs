//! Reading a 1.0 profile (`state.json` and `books\`) for the one-time import.
//!
//! The rules are the ones the 1.0 build applied when it read the same files,
//! so the import sees exactly what that build would have shown:
//!
//! - `state.json` goes through the tolerant reader; a file that is not JSON at
//!   all is skipped (1.0 renamed it aside; the import leaves it in place).
//! - A book is `books\<id>.json` whose `book_id` matches its file name. A
//!   file that does not parse, or names another book, is skipped: 1.0 never
//!   showed it either.
//! - A `<id>.redirect` file retires that identity; an interrupted re-key
//!   (`.identity-migration.json`) is completed the way 1.0 recovery would.
//!
//! Nothing here writes, renames or deletes a file. Skipped files are listed
//! by file name only (book ids are content hashes, never titles or paths).

use crate::state::tolerant::parse_persisted_state;
use crate::state::{BookRecord, PersistedState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Default)]
pub(in crate::state) struct LegacyProfile {
    /// `None` when there is no `state.json` or it could not be read at all.
    pub state: Option<PersistedState>,
    /// Active records by book id.
    pub records: BTreeMap<String, BookRecord>,
    /// Retired identity -> replacement.
    pub redirects: BTreeMap<String, String>,
    pub notes: Vec<String>,
}

impl LegacyProfile {
    pub fn is_empty(&self) -> bool {
        self.state.is_none() && self.records.is_empty() && self.redirects.is_empty()
    }
}

/// Whether `state_path` or `books_dir` holds anything a 1.0 build wrote.
pub(in crate::state) fn exists(state_path: &Path, books_dir: &Path) -> bool {
    state_path.is_file()
        || fs::read_dir(books_dir).is_ok_and(|mut entries| entries.next().is_some())
}

#[derive(Debug, Serialize, Deserialize)]
struct MigrationJournal {
    old_book_id: String,
    new_book_id: String,
    destination: BookRecord,
}

/// The file stem `books\` uses for `book_id`: every character other than
/// ASCII letters, digits, `-` and `_` becomes `_`.
pub(in crate::state) fn book_file_stem(book_id: &str) -> String {
    book_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// ERROR_SHARING_VIOLATION or ERROR_LOCK_VIOLATION.
fn is_held_elsewhere(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

/// Read a file, waiting a moment for a scanner or sync client to let go of it.
fn read_text(path: &Path) -> io::Result<String> {
    for _ in 0..10 {
        match fs::read_to_string(path) {
            Err(error) if is_held_elsewhere(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => return other,
        }
    }
    fs::read_to_string(path)
}

pub(in crate::state) fn read_profile(
    state_path: &Path,
    books_dir: &Path,
) -> io::Result<LegacyProfile> {
    let mut profile = LegacyProfile::default();
    let unreadable_state = format!(
        "{}: not readable, settings start from defaults",
        file_name(state_path)
    );
    match read_text(state_path) {
        Ok(text) => match parse_persisted_state(&text) {
            Ok(state) => profile.state = Some(state),
            Err(_) => profile.notes.push(unreadable_state),
        },
        // Not UTF-8: as unreadable as text that does not parse. Failing here
        // would fail on every start, and no database would ever exist.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            profile.notes.push(unreadable_state);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let entries = match fs::read_dir(books_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(profile),
        Err(error) => return Err(error),
    };
    let mut record_files = Vec::new();
    let mut redirect_stems = BTreeSet::new();
    let mut journal = None;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".identity-migration.json" {
            journal = Some(path);
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("json") => record_files.push(path),
            Some("redirect") => {
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    redirect_stems.insert(stem.to_owned());
                }
            }
            _ => {}
        }
    }

    let mut stems = BTreeMap::new();
    for path in record_files {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = match read_text(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // Another program holds the file. The import runs only once, so
            // leave it for the next start rather than drop this book.
            Err(error) if is_held_elsewhere(&error) => return Err(error),
            Err(_) => {
                profile.notes.push(format!(
                    "books/{}: could not be read, skipped",
                    file_name(&path)
                ));
                continue;
            }
        };
        let record = match serde_json::from_str::<BookRecord>(&text) {
            Ok(record) => record,
            Err(_) => {
                profile.notes.push(format!(
                    "books/{}: not a readable book record, skipped",
                    file_name(&path)
                ));
                continue;
            }
        };
        if book_file_stem(&record.book_id) != stem {
            profile.notes.push(format!(
                "books/{}: names a different book than its file name, skipped",
                file_name(&path)
            ));
            continue;
        }
        stems.insert(stem, record.book_id.clone());
        profile.records.insert(record.book_id.clone(), record);
    }

    // A redirect file is named after the retired id's stem and holds the new
    // id. A stem without a parsed record still retires whatever id maps to it.
    for stem in redirect_stems {
        let path = books_dir.join(format!("{stem}.redirect"));
        let target = match fs::read_to_string(&path) {
            Ok(target) if !target.trim().is_empty() => target,
            Ok(_) | Err(_) => {
                profile.notes.push(format!(
                    "books/{stem}.redirect: empty or unreadable, ignored"
                ));
                continue;
            }
        };
        match stems.get(&stem).cloned() {
            Some(old_book_id) => {
                profile.records.remove(&old_book_id);
                profile.redirects.insert(old_book_id, target);
            }
            // The usual case: a finished re-key deleted the old record file.
            None => match book_id_from_stem(&stem) {
                Some(old_book_id) => {
                    profile.redirects.insert(old_book_id, target);
                }
                None => profile.notes.push(format!(
                    "books/{stem}.redirect: names no book id this build makes, ignored"
                )),
            },
        }
    }

    if let Some(path) = journal {
        apply_migration_journal(&path, &mut profile);
    }
    Ok(profile)
}

/// 1.0 completed an interrupted re-key from its journal before the next
/// write: the destination record as journaled, the old identity retired.
fn apply_migration_journal(path: &Path, profile: &mut LegacyProfile) {
    let journal = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<MigrationJournal>(&text).ok());
    match journal {
        Some(journal) if journal.destination.book_id == journal.new_book_id => {
            profile.records.remove(&journal.old_book_id);
            profile.redirects.remove(&journal.new_book_id);
            profile
                .redirects
                .insert(journal.old_book_id.clone(), journal.new_book_id.clone());
            profile
                .records
                .insert(journal.new_book_id.clone(), journal.destination);
            profile
                .notes
                .push("books/.identity-migration.json: interrupted re-key completed".to_owned());
        }
        _ => profile
            .notes
            .push("books/.identity-migration.json: unreadable, ignored".to_owned()),
    }
}

/// The id behind a record file stem. Every id the app makes is
/// `<kind>:<lowercase hex>` with a kind of letters, digits and `-`, so the
/// first `_` is the `:`; other stems cannot be reversed.
fn book_id_from_stem(stem: &str) -> Option<String> {
    let (kind, hash) = stem.split_once('_')?;
    let kind_ok = !kind.is_empty()
        && kind.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        });
    let hash_ok = !hash.is_empty()
        && hash
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character));
    (kind_ok && hash_ok).then(|| format!("{kind}:{hash}"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

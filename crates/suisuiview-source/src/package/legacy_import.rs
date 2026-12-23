//! The Store edition's first start on a PC that already has a ZIP or MSI
//! profile copies that profile once into the package's own data folder.
//!
//! The source is only read, so the free edition keeps working unchanged and a
//! failed import loses nothing. After the copy the two profiles are separate;
//! nothing is synchronized. The copy is staged next to the target and renamed
//! into place, so an interrupted import never leaves a half-filled profile,
//! and the next start tries again if the target folder is still absent or empty.
//! Thumbnails and diagnostics are not copied.
//!
//! A state database is copied byte for byte under a candidate name
//! (`suisuiview.db.store-import`, with its `-wal`): SQLite is never run on the
//! redirected AppData path, and a copy taken while the other edition was
//! writing can be torn. The state layer checks the candidate before it becomes
//! the profile's database, and imports the JSON files instead if it fails.

use crate::profile::STATE_DATABASE_FILE;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

const STAGING_PREFIX: &str = "data.import-";
const PLUGINS_DIR: &str = "plugins";
/// Scanners briefly hold newly written files open, and renaming a folder
/// fails while any file in it is open.
const RENAME_ATTEMPTS: u32 = 10;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
enum ImportOutcome {
    /// The Store profile already exists; nothing was copied.
    AlreadyPresent,
    /// There is no earlier profile to copy.
    NothingToImport,
    Imported,
}

/// Copy `source` into a missing or empty `target` the way the Store edition's
/// first start does. `true` when it copied; `false` when `target` already
/// holds a profile or `source` has none.
pub fn import_profile_into(source: &Path, target: &Path) -> io::Result<bool> {
    import_profile(source, target).map(|outcome| outcome == ImportOutcome::Imported)
}

/// Runs before the first state load: only inside the package, and never with
/// an isolated profile. After an error the caller must not create anything in
/// the data folder: the next start copies again only while it is empty.
pub fn import_unpackaged_profile() -> io::Result<()> {
    if !matches!(crate::profile::override_directory(), Ok(None)) {
        return Ok(());
    }
    let (Some(store), Some(unpackaged)) = (super::store_dirs(), crate::profile::unpackaged_dirs())
    else {
        return Ok(());
    };
    import_profile(&unpackaged.data, &store.data).map(|_| ())
}

fn is_nonempty_target(target: &Path) -> io::Result<bool> {
    if !target.try_exists()? {
        return Ok(false);
    }
    if !target.is_dir() {
        return Ok(true);
    }
    Ok(fs::read_dir(target)?.next().is_some())
}

fn import_profile(source: &Path, target: &Path) -> io::Result<ImportOutcome> {
    if is_nonempty_target(target)? {
        remove_stale_staging(target);
        return Ok(ImportOutcome::AlreadyPresent);
    }
    if !source.is_dir() || fs::read_dir(source)?.next().is_none() {
        return Ok(ImportOutcome::NothingToImport);
    }
    // Remove an empty placeholder directory left by a failed or interrupted start
    // so the staged rename can claim the target path cleanly.
    if target.try_exists()? {
        let _ = fs::remove_dir(target);
    }
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("the Store data folder has no parent"))?;
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!("{STAGING_PREFIX}{}", std::process::id()));
    // Only a crashed earlier process with the same id can have left this.
    let _ = fs::remove_dir_all(&staging);
    match copy_tree(source, &staging, true).and_then(|()| rename_into_place(&staging, target)) {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            // A concurrent first start may have finished, and cleared this
            // staging copy, in the meantime.
            if is_nonempty_target(target)? {
                Ok(ImportOutcome::AlreadyPresent)
            } else {
                Err(error)
            }
        }
    }
}

/// Copies directories and regular files. Links are skipped: the import copies
/// the profile, not what it points to.
fn copy_tree(source: &Path, destination: &Path, top_level: bool) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let name = entry.file_name();
        if is_transient(&name) || (top_level && is_transient_database_file(&name)) {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let destination = destination.join(if top_level {
            database_candidate_name(&name)
        } else {
            name
        });
        if file_type.is_dir() && top_level && entry.file_name() == PLUGINS_DIR {
            copy_plugins(&entry.path(), &destination)?;
        } else if file_type.is_dir() {
            match copy_tree(&entry.path(), &destination, false) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let _ = fs::remove_dir_all(&destination);
                }
                Err(error) => return Err(error),
            }
        } else if file_type.is_file() {
            match fs::copy(entry.path(), &destination) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let _ = fs::remove_file(&destination);
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Plugins can be installed again; books, bookmarks and settings cannot. One
/// that cannot be copied whole (a file held open, say) is left out instead of
/// keeping the rest of the profile from being imported.
fn copy_plugins(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)?.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            continue;
        }
        let destination = destination.join(entry.file_name());
        if copy_tree(&entry.path(), &destination, false).is_err() {
            let _ = fs::remove_dir_all(&destination);
            eprintln!("SuiSuiView could not copy a plugin into the Store edition");
        }
    }
    Ok(())
}

/// Unfinished atomic writes and write locks belong to a running ZIP or MSI
/// process.
fn is_transient(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.ends_with(".tmp") || name.ends_with(".write.lock")
}

/// SQLite's shared-memory index and rollback journal are rebuilt from the
/// database, and a half-built database belongs to a starting ZIP or MSI
/// process.
fn is_transient_database_file(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let Some(rest) = name.strip_prefix(STATE_DATABASE_FILE) else {
        return false;
    };
    matches!(rest, "-shm" | "-journal") || rest.starts_with(".import-")
}

/// The copied database and its WAL keep their pairing under the candidate
/// name, which the state layer checks before using.
fn database_candidate_name(name: &OsStr) -> OsString {
    match name.to_string_lossy().strip_prefix(STATE_DATABASE_FILE) {
        Some("") => format!("{STATE_DATABASE_FILE}.store-import").into(),
        Some("-wal") => format!("{STATE_DATABASE_FILE}.store-import-wal").into(),
        _ => name.to_os_string(),
    }
}

fn rename_into_place(staging: &Path, target: &Path) -> io::Result<ImportOutcome> {
    let mut attempt = 1;
    loop {
        let error = match fs::rename(staging, target) {
            Ok(()) => return Ok(ImportOutcome::Imported),
            Err(error) => error,
        };
        if target.try_exists()? {
            // A concurrent first start won; its copy is as good as this one.
            let _ = fs::remove_dir_all(staging);
            return Ok(ImportOutcome::AlreadyPresent);
        }
        if attempt >= RENAME_ATTEMPTS {
            return Err(error);
        }
        attempt += 1;
        std::thread::sleep(RENAME_RETRY_DELAY);
    }
}

/// Once the profile exists, any staging folder belongs to a crashed import or
/// to a concurrent one that is bound to lose the rename.
fn remove_stale_staging(target: &Path) {
    let Some(entries) = target.parent().and_then(|parent| fs::read_dir(parent).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        let is_staging = entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGING_PREFIX);
        if is_staging && entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{import_profile, rename_into_place, ImportOutcome, STAGING_PREFIX};
    use std::fs;
    use std::path::{Path, PathBuf};

    /// A new directory this test owns; `create_dir` fails rather than reuse one.
    fn test_root(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "suisuiview-legacy-import-{name}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    fn remove_test_root(root: &Path) {
        assert!(root.starts_with(std::env::temp_dir()));
        fs::remove_dir_all(root).unwrap();
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn file_names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn copies_the_profile_and_leaves_the_source_unchanged() {
        let root = test_root("copy");
        let source = root.join("Roaming").join("data");
        write(&source.join("state.json"), "{\"settings\":{}}");
        write(&source.join("state.json.write.lock"), "");
        write(&source.join("state.json.123.tmp"), "half");
        write(
            &source.join("books").join("book-a.json"),
            "{\"book\":\"a\"}",
        );
        write(&source.join("books").join(".write.lock"), "");
        write(
            &source.join("plugins").join("rar").join("plugin.json"),
            "{\"id\":\"rar\"}",
        );
        let target = root.join("LocalState").join("data");

        assert_eq!(
            import_profile(&source, &target).unwrap(),
            ImportOutcome::Imported
        );

        assert_eq!(file_names(&target), ["books", "plugins", "state.json"]);
        assert_eq!(file_names(&target.join("books")), ["book-a.json"]);
        assert_eq!(
            fs::read_to_string(target.join("plugins").join("rar").join("plugin.json")).unwrap(),
            "{\"id\":\"rar\"}"
        );
        assert_eq!(
            file_names(&source),
            [
                "books",
                "plugins",
                "state.json",
                "state.json.123.tmp",
                "state.json.write.lock"
            ]
        );
        assert_eq!(
            fs::read_to_string(source.join("state.json")).unwrap(),
            "{\"settings\":{}}"
        );
        assert_eq!(file_names(&root.join("LocalState")), ["data"]);
        remove_test_root(&root);
    }

    #[test]
    fn an_existing_store_profile_is_kept_and_stale_staging_is_removed() {
        let root = test_root("existing");
        let source = root.join("Roaming").join("data");
        write(&source.join("state.json"), "old");
        let target = root.join("LocalState").join("data");
        write(&target.join("state.json"), "store");
        let stale = root.join("LocalState").join(format!("{STAGING_PREFIX}42"));
        write(&stale.join("state.json"), "partial");

        assert_eq!(
            import_profile(&source, &target).unwrap(),
            ImportOutcome::AlreadyPresent
        );

        assert_eq!(
            fs::read_to_string(target.join("state.json")).unwrap(),
            "store"
        );
        assert_eq!(file_names(&root.join("LocalState")), ["data"]);
        remove_test_root(&root);
    }

    #[test]
    fn a_missing_or_empty_source_creates_nothing() {
        let root = test_root("missing");
        let target = root.join("LocalState").join("data");

        let missing = root.join("Roaming").join("data");
        assert_eq!(
            import_profile(&missing, &target).unwrap(),
            ImportOutcome::NothingToImport
        );
        fs::create_dir_all(&missing).unwrap();
        assert_eq!(
            import_profile(&missing, &target).unwrap(),
            ImportOutcome::NothingToImport
        );

        assert!(!root.join("LocalState").exists());
        remove_test_root(&root);
    }

    #[test]
    fn losing_the_rename_to_a_concurrent_import_keeps_the_winner() {
        let root = test_root("race");
        let staging = root.join(format!("{STAGING_PREFIX}7"));
        write(&staging.join("state.json"), "loser");
        let target = root.join("data");
        write(&target.join("state.json"), "winner");

        assert_eq!(
            rename_into_place(&staging, &target).unwrap(),
            ImportOutcome::AlreadyPresent
        );

        assert_eq!(
            fs::read_to_string(target.join("state.json")).unwrap(),
            "winner"
        );
        assert!(!staging.exists());
        remove_test_root(&root);
    }

    #[test]
    fn an_empty_target_directory_does_not_block_import() {
        let root = test_root("empty-target");
        let source = root.join("Roaming").join("data");
        write(&source.join("state.json"), "{\"settings\":{}}");
        let target = root.join("LocalState").join("data");
        fs::create_dir_all(&target).unwrap();

        assert_eq!(
            import_profile(&source, &target).unwrap(),
            ImportOutcome::Imported
        );
        assert_eq!(
            fs::read_to_string(target.join("state.json")).unwrap(),
            "{\"settings\":{}}"
        );
        remove_test_root(&root);
    }

    #[test]
    fn a_state_database_is_copied_as_a_candidate_without_its_transient_files() {
        let root = test_root("database");
        let source = root.join("Roaming").join("data");
        write(&source.join("suisuiview.db"), "database");
        write(&source.join("suisuiview.db-wal"), "wal");
        write(&source.join("suisuiview.db-shm"), "shm");
        write(&source.join("suisuiview.db-journal"), "journal");
        write(&source.join("suisuiview.db.write.lock"), "");
        write(&source.join("suisuiview.db.import-12"), "half");
        write(&source.join("state.json"), "{\"settings\":{}}");
        write(
            &source.join("plugins").join("x").join("suisuiview.db"),
            "plugin's own",
        );
        let target = root.join("LocalState").join("data");

        assert_eq!(
            import_profile(&source, &target).unwrap(),
            ImportOutcome::Imported
        );

        assert_eq!(
            file_names(&target),
            [
                "plugins",
                "state.json",
                "suisuiview.db.store-import",
                "suisuiview.db.store-import-wal"
            ]
        );
        assert_eq!(
            fs::read_to_string(target.join("suisuiview.db.store-import")).unwrap(),
            "database"
        );
        assert_eq!(
            fs::read_to_string(target.join("plugins").join("x").join("suisuiview.db")).unwrap(),
            "plugin's own"
        );
        assert_eq!(
            fs::read_to_string(source.join("suisuiview.db")).unwrap(),
            "database"
        );
        remove_test_root(&root);
    }

    #[cfg(windows)]
    #[test]
    fn a_plugin_that_cannot_be_copied_does_not_keep_the_profile_back() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = test_root("held-plugin");
        let source = root.join("Roaming").join("data");
        write(&source.join("state.json"), "{\"settings\":{}}");
        write(&source.join("plugins").join("ok").join("plugin.json"), "{}");
        let busy = source.join("plugins").join("busy").join("plugin.exe");
        write(&busy, "exe");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&busy)
            .unwrap();
        let target = root.join("LocalState").join("data");

        assert_eq!(
            import_profile(&source, &target).unwrap(),
            ImportOutcome::Imported
        );
        assert_eq!(file_names(&target), ["plugins", "state.json"]);
        assert_eq!(file_names(&target.join("plugins")), ["ok"]);
        drop(held);
        remove_test_root(&root);
    }
}

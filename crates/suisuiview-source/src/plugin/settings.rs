//! Per-plugin setting values in `plugins/<id>/settings.json`.
//!
//! Values are checked against the manifest's schema on load and on save;
//! missing or invalid values fall back to the manifest default and unknown
//! keys are dropped. Both functions do file I/O and run off the UI thread
//! (registry scans and the settings save job).

use super::manifest::SettingSpec;
use serde_json::{Map, Value};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub const SETTINGS_FILE_NAME: &str = "settings.json";
pub const SETTINGS_UNREADABLE_FILE_NAME: &str = "settings.json.unreadable";
const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Why a present `settings.json` could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsProblem {
    TooLarge,
    Io,
    Invalid,
}

enum FileRead {
    Missing,
    Values(Map<String, Value>),
    Problem(SettingsProblem),
}

/// Effective values: stored ones that fit the schema, else the defaults.
/// Also reports why a present `settings.json` could not be used.
pub fn load(
    plugin_dir: &Path,
    specs: &[SettingSpec],
) -> (Map<String, Value>, Option<SettingsProblem>) {
    let (stored, problem) = match read_file(&plugin_dir.join(SETTINGS_FILE_NAME)) {
        FileRead::Missing => (Map::new(), None),
        FileRead::Values(stored) => (stored, None),
        FileRead::Problem(problem) => (Map::new(), Some(problem)),
    };
    (effective(&stored, specs), problem)
}

/// Write the values that fit the schema and return the effective values.
/// The file is replaced atomically, so a crash never leaves half a file.
pub fn save(
    plugin_dir: &Path,
    specs: &[SettingSpec],
    values: &Map<String, Value>,
) -> io::Result<Map<String, Value>> {
    let stored: Map<String, Value> = specs
        .iter()
        .filter_map(|spec| {
            let value = values.get(&spec.key)?;
            spec.accepts(value)
                .then(|| (spec.key.clone(), value.clone()))
        })
        .collect();
    let path = plugin_dir.join(SETTINGS_FILE_NAME);
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temporary = plugin_dir.join(format!(
        "{SETTINGS_FILE_NAME}.{}.{seq}.tmp",
        std::process::id()
    ));
    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(&Value::Object(stored.clone()))?)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    let mut set_aside = None;
    if matches!(read_file(&path), FileRead::Problem(_)) {
        let unreadable = plugin_dir.join(SETTINGS_UNREADABLE_FILE_NAME);
        if let Err(error) = fs::rename(&path, &unreadable) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        set_aside = Some(unreadable);
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(&temporary);
        // Best effort: put the user's file back rather than leave none.
        if let Some(unreadable) = set_aside {
            let _ = fs::rename(&unreadable, &path);
        }
        return Err(error);
    }
    Ok(effective(&stored, specs))
}

fn effective(stored: &Map<String, Value>, specs: &[SettingSpec]) -> Map<String, Value> {
    let mut values = Map::new();
    for spec in specs {
        let value = stored
            .get(&spec.key)
            .filter(|value| spec.accepts(value))
            .or(spec.default.as_ref());
        if let Some(value) = value {
            values.insert(spec.key.clone(), value.clone());
        }
    }
    values
}

fn read_file(path: &Path) -> FileRead {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return FileRead::Missing,
        Err(_) => return FileRead::Problem(SettingsProblem::Io),
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return FileRead::Problem(SettingsProblem::Io);
    }
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return FileRead::Problem(SettingsProblem::TooLarge);
    }
    // Text editors may save a hand-edited file with a UTF-8 BOM.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(values)) => FileRead::Values(values),
        _ => FileRead::Problem(SettingsProblem::Invalid),
    }
}

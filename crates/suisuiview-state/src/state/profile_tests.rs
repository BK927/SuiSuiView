//! Profile isolation checked end to end through the state store. These live
//! here rather than in `profile` because the store sits above the profile layer.
use super::StateStore;
use std::ffi::OsStr;
use suisuiview_source::profile::{initialize, override_directory, PROFILE_DIR_ENV};

const CHILD_ENV: &str = "SUISUIVIEW_PROFILE_TEST_CHILD";

#[test]
fn profile_child_state_roundtrip() {
    let Some(mode) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    if mode == "invalid" {
        assert!(initialize().is_err());
        return;
    }
    initialize().unwrap();
    let directory = override_directory()
        .unwrap()
        .expect("child must be isolated");
    let mut store = StateStore::load();
    let database = directory.join(suisuiview_source::profile::STATE_DATABASE_FILE);
    assert_eq!(store.path(), database);
    let mut settings = store.settings().clone();
    settings.single_instance = true;
    store.update_settings(settings).unwrap();
    assert!(database.is_file());
    // A new profile gets no 1.0 files.
    assert!(!directory.join("state.json").exists());
    assert!(StateStore::load().settings().single_instance);
}

#[test]
fn profile_override_is_process_scoped_and_invalid_values_fail_before_state_load() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "suisuiview-isolated-profile-{}-{unique}",
        std::process::id()
    ));
    // create_dir (not create_dir_all) proves this test owns a new directory.
    std::fs::create_dir(&directory).unwrap();
    let run_child = |value: &OsStr, mode: &str| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("profile_child_state_roundtrip")
            .arg("--nocapture")
            .env(CHILD_ENV, mode)
            .env(PROFILE_DIR_ENV, value)
            .output()
            .unwrap()
    };
    let isolated = run_child(directory.as_os_str(), "isolated");
    let invalid = run_child(OsStr::new("relative-profile-must-not-load"), "invalid");
    // Only the newly created, absolute temporary directory is removed.
    assert!(directory.is_absolute());
    assert!(directory.starts_with(std::env::temp_dir()));
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(
        isolated.status.success(),
        "{}",
        String::from_utf8_lossy(&isolated.stdout)
    );
    assert!(
        invalid.status.success(),
        "{}",
        String::from_utf8_lossy(&invalid.stdout)
    );
}

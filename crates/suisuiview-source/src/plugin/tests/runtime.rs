use super::temp_test_dir;
use crate::plugin::host::PluginStatus;
use crate::plugin::registry::PluginRegistry;
use crate::plugin::runtime::{self, image_media_types, PluginRuntime};
use crate::plugin::settings;
use crate::source::{classify_path, SourceKind};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use suisuiview_foundation::formats::WIC_DECODE;
use suisuiview_foundation::i18n::Language;

fn install(root: &Path, manifest: Value) {
    let dir = root.join(manifest["id"].as_str().unwrap());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("plugin.exe"), b"").unwrap();
}

fn manifest(id: &str, version: &str, sources: Value) -> Value {
    json!({
        "id": id, "name": id, "version": version, "protocol": "1",
        "command": "plugin.exe", "contributes": { "sources": sources }
    })
}

fn settings_plugin(root: &Path) -> std::path::PathBuf {
    let mut plugin = manifest(
        "synth",
        "1.0.0",
        json!([{ "id": "file", "extensions": ["synthbook"] }]),
    );
    plugin["contributes"]["settings"] = json!([
        { "key": "variant", "type": "enum", "title": "Variant",
          "options": [{ "value": "a", "title": "A" }, { "value": "b", "title": "B" }],
          "default": "a" }
    ]);
    install(root, plugin);
    root.join("synth")
}

fn fixture(name: &str) -> (std::path::PathBuf, PluginRegistry) {
    let root = temp_test_dir(name);
    install(
        &root,
        manifest(
            "synth",
            "1.0.0",
            json!([
                { "id": "file", "extensions": ["synthbook"] },
                { "id": "web", "scheme": "synth" }
            ]),
        ),
    );
    install(
        &root,
        manifest(
            "other",
            "1.0.0",
            json!([{ "id": "x", "extensions": ["otherbook"] }]),
        ),
    );
    let registry = PluginRegistry::scan(&root);
    assert_eq!(registry.plugins().len(), 2, "{:?}", registry.problems());
    (root, registry)
}

fn enabled(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn only_enabled_plugins_claim_files_and_remote_sources() {
    let (root, registry) = fixture("runtime-claims");
    let off = PluginRuntime::with_registry(Some(registry.clone()), enabled(&[]), Language::EnUs);
    assert!(off
        .file_source_for_path(Path::new("C:/books/a.synthbook"))
        .is_none());
    assert!(off.remote_source("synth", "web").is_none());
    assert!(off.host("synth").is_none());

    let on = PluginRuntime::with_registry(Some(registry), enabled(&["synth"]), Language::EnUs);
    let (plugin, source) = on
        .file_source_for_path(Path::new("C:/books/a.SYNTHBOOK"))
        .unwrap();
    assert_eq!((plugin.id(), source.id.as_str()), ("synth", "file"));
    assert!(on
        .file_source_for_path(Path::new("C:/books/a.otherbook"))
        .is_none());
    assert!(on.remote_source("synth", "web").is_some());
    // A file-backed source is not a remote source and vice versa.
    assert!(on.remote_source("synth", "file").is_none());

    assert!(on.existing_host("synth").is_none());
    let host = on.host("synth").unwrap();
    assert!(Arc::ptr_eq(&host, &on.host("synth").unwrap()));
    assert!(on.existing_host("synth").is_some());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_unscanned_runtime_claims_nothing() {
    let runtime = PluginRuntime::unscanned(Language::EnUs);
    assert!(!runtime.is_scanned());
    assert!(runtime
        .file_source_for_path(Path::new("a.synthbook"))
        .is_none());
}

#[test]
fn a_successor_keeps_hosts_that_stay_valid_and_retires_the_rest() {
    let (root, registry) = fixture("runtime-successor");
    let first =
        PluginRuntime::with_registry(Some(registry), enabled(&["synth", "other"]), Language::EnUs);
    let synth = first.host("synth").unwrap();
    let other = first.host("other").unwrap();

    let (second, retired) = first.successor(None, enabled(&["synth"]), Language::EnUs);
    assert!(Arc::ptr_eq(&second.existing_host("synth").unwrap(), &synth));
    assert!(second.existing_host("other").is_none());
    assert_eq!(retired.len(), 1);
    assert!(Arc::ptr_eq(&retired[0], &other));

    // A changed manifest or locale restarts the plugin with the new values.
    install(
        &root,
        manifest(
            "synth",
            "1.1.0",
            json!([{ "id": "file", "extensions": ["synthbook"] }]),
        ),
    );
    let (third, retired) = second.successor(
        Some(PluginRegistry::scan(&root)),
        enabled(&["synth"]),
        Language::EnUs,
    );
    assert!(third.existing_host("synth").is_none());
    assert_eq!(retired.len(), 1);

    // One that was shut down to replace its folder would refuse for good.
    third.host("synth").unwrap().shutdown();
    let (fourth, retired) = third.successor(None, enabled(&["synth"]), Language::EnUs);
    assert_eq!(retired.len(), 1);
    assert_ne!(
        fourth.host("synth").unwrap().status(),
        PluginStatus::Stopped
    );

    let (_, retired) = fourth.successor(None, enabled(&["synth"]), Language::KoKr);
    assert_eq!(retired.len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stored_settings_are_checked_against_the_schema() {
    let root = temp_test_dir("runtime-settings");
    let mut plugin = manifest(
        "synth",
        "1.0.0",
        json!([{ "id": "file", "extensions": ["synthbook"] }]),
    );
    plugin["contributes"]["settings"] = json!([
        { "key": "variant", "type": "enum", "title": "Variant",
          "options": [{ "value": "a", "title": "A" }, { "value": "b", "title": "B" }], "default": "a" },
        { "key": "pages", "type": "number", "title": "Pages", "min": 0, "max": 8, "default": 4 },
        { "key": "token", "type": "string", "title": "Token" },
        { "key": "blur", "type": "bool", "title": "Blur" }
    ]);
    install(&root, plugin);
    fs::write(
        root.join("synth").join("settings.json"),
        json!({ "variant": "b", "pages": 99, "token": "t", "unknown": 1 }).to_string(),
    )
    .unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    assert_eq!(
        Value::Object(plugin.settings.clone()),
        json!({ "variant": "b", "pages": 4, "token": "t" })
    );

    // Saving keeps only schema-valid values and is what the next scan reads.
    let specs = &plugin.manifest.contributes.settings;
    let edited = json!({ "variant": "a", "pages": 6, "blur": "yes", "unknown": 2 });
    let effective = settings::save(&plugin.dir, specs, edited.as_object().unwrap()).unwrap();
    assert_eq!(
        Value::Object(effective.clone()),
        json!({ "variant": "a", "pages": 6 })
    );
    let stored: Value =
        serde_json::from_slice(&fs::read(plugin.dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(stored, json!({ "variant": "a", "pages": 6 }));
    assert!(!plugin.dir.join("settings.json.tmp").exists());
    let rescanned = PluginRegistry::scan(&root);
    assert_eq!(rescanned.get("synth").unwrap().settings, effective);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn settings_problems_are_reported_and_a_missing_file_is_not() {
    use crate::plugin::settings::SettingsProblem;

    let root = temp_test_dir("runtime-settings-problems");
    let dir = settings_plugin(&root);
    let settings_path = dir.join(settings::SETTINGS_FILE_NAME);

    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    assert!(plugin.settings_problem.is_none());
    assert_eq!(
        Value::Object(plugin.settings.clone()),
        json!({ "variant": "a" })
    );

    fs::write(&settings_path, vec![b' '; 256 * 1024 + 1]).unwrap();
    let registry = PluginRegistry::scan(&root);
    assert_eq!(
        registry.get("synth").unwrap().settings_problem,
        Some(SettingsProblem::TooLarge)
    );

    fs::write(&settings_path, b"{ not json").unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    assert_eq!(plugin.settings_problem, Some(SettingsProblem::Invalid));
    assert_eq!(
        Value::Object(plugin.settings.clone()),
        json!({ "variant": "a" })
    );

    fs::write(&settings_path, b"[]").unwrap();
    let registry = PluginRegistry::scan(&root);
    assert_eq!(
        registry.get("synth").unwrap().settings_problem,
        Some(SettingsProblem::Invalid)
    );

    fs::remove_file(&settings_path).unwrap();
    fs::create_dir(&settings_path).unwrap();
    let registry = PluginRegistry::scan(&root);
    assert_eq!(
        registry.get("synth").unwrap().settings_problem,
        Some(SettingsProblem::Io)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn saving_over_an_invalid_settings_file_keeps_it_as_unreadable() {
    use crate::plugin::settings::SettingsProblem;

    let root = temp_test_dir("runtime-settings-save-invalid");
    let dir = settings_plugin(&root);
    let original = b"{ this is not valid settings".to_vec();
    fs::write(dir.join(settings::SETTINGS_FILE_NAME), &original).unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    assert_eq!(plugin.settings_problem, Some(SettingsProblem::Invalid));

    let values = json!({ "variant": "b" }).as_object().unwrap().clone();
    let effective = settings::save(&dir, &plugin.manifest.contributes.settings, &values).unwrap();
    assert_eq!(Value::Object(effective), json!({ "variant": "b" }));
    assert_eq!(
        fs::read(dir.join(settings::SETTINGS_UNREADABLE_FILE_NAME)).unwrap(),
        original
    );
    let stored: Value =
        serde_json::from_slice(&fs::read(dir.join(settings::SETTINGS_FILE_NAME)).unwrap()).unwrap();
    assert_eq!(stored, json!({ "variant": "b" }));

    let rescanned = PluginRegistry::scan(&root);
    let plugin = rescanned.get("synth").unwrap();
    assert!(plugin.settings_problem.is_none());
    assert_eq!(
        Value::Object(plugin.settings.clone()),
        json!({ "variant": "b" })
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn saving_over_a_valid_settings_file_creates_no_unreadable_copy() {
    let root = temp_test_dir("runtime-settings-save-valid");
    let dir = settings_plugin(&root);
    fs::write(
        dir.join(settings::SETTINGS_FILE_NAME),
        json!({ "variant": "a" }).to_string(),
    )
    .unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    assert!(plugin.settings_problem.is_none());

    let values = json!({ "variant": "b" }).as_object().unwrap().clone();
    settings::save(&dir, &plugin.manifest.contributes.settings, &values).unwrap();
    assert!(!dir.join(settings::SETTINGS_UNREADABLE_FILE_NAME).exists());
    let stored: Value =
        serde_json::from_slice(&fs::read(dir.join(settings::SETTINGS_FILE_NAME)).unwrap()).unwrap();
    assert_eq!(stored, json!({ "variant": "b" }));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn saving_over_an_invalid_settings_file_replaces_an_older_unreadable_copy() {
    let root = temp_test_dir("runtime-settings-save-replace-unreadable");
    let dir = settings_plugin(&root);
    let older = b"{\"variant\":\"a\"}".to_vec();
    let current = b"not json".to_vec();
    fs::write(dir.join(settings::SETTINGS_UNREADABLE_FILE_NAME), &older).unwrap();
    fs::write(dir.join(settings::SETTINGS_FILE_NAME), &current).unwrap();
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();

    let values = json!({ "variant": "b" }).as_object().unwrap().clone();
    settings::save(&dir, &plugin.manifest.contributes.settings, &values).unwrap();
    let preserved = fs::read(dir.join(settings::SETTINGS_UNREADABLE_FILE_NAME)).unwrap();
    assert_eq!(preserved, current);
    assert_ne!(preserved, older);
    let stored: Value =
        serde_json::from_slice(&fs::read(dir.join(settings::SETTINGS_FILE_NAME)).unwrap()).unwrap();
    assert_eq!(stored, json!({ "variant": "b" }));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_older_settings_save_that_gets_the_lock_late_writes_nothing() {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    let root = temp_test_dir("runtime-settings-order");
    let mut plugin = manifest(
        "synth",
        "1.0.0",
        json!([{ "id": "file", "extensions": ["synthbook"] }]),
    );
    plugin["contributes"]["settings"] = json!([
        { "key": "variant", "type": "enum", "title": "Variant",
          "options": [{ "value": "a", "title": "A" }, { "value": "b", "title": "B" }], "default": "a" }
    ]);
    install(&root, plugin);
    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").unwrap();
    let values = |variant: &str| json!({ "variant": variant }).as_object().unwrap().clone();

    static LATEST: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
    let older = runtime::begin_settings_save(&LATEST, "synth");
    let newer = runtime::begin_settings_save(&LATEST, "synth");
    let other_plugin = runtime::begin_settings_save(&LATEST, "other");

    // The lock went to the newer save first.
    let written =
        runtime::write_settings_if_latest(&LATEST, "synth", newer, Some(plugin), &values("b"));
    assert_eq!(written, Some(Ok(())));
    let skipped =
        runtime::write_settings_if_latest(&LATEST, "synth", older, Some(plugin), &values("a"));
    assert_eq!(skipped, None);
    let stored: Value =
        serde_json::from_slice(&fs::read(plugin.dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(stored, json!({ "variant": "b" }));
    // Another plugin's saves are tracked on their own.
    assert_eq!(
        runtime::write_settings_if_latest(&LATEST, "other", other_plugin, None, &values("a")),
        Some(Err("plugin \"other\" is not installed".to_owned()))
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manifests_and_settings_saved_with_a_utf8_bom_still_load() {
    // Notepad and Windows PowerShell 5.1 can save JSON with a UTF-8 BOM.
    let root = temp_test_dir("runtime-bom");
    let mut plugin = manifest(
        "synth",
        "1.0.0",
        json!([{ "id": "file", "extensions": ["synthbook"] }]),
    );
    plugin["contributes"]["settings"] =
        json!([{ "key": "token", "type": "string", "title": "Token" }]);
    install(&root, plugin.clone());
    let dir = root.join("synth");
    let with_bom =
        |value: &Value| [b"\xEF\xBB\xBF".as_slice(), value.to_string().as_bytes()].concat();
    fs::write(dir.join("plugin.json"), with_bom(&plugin)).unwrap();
    fs::write(
        dir.join("settings.json"),
        with_bom(&json!({ "token": "t" })),
    )
    .unwrap();

    let registry = PluginRegistry::scan(&root);
    let plugin = registry.get("synth").expect("BOM-prefixed manifest loads");
    assert_eq!(
        Value::Object(plugin.settings.clone()),
        json!({ "token": "t" })
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn changed_settings_retire_the_plugin_host() {
    let (root, registry) = fixture("runtime-settings-restart");
    let first =
        PluginRuntime::with_registry(Some(registry.clone()), enabled(&["synth"]), Language::EnUs);
    let host = first.host("synth").unwrap();
    let mut changed = registry;
    let mut plugin = changed.get("synth").unwrap().clone();
    plugin.settings.insert("variant".into(), json!("display"));
    changed = PluginRegistry::from_plugins(vec![plugin, changed.get("other").unwrap().clone()]);
    let (second, retired) = first.successor(Some(changed), enabled(&["synth"]), Language::EnUs);
    assert_eq!(retired.len(), 1);
    assert!(Arc::ptr_eq(&retired[0], &host));
    assert!(second.existing_host("synth").is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn advertised_media_types_are_decodable_formats() {
    let types = image_media_types();
    for expected in ["image/jpeg", "image/png", "image/webp", "image/gif"] {
        assert!(
            types.iter().any(|media_type| media_type == expected),
            "{expected}"
        );
    }
}

#[test]
fn a_retired_runtime_refuses_to_spawn_new_hosts() {
    let (root, registry) = fixture("runtime-retired-host");
    let first =
        PluginRuntime::with_registry(Some(registry), enabled(&["synth", "other"]), Language::EnUs);
    let (_second, _retired) = first.successor(None, enabled(&["synth"]), Language::EnUs);

    // Even if a worker still holds an Arc to the superseded runtime, calling
    // `host` must not lazily create a host for a disabled plugin.
    assert!(first.host("other").is_none());
    assert!(first.host("synth").is_none());
    let _ = fs::remove_dir_all(&root);
}

/// A runtime serving one fake plugin whose process is already running.
fn runtime_with_running_fake() -> (
    Arc<PluginRuntime>,
    Arc<crate::plugin::host::PluginHost>,
    super::fake::FakeStats,
) {
    use crate::plugin::host::{HostConfig, PluginHost};
    use crate::plugin::protocol::InitializeParams;

    let (launcher, stats) = super::fake::FakeLauncher::new(super::fake::echo);
    let params = InitializeParams::new("en-US", Vec::new(), serde_json::Map::new());
    let host = Arc::new(PluginHost::new(
        Box::new(launcher),
        params,
        HostConfig::default(),
    ));
    let runtime = Arc::new(PluginRuntime::unscanned(Language::EnUs));
    runtime.insert_host("fake", Arc::clone(&host));
    assert!(!runtime.has_running_host());
    host.start().unwrap();
    assert!(runtime.has_running_host());
    (runtime, host, stats)
}

#[test]
fn an_idle_plugin_is_stopped_without_the_ui_drawing_a_frame() {
    use crate::plugin::host::PluginStatus;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    static REAPER: AtomicBool = AtomicBool::new(false);
    let (runtime, host, stats) = runtime_with_running_fake();
    let watched = Arc::clone(&runtime);
    assert!(runtime::start_idle_reaper(
        &REAPER,
        move || Some(Arc::clone(&watched)),
        Duration::ZERO,
        Duration::from_millis(10),
    ));
    // One reaper at a time.
    assert!(!runtime::start_idle_reaper(
        &REAPER,
        || None,
        Duration::ZERO,
        Duration::from_millis(10),
    ));

    // Nothing else calls in: no frame, no request.
    let long = Duration::from_secs(5);
    assert!(super::wait_for(long, || host.status() != PluginStatus::Running));
    assert!(
        super::wait_for(long, || !REAPER.load(Ordering::Acquire)),
        "with no plugin process left the reaper ends"
    );
    assert!(!runtime.has_running_host());
    assert_eq!(stats.launches(), 1);
}

#[test]
fn the_idle_reaper_leaves_a_recently_used_plugin_running() {
    use crate::plugin::host::PluginStatus;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    static REAPER: AtomicBool = AtomicBool::new(false);
    let (runtime, host, _) = runtime_with_running_fake();
    let watched = Arc::clone(&runtime);
    assert!(runtime::start_idle_reaper(
        &REAPER,
        move || Some(Arc::clone(&watched)),
        Duration::from_secs(300),
        Duration::from_millis(5),
    ));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(host.status(), PluginStatus::Running);
    assert!(REAPER.load(Ordering::Acquire));

    host.stop();
    assert!(super::wait_for(Duration::from_secs(5), || !REAPER.load(Ordering::Acquire)));
}

#[test]
fn a_panicking_idle_check_lets_a_later_reaper_start() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    static REAPER: AtomicBool = AtomicBool::new(false);
    assert!(runtime::start_idle_reaper(
        &REAPER,
        || panic!("synthetic idle check failure"),
        Duration::ZERO,
        Duration::from_millis(1),
    ));
    assert!(super::wait_for(Duration::from_secs(5), || !REAPER.load(Ordering::Acquire)));
}

#[test]
fn a_plugin_settings_save_always_answers_once() {
    use std::sync::mpsc;

    type Outcome = Result<(), String>;
    fn watched() -> (
        runtime::SaveDone<impl FnOnce(Outcome) + Send + 'static>,
        mpsc::Receiver<Outcome>,
    ) {
        let (tx, rx) = mpsc::channel();
        let done = runtime::SaveDone::new(move |outcome| {
            let _ = tx.send(outcome);
        });
        (done, rx)
    }

    let (done, outcomes) = watched();
    done.finish(Ok(()));
    assert_eq!(outcomes.try_iter().collect::<Vec<_>>(), [Ok(())]);

    // A save thread that never starts drops its closure, and the guard in it.
    let (done, outcomes) = watched();
    drop(done);
    let answered: Vec<Outcome> = outcomes.try_iter().collect();
    assert!(matches!(answered.as_slice(), [Err(_)]), "{answered:?}");

    let (done, outcomes) = watched();
    let save = std::thread::spawn(move || {
        let _done = done;
        panic!("synthetic settings save failure");
    });
    assert!(save.join().is_err());
    let answered: Vec<Outcome> = outcomes.try_iter().collect();
    assert!(matches!(answered.as_slice(), [Err(_)]), "{answered:?}");
}

#[test]
fn unclaimable_extensions_are_dropped_and_recorded_while_book_sources_load() {
    let root = temp_test_dir("runtime-ignored-extensions");
    install(
        &root,
        manifest(
            "books",
            "1.0.0",
            json!([
                { "id": "mixed", "extensions": ["heic", "jxr", "nef", "avif", "png", "bpg", "ace"] },
                { "id": "photos", "extensions": ["dng", "raw"] }
            ]),
        ),
    );
    let registry = PluginRegistry::scan(&root);
    assert_eq!(registry.plugins().len(), 1, "{:?}", registry.problems());
    let plugin = registry.get("books").unwrap();
    assert_eq!(plugin.manifest.contributes.sources.len(), 1);
    assert_eq!(plugin.manifest.contributes.sources[0].id, "mixed");
    assert_eq!(
        plugin.manifest.contributes.sources[0].extensions,
        vec!["ace".to_owned()]
    );
    let mut ignored = plugin.manifest.ignored_extensions.clone();
    ignored.sort();
    assert_eq!(
        ignored,
        ["avif", "bpg", "dng", "heic", "jxr", "nef", "png", "raw"]
            .map(str::to_owned)
            .to_vec()
    );

    let runtime = PluginRuntime::with_registry(Some(registry), enabled(&["books"]), Language::EnUs);
    let (plugin, source) = runtime
        .file_source_for_path(Path::new("C:/books/a.ACE"))
        .unwrap();
    assert_eq!((plugin.id(), source.id.as_str()), ("books", "mixed"));
    assert!(runtime
        .file_source_for_path(Path::new("C:/photos/a.heic"))
        .is_none());
    assert_eq!(runtime.enabled_file_extensions(), vec!["ace".to_owned()]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn known_image_formats_never_classify_as_plugin_files() {
    let root = temp_test_dir("runtime-image-classification");
    install(
        &root,
        manifest(
            "books",
            "1.0.0",
            json!([{ "id": "mixed", "extensions": ["heic", "jxr", "nef", "avif", "png", "bpg", "ace"] }]),
        ),
    );
    let registry = PluginRegistry::scan(&root);
    assert_eq!(registry.plugins().len(), 1, "{:?}", registry.problems());
    let runtime = PluginRuntime::with_registry(Some(registry), enabled(&["books"]), Language::EnUs);
    let previous = runtime::replace(Some(Arc::new(runtime)));
    let heic = classify_path(Path::new("C:/photos/photo.heic"));
    let jxr = classify_path(Path::new("C:/photos/photo.jxr"));
    let nef = classify_path(Path::new("C:/photos/photo.nef"));
    let avif = classify_path(Path::new("C:/photos/candidate.avif"));
    let png = classify_path(Path::new("C:/photos/page.png"));
    let bpg = classify_path(Path::new("C:/photos/page.bpg"));
    let ace = classify_path(Path::new("C:/books/book.ace"));
    runtime::replace(previous);

    // A known image format classifies as it does without plugins.
    let codec_page = if WIC_DECODE {
        SourceKind::SingleImage
    } else {
        SourceKind::Unsupported
    };
    assert_eq!(heic, codec_page);
    assert_eq!(jxr, codec_page);
    assert_eq!(nef, codec_page);
    assert_eq!(
        avif,
        if suisuiview_foundation::formats::is_image_page_name("candidate.avif") {
            SourceKind::SingleImage
        } else {
            SourceKind::Unsupported
        }
    );
    assert_eq!(png, SourceKind::SingleImage);
    assert_eq!(bpg, SourceKind::Unsupported);
    // A book container the plugin may claim still reaches the plugin.
    assert_eq!(ace, SourceKind::PluginFile);
    let _ = fs::remove_dir_all(&root);
}

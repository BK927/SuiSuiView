use super::temp_test_dir;
use crate::plugin::install::{cleanup_stale_for_test, manifest_path, read_candidate};
use crate::plugin::manifest::{unknown_fields, ManifestError, PluginManifest};
use crate::plugin::manifest::{FIELDS, PAGE_TOOL_FIELDS};
use crate::plugin::page_tool::{command_text, ToolProgram};
use crate::plugin::registry::{load_plugin_dir, PluginRegistry, ProblemReason};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn document() -> Value {
    json!({
        "id": "sample",
        "name": "Sample",
        "version": "1.0.0",
        "protocol": "1",
        "description": { "en": "Enlarges pages.", "ko": "페이지를 확대합니다." },
        "homepage": "https://example.com/sample",
        "program": "sample.exe",
        "contributes": { "pageTools": [tool()] }
    })
}

fn tool() -> Value {
    json!({ "id": "upscale", "kind": "upscale", "scales": [2], "run": ["{in}", "-o", "{out}"] })
}

fn parse(document: &Value) -> Result<PluginManifest, ManifestError> {
    PluginManifest::parse(document.to_string().as_bytes())
}

fn with_tool(key: &str, value: Value) -> Result<PluginManifest, ManifestError> {
    let mut document = document();
    document["contributes"]["pageTools"][0][key] = value;
    parse(&document)
}

fn with(key: &str, value: Value) -> Result<PluginManifest, ManifestError> {
    let mut document = document();
    document[key] = value;
    parse(&document)
}

#[test]
fn a_misleading_or_broken_page_tool_is_refused() {
    for (key, value) in [
        ("id", json!("Up Scale")),
        ("title", json!(" ")),
        ("kind", json!("paint")),
        ("run", json!(["{in}"])),
        ("run", json!(["{out}"])),
        ("run", json!(["{in}", "{out}", "\n--hidden"])),
        ("run", json!(vec!["{in}{out}"; 65])),
        ("scales", json!([])),
        ("scales", json!([1])),
        ("scales", json!([9])),
        ("scales", json!([4, 2])),
        ("scales", json!([2, 2])),
        ("scales", json!([1.5])),
        // Two scales, but the command cannot tell them apart.
        ("scales", json!([2, 4])),
    ] {
        assert!(with_tool(key, value.clone()).is_err(), "{key}: {value}");
    }
    for (key, value) in [
        ("program", json!("C:\\Windows\\sample.exe")),
        ("program", json!("../sample.exe")),
        ("program", json!("safe\u{202E}exe.tool")),
        ("homepage", json!("http://example.com")),
        ("homepage", json!("https://example.com/ file:///c:/")),
        ("homepage", json!(null)),
        ("description", json!({ "en": "a\u{200B}b" })),
        ("setup", json!(["\u{202E}"])),
        // Two programs, or one nothing uses.
        ("command", json!("sample.exe")),
        ("contributes", json!({})),
        (
            "contributes",
            json!({ "sources": [{ "id": "x", "scheme": "sample" }], "pageTools": [tool()] }),
        ),
    ] {
        assert!(with(key, value.clone()).is_err(), "{key}: {value}");
    }
}

#[test]
fn arguments_keep_folder_names_in_one_piece() {
    let run = json!(["--from={in}", "-o", "{out}", "a b", "-s{scale}x"]);
    let manifest = with_tool("run", run).unwrap();
    let tool = &manifest.contributes.page_tools[0];
    let arguments = tool.arguments(Path::new("C:/a b/in"), Path::new("C:/a b/out"), 4);
    assert_eq!(
        arguments,
        ["--from=C:/a b/in", "-o", "C:/a b/out", "a b", "-s4x"]
    );
    assert_eq!(
        command_text("sample.exe", &tool.run),
        "sample.exe --from={in} -o {out} \"a b\" -s{scale}x"
    );
}

/// The table in PLUGINS.md.
#[test]
fn the_smallest_scale_that_is_large_enough_is_asked_for() {
    let mut document = document();
    let tool = &mut document["contributes"]["pageTools"][0];
    tool["scales"] = json!([2, 4]);
    tool["run"] = json!(["{in}", "{out}", "{scale}"]);
    let manifest = parse(&document).unwrap();
    let tool = &manifest.contributes.page_tools[0];
    for (needed, asked) in [(1.5, 2), (2.0, 2), (2.01, 2), (2.1, 4), (3.0, 4), (5.0, 4)] {
        assert_eq!(tool.scale_for(needed, |_| true), Some(asked));
    }
    assert_eq!(tool.scale_for(3.0, |scale| scale < 4), Some(2));
    assert_eq!(tool.scale_for(3.0, |_| false), None);
}

/// Authors copy the example, so it must be a file this build accepts, and the
/// tables must list the fields this build knows.
#[test]
fn the_published_contract_matches_this_build() {
    let contract = include_str!("../../../../../PLUGINS.md").replace("\r\n", "\n");
    let example = contract
        .split("```json\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("an example");
    let manifest = PluginManifest::parse(example.as_bytes()).unwrap();
    assert_eq!(manifest.contributes.page_tools[0].scales, [2, 4]);
    assert!(unknown_fields(example.as_bytes()).is_empty());
    let table = |heading: &str| -> Vec<&str> {
        contract
            .split(heading)
            .nth(1)
            .and_then(|rest| rest.split("| Field |").nth(1))
            .expect("a table of fields")
            .lines()
            .skip(2)
            .map_while(|line| line.strip_prefix("| `")?.split('`').next())
            .collect()
    };
    assert_eq!(table("### The plugin\n"), FIELDS);
    assert_eq!(table("### A page tool\n"), PAGE_TOOL_FIELDS);
}

#[test]
fn a_typing_mistake_is_named_but_does_not_break_the_plugin() {
    assert!(unknown_fields(document().to_string().as_bytes()).is_empty());
    let mut document = document();
    document["$schema"] = json!("https://example.com/schema.json");
    document["homepge"] = json!("x");
    document["contributes"]["pageTools"][0]["scale"] = json!(2);
    assert!(parse(&document).is_ok());
    assert_eq!(
        unknown_fields(document.to_string().as_bytes()),
        ["homepge", "contributes.pageTools.scale"]
    );
}

#[test]
fn a_plugin_that_wraps_an_installed_tool_is_only_its_manifest() {
    let root = temp_test_dir("install-tool");
    let downloads = root.join("downloads");
    let unpacked = downloads.join("sample-1.0");
    fs::create_dir_all(&unpacked).unwrap();
    fs::write(downloads.join("other.txt"), b"mine").unwrap();
    fs::write(downloads.join("plugin.json"), document().to_string()).unwrap();
    let plugins = root.join("data").join("plugins");

    let manifest = manifest_path(&downloads).expect("found in the folder");
    assert_eq!(manifest_path(&manifest), Some(manifest.clone()));
    assert_eq!(manifest_path(&downloads.join("other.txt")), None);
    let again = downloads.join("plugin (1).json");
    fs::write(&again, document().to_string()).unwrap();
    assert_eq!(manifest_path(&again), Some(again.clone()));
    let other = downloads.join("package.json");
    fs::write(&other, r#"{"name": "x"}"#).unwrap();
    assert_eq!(manifest_path(&other), None);
    let candidate = read_candidate(&manifest).unwrap();
    assert_eq!(candidate.find_program(), None);
    fs::write(unpacked.join("sample.exe"), b"").unwrap();
    assert_eq!(candidate.find_program(), Some(unpacked.join("sample.exe")));
    fs::write(downloads.join("sample.exe"), b"").unwrap();
    assert_eq!(candidate.find_program(), Some(downloads.join("sample.exe")));

    // Installing again replaces the manifest and keeps the user's settings.
    for _ in 0..2 {
        candidate.install(&plugins).unwrap();
        fs::write(plugins.join("sample").join("settings.json"), b"{}").unwrap();
    }
    let mut names: Vec<_> = fs::read_dir(plugins.join("sample"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["plugin.json", "settings.json"]);
    let registry = PluginRegistry::scan(&plugins);
    assert!(registry.problems().is_empty(), "{:?}", registry.problems());
    let plugin = registry.get("sample").unwrap();
    assert!(plugin.launcher().is_none());
    let tool = plugin.page_tools().next().unwrap();
    assert_eq!(tool.key(), "sample/upscale");
    assert_eq!(
        tool.program,
        ToolProgram::Installed("sample.exe".to_owned())
    );
    let _ = fs::remove_dir_all(&root);
}

/// What a scan would refuse afterwards is known before anything is replaced.
#[test]
fn a_plugin_that_would_not_load_is_named_before_it_is_added() {
    let root = temp_test_dir("install-problem");
    let plugins = root.join("plugins");
    let reader = |id: &str, folder: &std::path::Path, with_program: bool| {
        let manifest = json!({
            "id": id, "name": id, "version": "1", "protocol": "1", "command": "reader.exe",
            "contributes": { "sources": [{ "id": "file", "extensions": ["synthbook"] }] }
        });
        let dir = folder.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
        if with_program {
            fs::write(dir.join("reader.exe"), b"").unwrap();
        }
        read_candidate(&dir.join("plugin.json")).unwrap()
    };
    let downloads = root.join("downloads");
    let unbuilt = reader("unbuilt", &downloads, false);
    assert_eq!(
        unbuilt.problem(&plugins),
        Some(ProblemReason::MissingCommand)
    );
    let second = reader("second", &downloads, true);
    assert_eq!(second.problem(&plugins), None);
    second.install(&plugins).unwrap();
    assert_eq!(second.problem(&plugins), None, "a new version of itself");
    // By its name it would come first and push the other one out.
    let first = reader("first", &downloads, true);
    assert_eq!(
        first.problem(&plugins),
        Some(ProblemReason::Conflict {
            claim: "extension synthbook".to_owned(),
            owner: "second".to_owned(),
        })
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_plugin_with_its_own_program_is_copied_as_a_folder() {
    let root = temp_test_dir("install-folder");
    let mut document = document();
    document["command"] = json!("bin/sample.exe");
    let fields = document.as_object_mut().unwrap();
    fields.remove("program");
    let source = root.join("downloads").join("sample");
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin").join("sample.exe"), b"one").unwrap();
    fs::write(source.join("plugin.json"), document.to_string()).unwrap();
    let data = root.join("data");
    let plugins = data.join("plugins");

    let candidate = read_candidate(&source.join("plugin.json")).unwrap();
    candidate.install(&plugins).unwrap();
    let installed = plugins.join("sample");
    fs::write(installed.join("settings.json"), b"{}").unwrap();
    fs::write(source.join("bin").join("sample.exe"), b"two").unwrap();
    candidate.install(&plugins).unwrap();
    let program = installed.join("bin").join("sample.exe");
    assert_eq!(fs::read(&program).unwrap(), b"two");
    assert!(installed.join("settings.json").is_file());
    // Dropping the installed copy itself changes nothing.
    read_candidate(&installed.join("plugin.json"))
        .unwrap()
        .install(&plugins)
        .unwrap();
    assert!(program.is_file());
    let left: Vec<_> = fs::read_dir(&data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["plugins"], "nothing half-copied stays behind");

    let plugin = load_plugin_dir(&installed).unwrap();
    let tool = plugin.page_tools().next().unwrap();
    assert!(matches!(tool.program, ToolProgram::Bundled(_)));

    // A manifest saved among other files must not take them along.
    let downloads = root.join("downloads").join("plugin.json");
    fs::write(&downloads, document.to_string()).unwrap();
    assert!(matches!(
        read_candidate(&downloads),
        Err(ProblemReason::IdMismatch { .. })
    ));
    let _ = fs::remove_dir_all(&root);
}

/// Authors check the folder they work in, for example a repository. It counts
/// what counts when the plugin is added.
#[test]
fn a_checked_folder_needs_the_name_only_with_a_program_of_its_own() {
    let root = temp_test_dir("check-folder");
    let folder = root.join("other-name");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("sample.exe"), b"").unwrap();
    let manifest = folder.join("plugin.json");
    fs::write(&manifest, document().to_string()).unwrap();
    assert_eq!(load_plugin_dir(&folder).unwrap().id(), "sample");

    let mut document = document();
    document["command"] = json!("sample.exe");
    document.as_object_mut().unwrap().remove("program");
    fs::write(&manifest, document.to_string()).unwrap();
    assert!(matches!(
        load_plugin_dir(&folder),
        Err(ProblemReason::IdMismatch { .. })
    ));
    let _ = fs::remove_dir_all(&root);
}

fn set_dir_modified(path: &Path, time: std::time::SystemTime) {
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    };
    #[cfg(not(windows))]
    let file = fs::File::open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn bundled_candidate(
    root: &Path,
    id: &str,
    binary_bytes: &[u8],
) -> crate::plugin::install::Candidate {
    let mut doc = document();
    doc["id"] = json!(id);
    doc["command"] = json!("bin/tool.exe");
    doc.as_object_mut().unwrap().remove("program");
    let source = root.join("downloads").join(id);
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin").join("tool.exe"), binary_bytes).unwrap();
    fs::write(source.join("plugin.json"), doc.to_string()).unwrap();
    read_candidate(&source.join("plugin.json")).unwrap()
}

#[test]
fn stale_staging_folders_are_cleaned_and_similar_or_recent_ones_stay() {
    let root = temp_test_dir("install-stale-cleanup");
    let data = root.join("data");
    let plugins = data.join("plugins");
    let candidate = bundled_candidate(&root, "a", b"v1");
    candidate.install(&plugins).unwrap();

    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
    let make_dir = |name: &str, stale: bool| {
        let dir = data.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("marker.txt"), b"x").unwrap();
        if stale {
            set_dir_modified(&dir, old_time);
        }
        dir
    };

    let stale_new = make_dir("plugin-new-a-100", true);
    let stale_old = make_dir("plugin-old-a-101", true);
    let similar_dash = make_dir("plugin-new-a-b-102", true);
    let similar_num = make_dir("plugin-old-a-1-103", true);
    let similar_prefix = make_dir("plugin-new-ab-104", true);
    let non_numeric = make_dir("plugin-new-a-notapid", true);
    let recent_new = make_dir("plugin-new-a-200", false);
    let recent_old = make_dir("plugin-old-a-201", false);

    candidate.install(&plugins).unwrap();

    assert!(!stale_new.exists(), "stale new staging should be removed");
    assert!(!stale_old.exists(), "stale old staging should be removed");
    for kept in [
        &similar_dash,
        &similar_num,
        &similar_prefix,
        &non_numeric,
        &recent_new,
        &recent_old,
    ] {
        assert!(kept.is_dir(), "must keep {}", kept.display());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stale_old_staging_recovers_missing_target_and_keeps_settings() {
    let root = temp_test_dir("install-stale-recovery");
    let data = root.join("data");
    let plugins = data.join("plugins");
    fs::create_dir_all(&plugins).unwrap();

    // Crash after retiring the existing plugin: only `plugin-old-.../plugin` has settings.
    let backup = data.join("plugin-old-sample-42");
    let retired = backup.join("plugin");
    fs::create_dir_all(retired.join("bin")).unwrap();
    fs::write(retired.join("bin").join("tool.exe"), b"old").unwrap();
    fs::write(retired.join("settings.json"), b"{\"keep\":true}").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
    set_dir_modified(&backup, old_time);

    let candidate = bundled_candidate(&root, "sample", b"new");
    candidate.install(&plugins).unwrap();

    let installed = plugins.join("sample");
    assert_eq!(
        fs::read(installed.join("bin").join("tool.exe")).unwrap(),
        b"new"
    );
    assert_eq!(
        fs::read(installed.join("settings.json")).unwrap(),
        b"{\"keep\":true}"
    );
    assert!(
        !backup.exists(),
        "backup folder should be cleaned after recovery"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unrestorable_old_staging_backup_is_not_deleted() {
    let root = temp_test_dir("install-unrestorable-backup");
    let data = root.join("data");
    let backup = data.join("plugin-old-sample-99");
    let retired = backup.join("plugin");
    fs::create_dir_all(&retired).unwrap();
    fs::write(retired.join("settings.json"), b"{\"keep\":true}").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
    set_dir_modified(&backup, old_time);

    // Target parent does not exist, so renaming `retired` to `target` fails.
    let impossible_target = data.join("missing-parent").join("sample");
    cleanup_stale_for_test(&data, "sample", &impossible_target);

    assert!(
        retired.join("settings.json").is_file(),
        "backup must stay when restoring fails"
    );
    let _ = fs::remove_dir_all(&root);
}

use super::temp_test_dir;
use crate::plugin::manifest::{ManifestError, SourceKind};
use crate::plugin::registry::{PluginRegistry, ProblemReason};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn manifest(id: &str, sources: Value) -> Value {
    json!({
        "id": id,
        "name": id,
        "version": "1.0.0",
        "protocol": "1",
        "command": "plugin.exe",
        "args": ["--stdio"],
        "contributes": { "sources": sources }
    })
}

fn install(root: &Path, dir_name: &str, manifest: &str, with_command: bool) {
    let dir = root.join(dir_name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("plugin.json"), manifest).unwrap();
    if with_command {
        fs::write(dir.join("plugin.exe"), b"").unwrap();
    }
}

fn install_json(root: &Path, dir_name: &str, manifest: &Value) {
    install(root, dir_name, &manifest.to_string(), true);
}

#[test]
fn scan_loads_valid_plugins_and_reports_the_rest() {
    let root = temp_test_dir("registry-scan");
    let ace = json!([{ "id": "ace", "extensions": ["ace", "cba"] }]);
    install_json(&root, "good.ace", &manifest("good.ace", ace));
    install_json(
        &root,
        "remote",
        &manifest("remote", json!([{ "id": "post", "scheme": "arca" }])),
    );
    install_json(
        &root,
        "mismatch",
        &manifest("other", json!([{ "id": "x", "extensions": ["x"] }])),
    );
    install(
        &root,
        "nocommand",
        &manifest("nocommand", json!([{ "id": "x", "extensions": ["xx"] }])).to_string(),
        false,
    );
    install(&root, "broken", "{ not json", true);
    install_json(
        &root,
        "zz.dup",
        &manifest("zz.dup", json!([{ "id": "cba", "extensions": ["cba"] }])),
    );
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("notes.txt"), b"not a plugin").unwrap();

    let registry = PluginRegistry::scan(&root);

    let ids: Vec<_> = registry
        .plugins()
        .iter()
        .map(|plugin| plugin.id())
        .collect();
    assert_eq!(ids, ["good.ace", "remote"]);
    let problems: Vec<_> = registry
        .problems()
        .iter()
        .map(|problem| (problem.dir_name.as_str(), &problem.reason))
        .collect();
    assert_eq!(problems.len(), 5, "{problems:?}");
    assert!(matches!(
        problems[0],
        ("broken", ProblemReason::Manifest(ManifestError::Invalid(_)))
    ));
    assert!(matches!(
        problems[1],
        ("empty", ProblemReason::Unreadable(_))
    ));
    assert!(matches!(problems[2], ("mismatch", ProblemReason::IdMismatch { id }) if id == "other"));
    assert!(matches!(
        problems[3],
        ("nocommand", ProblemReason::MissingCommand)
    ));
    assert!(matches!(
        problems[4],
        ("zz.dup", ProblemReason::Conflict { claim, owner })
            if claim == "extension cba" && owner == "good.ace"
    ));

    let (plugin, source) = registry.source_for_extension(".CBA").unwrap();
    assert_eq!((plugin.id(), source.id.as_str()), ("good.ace", "ace"));
    assert!(registry.source_for_extension("zip").is_none());
    let (plugin, source) = registry.source_for_scheme("arca").unwrap();
    assert_eq!((plugin.id(), source.kind()), ("remote", SourceKind::Remote));

    let launcher = registry.get("good.ace").unwrap().launcher().unwrap();
    assert_eq!(
        launcher.program,
        fs::canonicalize(root.join("good.ace").join("plugin.exe")).unwrap()
    );
    assert_eq!(launcher.args, ["--stdio"]);
    assert_eq!(launcher.current_dir, root.join("good.ace"));

    let _ = fs::remove_dir_all(&root);
}

fn command_plugin(root: &Path, id: &str, command: &str, files: &[&str]) {
    let mut plugin = manifest(id, json!([{ "id": "x", "extensions": [id] }]));
    plugin["command"] = json!(command);
    install(root, id, &plugin.to_string(), false);
    for file in files {
        fs::write(root.join(id).join(file), b"").unwrap();
    }
}

#[test]
fn the_launched_program_is_the_file_the_scan_checked() {
    let root = temp_test_dir("registry-launch-path");
    command_plugin(&root, "batch", "run.cmd", &["run.cmd"]);
    command_plugin(&root, "shadowed", "run.cmd", &["run.cmd", "run.cmd.exe"]);
    let registry = PluginRegistry::scan(&root);
    assert!(registry.problems().is_empty(), "{:?}", registry.problems());

    let program = |id: &str| registry.get(id).unwrap().launcher().unwrap().program;
    assert_eq!(
        program("batch"),
        fs::canonicalize(root.join("batch").join("run.cmd")).unwrap()
    );
    // Windows starts `run.cmd.exe` for a command `run.cmd` when it exists,
    // so that is the file checked and launched.
    let shadowed = if cfg!(windows) {
        "run.cmd.exe"
    } else {
        "run.cmd"
    };
    assert_eq!(
        program("shadowed"),
        fs::canonicalize(root.join("shadowed").join(shadowed)).unwrap()
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn a_same_named_exe_folder_rejects_the_plugin_instead_of_falling_back() {
    let root = temp_test_dir("registry-exe-folder");
    command_plugin(&root, "folder", "run.cmd", &["run.cmd"]);
    fs::create_dir(root.join("folder").join("run.cmd.exe")).unwrap();
    let registry = PluginRegistry::scan(&root);

    // Windows would pick the folder over `run.cmd`; nothing could start.
    assert!(registry.get("folder").is_none());
    let problem = &registry.problems()[0];
    assert_eq!(problem.dir_name, "folder");
    let ProblemReason::Manifest(ManifestError::Invalid(detail)) = &problem.reason else {
        panic!("{problem:?}");
    };
    assert!(detail.contains("not a file"), "{detail}");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[test]
fn a_program_that_appears_after_the_scan_does_not_launch_instead() {
    use crate::plugin::transport::Launcher;

    let root = temp_test_dir("registry-late-substitute");
    command_plugin(&root, "batch", "run.cmd", &["run.cmd"]);
    let registry = PluginRegistry::scan(&root);
    let launcher = registry.get("batch").unwrap().launcher().unwrap();
    fs::write(root.join("batch").join("run.cmd.exe"), b"").unwrap();

    let error = launcher.launch().err().expect("the launch is refused");
    assert!(error.to_string().contains("rescan"), "{error}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_unresolvable_command_is_not_reported_as_outside_the_directory() {
    use crate::plugin::registry::program_inside_dir;
    use std::io::{Error, ErrorKind};
    use std::path::PathBuf;

    let invalid = |reason: ProblemReason| match reason {
        ProblemReason::Manifest(ManifestError::Invalid(detail)) => detail,
        other => panic!("{other:?}"),
    };
    let dir = PathBuf::from("plugins").join("x");
    let denied = program_inside_dir(
        Ok(dir.clone()),
        Err(Error::from(ErrorKind::PermissionDenied)),
    )
    .unwrap_err();
    assert!(invalid(denied).contains("could not be resolved"));
    let outside =
        program_inside_dir(Ok(dir.clone()), Ok(PathBuf::from("elsewhere/run.exe"))).unwrap_err();
    assert!(invalid(outside).contains("outside the plugin directory"));
    assert_eq!(
        program_inside_dir(Ok(dir.clone()), Ok(dir.join("run.exe"))).unwrap(),
        dir.join("run.exe")
    );
}

#[test]
fn a_missing_plugins_dir_is_an_empty_registry() {
    let root = temp_test_dir("registry-missing");
    let registry = PluginRegistry::scan(&root.join("plugins"));
    assert!(registry.plugins().is_empty());
    assert!(registry.problems().is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_oversized_manifest_is_not_parsed() {
    let root = temp_test_dir("registry-oversized");
    let padding = " ".repeat(300 * 1024);
    let text = format!(
        "{}{padding}",
        manifest("big", json!([{ "id": "x", "extensions": ["xx"] }]))
    );
    install(&root, "big", &text, true);
    let registry = PluginRegistry::scan(&root);
    assert!(matches!(
        registry.problems()[0].reason,
        ProblemReason::Unreadable(ref reason) if reason.contains("larger")
    ));
    let _ = fs::remove_dir_all(&root);
}

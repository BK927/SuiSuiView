use super::temp_test_dir;
use crate::core::plugin::manifest::{ManifestError, SourceKind};
use crate::core::plugin::registry::{PluginRegistry, ProblemReason};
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
    let rar = json!([{ "id": "rar", "extensions": ["rar", "cbr"] }]);
    install_json(&root, "good.rar", &manifest("good.rar", rar));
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
        &manifest("zz.dup", json!([{ "id": "cbr", "extensions": ["cbr"] }])),
    );
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("notes.txt"), b"not a plugin").unwrap();

    let registry = PluginRegistry::scan(&root);

    let ids: Vec<_> = registry
        .plugins()
        .iter()
        .map(|plugin| plugin.id())
        .collect();
    assert_eq!(ids, ["good.rar", "remote"]);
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
            if claim == "extension cbr" && owner == "good.rar"
    ));

    let (plugin, source) = registry.source_for_extension(".CBR").unwrap();
    assert_eq!((plugin.id(), source.id.as_str()), ("good.rar", "rar"));
    assert!(registry.source_for_extension("zip").is_none());
    let (plugin, source) = registry.source_for_scheme("arca").unwrap();
    assert_eq!((plugin.id(), source.kind()), ("remote", SourceKind::Remote));

    let launcher = registry.get("good.rar").unwrap().launcher();
    assert_eq!(launcher.program, root.join("good.rar").join("plugin.exe"));
    assert_eq!(launcher.args, ["--stdio"]);
    assert_eq!(launcher.current_dir, root.join("good.rar"));

    let _ = fs::remove_dir_all(&root);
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

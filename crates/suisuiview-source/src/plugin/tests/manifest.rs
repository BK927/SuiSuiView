use crate::plugin::manifest::{
    unknown_fields, FilesystemAccess, LocalizedText, ManifestError, PluginManifest, SettingKind,
    SourceKind,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// An ACE/CBA reader for a book format SuiSuiView does not read itself
/// (the RAR example became built-in with the RAR reader).
fn example_manifest() -> Value {
    json!({
        "id": "example.unace",
        "name": "ACE/CBA",
        "version": "1.0.0",
        "protocol": "1",
        "command": "unace-plugin.exe",
        "args": [],
        "contributes": {
            "sources": [{ "id": "ace", "extensions": ["ace", "cba"] }],
            "catalogs": [],
            "settings": [{ "key": "unace_path", "type": "path", "title": "unace.exe" }]
        },
        "permissions": { "network": [], "filesystem": "opened-book", "spawn": ["unace.exe"] },
        "contentWarning": false
    })
}

fn parse(manifest: &Value) -> Result<PluginManifest, ManifestError> {
    PluginManifest::parse(&serde_json::to_vec(manifest).unwrap())
}

fn edited(edit: impl FnOnce(&mut Value)) -> Result<PluginManifest, ManifestError> {
    let mut manifest = example_manifest();
    edit(&mut manifest);
    parse(&manifest)
}

#[test]
fn the_example_manifest_parses() {
    let manifest = parse(&example_manifest()).unwrap();
    assert_eq!(manifest.id, "example.unace");
    assert_eq!(manifest.name.resolve("ko-KR"), "ACE/CBA");
    assert_eq!(
        manifest.contributes.sources[0].kind(),
        SourceKind::FileBacked
    );
    assert_eq!(manifest.contributes.settings[0].kind, SettingKind::Path);
    assert_eq!(
        manifest.permissions.filesystem,
        FilesystemAccess::OpenedBook
    );
    assert!(!manifest.content_warning);
    assert_eq!(
        manifest.command_path(std::path::Path::new("plugins/example.unace")),
        Some(std::path::Path::new("plugins/example.unace").join("unace-plugin.exe"))
    );
}

#[test]
fn a_remote_source_with_a_catalog_parses() {
    let manifest = parse(&json!({
        "id": "arca",
        "name": { "ko-KR": "아카라이브", "en": "arca.live" },
        "version": "0.1.0",
        "protocol": "1.0",
        "command": "bin/arca-plugin.exe",
        "contributes": {
            "sources": [{ "id": "post", "scheme": "arca" }],
            "catalogs": [{ "id": "aiart", "title": { "ko": "AI 그림", "en": "AI art" }, "source": "post" }],
            "settings": [
                { "key": "variant", "type": "enum", "title": "Image",
                  "options": [{ "value": "display", "title": "Display" }, { "value": "original", "title": "Original" }],
                  "default": "original" },
                { "key": "prefetch_pages", "type": "number", "title": "Prefetch", "min": 0, "max": 16, "default": 4 },
                { "key": "blur", "type": "bool", "title": "Blur", "default": true }
            ]
        },
        "permissions": { "network": ["arca.live", "*.arca.live"] },
        "contentWarning": true
    }))
    .unwrap();
    assert_eq!(manifest.name.resolve("en-US"), "arca.live");
    assert_eq!(manifest.contributes.sources[0].kind(), SourceKind::Remote);
    assert_eq!(
        manifest.contributes.catalogs[0].title.resolve("ko-KR"),
        "AI 그림"
    );
    assert_eq!(manifest.permissions.filesystem, FilesystemAccess::None);
    assert!(manifest.content_warning);
}

#[test]
fn unknown_fields_are_ignored_for_forward_compatibility() {
    let manifest = edited(|manifest| {
        manifest["homepage"] = json!("https://example.invalid");
        manifest["contributes"]["decoders"] = json!([{ "id": "future" }]);
    });
    assert!(manifest.is_ok(), "{manifest:?}");
}

#[test]
fn a_different_protocol_major_is_reported_separately() {
    assert_eq!(
        edited(|manifest| manifest["protocol"] = json!("2")).unwrap_err(),
        ManifestError::IncompatibleProtocol("2".into())
    );
    assert!(matches!(
        edited(|manifest| manifest["protocol"] = json!("one")),
        Err(ManifestError::Invalid(_))
    ));
}

#[test]
fn unclaimable_extensions_are_dropped_and_recorded() {
    let manifest = edited(|manifest| {
        manifest["contributes"]["sources"] = json!([
            { "id": "photos", "extensions": ["heic", "jxr", "nef", "avif", "png", "bpg"] },
            { "id": "books", "extensions": ["ace", "epub", "rar", "7z", "pdf"] }
        ]);
    })
    .unwrap();
    // A source left with no extensions is dropped.
    assert_eq!(manifest.contributes.sources.len(), 1);
    assert_eq!(manifest.contributes.sources[0].id, "books");
    let expected: Vec<String> = ["ace", "epub", "rar", "7z", "pdf"]
        .into_iter()
        .filter(|extension| suisuiview_foundation::formats::plugin_may_claim_extension(extension))
        .map(str::to_owned)
        .collect();
    assert_eq!(manifest.contributes.sources[0].extensions, expected);
    for extension in ["heic", "jxr", "nef", "avif", "png", "bpg"] {
        assert!(
            manifest
                .ignored_extensions
                .iter()
                .any(|ignored| ignored == extension),
            "{extension}: {:?}",
            manifest.ignored_extensions
        );
    }

    let only_images = edited(|manifest| {
        manifest["contributes"]["sources"] =
            json!([{ "id": "photos", "extensions": ["heic", "png"] }]);
    })
    .unwrap();
    assert!(only_images.contributes.sources.is_empty());
    assert_eq!(
        only_images.ignored_extensions,
        vec!["heic".to_owned(), "png".to_owned()]
    );
}

#[test]
fn built_in_archives_are_dropped_only_when_the_reader_exists() {
    for extension in ["7z", "cb7"] {
        let manifest = edited(|manifest| {
            manifest["contributes"]["sources"][0]["extensions"] = json!([extension, "ace"]);
        })
        .unwrap();
        let claimable = suisuiview_foundation::formats::plugin_may_claim_extension(extension);
        assert_eq!(
            manifest.contributes.sources[0].extensions,
            if claimable {
                vec![extension.to_owned(), "ace".to_owned()]
            } else {
                vec!["ace".to_owned()]
            },
            "{extension}"
        );
        assert_eq!(
            manifest
                .ignored_extensions
                .iter()
                .any(|ignored| ignored == extension),
            !claimable,
            "{extension}"
        );
    }

    let reader = suisuiview_foundation::formats::is_rar_book_extension("rar");
    for extension in ["rar", "cbr"] {
        let manifest = edited(|manifest| {
            manifest["contributes"]["sources"][0]["extensions"] = json!([extension, "ace"]);
        })
        .unwrap();
        assert_eq!(
            manifest.contributes.sources[0].extensions,
            if reader {
                vec!["ace".to_owned()]
            } else {
                vec![extension.to_owned(), "ace".to_owned()]
            },
            "{extension}"
        );
        assert_eq!(
            manifest
                .ignored_extensions
                .iter()
                .any(|ignored| ignored == extension),
            reader,
            "{extension}"
        );
    }
}

#[test]
fn malformed_or_repeated_extensions_are_still_rejected() {
    for extensions in [
        json!(["ace", ".ace"]),
        json!(["ace", "ACE"]),
        json!(["ace", "ace"]),
        json!(["ace", "heic", "heic"]),
        json!(["ace", ""]),
        json!(["ace", "seventeenlettersx"]),
    ] {
        let result = edited(|manifest| {
            manifest["contributes"]["sources"][0]["extensions"] = extensions.clone();
        });
        assert!(
            matches!(result, Err(ManifestError::Invalid(_))),
            "{extensions}: {result:?}"
        );
    }
}

#[test]
fn invalid_manifests_are_rejected() {
    let source = "/contributes/sources/0";
    let setting = "/contributes/settings/0";
    let cases: Vec<(&str, Value)> = vec![
        ("/id", json!("Upper")),
        ("/id", json!("")),
        ("/id", json!("a..b")),
        ("/id", json!(".hidden")),
        ("/id", json!("a/b")),
        ("/name", json!(" ")),
        ("/name", json!({})),
        ("/name", json!({ "en": "" })),
        ("/version", json!("")),
        ("/command", json!("../evil.exe")),
        ("/command", json!("C:\\evil.exe")),
        ("/command", json!("/usr/bin/evil")),
        ("/command", json!("bin/")),
        ("/command", json!("")),
        ("/args", json!(["a\u{0}b"])),
        (
            source,
            json!({ "id": "ace", "extensions": ["ace"], "scheme": "ace" }),
        ),
        (source, json!({ "id": "ace" })),
        (source, json!({ "id": "Ace", "extensions": ["ace"] })),
        (source, json!({ "id": "ace", "extensions": [".ace"] })),
        (source, json!({ "id": "ace", "extensions": ["ACE"] })),
        (source, json!({ "id": "ace", "extensions": ["ace", "ace"] })),
        (source, json!({ "id": "web", "scheme": "https" })),
        (source, json!({ "id": "web", "scheme": "Arca" })),
        (source, json!({ "id": "web", "scheme": "1arca" })),
        (
            source,
            json!({ "id": "ace", "extensions": ["ace"], "title": "" }),
        ),
        (
            setting,
            json!({ "key": "mode", "type": "enum", "title": "Mode" }),
        ),
        (
            setting,
            json!({ "key": "mode", "type": "enum", "title": "Mode",
                    "options": [{ "value": "a", "title": "A" }, { "value": "a", "title": "B" }] }),
        ),
        (
            setting,
            json!({ "key": "mode", "type": "enum", "title": "Mode",
                    "options": [{ "value": "a", "title": "A" }], "default": "b" }),
        ),
        (
            setting,
            json!({ "key": "on", "type": "bool", "title": "On", "default": "yes" }),
        ),
        (
            setting,
            json!({ "key": "n", "type": "number", "title": "N", "max": 3, "default": 4 }),
        ),
        (
            setting,
            json!({ "key": "n", "type": "number", "title": "N", "min": 5, "max": 3 }),
        ),
        (
            setting,
            json!({ "key": "s", "type": "string", "title": "S", "options": [{ "value": "a", "title": "A" }] }),
        ),
        (
            setting,
            json!({ "key": "Bad", "type": "string", "title": "S" }),
        ),
        (
            setting,
            json!({ "key": "s", "type": "color", "title": "S" }),
        ),
        (
            setting,
            json!({ "key": "s", "type": "string", "title": "" }),
        ),
        ("/permissions/network", json!(["Arca.live"])),
        ("/permissions/network", json!(["https://arca.live"])),
        ("/permissions/filesystem", json!("everything")),
        ("/permissions/spawn", json!([""])),
    ];
    for (pointer, value) in cases {
        let result = edited(|manifest| *manifest.pointer_mut(pointer).unwrap() = value.clone());
        assert!(
            matches!(result, Err(ManifestError::Invalid(_))),
            "{pointer} = {value}: {result:?}"
        );
    }
}

#[test]
fn structural_mistakes_are_rejected() {
    let repeated_extension = edited(|manifest| {
        manifest["contributes"]["sources"] = json!([
            { "id": "ace", "extensions": ["ace"] },
            { "id": "cba", "extensions": ["ace"] }
        ]);
    });
    let repeated_source = edited(|manifest| {
        manifest["contributes"]["sources"] = json!([
            { "id": "ace", "extensions": ["ace"] },
            { "id": "ace", "extensions": ["cba"] }
        ]);
    });
    let unknown_catalog_source = edited(|manifest| {
        manifest["contributes"]["catalogs"] =
            json!([{ "id": "all", "title": "All", "source": "nope" }]);
    });
    let repeated_setting = edited(|manifest| {
        manifest["contributes"]["settings"] = json!([
            { "key": "a", "type": "string", "title": "A" },
            { "key": "a", "type": "path", "title": "A" }
        ]);
    });
    for (label, result) in [
        ("repeated extension", repeated_extension),
        ("repeated source", repeated_source),
        ("unknown catalog source", unknown_catalog_source),
        ("repeated setting", repeated_setting),
    ] {
        assert!(
            matches!(result, Err(ManifestError::Invalid(_))),
            "{label}: {result:?}"
        );
    }
}

#[test]
fn localized_text_falls_back_from_exact_tag_to_language_to_english() {
    let text = LocalizedText::Localized(BTreeMap::from([
        ("en".to_owned(), "Art".to_owned()),
        ("ja".to_owned(), "絵".to_owned()),
        ("ko-KR".to_owned(), "그림".to_owned()),
    ]));
    assert_eq!(text.resolve("ko-KR"), "그림");
    assert_eq!(text.resolve("KO-kr"), "그림");
    assert_eq!(text.resolve("ko"), "그림");
    assert_eq!(text.resolve("ja-JP"), "絵");
    assert_eq!(text.resolve("fr-FR"), "Art");

    let without_english = LocalizedText::Localized(BTreeMap::from([
        ("zh".to_owned(), "画".to_owned()),
        ("ja".to_owned(), "絵".to_owned()),
    ]));
    assert_eq!(without_english.resolve("fr"), "絵");
    assert_eq!(LocalizedText::Plain("RAR".into()).resolve("ko-KR"), "RAR");
}

#[test]
fn actions_parse_and_reject_bad_entries() {
    let manifest = edited(|manifest| {
        manifest["contributes"]["actions"] = json!([
            { "id": "login", "title": { "ko-KR": "로그인", "en": "Log in" } },
            { "id": "logout", "title": "Log out" }
        ]);
    })
    .unwrap();
    let actions = &manifest.contributes.actions;
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].title.resolve("ko-KR"), "로그인");

    for bad in [
        json!([{ "id": "Login", "title": "x" }]),
        json!([{ "id": "login", "title": "" }]),
        json!([{ "id": "a", "title": "x" }, { "id": "a", "title": "y" }]),
        json!([{ "title": "no id" }]),
    ] {
        let result = edited(|manifest| manifest["contributes"]["actions"] = bad.clone());
        assert!(
            matches!(result, Err(ManifestError::Invalid(_))),
            "{bad}: {result:?}"
        );
    }
}

#[test]
fn unknown_fields_reports_nested_typos_and_ignores_free_form_maps() {
    assert!(unknown_fields(&serde_json::to_vec(&example_manifest()).unwrap()).is_empty());

    let mut full = json!({
        "id": "example.full",
        "name": { "en": "Full", "ko-KR": "전체", "ja": "全部" },
        "version": "1.0.0",
        "protocol": "1",
        "description": { "en": "Desc", "ko": "설명" },
        "homepage": "https://example.com/full",
        "command": "bin/plugin.exe",
        "args": ["--serve"],
        "contributes": {
            "sources": [{
                "id": "post",
                "title": { "en": "Post", "ko": "글" },
                "scheme": "demo"
            }],
            "catalogs": [{
                "id": "all",
                "title": { "en": "All", "ko": "전체" },
                "source": "post"
            }],
            "settings": [{
                "key": "variant",
                "type": "enum",
                "title": { "en": "Image", "ko": "화질" },
                "options": [
                    { "value": "display", "title": { "en": "Display", "ko": "표시" } },
                    { "value": "original", "title": "Original" }
                ],
                "default": "original"
            }],
            "actions": [{
                "id": "login",
                "title": { "en": "Log in", "ko-KR": "로그인" }
            }],
            "pageTools": [{
                "id": "upscale",
                "title": { "en": "Upscale", "ko": "확대" },
                "kind": "upscale",
                "scales": [2],
                "run": ["{in}", "{out}"]
            }]
        },
        "permissions": {
            "network": ["example.com"],
            "filesystem": "opened-book",
            "spawn": ["helper.exe"]
        },
        "contentWarning": false
    });
    assert!(parse(&full).is_ok());
    assert!(unknown_fields(&serde_json::to_vec(&full).unwrap()).is_empty());

    full["$schema"] = json!("https://example.com/schema.json");
    full["homepge"] = json!("x");
    full["permissions"]["netwrok"] = json!(["example.com"]);
    full["contributes"]["source"] = json!([]);
    full["contributes"]["sources"][0]["schem"] = json!("demo");
    full["contributes"]["catalogs"][0]["sources"] = json!("post");
    full["contributes"]["settings"][0]["label"] = json!("x");
    full["contributes"]["settings"][0]["options"][0]["label"] = json!("x");
    full["contributes"]["actions"][0]["label"] = json!("x");
    full["contributes"]["pageTools"][0]["scale"] = json!(2);

    assert!(parse(&full).is_ok());
    assert_eq!(
        unknown_fields(&serde_json::to_vec(&full).unwrap()),
        [
            "homepge",
            "permissions.netwrok",
            "contributes.source",
            "contributes.sources.schem",
            "contributes.catalogs.sources",
            "contributes.settings.label",
            "contributes.settings.options.label",
            "contributes.actions.label",
            "contributes.pageTools.scale",
        ]
    );
}

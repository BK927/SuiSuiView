use crate::core::plugin::locator::{is_virtual_book_path, RemoteBookLocation};
use crate::core::source::{classify_path, SourceKind};
use std::path::{Component, Path};

fn location(locator: &str) -> RemoteBookLocation {
    RemoteBookLocation {
        plugin_id: "arca".into(),
        source_id: "post".into(),
        locator: locator.into(),
    }
}

#[test]
fn virtual_paths_round_trip_any_locator() {
    for locator in [
        "aiart/190502739",
        "a b?c=d&e#f",
        "한글/제목",
        "100%",
        "C:\\x:y*z",
    ] {
        let original = location(locator);
        let path = original.to_path();
        assert!(is_virtual_book_path(&path));
        assert_eq!(
            RemoteBookLocation::parse(&path),
            Some(original),
            "{locator}"
        );
    }
}

#[test]
fn the_encoded_locator_is_one_path_component_without_windows_reserved_characters() {
    let path = location("aiart/190502739?p=2").to_path();
    let text = path.to_str().unwrap();
    assert_eq!(text, "suisui-plugin:arca/post/aiart%2F190502739%3Fp%3D2");
    let encoded = text.rsplit('/').next().unwrap();
    assert!(!encoded.contains(['\\', ':', '*', '?', '"', '<', '>', '|']));
    assert!(path
        .components()
        .all(|component| matches!(component, Component::Normal(_))));
}

#[test]
fn malformed_virtual_paths_are_rejected() {
    for text in [
        "suisui-plugin:",
        "suisui-plugin:arca",
        "suisui-plugin:arca/post",
        "suisui-plugin:arca/post/",
        "suisui-plugin:/post/x",
        "suisui-plugin:arca/post/%zz",
        "suisui-plugin:arca/post/%e",
        "C:\\books\\a.cbz",
    ] {
        assert_eq!(RemoteBookLocation::parse(Path::new(text)), None, "{text}");
    }
    assert!(!is_virtual_book_path(Path::new("C:\\suisui-plugin:x")));
}

#[test]
fn virtual_paths_classify_as_remote_plugin_books_without_touching_the_disk() {
    let path = location("aiart/1").to_path();
    assert_eq!(classify_path(&path), SourceKind::PluginRemote);
}

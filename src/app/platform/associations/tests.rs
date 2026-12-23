use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct MemoryRegistry {
    values: BTreeMap<(String, String), Value>,
    writes: usize,
    fail_at: Option<usize>,
}
impl Registry for MemoryRegistry {
    fn read(&self, key: &str, name: &str) -> Result<Option<Value>, String> {
        Ok(self.values.get(&(key.into(), name.into())).cloned())
    }
    fn write(&mut self, key: &str, name: &str, value: Option<&Value>) -> Result<(), String> {
        self.writes += 1;
        if self.fail_at == Some(self.writes) {
            return Err("injected write failure".into());
        }
        let key = (key.into(), name.into());
        if let Some(value) = value {
            self.values.insert(key, value.clone());
        } else {
            self.values.remove(&key);
        }
        Ok(())
    }
}

#[test]
fn invalid_extensions_are_rejected_before_mutation() {
    let context = Context::for_executable(Path::new("C:\\Viewer\\suisuiview.exe"), false).unwrap();
    for invalid in ["", "jpg\\shell", "a\0b", "png\"", "not-supported"] {
        assert!(plan(&context, &[invalid], &["png", "cbz"]).is_err());
    }
}

#[test]
fn failure_restores_all_original_values_at_every_write_boundary() {
    let context =
        Context::for_executable(Path::new("C:\\한글 경로\\suisuiview.exe"), false).unwrap();
    let first = plan(&context, &["png"], &["png", "cbz"]).unwrap();
    let second = plan(&context, &["cbz"], &["png", "cbz"]).unwrap();
    for failure in 1..=second.len() {
        let mut registry = MemoryRegistry::default();
        apply(&mut registry, &first).unwrap();
        let before = registry.values.clone();
        registry.fail_at = Some(registry.writes + failure);
        assert!(apply(&mut registry, &second).is_err());
        assert_eq!(registry.values, before, "failed write {failure}");
    }
}

#[test]
fn installed_and_multiple_portable_copies_preserve_each_other_and_user_choice() {
    let installed =
        Context::for_executable(Path::new("C:\\Program Files\\suisuiview.exe"), true).unwrap();
    let portable =
        Context::for_executable(Path::new("C:\\한글 폴더\\suisuiview.exe"), false).unwrap();
    let other = Context::for_executable(Path::new("D:\\copy\\suisuiview.exe"), false).unwrap();
    assert_ne!(portable.id, other.id);
    let mut registry = MemoryRegistry::default();
    let user_choice = (
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.png\\UserChoice".into(),
        "ProgId".into(),
    );
    registry
        .values
        .insert(user_choice.clone(), Value::string("Other.App"));
    for context in [&installed, &portable, &other] {
        apply(
            &mut registry,
            &plan(context, &["png"], &["png", "zip"]).unwrap(),
        )
        .unwrap();
    }
    let command = registry
        .read(
            &format!(
                "Software\\Classes\\{}.png\\shell\\open\\command",
                portable.id
            ),
            "",
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        command.as_string().unwrap(),
        "\"C:\\한글 폴더\\suisuiview.exe\" \"%1\""
    );
    assert!(registry
        .read(
            "Software\\Classes\\.png\\OpenWithProgids",
            &format!("{}.png", portable.id)
        )
        .unwrap()
        .is_some());
    apply(
        &mut registry,
        &plan(&installed, &[], &["png", "zip"]).unwrap(),
    )
    .unwrap();
    assert!(registry
        .read(REGISTERED_APPS, &installed.id)
        .unwrap()
        .is_none());
    assert!(registry
        .read(REGISTERED_APPS, &portable.id)
        .unwrap()
        .is_some());
    assert!(registry.read(REGISTERED_APPS, &other.id).unwrap().is_some());
    assert_eq!(registry.values[&user_choice], Value::string("Other.App"));
}

#[test]
fn turning_a_type_off_leaves_the_value_that_setup_owns() {
    let known = ["png", "zip"];
    for (installed, kept) in [(true, true), (false, false)] {
        let context =
            Context::for_executable(Path::new("C:\\Viewer\\suisuiview.exe"), installed).unwrap();
        let prog_id = format!("{}.png", context.id);
        let mut registry = MemoryRegistry::default();
        apply(&mut registry, &plan(&context, &["png"], &known).unwrap()).unwrap();
        apply(&mut registry, &plan(&context, &["zip"], &known).unwrap()).unwrap();

        // Without its ProgID, Windows ignores the value that stays.
        assert!(!registry
            .values
            .keys()
            .any(|(key, _)| key.starts_with(&format!("Software\\Classes\\{prog_id}"))));
        let open_with = registry
            .read("Software\\Classes\\.png\\OpenWithProgids", &prog_id)
            .unwrap();
        assert_eq!(open_with.is_some(), kept, "installed: {installed}");
        assert_eq!(
            registered_extensions_in(&registry, &context, &known).unwrap(),
            vec![".zip".to_owned()]
        );
    }
}

#[test]
fn windows_registry_round_trip_uses_only_a_unique_test_root() {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW, HKEY_CURRENT_USER};
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = format!("Software\\SuiSuiViewTests\\{}-{stamp}", std::process::id());
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let wide: Vec<_> = self.0.encode_utf16().chain([0]).collect();
            // The shared parent goes too; RegDeleteKeyW refuses while another
            // run still has a subkey there.
            let parent: Vec<_> = "Software\\SuiSuiViewTests"
                .encode_utf16()
                .chain([0])
                .collect();
            unsafe {
                RegDeleteTreeW(HKEY_CURRENT_USER, wide.as_ptr());
                RegDeleteKeyW(HKEY_CURRENT_USER, parent.as_ptr());
            }
        }
    }
    let _cleanup = Cleanup(root.clone());
    let context =
        Context::for_executable(Path::new("C:\\한글 경로\\suisuiview.exe"), false).unwrap();
    let scoped = |selected: &[&str]| {
        plan(&context, selected, &["png", "cbz"])
            .unwrap()
            .into_iter()
            .map(|mut c| {
                c.key = format!("{root}\\{}", c.key);
                c
            })
            .collect::<Vec<_>>()
    };
    let changes = scoped(&["png", "cbz"]);
    let mut registry = WindowsRegistry;
    apply(&mut registry, &changes).unwrap();
    for change in &changes {
        assert_eq!(
            registry.read(&change.key, &change.name).unwrap(),
            change.value
        );
    }
    apply(&mut registry, &scoped(&[])).unwrap();
    for change in &changes {
        assert!(registry.read(&change.key, &change.name).unwrap().is_none());
    }
}

#[test]
fn registered_extensions_read_back_only_this_copys_selection() {
    let portable = Context::for_executable(Path::new("C:\\Viewer\\suisuiview.exe"), false).unwrap();
    let other = Context::for_executable(Path::new("D:\\copy\\suisuiview.exe"), false).unwrap();
    let known = ["png", "jpg", "cbz"];
    let mut registry = MemoryRegistry::default();
    apply(&mut registry, &plan(&portable, &["png"], &known).unwrap()).unwrap();
    apply(&mut registry, &plan(&other, &["cbz"], &known).unwrap()).unwrap();

    let registered = registered_extensions_in(&registry, &portable, &known).unwrap();

    assert_eq!(registered, vec![".png".to_owned()]);
}

#[test]
fn default_apps_uri_opens_the_apps_own_page_only_when_windows_lists_it() {
    assert_eq!(
        default_apps_uri(Some("BK927.SuiSuiView_abc!SuiSuiView"), None),
        "ms-settings:defaultapps?registeredAUMID=BK927.SuiSuiView_abc!SuiSuiView"
    );
    assert_eq!(
        default_apps_uri(None, Some("SuiSuiView.Installed")),
        "ms-settings:defaultapps?registeredAppUser=SuiSuiView.Installed"
    );
    assert_eq!(default_apps_uri(None, None), "ms-settings:defaultapps");
}

#[test]
fn windows_store_product_uri_accepts_only_alphanumeric_ids() {
    assert_eq!(
        windows_store_product_uri("9PMMSR1CGPWG").as_deref(),
        Some("ms-windows-store://pdp/?ProductId=9PMMSR1CGPWG")
    );
    assert_eq!(
        windows_store_web_url("9PMMSR1CGPWG").as_deref(),
        Some("https://apps.microsoft.com/detail/9PMMSR1CGPWG")
    );
    assert_eq!(windows_store_product_uri(""), None);
    assert_eq!(windows_store_product_uri("9PMM&bad=1"), None);
    assert_eq!(windows_store_product_uri("9PMM /c calc"), None);
    assert_eq!(windows_store_web_url("9PMM /c calc"), None);
}

#[test]
fn association_belongs_to_this_copy_by_prog_id_aumid_or_executable() {
    let installed = OwnIdentity {
        prog_id_prefix: Some("SuiSuiView.Installed.".to_owned()),
        app_user_model_id: None,
        executable: Some(
            r"C:\Users\me\AppData\Local\Programs\SuiSuiView\suisuiview.exe".to_owned(),
        ),
    };
    let owner = |prog_id: &str, executable: &str| AssociationOwner {
        prog_id: Some(prog_id.to_owned()),
        app_id: None,
        executable: Some(executable.to_owned()),
    };
    assert!(installed.owns(&owner("suisuiview.installed.jpg", r"C:\Windows\other.exe")));
    assert!(installed.owns(&owner(
        "Some.Other.Prog",
        r"c:\users\me\appdata\local\programs\suisuiview\SuiSuiView.exe"
    )));
    // Another copy's namespace, the bare prefix and Photos are not this copy.
    assert!(!installed.owns(&owner(
        "SuiSuiView.Portable.0123456789abcdef.jpg",
        r"D:\copy\suisuiview.exe"
    )));
    assert!(!installed.owns(&owner("SuiSuiView.Installed.", r"D:\x.exe")));
    assert!(!installed.owns(&owner("AppX43hnxtbyyps62jhe9sqpdzxn1790zetc", r"D:\x.exe")));
    assert!(!installed.owns(&AssociationOwner::default()));

    let packaged = OwnIdentity {
        prog_id_prefix: None,
        app_user_model_id: Some("BK927.SuiSuiView_abc!SuiSuiView".to_owned()),
        executable: None,
    };
    assert!(packaged.owns(&AssociationOwner {
        prog_id: Some("AppXabc".to_owned()),
        app_id: Some("bk927.suisuiview_ABC!SuiSuiView".to_owned()),
        executable: None,
    }));
    assert!(!packaged.owns(&AssociationOwner {
        prog_id: Some("AppXabc".to_owned()),
        app_id: Some("Microsoft.Windows.Photos_8wekyb3d8bbwe!App".to_owned()),
        executable: None,
    }));
}

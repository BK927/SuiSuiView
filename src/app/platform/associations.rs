//! Per-user registration. Each installation owns a distinct namespace; UserChoice
//! and extension defaults are deliberately outside the write set.
use std::collections::BTreeSet;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

mod registry;
use registry::{Registry, Value, WindowsRegistry};

const INSTALLER_KEY: &str = "Software\\BK927\\SuiSuiView\\Installer";
const REGISTERED_APPS: &str = "Software\\RegisteredApplications";

struct Context {
    id: String,
    executable: String,
    /// The MSI edition, whose `OpenWithProgids` values belong to setup.
    installed: bool,
}

impl Context {
    fn current() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let location = WindowsRegistry
            .read(INSTALLER_KEY, "InstallLocation")?
            .and_then(|v| v.as_string())
            .map(PathBuf::from);
        let installed = location.as_deref().and_then(|p| p.canonicalize().ok())
            == exe.parent().and_then(|p| p.canonicalize().ok());
        Self::for_executable(&exe, location.is_some() && installed)
    }

    fn for_executable(exe: &Path, installed: bool) -> Result<Self, String> {
        let executable = exe
            .to_str()
            .ok_or("Executable path is not valid Unicode")?
            .to_owned();
        if executable.contains(['"', '\0']) {
            return Err("Invalid executable path".into());
        }
        let id = if installed {
            "SuiSuiView.Installed".to_owned()
        } else {
            let hash = blake3::hash(executable.to_lowercase().as_bytes()).to_hex();
            format!("SuiSuiView.Portable.{}", &hash[..16])
        };
        Ok(Self {
            id,
            executable,
            installed,
        })
    }

    fn capabilities(&self) -> String {
        format!(
            "Software\\BK927\\SuiSuiView\\Associations\\{}\\Capabilities",
            self.id
        )
    }
}

#[derive(Clone)]
struct Change {
    key: String,
    name: String,
    value: Option<Value>,
}

fn normalize(extension: &str) -> Result<String, String> {
    let extension = extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if extension.is_empty()
        || !extension
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!("Invalid file extension: {extension}"));
    }
    Ok(format!(".{extension}"))
}

fn plan(context: &Context, selected: &[&str], known: &[&str]) -> Result<Vec<Change>, String> {
    let known: BTreeSet<_> = known
        .iter()
        .map(|e| normalize(e))
        .collect::<Result<_, _>>()?;
    let selected: BTreeSet<_> = selected
        .iter()
        .map(|e| normalize(e))
        .collect::<Result<_, _>>()?;
    if !selected.is_subset(&known) {
        return Err("Unsupported file extension selected".into());
    }
    let active = !selected.is_empty();
    let capabilities = context.capabilities();
    let mut changes = Vec::new();
    let mut add = |key: String, name: &str, value: String, enabled: bool| {
        changes.push(Change {
            key,
            name: name.into(),
            value: enabled.then(|| Value::string(&value)),
        });
    };
    for (name, value) in [
        ("ApplicationName", "SuiSuiView".to_owned()),
        (
            "ApplicationDescription",
            "Image and comic viewer".to_owned(),
        ),
        ("ApplicationIcon", format!("\"{}\",0", context.executable)),
        ("OwnedExecutable", context.executable.clone()),
    ] {
        add(capabilities.clone(), name, value, active);
    }
    for extension in known {
        let enabled = selected.contains(&extension);
        let prog_id = format!("{}.{}", context.id, &extension[1..]);
        let class = format!("Software\\Classes\\{prog_id}");
        add(
            format!("{capabilities}\\FileAssociations"),
            &extension,
            prog_id.clone(),
            enabled,
        );
        // Setup writes this value for every known type and removes it on
        // uninstall, so the installed copy never deletes it. Windows lists a
        // type only while its ProgID exists; deleting that turns it off.
        if enabled || !context.installed {
            add(
                format!("Software\\Classes\\{extension}\\OpenWithProgids"),
                &prog_id,
                String::new(),
                enabled,
            );
        }
        add(
            class.clone(),
            "",
            format!("SuiSuiView {} file", &extension[1..]),
            enabled,
        );
        add(
            class.clone(),
            "FriendlyTypeName",
            format!("SuiSuiView {} file", &extension[1..]),
            enabled,
        );
        add(
            format!("{class}\\DefaultIcon"),
            "",
            format!("\"{}\",0", context.executable),
            enabled,
        );
        add(
            format!("{class}\\shell\\open\\command"),
            "",
            format!("\"{}\" \"%1\"", context.executable),
            enabled,
        );
    }
    // Publish the complete candidate only after its commands have been written.
    add(REGISTERED_APPS.into(), &context.id, capabilities, active);
    Ok(changes)
}

fn apply(registry: &mut impl Registry, changes: &[Change]) -> Result<(), String> {
    // Read every original value before the first mutation, including its type.
    let before = changes
        .iter()
        .map(|c| registry.read(&c.key, &c.name))
        .collect::<Result<Vec<_>, _>>()?;
    for (index, change) in changes.iter().enumerate() {
        if let Err(error) = registry.write(&change.key, &change.name, change.value.as_ref()) {
            let mut recovery_errors = Vec::new();
            for (change, original) in changes[..=index].iter().zip(&before).rev() {
                if let Err(e) = registry.write(&change.key, &change.name, original.as_ref()) {
                    recovery_errors.push(e);
                }
            }
            registry.remove_empty_keys(changes);
            return Err(if recovery_errors.is_empty() {
                error
            } else {
                format!(
                    "{error}; registry rollback also failed: {}",
                    recovery_errors.join("; ")
                )
            });
        }
    }
    registry.remove_empty_keys(changes);
    Ok(())
}

fn write_registration(
    registry: &mut impl Registry,
    context: &Context,
    selected: &[&str],
    known: &[&str],
) -> Result<(), String> {
    let changes = plan(context, selected, known)?;
    if let Some(owner) = registry
        .read(&context.capabilities(), "OwnedExecutable")?
        .and_then(|v| v.as_string())
    {
        if !owner.eq_ignore_ascii_case(&context.executable) {
            return Err("This file registration belongs to a different executable".into());
        }
    }
    apply(registry, &changes)?;
    Ok(())
}

fn update(selected: &[&str], known: &[&str]) -> Result<(), String> {
    // Invalid requests must fail before reading or changing registrations.
    for extension in selected.iter().chain(known) {
        normalize(extension)?;
    }
    let context = Context::current()?;
    write_registration(&mut WindowsRegistry, &context, selected, known)?;
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
    Ok(())
}

pub(in crate::app) fn register_file_associations(
    selected: &[&str],
    known: &[&str],
) -> Result<usize, String> {
    update(selected, known)?;
    Ok(selected
        .iter()
        .map(|e| normalize(e))
        .collect::<Result<BTreeSet<_>, _>>()?
        .len())
}

pub(in crate::app) fn unregister_file_associations(known: &[&str]) -> Result<(), String> {
    update(&[], known)
}

/// Extensions this copy currently registers, so the settings page can show the
/// real registration instead of the defaults.
pub(in crate::app) fn registered_file_extensions(known: &[&str]) -> Result<Vec<String>, String> {
    registered_extensions_in(&WindowsRegistry, &Context::current()?, known)
}

fn registered_extensions_in(
    registry: &impl Registry,
    context: &Context,
    known: &[&str],
) -> Result<Vec<String>, String> {
    let associations = format!("{}\\FileAssociations", context.capabilities());
    let mut registered = Vec::new();
    for extension in known
        .iter()
        .filter_map(|extension| normalize(extension).ok())
    {
        if registry.read(&associations, &extension)?.is_some() {
            registered.push(extension);
        }
    }
    Ok(registered)
}

/// The general Default Apps page, for a copy Windows does not list as an app.
const DEFAULT_APPS_PAGE: &str = "ms-settings:defaultapps";

pub(in crate::app) fn open_windows_default_apps_for_suisuiview() -> Result<(), String> {
    let aumid = super::packaged_app_user_model_id();
    let registered_name = match aumid {
        Some(_) => None,
        None => {
            let context = Context::current()?;
            WindowsRegistry
                .read(REGISTERED_APPS, &context.id)?
                .is_some()
                .then_some(context.id)
        }
    };
    let target = default_apps_uri(aumid.as_deref(), registered_name.as_deref());
    Command::new("explorer.exe")
        .arg(target)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(in crate::app) fn open_windows_store_product(product_id: &str) -> Result<(), String> {
    let uri = windows_store_product_uri(product_id)
        .ok_or_else(|| format!("invalid Microsoft Store product id: {product_id}"))?;
    if shell_open_uri(&uri).is_ok() {
        return Ok(());
    }
    let web_url = windows_store_web_url(product_id)
        .ok_or_else(|| format!("invalid Microsoft Store product id: {product_id}"))?;
    shell_open_uri(&web_url)
}

fn shell_open_uri(uri: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let operation = wide("open");
    let target = wide(uri);
    // `explorer.exe` treats some `ms-windows-store://` URIs as a fallback folder
    // launch (opening Documents). `ShellExecuteW` dispatches the registered URI
    // protocol handler directly to Microsoft Store.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {result}"))
    }
}

fn windows_store_product_uri(product_id: &str) -> Option<String> {
    if product_id.is_empty() || !product_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("ms-windows-store://pdp/?ProductId={product_id}"))
}

fn windows_store_web_url(product_id: &str) -> Option<String> {
    if product_id.is_empty() || !product_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("https://apps.microsoft.com/detail/{product_id}"))
}

/// The Settings page that lists SuiSuiView's file types. A packaged app is
/// registered through its manifest under its AUMID; the MSI and the ZIP
/// edition register under `HKCU\Software\RegisteredApplications`. A copy that
/// is not registered has no page of its own, so it gets the general one.
fn default_apps_uri(packaged_aumid: Option<&str>, registered_name: Option<&str>) -> String {
    match (packaged_aumid, registered_name) {
        (Some(aumid), _) => format!("{DEFAULT_APPS_PAGE}?registeredAUMID={aumid}"),
        (None, Some(name)) => format!("{DEFAULT_APPS_PAGE}?registeredAppUser={name}"),
        (None, None) => DEFAULT_APPS_PAGE.to_owned(),
    }
}

/// What Windows currently opens a file type with. Read-only: AssocQueryString
/// resolves the user's choice without admin rights and without changing it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AssociationOwner {
    prog_id: Option<String>,
    app_id: Option<String>,
    executable: Option<String>,
}

/// How this copy appears in an association: its ProgID namespace for the MSI
/// and ZIP editions, its AUMID for the Store edition, and its executable.
struct OwnIdentity {
    prog_id_prefix: Option<String>,
    app_user_model_id: Option<String>,
    executable: Option<String>,
}

impl OwnIdentity {
    fn current() -> Self {
        let aumid = super::packaged_app_user_model_id();
        let context = Context::current().ok();
        Self {
            prog_id_prefix: match aumid {
                Some(_) => None,
                None => context.as_ref().map(|context| format!("{}.", context.id)),
            },
            app_user_model_id: aumid,
            executable: context.map(|context| context.executable),
        }
    }

    fn owns(&self, owner: &AssociationOwner) -> bool {
        let prog_id_matches = owner
            .prog_id
            .as_ref()
            .zip(self.prog_id_prefix.as_ref())
            .is_some_and(|(prog_id, prefix)| {
                prog_id.len() > prefix.len()
                    && prog_id.is_char_boundary(prefix.len())
                    && prog_id[..prefix.len()].eq_ignore_ascii_case(prefix)
            });
        let app_id_matches = owner
            .app_id
            .as_ref()
            .zip(self.app_user_model_id.as_ref())
            .is_some_and(|(owner, ours)| owner.eq_ignore_ascii_case(ours));
        let executable_matches = owner
            .executable
            .as_ref()
            .zip(self.executable.as_ref())
            .is_some_and(|(owner, ours)| same_executable(owner, ours));
        prog_id_matches || app_id_matches || executable_matches
    }
}

fn same_executable(left: &str, right: &str) -> bool {
    let normalize = |path: &str| {
        crate::core::package::strip_verbatim_prefix(Path::new(path.trim_matches('"')))
            .to_string_lossy()
            .to_lowercase()
    };
    normalize(left) == normalize(right)
}

/// The extensions among `extensions` that Windows does not open with this copy
/// of SuiSuiView. Reads the current associations only; it never changes them.
pub(in crate::app) fn extensions_not_defaulted(extensions: &[String]) -> Vec<String> {
    let identity = OwnIdentity::current();
    extensions
        .iter()
        .filter(|extension| !identity.owns(&association_owner(extension)))
        .cloned()
        .collect()
}

/// Opens `path` with the app Windows opens its type with. When that app is
/// this copy of SuiSuiView, Windows' Open with dialog asks instead, so the
/// page does not come straight back here; the dialog never offers to change
/// the default. Call from a worker thread: the shell may block, and it needs
/// COM on the calling thread.
pub(in crate::app) fn open_with_default_app(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::{
        SHOpenWithDialog, ShellExecuteExW, OAIF_EXEC, OAIF_HIDE_REGISTRATION, OPENASINFO,
        SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    /// HRESULT_FROM_WIN32(ERROR_CANCELLED): the user closed the dialog.
    const CANCELLED: i32 = 0x8007_04C7_u32 as i32;

    let opens_here = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            OwnIdentity::current().owns(&association_owner(&format!(".{extension}")))
        });
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: COM is initialized for this thread only and balanced below.
    let com = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let result = if opens_here {
        let info = OPENASINFO {
            pcszFile: file.as_ptr(),
            pcszClass: std::ptr::null(),
            oaifInFlags: OAIF_EXEC | OAIF_HIDE_REGISTRATION,
        };
        // SAFETY: `info` and the NUL-terminated path outlive the call.
        let hr = unsafe { SHOpenWithDialog(std::ptr::null_mut(), &info) };
        if hr >= 0 || hr == CANCELLED {
            Ok(())
        } else {
            Err(format!("HRESULT 0x{:08X}", hr as u32))
        }
    } else {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            lpFile: file.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: `info` is initialized and the path outlives the call.
        if unsafe { ShellExecuteExW(&mut info) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    };
    if com >= 0 {
        // SAFETY: balances the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}

fn association_owner(extension: &str) -> AssociationOwner {
    use windows_sys::Win32::UI::Shell::{ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, ASSOCSTR_PROGID};
    AssociationOwner {
        prog_id: assoc_query_string(extension, ASSOCSTR_PROGID),
        app_id: assoc_query_string(extension, ASSOCSTR_APPID),
        executable: assoc_query_string(extension, ASSOCSTR_EXECUTABLE),
    }
}

fn assoc_query_string(
    extension: &str,
    kind: windows_sys::Win32::UI::Shell::ASSOCSTR,
) -> Option<String> {
    use windows_sys::Win32::UI::Shell::{
        AssocQueryStringW, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE,
    };
    let extension: Vec<u16> = extension.encode_utf16().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 2048];
    let mut length = buffer.len() as u32;
    // SAFETY: both strings are NUL-terminated and `length` is the buffer size
    // in characters; NOTRUNCATE makes a too-small buffer fail instead.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN | ASSOCF_NOTRUNCATE,
            kind,
            extension.as_ptr(),
            std::ptr::null(),
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if result < 0 {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let value = String::from_utf16_lossy(&buffer[..end]);
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests;

use super::ui;
use arboard::{Clipboard, ImageData as ClipboardImageData};
use egui::epaint::ColorImage;
use egui::{self, FontData, FontDefinitions, FontFamily};
use std::borrow::Cow;
#[cfg(target_os = "windows")]
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
const RESTART_BYPASS_SINGLE_INSTANCE_ENV: &str = "SUISUIVIEW_RESTART_BYPASS_SINGLE_INSTANCE";
const GPU_DEMOTION_GLOW_RESTART_ENV: &str = "SUISUIVIEW_GPU_DEMOTION_GLOW_RESTART";

pub(in crate::app) fn install_app_fonts(ctx: &egui::Context) {
    static REGULAR: OnceLock<Option<SystemFont>> = OnceLock::new();
    static BOLD: OnceLock<Option<SystemFont>> = OnceLock::new();
    let regular = REGULAR.get_or_init(|| map_first_font(korean_font_candidates()));
    let bold = BOLD.get_or_init(|| map_first_font(korean_bold_font_candidates()));

    let mut fonts = FontDefinitions::default();
    for font in [regular, bold].into_iter().flatten() {
        let data = FontData::from_static(font.bytes);
        fonts.font_data.insert(font.name.clone(), Arc::new(data));
    }
    if let Some(regular) = regular {
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let faces = fonts.families.entry(family).or_default();
            faces.push(regular.name.clone());
        }
    }
    // Always there, whatever the system has: egui panics on an unknown family.
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (family, faces) in [
        (ui::fonts::TEXT_FONT, vec![regular]),
        (ui::fonts::BOLD_FONT, vec![bold, regular]),
    ] {
        let mut faces: Vec<String> = faces
            .into_iter()
            .flatten()
            .map(|font| font.name.clone())
            .collect();
        faces.extend(fallback.iter().cloned());
        fonts
            .families
            .insert(FontFamily::Name(family.into()), faces);
    }
    install_icon_font(
        &mut fonts,
        ui::icons::REGULAR_FONT,
        include_bytes!("../../assets/fonts/FluentSystemIcons-Regular.ttf"),
    );
    install_icon_font(
        &mut fonts,
        ui::icons::FILLED_FONT,
        include_bytes!("../../assets/fonts/FluentSystemIcons-Filled.ttf"),
    );
    ctx.set_fonts(fonts);
}

fn install_icon_font(fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]) {
    fonts
        .font_data
        .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    fonts
        .families
        .insert(FontFamily::Name(name.into()), vec![name.to_owned()]);
}

pub(in crate::app) struct SystemFont {
    pub(in crate::app) name: String,
    pub(in crate::app) bytes: &'static [u8],
}

pub(in crate::app) fn map_first_font(candidates: Vec<PathBuf>) -> Option<SystemFont> {
    candidates.into_iter().find_map(|path| {
        Some(SystemFont {
            name: format!(
                "suisuiview-cjk-{}",
                sanitize_font_name(&path.to_string_lossy())
            ),
            bytes: map_font(&path)?,
        })
    })
}

/// A Korean font is over 10 MB. Mapped, only the glyphs that are drawn come
/// into memory; bytes read into a `Vec` stay there twice, because egui copies
/// them. The map is kept until the app ends, like the fonts themselves.
fn map_font(path: &Path) -> Option<&'static [u8]> {
    let file = fs::File::open(path).ok()?;
    // SAFETY: the map is read-only and never unmapped once leaked. The files
    // are system fonts, and Windows does not let a mapped file be cut short.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    if !is_valid_font_bytes(&map) {
        return None;
    }
    Some(Box::leak(Box::new(map)))
}

/// Checks the SFNT (or TTC face 0) header, table directory bounds, and core
/// tables (`head`, `maxp`, `hhea`, `hmtx`) without reading glyph data.
fn is_valid_font_bytes(bytes: &[u8]) -> bool {
    let Some(face_offset) = sfnt_face_offset(bytes) else {
        return false;
    };
    let Some(header_end) = face_offset.checked_add(12) else {
        return false;
    };
    let Some(header) = bytes.get(face_offset..header_end) else {
        return false;
    };
    if !matches!(&header[0..4], [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true") {
        return false;
    }
    let num_tables = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if num_tables == 0 {
        return false;
    }
    let Some(records_end) = num_tables
        .checked_mul(16)
        .and_then(|size| header_end.checked_add(size))
    else {
        return false;
    };
    let Some(records) = bytes.get(header_end..records_end) else {
        return false;
    };

    let mut head = None;
    let mut maxp = None;
    let mut hhea = None;
    let mut hmtx_len = None;
    for record in records.as_chunks::<16>().0 {
        let offset = u32::from_be_bytes([record[8], record[9], record[10], record[11]]) as usize;
        let length = u32::from_be_bytes([record[12], record[13], record[14], record[15]]) as usize;
        let Some(end) = offset.checked_add(length) else {
            return false;
        };
        if end > bytes.len() {
            return false;
        }
        match &record[0..4] {
            b"head" => head = Some((offset, length)),
            b"maxp" => maxp = Some((offset, length)),
            b"hhea" => hhea = Some((offset, length)),
            b"hmtx" => hmtx_len = Some(length),
            _ => {}
        }
    }

    let Some((head_offset, head_len)) = head else {
        return false;
    };
    if head_len < 54 {
        return false;
    }
    let head_bytes = &bytes[head_offset..head_offset + 54];
    if head_bytes[12..16] != [0x5F, 0x0F, 0x3C, 0xF5] {
        return false;
    }
    let units_per_em = u16::from_be_bytes([head_bytes[18], head_bytes[19]]);
    if !(16..=16_384).contains(&units_per_em) {
        return false;
    }

    let Some((maxp_offset, maxp_len)) = maxp else {
        return false;
    };
    if maxp_len < 6 {
        return false;
    }
    let num_glyphs = u16::from_be_bytes([bytes[maxp_offset + 4], bytes[maxp_offset + 5]]);
    if num_glyphs == 0 {
        return false;
    }

    let Some((hhea_offset, hhea_len)) = hhea else {
        return false;
    };
    if hhea_len < 36 {
        return false;
    }
    let num_hmetrics = usize::from(u16::from_be_bytes([
        bytes[hhea_offset + 34],
        bytes[hhea_offset + 35],
    ]));
    num_hmetrics > 0 && hmtx_len.is_some_and(|len| len >= num_hmetrics * 4)
}

fn sfnt_face_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.get(..4)? != b"ttcf" {
        return Some(0);
    }
    let version = u32::from_be_bytes(bytes.get(4..8)?.try_into().ok()?);
    if !matches!(version, 0x0001_0000 | 0x0002_0000) {
        return None;
    }
    let num_fonts = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?) as usize;
    if num_fonts == 0 {
        return None;
    }
    let offsets_end = num_fonts.checked_mul(4)?.checked_add(12)?;
    if offsets_end > bytes.len() {
        return None;
    }
    let first = u32::from_be_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
    Some(first)
}

pub(in crate::app) fn korean_font_candidates() -> Vec<PathBuf> {
    font_candidates(
        &["malgun.ttf", "malgunbd.ttf"],
        &[
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/System/Library/Fonts/AppleGothic.ttf",
            "/usr/share/fonts/opentype/noto/NotoSansCJKkr-Regular.otf",
            "/usr/share/fonts/opentype/noto/NotoSansKR-Regular.otf",
            "/usr/share/fonts/truetype/noto/NotoSansKR-Regular.ttf",
        ],
    )
}

pub(in crate::app) fn korean_bold_font_candidates() -> Vec<PathBuf> {
    font_candidates(
        &["malgunbd.ttf"],
        &[
            "/usr/share/fonts/opentype/noto/NotoSansCJKkr-Bold.otf",
            "/usr/share/fonts/opentype/noto/NotoSansKR-Bold.otf",
            "/usr/share/fonts/truetype/noto/NotoSansKR-Bold.ttf",
        ],
    )
}

/// Windows fonts by name, in the folder of this Windows first, then the other
/// systems' files.
fn font_candidates(windows: &[&str], others: &[&str]) -> Vec<PathBuf> {
    let installed = std::env::var_os("WINDIR").map(PathBuf::from);
    installed
        .into_iter()
        .chain([PathBuf::from("C:\\Windows")])
        .flat_map(|root| {
            let folder = root.join("Fonts");
            windows.iter().map(move |file| folder.join(file))
        })
        .chain(others.iter().map(PathBuf::from))
        .collect()
}

pub(in crate::app) fn sanitize_font_name(path: &str) -> String {
    path.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

pub(in crate::app) fn apply_window_level(ctx: &egui::Context, always_on_top: bool) {
    let level = if always_on_top {
        egui::WindowLevel::AlwaysOnTop
    } else {
        egui::WindowLevel::Normal
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
}

/// Start Windows' display and sleep time-outs over, as a key press would. It
/// has to be repeated, and in return there is nothing to release at the end.
pub(in crate::app) fn restart_idle_timers() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        };
        // SAFETY: takes flags only; without ES_CONTINUOUS it leaves no state.
        unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
    }
}

pub(in crate::app) fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    Clipboard::new()
        .map_err(|error| error.to_string())?
        .set_text(text.to_owned())
        .map_err(|error| error.to_string())
}

pub(in crate::app) fn copy_color_image_to_clipboard(image: &ColorImage) -> Result<(), String> {
    let bytes = clipboard_rgba_bytes(image);
    Clipboard::new()
        .map_err(|error| error.to_string())?
        .set_image(ClipboardImageData {
            width: image.size[0],
            height: image.size[1],
            bytes: Cow::Owned(bytes),
        })
        .map_err(|error| error.to_string())
}

/// A file dialog owned by the main window. Without an owner it can open behind
/// a window kept on top, and the app then looks frozen while it waits.
pub(in crate::app) fn file_dialog() -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    #[cfg(windows)]
    if let Some(window) = super::window::main_window_handle().and_then(std::num::NonZeroIsize::new)
    {
        return dialog.set_parent(&DialogOwner(window));
    }
    dialog
}

#[cfg(windows)]
struct DialogOwner(std::num::NonZeroIsize);

#[cfg(windows)]
impl wgpu::rwh::HasWindowHandle for DialogOwner {
    fn window_handle(&self) -> Result<wgpu::rwh::WindowHandle<'_>, wgpu::rwh::HandleError> {
        let handle = wgpu::rwh::Win32WindowHandle::new(self.0);
        // SAFETY: the main window outlives the dialog, which blocks the thread
        // that owns the window.
        Ok(unsafe { wgpu::rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

#[cfg(windows)]
impl wgpu::rwh::HasDisplayHandle for DialogOwner {
    fn display_handle(&self) -> Result<wgpu::rwh::DisplayHandle<'_>, wgpu::rwh::HandleError> {
        Ok(wgpu::rwh::DisplayHandle::windows())
    }
}

pub(in crate::app) fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let path = package::path_for_explorer(path);
        let args = windows_explorer_select_arguments(&path);
        Command::new("explorer.exe")
            .args(args)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let target = path.parent().unwrap_or(path);
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Opens `path` in `editor`, or with the file type's default app when no
/// editor is set. Blocks on the shell, so call it from a worker thread.
pub(in crate::app) fn open_with_external_app(
    path: &Path,
    editor: Option<&Path>,
) -> Result<(), String> {
    // Other programs get a plain path: the Store edition's real path, without
    // the `\\?\` prefix many editors cannot open.
    #[cfg(target_os = "windows")]
    let path =
        crate::core::package::strip_verbatim_prefix(&package::path_for_explorer(path)).into_owned();
    #[cfg(not(target_os = "windows"))]
    let path = path.to_path_buf();
    if let Some(editor) = editor {
        return Command::new(editor)
            .arg(&path)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string());
    }
    #[cfg(target_os = "windows")]
    {
        associations::open_with_default_app(&path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        Command::new(opener)
            .arg(&path)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

pub(in crate::app) fn restart_current_process(reopen_path: Option<&Path>) -> Result<(), String> {
    restart_current_process_with_env(reopen_path, false, &[])
}

/// Restart with the same renderer and these extra environment variables.
pub(in crate::app) fn restart_current_process_with(
    reopen_path: Option<&Path>,
    extra_env: &[(&str, String)],
) -> Result<(), String> {
    restart_current_process_with_env(reopen_path, false, extra_env)
}

pub(in crate::app) fn restart_current_process_into_glow(
    reopen_path: Option<&Path>,
) -> Result<(), String> {
    restart_current_process_with_env(reopen_path, true, &[])
}

fn restart_current_process_with_env(
    reopen_path: Option<&Path>,
    force_glow_once: bool,
    extra_env: &[(&str, String)],
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = Command::new(exe);
    if let Some(path) = reopen_path {
        command.arg(path);
    }
    command.env(RESTART_BYPASS_SINGLE_INSTANCE_ENV, "1");
    if force_glow_once {
        command.env(GPU_DEMOTION_GLOW_RESTART_ENV, "1");
    } else {
        command.env_remove(GPU_DEMOTION_GLOW_RESTART_ENV);
    }
    for (name, value) in extra_env {
        command.env(name, value);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn clipboard_rgba_bytes(image: &ColorImage) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(image.pixels.len() * 4);
    for pixel in &image.pixels {
        bytes.extend_from_slice(&pixel.to_srgba_unmultiplied());
    }
    bytes
}

#[cfg(test)]
mod clipboard_tests {
    #[test]
    fn clipboard_preserves_straight_alpha_colors() {
        let rgba = [
            255, 0, 0, 255, 255, 0, 0, 128, 0, 255, 0, 128, 0, 0, 255, 64,
        ];
        let image = egui::ColorImage::from_rgba_unmultiplied([4, 1], &rgba);
        assert_eq!(super::clipboard_rgba_bytes(&image), rgba);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn explorer_select_arguments_strip_verbatim_prefixes() {
        use std::ffi::OsStr;
        use std::path::Path;

        let local = super::windows_explorer_select_arguments(Path::new(r"\\?\C:\Books\a.cbz"));
        assert_eq!(local[0], OsStr::new("/select,"));
        assert_eq!(local[1], OsStr::new(r"C:\Books\a.cbz"));

        let unc =
            super::windows_explorer_select_arguments(Path::new(r"\\?\UNC\nas\comics\b.cbz"));
        assert_eq!(unc[1], OsStr::new(r"\\nas\comics\b.cbz"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn explorer_select_args_keep_switch_and_path_separate() {
        use std::path::Path;

        let path = Path::new(r"C:\Users\guest\Pictures\folder with space\image.png");
        let args = super::windows_explorer_select_arguments(path);

        assert_eq!(args[0], std::ffi::OsString::from("/select,"));
        assert_eq!(args[1], path.as_os_str().to_os_string());
        assert!(!args[0].to_string_lossy().contains("image.png"));
    }
}

#[cfg(test)]
mod font_tests {
    use super::{
        korean_bold_font_candidates, korean_font_candidates, map_first_font, sanitize_font_name,
    };

    #[test]
    fn korean_font_candidates_include_windows_default() {
        assert!(korean_font_candidates()
            .iter()
            .any(|path| path.ends_with("malgun.ttf")));
        assert_eq!(
            sanitize_font_name("C:\\Windows\\Fonts\\malgun.ttf"),
            "C--Windows-Fonts-malgun-ttf"
        );
    }

    #[test]
    fn loads_a_system_korean_font_on_windows() {
        if cfg!(target_os = "windows") {
            let Some(regular) = map_first_font(korean_font_candidates()) else {
                panic!("Windows should provide a Korean UI fallback font");
            };
            assert!(!regular.bytes.is_empty());
            let bold = map_first_font(korean_bold_font_candidates());
            assert!(bold.is_some_and(|bold| bold.name != regular.name));
        }
    }

    fn minimal_sfnt(magic: [u8; 4], face_offset: usize) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[12..16].copy_from_slice(&[0x5F, 0x0F, 0x3C, 0xF5]);
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut maxp = vec![0u8; 6];
        maxp[4..6].copy_from_slice(&1u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let hmtx = vec![0u8; 4];
        let tables: [([u8; 4], &[u8]); 4] = [
            (*b"head", &head),
            (*b"hhea", &hhea),
            (*b"hmtx", &hmtx),
            (*b"maxp", &maxp),
        ];

        let dir_size = 12 + tables.len() * 16;
        let mut data = Vec::new();
        data.extend_from_slice(&magic);
        data.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        let mut offset = face_offset + dir_size;
        for (tag, payload) in &tables {
            data.extend_from_slice(tag);
            data.extend_from_slice(&0u32.to_be_bytes());
            data.extend_from_slice(&(offset as u32).to_be_bytes());
            data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            offset += payload.len();
        }
        for (_, payload) in &tables {
            data.extend_from_slice(payload);
        }
        data
    }

    #[test]
    fn map_first_font_skips_empty_invalid_and_truncated_candidates() {
        use std::fs;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("suisuiview-font-test-{stamp}"));
        fs::create_dir_all(&dir).unwrap();

        let valid = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets/fonts/FluentSystemIcons-Regular.ttf");
        let valid_bytes = fs::read(&valid).unwrap();

        let empty = dir.join("empty.ttf");
        fs::write(&empty, b"").unwrap();
        let not_font = dir.join("not-a-font.ttf");
        fs::write(&not_font, b"plain text, not a font file").unwrap();
        let truncated = dir.join("truncated.ttf");
        fs::write(&truncated, &valid_bytes[..valid_bytes.len() / 2]).unwrap();

        let chosen = super::map_first_font(vec![
            empty.clone(),
            not_font.clone(),
            truncated.clone(),
            valid.clone(),
        ])
        .expect("should fall through to the valid font");
        assert_eq!(chosen.bytes.len(), valid_bytes.len());
        assert_eq!(
            chosen.name,
            format!(
                "suisuiview-cjk-{}",
                super::sanitize_font_name(&valid.to_string_lossy())
            )
        );

        assert!(super::map_first_font(vec![empty, not_font, truncated]).is_none());
        // Rejected candidates must be unmapped so their temp files can be removed.
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn font_validator_handles_ttf_otf_ttc_and_truncation() {
        let otf = minimal_sfnt(*b"OTTO", 0);
        assert!(super::is_valid_font_bytes(&otf));
        assert!(!super::is_valid_font_bytes(&otf[..otf.len() - 1]));

        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u32.to_be_bytes());
        ttc.extend_from_slice(&16u32.to_be_bytes());
        ttc.extend_from_slice(&minimal_sfnt([0x00, 0x01, 0x00, 0x00], 16));
        assert!(super::is_valid_font_bytes(&ttc));
        assert!(!super::is_valid_font_bytes(&ttc[..ttc.len() - 1]));

        assert!(super::is_valid_font_bytes(include_bytes!(
            "../../assets/fonts/FluentSystemIcons-Regular.ttf"
        )));
        assert!(super::is_valid_font_bytes(include_bytes!(
            "../../assets/fonts/FluentSystemIcons-Filled.ttf"
        )));
    }
}

#[cfg(target_os = "windows")]
pub(in crate::app) fn windows_explorer_select_arguments(path: &Path) -> [OsString; 2] {
    let normalized = crate::core::package::strip_verbatim_prefix(path);
    [
        OsString::from("/select,"),
        normalized.as_os_str().to_os_string(),
    ]
}

#[cfg(target_os = "windows")]
mod associations;
#[cfg(target_os = "windows")]
mod package;
#[cfg(target_os = "windows")]
mod print;
#[cfg(target_os = "windows")]
pub(in crate::app) use associations::{
    extensions_not_defaulted, open_windows_default_apps_for_suisuiview, open_windows_store_product,
    register_file_associations, registered_file_extensions, unregister_file_associations,
};
#[cfg(target_os = "windows")]
pub(in crate::app) use package::{is_packaged, packaged_app_user_model_id};
#[cfg(target_os = "windows")]
pub(in crate::app) use print::{ComApartment, PrintImage, Printer};

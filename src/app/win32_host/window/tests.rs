//! In-process tests that drive the real window procedure with Win32 messages
//! and read back the egui input it produced. They create a hidden native
//! window, so they are ignored by default like the GPU tests:
//! `cargo test --bin suisuiview -- --ignored win32_host::window`.

use super::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_DELETE, VK_LCONTROL, VK_NEXT, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, WM_KILLFOCUS};

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
}

fn test_window() -> (Rc<Shared>, Window) {
    let shared = Shared::new([200.0, 150.0]);
    let plan = StartupPlan {
        geometry: CreateGeometry::OsDefault {
            inner_logical: [640.0, 480.0],
        },
        maximized: false,
        restore_rect: None,
    };
    let icon = egui::IconData {
        rgba: vec![255; 16 * 16 * 4],
        width: 16,
        height: 16,
    };
    let window = Window::create(&shared, &plan, "SuiSuiView test", &icon).expect("window");
    (shared, window)
}

fn send(window: &Window, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { SendMessageW(window.hwnd, msg, wparam, lparam) }
}

fn events(shared: &Shared) -> Vec<egui::Event> {
    shared.take_egui_input(1.0).events
}

fn key_lparam(scancode: u32, extended: bool, up: bool) -> LPARAM {
    let mut value = 1 | (scancode << 16) | (u32::from(extended) << 24);
    if up {
        value |= (1 << 30) | (1 << 31);
    }
    value as LPARAM
}

/// Marks keys as held in this thread's key state for the guard's lifetime.
struct HeldKeys {
    saved: [u8; 256],
}

impl HeldKeys {
    fn new(keys: &[u16]) -> Self {
        let mut saved = [0u8; 256];
        unsafe { GetKeyboardState(saved.as_mut_ptr()) };
        let mut state = saved;
        for key in keys {
            state[usize::from(*key)] = 0x80;
        }
        unsafe { SetKeyboardState(state.as_ptr()) };
        Self { saved }
    }
}

impl Drop for HeldKeys {
    fn drop(&mut self) {
        unsafe { SetKeyboardState(self.saved.as_ptr()) };
    }
}

fn key_events(events: &[egui::Event]) -> Vec<(egui::Key, bool, egui::Modifiers)> {
    events
        .iter()
        .filter_map(|event| match event {
            egui::Event::Key {
                key,
                pressed,
                modifiers,
                ..
            } => Some((*key, *pressed, *modifiers)),
            _ => None,
        })
        .collect()
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn window_is_created_hidden_at_the_planned_size() {
    let (shared, window) = test_window();
    assert_eq!(unsafe { IsWindowVisible(window.hwnd) }, 0);
    let scale = shared.pixels_per_point();
    let expected = placement::physical_inner_size([640.0, 480.0], scale);
    assert_eq!(
        shared.client_size(),
        [expected[0] as u32, expected[1] as u32]
    );
    let mut class = [0u16; 64];
    let len = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(
            window.hwnd,
            class.as_mut_ptr(),
            64,
        )
    };
    assert_eq!(String::from_utf16_lossy(&class[..len as usize]), CLASS_NAME);
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn navigation_keys_and_text_reach_egui() {
    let (shared, window) = test_window();
    send(
        &window,
        WM_KEYDOWN,
        VK_NEXT as WPARAM,
        key_lparam(0x51, true, false),
    );
    send(
        &window,
        WM_KEYUP,
        VK_NEXT as WPARAM,
        key_lparam(0x51, true, true),
    );
    send(&window, WM_KEYDOWN, 0x41, key_lparam(0x1E, false, false));
    send(
        &window,
        WM_CHAR,
        'a' as WPARAM,
        key_lparam(0x1E, false, false),
    );
    send(&window, WM_KEYUP, 0x41, key_lparam(0x1E, false, true));
    // A character message without a key press (IME output) is not text.
    send(&window, WM_CHAR, 'z' as WPARAM, 0);
    let events = events(&shared);
    let keys = key_events(&events);
    assert_eq!(
        keys.iter().map(|(k, p, _)| (*k, *p)).collect::<Vec<_>>(),
        vec![
            (egui::Key::PageDown, true),
            (egui::Key::PageDown, false),
            (egui::Key::A, true),
            (egui::Key::A, false),
        ]
    );
    let texts: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            egui::Event::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["a"]);
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn clipboard_chords_keep_their_key_and_drop_control_text() {
    let (shared, window) = test_window();
    {
        let _ctrl = HeldKeys::new(&[VK_CONTROL, VK_LCONTROL]);
        send(&window, WM_KEYDOWN, 0x43, key_lparam(0x2E, false, false));
        send(&window, WM_CHAR, 0x03, key_lparam(0x2E, false, false));
        send(&window, WM_KEYUP, 0x43, key_lparam(0x2E, false, true));
    }
    {
        let _shift = HeldKeys::new(&[VK_SHIFT]);
        send(
            &window,
            WM_KEYDOWN,
            VK_DELETE as WPARAM,
            key_lparam(0x53, true, false),
        );
    }
    let events = events(&shared);
    assert!(
        matches!(events.first(), Some(egui::Event::Copy)),
        "{events:?}"
    );
    let keys = key_events(&events);
    assert_eq!(keys[0].0, egui::Key::C);
    assert!(keys[0].1 && keys[0].2.ctrl && keys[0].2.command);
    assert!(events.iter().any(|event| matches!(event, egui::Event::Cut)));
    let delete = keys
        .iter()
        .find(|(key, pressed, _)| *key == egui::Key::Delete && *pressed)
        .expect("Shift+Delete keeps its key");
    assert!(delete.2.shift && !delete.2.ctrl);
    assert!(!events
        .iter()
        .any(|event| matches!(event, egui::Event::Text(_))));
}

/// T, P, Ctrl+E and Ctrl+P from the window procedure reach the app's command
/// map as the overview, slideshow, external editor and print commands.
#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn viewer_shortcuts_reach_the_command_map() {
    use crate::app::commands::{collect_keyboard_actions, AppCommand, KeyboardAction};

    let (shared, window) = test_window();
    // (virtual key, scancode, the WM_CHAR the key produces)
    let press = |vk: u32, scancode: u32, character: u32| {
        send(
            &window,
            WM_KEYDOWN,
            vk as WPARAM,
            key_lparam(scancode, false, false),
        );
        send(
            &window,
            WM_CHAR,
            character as WPARAM,
            key_lparam(scancode, false, false),
        );
        send(
            &window,
            WM_KEYUP,
            vk as WPARAM,
            key_lparam(scancode, false, true),
        );
    };
    press(0x54, 0x14, 't' as u32);
    press(0x50, 0x19, 'p' as u32);
    {
        let _ctrl = HeldKeys::new(&[VK_CONTROL, VK_LCONTROL]);
        press(0x45, 0x12, 0x05);
        press(0x50, 0x19, 0x10);
    }
    let raw = shared.take_egui_input(1.0);
    let settings = crate::core::state::AppSettings::default();
    let ctx = egui::Context::default();
    let mut commands = Vec::new();
    let _ = ctx.run(raw, |ctx| {
        commands = ctx.input(|input| collect_keyboard_actions(input, &settings));
    });
    let commands: Vec<_> = commands
        .into_iter()
        .filter_map(|action| match action {
            KeyboardAction::Command { command, .. } => Some(command),
            KeyboardAction::Release(_) => None,
        })
        .collect();
    assert_eq!(
        commands,
        vec![
            AppCommand::ToggleOverview,
            AppCommand::ToggleSlideshow,
            AppCommand::OpenInExternalEditor,
            AppCommand::Print,
        ]
    );
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn wheel_and_extra_buttons_match_egui_winit() {
    let (shared, window) = test_window();
    send(&window, WM_MOUSEMOVE, 0, (20 << 16) | 10);
    send(&window, WM_MOUSEWHEEL, (120usize << 16) as WPARAM, 0);
    send(&window, WM_MOUSEHWHEEL, (120usize << 16) as WPARAM, 0);
    send(
        &window,
        WM_XBUTTONDOWN,
        (1usize << 16) as WPARAM,
        (20 << 16) | 10,
    );
    send(
        &window,
        WM_XBUTTONUP,
        (1usize << 16) as WPARAM,
        (20 << 16) | 10,
    );
    send(
        &window,
        WM_XBUTTONDOWN,
        (2usize << 16) as WPARAM,
        (20 << 16) | 10,
    );
    send(
        &window,
        WM_XBUTTONUP,
        (2usize << 16) as WPARAM,
        (20 << 16) | 10,
    );
    let ppp = shared.pixels_per_point();
    let events = events(&shared);
    let position = egui::pos2(10.0 / ppp, 20.0 / ppp);
    assert!(events.contains(&egui::Event::PointerMoved(position)));
    let wheels: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            egui::Event::MouseWheel { unit, delta, .. } => Some((*unit, *delta)),
            _ => None,
        })
        .collect();
    assert_eq!(
        wheels,
        vec![
            (egui::MouseWheelUnit::Line, egui::vec2(0.0, 1.0)),
            (egui::MouseWheelUnit::Line, egui::vec2(-1.0, 0.0)),
        ]
    );
    let buttons: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            egui::Event::PointerButton {
                button, pressed, ..
            } => Some((*button, *pressed)),
            _ => None,
        })
        .collect();
    assert_eq!(
        buttons,
        vec![
            (egui::PointerButton::Extra1, true),
            (egui::PointerButton::Extra1, false),
            (egui::PointerButton::Extra2, true),
            (egui::PointerButton::Extra2, false),
        ]
    );
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn dropped_files_reach_egui_in_order() {
    let (shared, window) = test_window();
    let paths = ["C:\\books\\첫 권.cbz", "C:\\books\\second"];
    let mut wide_paths: Vec<u16> = Vec::new();
    for path in paths {
        wide_paths.extend(path.encode_utf16());
        wide_paths.push(0);
    }
    wide_paths.push(0);
    // DROPFILES: pFiles, pt.x, pt.y, fNC, fWide.
    let header: [u32; 5] = [20, 0, 0, 0, 1];
    let bytes = 20 + wide_paths.len() * 2;
    let memory = unsafe { GlobalAlloc(0x0042, bytes) };
    assert!(!memory.is_null());
    unsafe {
        let base = GlobalLock(memory) as *mut u8;
        std::ptr::copy_nonoverlapping(header.as_ptr() as *const u8, base, 20);
        std::ptr::copy_nonoverlapping(
            wide_paths.as_ptr() as *const u8,
            base.add(20),
            wide_paths.len() * 2,
        );
        GlobalUnlock(memory);
    }
    send(&window, WM_DROPFILES, memory as WPARAM, 0);
    let input = shared.take_egui_input(1.0);
    let dropped: Vec<_> = input
        .dropped_files
        .iter()
        .map(|file| file.path.clone().unwrap())
        .collect();
    assert_eq!(
        dropped,
        paths.map(std::path::PathBuf::from).to_vec(),
        "dropped paths"
    );
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn dpi_change_applies_the_suggested_rect_and_scale() {
    let (shared, window) = test_window();
    let suggested = RECT {
        left: 100,
        top: 120,
        right: 1060,
        bottom: 840,
    };
    send(
        &window,
        WM_DPICHANGED,
        (144 << 16) | 144,
        &suggested as *const RECT as LPARAM,
    );
    let mut rect = empty_rect();
    unsafe { GetWindowRect(window.hwnd, &mut rect) };
    assert_eq!(
        [rect.left, rect.top, rect.right, rect.bottom],
        [100, 120, 1060, 840]
    );
    let input = shared.take_egui_input(1.0);
    assert_eq!(
        input.viewports[&egui::ViewportId::ROOT].native_pixels_per_point,
        Some(1.5)
    );
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn egui_learns_whether_the_window_is_minimized() {
    let (shared, window) = test_window();
    let minimized = || {
        let input = shared.take_egui_input(1.0);
        input.viewports[&egui::ViewportId::ROOT].minimized
    };
    send(&window, WM_SIZE, SIZE_MINIMIZED as WPARAM, 0);
    assert_eq!(minimized(), Some(true));
    // SIZE_RESTORED
    send(&window, WM_SIZE, 0, (480 << 16) | 640);
    assert_eq!(minimized(), Some(false));
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn focus_loss_releases_held_keys() {
    let (shared, window) = test_window();
    send(
        &window,
        WM_KEYDOWN,
        VK_NEXT as WPARAM,
        key_lparam(0x51, true, false),
    );
    send(&window, WM_KILLFOCUS, 0, 0);
    let events = events(&shared);
    let keys = key_events(&events);
    assert_eq!(
        keys.iter().map(|(k, p, _)| (*k, *p)).collect::<Vec<_>>(),
        vec![(egui::Key::PageDown, true), (egui::Key::PageDown, false)]
    );
    assert_eq!(events.last(), Some(&egui::Event::WindowFocused(false)));
}

#[test]
#[ignore = "creates a native window; run locally with --ignored"]
fn ime_composition_events_follow_the_allowed_state() {
    let (shared, window) = test_window();
    // Not allowed: a composition start is ignored (egui-winit only hears
    // about IME while a text field wants it).
    send(&window, WM_IME_STARTCOMPOSITION, 0, 0);
    assert!(events(&shared).is_empty());
    window.set_ime_allowed(true);
    send(&window, WM_IME_STARTCOMPOSITION, 0, 0);
    send(&window, WM_IME_ENDCOMPOSITION, 0, 0);
    assert_eq!(
        events(&shared),
        vec![
            egui::Event::Ime(egui::ImeEvent::Enabled),
            egui::Event::Ime(egui::ImeEvent::Disabled),
        ]
    );
}

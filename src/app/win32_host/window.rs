//! The native main window: class registration, hidden creation at the saved
//! placement, the window procedure that turns Win32 messages into egui input,
//! and the window commands egui and the app issue (title, fullscreen,
//! maximize, focus, cursor, IME).
//!
//! Re-entrancy rule: Win32 calls such as SetWindowPos, ShowWindow, SetCapture
//! and modal dialogs send messages straight back into the window procedure.
//! Nothing here holds a `RefCell` borrow across a Win32 call; each handler
//! reads Win32 state first and then updates the collector in one short borrow.

use super::input::{self, HeldModifiers, ImeEvents, VirtualKeyKind, WinitIme};
use super::placement::{self, CreateGeometry, StartupPlan};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromRect,
    MonitorFromWindow, HBRUSH, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::Input::Ime::{
    ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow, CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT,
    COMPOSITIONFORM, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, IACE_CHILDREN,
    IACE_DEFAULT, ISC_SHOWUICOMPOSITIONWINDOW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, MapVirtualKeyExW, ReleaseCapture, SendInput,
    SetCapture, ToUnicodeEx, TrackMouseEvent, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MAPVK_VK_TO_VSC_EX, TME_LEAVE,
    TRACKMOUSEEVENT, VK_CONTROL, VK_DIVIDE, VK_F4, VK_LCONTROL, VK_LMENU, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIcon, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, GetClientRect,
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowPlacement, IsIconic,
    IsWindowVisible, IsZoomed, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, SetWindowTextW, ShowWindow, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT,
    GWLP_USERDATA, GWL_STYLE, HCURSOR, HICON, HTCAPTION, HTCLIENT, HWND_NOTOPMOST, HWND_TOP,
    HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, MINMAXINFO, MNC_CLOSE, SIZE_MINIMIZED,
    SM_IMMENABLED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED,
    SW_SHOWNORMAL, WINDOWPLACEMENT, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DEADCHAR,
    WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE, WM_EXITMENULOOP,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MENUCHAR, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SETICON, WM_SIZE, WM_SYSCHAR, WM_SYSCOMMAND,
    WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSEXW, WS_CAPTION, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_ACCEPTFILES, WS_EX_APPWINDOW,
    WS_EX_WINDOWEDGE, WS_MAXIMIZE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_SIZEBOX,
    WS_SYSMENU,
};

/// `WM_MOUSELEAVE` lives in the Controls feature set; the value is fixed.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// `SC_SCREENSAVE` is outside the enabled feature set; the value is fixed.
const SC_SCREENSAVE: u32 = 0xF140;
/// Cross-thread wake-up posted by egui's repaint callback.
pub(super) const WM_APP_WAKE: u32 = WM_APP + 1;
/// Timer that services repaint deadlines inside modal move/size loops,
/// where the main loop does not run.
const MODAL_REPAINT_TIMER: usize = 1;
const CLASS_NAME: &str = "SuiSuiView Main Window";
const BASE_DPI: f32 = 96.0;
/// COLORREF 0x00BBGGRR of the viewer clear colour, so anything Windows paints
/// before the first frame (or while resizing) is dark, as under the winit host.
const BACKGROUND_COLORREF: u32 = 0x0005_0404;

/// Redraw entry point the window procedure uses inside modal loops (window
/// move/resize, the system menu), where the host's main loop is suspended.
pub(super) trait RedrawTarget {
    /// `forced`: a WM_PAINT or resize demands a frame now; otherwise redraw
    /// only when a repaint is due.
    fn service_from_window(&mut self, forced: bool);
}

/// The egui input accumulated between frames, egui-winit's `State` minus the
/// winit types.
struct InputCollector {
    raw: egui::RawInput,
    start_time: Instant,
    pointer_pos: Option<egui::Pos2>,
    last_mouse_px: Option<(i32, i32)>,
    mouse_inside: bool,
    capture_count: u32,
    keys_down: Vec<egui::Key>,
    /// A key press whose WM_CHAR text may follow (winit pairs them).
    key_text_pending: bool,
    high_surrogate: Option<u16>,
    ime: ImeEvents,
}

impl InputCollector {
    fn new(native_pixels_per_point: f32) -> Self {
        let mut raw = egui::RawInput {
            focused: false,
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(native_pixels_per_point);
        Self {
            raw,
            start_time: Instant::now(),
            pointer_pos: None,
            last_mouse_px: None,
            mouse_inside: false,
            capture_count: 0,
            keys_down: Vec::new(),
            key_text_pending: false,
            high_surrogate: None,
            ime: ImeEvents::default(),
        }
    }

    fn cursor_moved(&mut self, x: i32, y: i32, pixels_per_point: f32) {
        let pos = egui::pos2(x as f32 / pixels_per_point, y as f32 / pixels_per_point);
        self.pointer_pos = Some(pos);
        self.raw.events.push(egui::Event::PointerMoved(pos));
    }

    fn cursor_left(&mut self) {
        self.pointer_pos = None;
        self.raw.events.push(egui::Event::PointerGone);
    }

    fn mouse_button(&mut self, button: egui::PointerButton, pressed: bool) {
        if let Some(pos) = self.pointer_pos {
            self.raw.events.push(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: self.raw.modifiers,
            });
        }
    }

    fn key(
        &mut self,
        key: Option<egui::Key>,
        physical_key: Option<egui::Key>,
        pressed: bool,
        paste: Option<String>,
    ) {
        let Some(key) = key else {
            return;
        };
        let modifiers = self.raw.modifiers;
        if pressed {
            if !self.keys_down.contains(&key) {
                self.keys_down.push(key);
            }
            if let Some(command) = input::clipboard_command(modifiers, key) {
                match command {
                    input::ClipboardCommand::Cut => self.raw.events.push(egui::Event::Cut),
                    input::ClipboardCommand::Copy => self.raw.events.push(egui::Event::Copy),
                    input::ClipboardCommand::Paste => {
                        if let Some(text) = paste {
                            self.raw.events.push(egui::Event::Paste(text));
                        }
                    }
                }
                // The winit host's `clipboard_keys` keeps the original key so
                // viewer shortcuts and shortcut recording still see it.
                if input::clipboard_chord_keeps_key(key) {
                    self.raw.events.push(egui::Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    });
                }
                return;
            }
        } else {
            self.keys_down.retain(|down| *down != key);
        }
        self.raw.events.push(egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat: false,
            modifiers,
        });
    }

    fn character(&mut self, unit: u32) {
        let chr = if (0xD800..=0xDBFF).contains(&unit) {
            self.high_surrogate = Some(unit as u16);
            return;
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            let Some(high) = self.high_surrogate.take() else {
                return;
            };
            char::decode_utf16([high, unit as u16])
                .next()
                .and_then(Result::ok)
        } else {
            char::from_u32(unit)
        };
        let Some(chr) = chr else {
            return;
        };
        if input::is_printable_char(chr) && input::text_allowed(self.raw.modifiers) {
            self.raw.events.push(egui::Event::Text(chr.to_string()));
        }
    }

    fn focus_lost(&mut self) {
        // winit synthesizes releases for held keys when focus leaves, and
        // egui-winit forwards synthetic releases.
        for key in std::mem::take(&mut self.keys_down) {
            self.raw.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        self.raw.modifiers = egui::Modifiers::NONE;
        self.raw.focused = false;
        self.raw.events.push(egui::Event::WindowFocused(false));
    }

    fn focus_gained(&mut self, modifiers: egui::Modifiers) {
        self.raw.modifiers = modifiers;
        self.raw.focused = true;
        self.raw.events.push(egui::Event::WindowFocused(true));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImeState {
    Disabled,
    Enabled,
    Preedit,
}

struct FullscreenRestore {
    placement: WINDOWPLACEMENT,
    style: isize,
}

/// Window state shared between the host and the window procedure.
pub(super) struct Shared {
    hwnd: Cell<HWND>,
    input: RefCell<InputCollector>,
    client_size: Cell<[u32; 2]>,
    size_changed: Cell<bool>,
    /// Native pixels per point (window DPI / 96).
    scale: Cell<f32>,
    /// egui's zoom factor, cached each frame so the window procedure never
    /// calls into egui.
    zoom: Cell<f32>,
    min_inner_logical: [f32; 2],
    needs_redraw: Cell<bool>,
    close_requested: Cell<bool>,
    in_size_move: Cell<bool>,
    in_menu_loop: Cell<bool>,
    minimized: Cell<bool>,
    cursor: Cell<HCURSOR>,
    ime_allowed: Cell<bool>,
    ime_state: Cell<ImeState>,
    fullscreen: RefCell<Option<FullscreenRestore>>,
    wake_pending: Arc<AtomicBool>,
    redraw_target: RefCell<Option<Weak<RefCell<dyn RedrawTarget>>>>,
    panic: RefCell<Option<Box<dyn Any + Send>>>,
}

impl Shared {
    pub(super) fn new(min_inner_logical: [f32; 2]) -> Rc<Self> {
        Rc::new(Self {
            hwnd: Cell::new(std::ptr::null_mut()),
            input: RefCell::new(InputCollector::new(1.0)),
            client_size: Cell::new([0, 0]),
            size_changed: Cell::new(false),
            scale: Cell::new(1.0),
            zoom: Cell::new(1.0),
            min_inner_logical,
            needs_redraw: Cell::new(true),
            close_requested: Cell::new(false),
            in_size_move: Cell::new(false),
            in_menu_loop: Cell::new(false),
            minimized: Cell::new(false),
            cursor: Cell::new(unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) }),
            ime_allowed: Cell::new(false),
            ime_state: Cell::new(ImeState::Disabled),
            fullscreen: RefCell::new(None),
            wake_pending: Arc::new(AtomicBool::new(false)),
            redraw_target: RefCell::new(None),
            panic: RefCell::new(None),
        })
    }

    pub(super) fn set_redraw_target(&self, target: Weak<RefCell<dyn RedrawTarget>>) {
        *self.redraw_target.borrow_mut() = Some(target);
    }

    pub(super) fn wake_handle(&self) -> WakeHandle {
        WakeHandle {
            hwnd: self.hwnd.get() as isize,
            pending: self.wake_pending.clone(),
        }
    }

    pub(super) fn close_requested(&self) -> bool {
        self.close_requested.get()
    }

    pub(super) fn needs_redraw(&self) -> bool {
        self.needs_redraw.get()
    }

    pub(super) fn in_modal_loop(&self) -> bool {
        self.in_size_move.get() || self.in_menu_loop.get()
    }

    pub(super) fn is_fullscreen(&self) -> bool {
        self.fullscreen.borrow().is_some()
    }

    pub(super) fn pixels_per_point(&self) -> f32 {
        self.scale.get() * self.zoom.get()
    }

    pub(super) fn client_size(&self) -> [u32; 2] {
        self.client_size.get()
    }

    /// The new client size if it changed since the last call.
    pub(super) fn take_size_change(&self) -> Option<[u32; 2]> {
        self.size_changed
            .replace(false)
            .then(|| self.client_size.get())
    }

    pub(super) fn pointer_in_window(&self) -> bool {
        self.input.borrow().pointer_pos.is_some()
    }

    pub(super) fn set_max_texture_side(&self, side: usize) {
        self.input.borrow_mut().raw.max_texture_side = Some(side);
    }

    /// egui-winit's `take_egui_input`: time, screen rect (none while
    /// minimized), and the native scale for the root viewport.
    pub(super) fn take_egui_input(&self, zoom_factor: f32) -> egui::RawInput {
        self.zoom.set(zoom_factor);
        self.needs_redraw.set(false);
        let [width, height] = self.client_size.get();
        let pixels_per_point = self.pixels_per_point();
        let native = self.scale.get();
        let mut input = self.input.borrow_mut();
        input.raw.time = Some(input.start_time.elapsed().as_secs_f64());
        let size = egui::vec2(width as f32, height as f32) / pixels_per_point;
        input.raw.screen_rect = (size.x > 0.0 && size.y > 0.0)
            .then(|| egui::Rect::from_min_size(egui::Pos2::ZERO, size));
        input.raw.viewport_id = egui::ViewportId::ROOT;
        input
            .raw
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(native);
        input.raw.take()
    }

    pub(super) fn take_panic(&self) -> Option<Box<dyn Any + Send>> {
        self.panic.borrow_mut().take()
    }

    fn redraw_target(&self) -> Option<Rc<RefCell<dyn RedrawTarget>>> {
        self.redraw_target.borrow().as_ref().and_then(Weak::upgrade)
    }

    /// Draw from inside the window procedure when the host is not already
    /// drawing (it is busy only while a frame, or a modal dialog opened by
    /// the app, is on the stack).
    fn service_redraw(&self, forced: bool) {
        let Some(target) = self.redraw_target() else {
            return;
        };
        if let Ok(mut target) = target.try_borrow_mut() {
            target.service_from_window(forced);
        };
    }

    fn modifiers_now(&self) -> egui::Modifiers {
        let held = held_modifiers();
        input::egui_modifiers(held, layout_has_alt_graph(current_layout()))
    }

    fn handle(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_CLOSE => {
                self.close_requested.set(true);
                self.needs_redraw.set(true);
                0
            }
            WM_DESTROY => 0,
            WM_PAINT => {
                // Validates (and erases with the dark class brush) like
                // winit's WM_PAINT, then draws if the host is free.
                let result = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                self.needs_redraw.set(true);
                self.service_redraw(true);
                result
            }
            WM_SIZE => {
                let size = [
                    u32::from(loword(lparam as u32)),
                    u32::from(hiword(lparam as u32)),
                ];
                self.minimized.set(wparam as u32 == SIZE_MINIMIZED);
                if self.client_size.replace(size) != size {
                    self.size_changed.set(true);
                }
                self.needs_redraw.set(true);
                0
            }
            WM_GETMINMAXINFO => {
                let [width, height] =
                    placement::physical_inner_size(self.min_inner_logical, self.scale.get());
                if let Some([outer_w, outer_h]) = outer_size_for_client(hwnd, width, height) {
                    let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
                    info.ptMinTrackSize = POINT {
                        x: outer_w,
                        y: outer_h,
                    };
                }
                0
            }
            WM_DPICHANGED => {
                self.on_dpi_changed(hwnd, wparam, lparam);
                0
            }
            WM_ENTERSIZEMOVE => {
                self.in_size_move.set(true);
                0
            }
            WM_EXITSIZEMOVE => {
                self.in_size_move.set(false);
                unsafe { KillTimer(hwnd, MODAL_REPAINT_TIMER) };
                self.needs_redraw.set(true);
                0
            }
            WM_ENTERMENULOOP => {
                self.in_menu_loop.set(true);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_EXITMENULOOP => {
                self.in_menu_loop.set(false);
                unsafe { KillTimer(hwnd, MODAL_REPAINT_TIMER) };
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONDOWN => {
                if wparam as u32 == HTCAPTION {
                    // winit: a dummy move cancels the ~500 ms pause Windows
                    // inserts before the caption drag loop starts.
                    unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, 0, 0) };
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_TIMER if wparam == MODAL_REPAINT_TIMER => {
                unsafe { KillTimer(hwnd, MODAL_REPAINT_TIMER) };
                self.service_redraw(false);
                0
            }
            WM_APP_WAKE => {
                self.wake_pending.store(false, Ordering::Release);
                if self.in_modal_loop() {
                    self.service_redraw(false);
                }
                0
            }
            WM_SETCURSOR => {
                if u32::from(loword(lparam as u32)) == HTCLIENT {
                    unsafe { SetCursor(self.cursor.get()) };
                    1
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_MOUSEMOVE => {
                self.on_mouse_move(hwnd, lparam);
                0
            }
            WM_MOUSELEAVE => {
                let mut input = self.input.borrow_mut();
                input.mouse_inside = false;
                input.cursor_left();
                drop(input);
                self.needs_redraw.set(true);
                0
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                self.on_mouse_button(hwnd, msg, wparam, true);
                if msg == WM_XBUTTONDOWN {
                    1
                } else {
                    0
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                self.on_mouse_button(hwnd, msg, wparam, false);
                if msg == WM_XBUTTONUP {
                    1
                } else {
                    0
                }
            }
            WM_CAPTURECHANGED => {
                if lparam as HWND != hwnd {
                    self.input.borrow_mut().capture_count = 0;
                }
                0
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let raw = hiword(wparam as u32) as i16;
                let delta = input::wheel_lines(raw, msg == WM_MOUSEHWHEEL);
                let modifiers = self.modifiers_now();
                let mut input = self.input.borrow_mut();
                input.raw.modifiers = modifiers;
                input.raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta,
                    modifiers,
                });
                drop(input);
                self.needs_redraw.set(true);
                0
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam as u16;
                if msg == WM_SYSKEYDOWN && vk == VK_F4 {
                    // Alt+F4 is the system's close chord, never an app key.
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                self.on_key(vk, lparam, true);
                if msg == WM_SYSKEYDOWN {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                } else {
                    0
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                self.on_key(wparam as u16, lparam, false);
                0
            }
            WM_CHAR | WM_SYSCHAR => {
                let mut input = self.input.borrow_mut();
                if !input.key_text_pending {
                    // Not produced by a key press (winit treats it as IME
                    // output and lets Windows handle it).
                    drop(input);
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                input.character(wparam as u32);
                drop(input);
                self.needs_redraw.set(true);
                0
            }
            WM_DEADCHAR | WM_SYSDEADCHAR => 0,
            WM_SETFOCUS => {
                let modifiers = self.modifiers_now();
                self.input.borrow_mut().focus_gained(modifiers);
                self.needs_redraw.set(true);
                0
            }
            WM_KILLFOCUS => {
                self.input.borrow_mut().focus_lost();
                self.needs_redraw.set(true);
                0
            }
            WM_SYSCOMMAND => {
                if wparam as u32 == SC_SCREENSAVE && self.is_fullscreen() {
                    return 0;
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_MENUCHAR => (MNC_CLOSE << 16) as LRESULT,
            WM_IME_SETCONTEXT => {
                // Hide the IME's own composition window; egui draws preedit.
                let lparam = lparam & !(ISC_SHOWUICOMPOSITIONWINDOW as isize);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_IME_STARTCOMPOSITION => {
                if self.ime_allowed.get() {
                    self.ime_state.set(ImeState::Enabled);
                    self.ime_event(WinitIme::Enabled);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_IME_COMPOSITION => {
                self.on_ime_composition(hwnd, lparam);
                // Not calling DefWindowProc keeps the IME from drawing its
                // own composition text (and from emitting WM_IME_CHAR).
                0
            }
            WM_IME_ENDCOMPOSITION => {
                self.on_ime_end_composition(hwnd);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DROPFILES => {
                self.on_drop_files(wparam as HDROP);
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn on_dpi_changed(&self, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
        let new_scale = f32::from(loword(wparam as u32)) / BASE_DPI;
        let old_scale = self.scale.replace(new_scale);
        if new_scale == old_scale {
            return;
        }
        self.input
            .borrow_mut()
            .raw
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(new_scale);
        self.needs_redraw.set(true);
        if self.is_fullscreen() {
            // A fullscreen window keeps covering its monitor.
            if let Some(rect) =
                monitor_rect(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
            {
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
            return;
        }
        // The suggested rect keeps the logical size and the cursor's grip;
        // applying it verbatim is what the patched winit does on Windows 11
        // (rust-windowing/winit#4341).
        let suggested = unsafe { *(lparam as *const RECT) };
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    fn on_mouse_move(&self, hwnd: HWND, lparam: LPARAM) {
        let x = get_x_lparam(lparam);
        let y = get_y_lparam(lparam);
        let inside = client_contains(hwnd, x, y);
        let was_inside = self.input.borrow().mouse_inside;
        if !was_inside && inside {
            self.input.borrow_mut().mouse_inside = true;
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe { TrackMouseEvent(&mut track) };
        } else if was_inside && !inside {
            let mut input = self.input.borrow_mut();
            input.mouse_inside = false;
            input.cursor_left();
        }
        let modifiers = self.modifiers_now();
        let pixels_per_point = self.pixels_per_point();
        let mut input = self.input.borrow_mut();
        // Windows repeats WM_MOUSEMOVE for an unmoved cursor; winit drops those.
        if input.last_mouse_px != Some((x, y)) {
            input.last_mouse_px = Some((x, y));
            input.raw.modifiers = modifiers;
            input.cursor_moved(x, y, pixels_per_point);
            drop(input);
            self.needs_redraw.set(true);
        }
    }

    fn on_mouse_button(&self, hwnd: HWND, msg: u32, wparam: WPARAM, pressed: bool) {
        let button = match msg {
            WM_LBUTTONDOWN | WM_LBUTTONUP => Some(egui::PointerButton::Primary),
            WM_RBUTTONDOWN | WM_RBUTTONUP => Some(egui::PointerButton::Secondary),
            WM_MBUTTONDOWN | WM_MBUTTONUP => Some(egui::PointerButton::Middle),
            _ => input::x_button(hiword(wparam as u32)),
        };
        if pressed {
            self.input.borrow_mut().capture_count += 1;
            unsafe { SetCapture(hwnd) };
        } else {
            let release = {
                let mut input = self.input.borrow_mut();
                input.capture_count = input.capture_count.saturating_sub(1);
                input.capture_count == 0
            };
            if release {
                unsafe { ReleaseCapture() };
            }
        }
        let modifiers = self.modifiers_now();
        let mut input = self.input.borrow_mut();
        input.raw.modifiers = modifiers;
        if let Some(button) = button {
            input.mouse_button(button, pressed);
        }
        drop(input);
        self.needs_redraw.set(true);
    }

    fn on_key(&self, vk: u16, lparam: LPARAM, pressed: bool) {
        let layout = current_layout();
        let held = held_modifiers();
        let modifiers = input::egui_modifiers(held, layout_has_alt_graph(layout));
        let mut scancode = input::scancode_from_lparam(lparam);
        if scancode == 0 {
            scancode = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, layout) };
        }
        let physical = input::key_from_scancode(scancode);
        let logical = match input::classify_virtual_key(vk) {
            VirtualKeyKind::Named(key) => key,
            VirtualKeyKind::Character => layout_text(vk, scancode, held, layout)
                .as_deref()
                .and_then(input::key_from_layout_text),
        };
        let key = input::active_key(logical, physical);
        let paste = match key {
            Some(key)
                if pressed
                    && input::clipboard_command(modifiers, key)
                        == Some(input::ClipboardCommand::Paste) =>
            {
                clipboard_text().as_deref().and_then(input::paste_text)
            }
            _ => None,
        };
        let mut input = self.input.borrow_mut();
        input.raw.modifiers = modifiers;
        input.key_text_pending = pressed;
        input.key(key, physical, pressed, paste);
        drop(input);
        self.needs_redraw.set(true);
    }

    fn ime_event(&self, event: WinitIme) {
        let mut input = self.input.borrow_mut();
        let InputCollector { raw, ime, .. } = &mut *input;
        ime.translate(event, &mut raw.events);
        drop(input);
        self.needs_redraw.set(true);
    }

    fn on_ime_composition(&self, hwnd: HWND, lparam: LPARAM) {
        // The Hangul IME sends WM_IME_COMPOSITION after WM_IME_ENDCOMPOSITION,
        // so only a live composition counts (winit).
        if !self.ime_allowed.get() || self.ime_state.get() == ImeState::Disabled {
            return;
        }
        let context = ImeContext::current(hwnd);
        if lparam == 0 {
            self.ime_event(WinitIme::Preedit(String::new(), None));
        }
        let flags = lparam as u32;
        // Google Japanese Input and ATOK set both flags: result first.
        if flags & GCS_RESULTSTR != 0 {
            if let Some(text) = context.string(GCS_RESULTSTR) {
                self.ime_state.set(ImeState::Enabled);
                self.ime_event(WinitIme::Preedit(String::new(), None));
                self.ime_event(WinitIme::Commit(text));
            }
        }
        if flags & GCS_COMPSTR != 0 {
            if let Some(text) = context.string(GCS_COMPSTR) {
                let attributes = context.data(GCS_COMPATTR).unwrap_or_default();
                let cursor = input::composition_cursor(&text, &attributes, context.caret());
                self.ime_state.set(ImeState::Preedit);
                self.ime_event(WinitIme::Preedit(text, cursor));
            }
        }
    }

    fn on_ime_end_composition(&self, hwnd: HWND) {
        if !self.ime_allowed.get() && self.ime_state.get() == ImeState::Disabled {
            return;
        }
        if self.ime_state.get() == ImeState::Preedit {
            if let Some(text) = ImeContext::current(hwnd).string(GCS_RESULTSTR) {
                self.ime_event(WinitIme::Preedit(String::new(), None));
                self.ime_event(WinitIme::Commit(text));
            }
        }
        self.ime_state.set(ImeState::Disabled);
        self.ime_event(WinitIme::Disabled);
    }

    fn on_drop_files(&self, hdrop: HDROP) {
        let paths = dropped_paths(hdrop);
        unsafe { DragFinish(hdrop) };
        let mut input = self.input.borrow_mut();
        input.raw.hovered_files.clear();
        for path in paths {
            input.raw.dropped_files.push(egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            });
        }
        drop(input);
        self.needs_redraw.set(true);
    }
}

/// The paths in a shell drop (`WM_DROPFILES`), in drop order.
fn dropped_paths(hdrop: HDROP) -> Vec<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0) };
    (0..count)
        .map(|index| {
            let len = unsafe { DragQueryFileW(hdrop, index, std::ptr::null_mut(), 0) };
            let mut buffer = vec![0u16; len as usize + 1];
            let written = unsafe { DragQueryFileW(hdrop, index, buffer.as_mut_ptr(), len + 1) };
            buffer.truncate(written as usize);
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer))
        })
        .collect()
}

/// Posts the cross-thread wake-up; `Send` so egui's repaint callback can own
/// it. Coalesced: at most one wake message is queued at a time.
#[derive(Clone)]
pub(super) struct WakeHandle {
    hwnd: isize,
    pending: Arc<AtomicBool>,
}

impl WakeHandle {
    pub(super) fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel)
            && unsafe { PostMessageW(self.hwnd as HWND, WM_APP_WAKE, 0, 0) } == 0
        {
            self.pending.store(false, Ordering::Release);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let shared = create.lpCreateParams as *const Shared;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared as isize);
        if let Some(shared) = shared.as_ref() {
            shared.hwnd.set(hwnd);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    // The host owns `Shared` for longer than the window lives (it destroys
    // the window before dropping its `Rc`), so the pointer stays valid.
    let Some(shared) = shared.as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    if shared.panic.borrow().is_some() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    // A panic must not unwind through the system's frames; park it and let
    // the host resume it once DispatchMessageW returns (as winit does).
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        shared.handle(hwnd, msg, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(payload) => {
            *shared.panic.borrow_mut() = Some(payload);
            0
        }
    }
}

/// The created window. Dropping it destroys the window, its icon and class.
pub(super) struct Window {
    hwnd: HWND,
    shared: Rc<Shared>,
    icon: HICON,
    reveal: RevealState,
}

struct RevealState {
    revealed: bool,
    maximized: bool,
    restore_rect: Option<[i32; 4]>,
    focus_pending: bool,
}

impl Window {
    pub(super) fn create(
        shared: &Rc<Shared>,
        plan: &StartupPlan,
        title: &str,
        icon: &egui::IconData,
    ) -> Result<Self, String> {
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class_name = wide(CLASS_NAME);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            // Null so WM_SETCURSOR alone decides the cursor (winit).
            hCursor: std::ptr::null_mut(),
            hbrBackground: unsafe { CreateSolidBrush(BACKGROUND_COLORREF) } as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        if unsafe { RegisterClassExW(&class) } == 0
            && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
        {
            return Err(format!(
                "failed to register the window class: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut style = WS_CAPTION
            | WS_SYSMENU
            | WS_SIZEBOX
            | WS_MAXIMIZEBOX
            | WS_MINIMIZEBOX
            | WS_CLIPSIBLINGS
            | WS_CLIPCHILDREN;
        if plan.maximized {
            // Created maximized but hidden, so the first frame is painted at
            // the size it is revealed at.
            style |= WS_MAXIMIZE;
        }
        let ex_style = WS_EX_WINDOWEDGE | WS_EX_ACCEPTFILES | WS_EX_APPWINDOW;
        let (x, y, width, height, assumed_dpi) = creation_rect(&plan.geometry, style, ex_style);
        let title = wide(title);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                title.as_ptr(),
                style,
                x,
                y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                Rc::as_ptr(shared) as *const c_void,
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "failed to create the main window: {}",
                std::io::Error::last_os_error()
            ));
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
        shared.scale.set(dpi as f32 / BASE_DPI);
        shared
            .input
            .borrow_mut()
            .raw
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(shared.scale.get());
        // The OS-default position may land on a monitor whose DPI differs
        // from the guess the size was computed with.
        if let (Some(assumed), CreateGeometry::OsDefault { inner_logical }) =
            (assumed_dpi, plan.geometry)
        {
            if assumed != dpi && !plan.maximized {
                let [w, h] = placement::physical_inner_size(inner_logical, shared.scale.get());
                if let Some([outer_w, outer_h]) = outer_size_for_client(hwnd, w, h) {
                    unsafe {
                        SetWindowPos(
                            hwnd,
                            std::ptr::null_mut(),
                            0,
                            0,
                            outer_w,
                            outer_h,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
            }
        }
        let mut client = empty_rect();
        unsafe { GetClientRect(hwnd, &mut client) };
        shared.client_size.set([
            (client.right - client.left).max(0) as u32,
            (client.bottom - client.top).max(0) as u32,
        ]);
        shared.size_changed.set(false);

        apply_dark_title_bar(hwnd);
        let icon = create_icon(icon);
        if !icon.is_null() {
            unsafe {
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
            }
        }
        // IME stays off until egui asks for text input (winit's default).
        set_ime_context(hwnd, false);
        crate::app::window::set_main_window_handle(hwnd as isize);

        Ok(Self {
            hwnd,
            shared: shared.clone(),
            icon,
            reveal: RevealState {
                revealed: false,
                maximized: plan.maximized,
                restore_rect: plan.restore_rect,
                focus_pending: false,
            },
        })
    }

    /// The window as raw-window-handle describes it, with the module handle
    /// that Vulkan surfaces and glutin's WGL extension loading require.
    pub(super) fn raw_window_handle(&self) -> Option<egui_wgpu::wgpu::rwh::RawWindowHandle> {
        use egui_wgpu::wgpu::rwh;
        let mut handle =
            rwh::Win32WindowHandle::new(std::num::NonZeroIsize::new(self.hwnd as isize)?);
        handle.hinstance =
            std::num::NonZeroIsize::new(unsafe { GetModuleHandleW(std::ptr::null()) } as isize);
        Some(rwh::RawWindowHandle::Win32(handle))
    }

    /// The single first show, after the first frame is presented: the saved
    /// restore rect and show state in one SetWindowPlacement round-trip (the
    /// winit host's reveal), else a plain show.
    pub(super) fn reveal(&mut self) {
        if self.reveal.revealed {
            return;
        }
        self.reveal.revealed = true;
        let show = if self.reveal.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        };
        let placed = self.reveal.restore_rect.is_some_and(|rect| {
            let mut wp = zeroed_placement();
            wp.showCmd = show as u32;
            wp.ptMinPosition = POINT { x: -1, y: -1 };
            wp.ptMaxPosition = POINT { x: -1, y: -1 };
            wp.rcNormalPosition = RECT {
                left: rect[0],
                top: rect[1],
                right: rect[2],
                bottom: rect[3],
            };
            unsafe { SetWindowPlacement(self.hwnd, &wp) != 0 }
        });
        if !placed {
            unsafe { ShowWindow(self.hwnd, show) };
        }
        if std::mem::take(&mut self.reveal.focus_pending) {
            self.focus();
        }
    }

    pub(super) fn set_title(&self, title: &str) {
        let title = wide(title);
        unsafe { SetWindowTextW(self.hwnd, title.as_ptr()) };
    }

    pub(super) fn set_visible(&self, visible: bool) {
        if !self.reveal.revealed {
            // The first-frame reveal shows the window.
            return;
        }
        let shown = unsafe { IsWindowVisible(self.hwnd) } != 0;
        if visible && !shown {
            unsafe { ShowWindow(self.hwnd, SW_SHOW) };
        } else if !visible && shown {
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// winit's `focus_window`: only a visible, restored, background window is
    /// forced to the front (the Alt tap lets SetForegroundWindow succeed when
    /// a forwarded launch asks the running instance to come forward).
    pub(super) fn focus(&mut self) {
        if !self.reveal.revealed {
            self.reveal.focus_pending = true;
            return;
        }
        let hwnd = self.hwnd;
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let foreground = unsafe { GetForegroundWindow() } == hwnd;
        if visible && !minimized && !foreground {
            force_window_active(hwnd);
        }
    }

    pub(super) fn set_minimized(&self, minimized: bool) {
        if !self.reveal.revealed {
            return;
        }
        let iconic = unsafe { IsIconic(self.hwnd) } != 0;
        if minimized && !iconic {
            unsafe { ShowWindow(self.hwnd, SW_MINIMIZE) };
        } else if !minimized && iconic {
            unsafe { ShowWindow(self.hwnd, SW_RESTORE) };
        }
    }

    pub(super) fn set_maximized(&mut self, maximized: bool) {
        if !self.reveal.revealed {
            self.reveal.maximized = maximized;
            return;
        }
        let zoomed = unsafe { IsZoomed(self.hwnd) } != 0;
        if maximized && !zoomed {
            unsafe { ShowWindow(self.hwnd, SW_MAXIMIZE) };
        } else if !maximized && zoomed {
            unsafe { ShowWindow(self.hwnd, SW_RESTORE) };
        }
    }

    /// Borderless fullscreen on the window's monitor, restoring the exact
    /// prior placement (maximized or not) on exit.
    pub(super) fn set_fullscreen(&self, fullscreen: bool) {
        let hwnd = self.hwnd;
        if fullscreen == self.shared.is_fullscreen() {
            return;
        }
        if fullscreen {
            let mut wp = zeroed_placement();
            if unsafe { GetWindowPlacement(hwnd, &mut wp) } == 0 {
                return;
            }
            let Some(rect) =
                monitor_rect(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
            else {
                return;
            };
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
            *self.shared.fullscreen.borrow_mut() = Some(FullscreenRestore {
                placement: wp,
                style,
            });
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW as isize));
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        } else {
            let Some(restore) = self.shared.fullscreen.borrow_mut().take() else {
                return;
            };
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_STYLE, restore.style);
                SetWindowPlacement(hwnd, &restore.placement);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        self.shared.needs_redraw.set(true);
    }

    pub(super) fn set_always_on_top(&self, on_top: bool) {
        let after = if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
        unsafe {
            SetWindowPos(
                self.hwnd,
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }

    pub(super) fn set_outer_position(&self, x: i32, y: i32) {
        unsafe {
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    pub(super) fn set_inner_size(&self, width: i32, height: i32) {
        if let Some([w, h]) = outer_size_for_client(self.hwnd, width, height) {
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
    }

    /// egui-winit's cursor rule: apply now when the pointer is over the
    /// client area, and remember it for WM_SETCURSOR.
    pub(super) fn set_cursor(&self, icon: egui::CursorIcon) {
        let cursor = input::cursor_resource(icon)
            .map(|id| unsafe { LoadCursorW(std::ptr::null_mut(), id as usize as *const u16) })
            .unwrap_or(std::ptr::null_mut());
        self.shared.cursor.set(cursor);
        unsafe { SetCursor(cursor) };
    }

    pub(super) fn set_ime_allowed(&self, allowed: bool) {
        self.shared.ime_allowed.set(allowed);
        set_ime_context(self.hwnd, allowed);
    }

    /// Candidate and composition window placement, in client pixels
    /// (winit's `set_ime_cursor_area`).
    pub(super) fn set_ime_cursor_area(&self, rect_px: egui::Rect) {
        if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
            return;
        }
        let x = rect_px.min.x as i32;
        let y = rect_px.min.y as i32;
        let width = rect_px.width() as i32;
        let height = rect_px.height() as i32;
        let area = RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        let candidate = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT { x, y },
            rcArea: area,
        };
        let composition = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT { x, y: y + height },
            rcArea: area,
        };
        let context = ImeContext::current(self.hwnd);
        unsafe {
            ImmSetCompositionWindow(context.himc, &composition);
            ImmSetCandidateWindow(context.himc, &candidate);
        }
    }

    /// Schedule a modal-loop repaint (the main loop is suspended there).
    pub(super) fn schedule_modal_repaint(&self, delay_ms: u32) {
        unsafe { SetTimer(self.hwnd, MODAL_REPAINT_TIMER, delay_ms.max(1), None) };
    }

    /// The monitor's GDI device name (`\\.\DISPLAYn`), which is what winit's
    /// `MonitorHandle::name` reports; monitor color management keys on it.
    pub(super) fn monitor_name(&self) -> Option<String> {
        let monitor = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) };
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO) } == 0 {
            return None;
        }
        let len = info
            .szDevice
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(info.szDevice.len());
        Some(String::from_utf16_lossy(&info.szDevice[..len]))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        crate::app::window::set_main_window_handle(0);
        unsafe {
            DestroyWindow(self.hwnd);
            if !self.icon.is_null() {
                DestroyIcon(self.icon);
            }
        }
        // The class stays registered for the process, as winit's does.
    }
}

/// Outer rect for the hidden window: `(x, y, width, height, assumed_dpi)`;
/// `assumed_dpi` is set when the size was computed for a guessed monitor.
fn creation_rect(
    geometry: &CreateGeometry,
    style: u32,
    ex_style: u32,
) -> (i32, i32, i32, i32, Option<u32>) {
    match *geometry {
        CreateGeometry::OuterRect([left, top, right, bottom]) => {
            (left, top, right - left, bottom - top, None)
        }
        CreateGeometry::PhysicalPosition {
            position,
            inner_logical,
        } => {
            let dpi = dpi_at_point([position[0] + 32, position[1] + 16]);
            let [w, h] = outer_size_at_dpi(inner_logical, dpi, style, ex_style);
            (position[0], position[1], w, h, None)
        }
        CreateGeometry::LogicalPosition {
            position,
            inner_logical,
        } => {
            let probe = [position[0] as i32 + 32, position[1] as i32 + 16];
            let dpi = dpi_at_point(probe);
            let scale = dpi as f32 / BASE_DPI;
            let [w, h] = outer_size_at_dpi(inner_logical, dpi, style, ex_style);
            (
                (position[0] * scale).round() as i32,
                (position[1] * scale).round() as i32,
                w,
                h,
                None,
            )
        }
        CreateGeometry::OsDefault { inner_logical } => {
            let primary =
                unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
            let dpi = monitor_dpi(primary);
            let [w, h] = outer_size_at_dpi(inner_logical, dpi, style, ex_style);
            (CW_USEDEFAULT, CW_USEDEFAULT, w, h, Some(dpi))
        }
    }
}

fn outer_size_at_dpi(inner_logical: [f32; 2], dpi: u32, style: u32, ex_style: u32) -> [i32; 2] {
    let [w, h] = placement::physical_inner_size(inner_logical, dpi as f32 / BASE_DPI);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    unsafe { AdjustWindowRectExForDpi(&mut rect, style, 0, ex_style, dpi) };
    [rect.right - rect.left, rect.bottom - rect.top]
}

fn outer_size_for_client(hwnd: HWND, width: i32, height: i32) -> Option<[i32; 2]> {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let ex_style = unsafe {
        GetWindowLongPtrW(
            hwnd,
            windows_sys::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
        )
    } as u32;
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        return None;
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    (unsafe { AdjustWindowRectExForDpi(&mut rect, style & !WS_MAXIMIZE, 0, ex_style, dpi) } != 0)
        .then_some([rect.right - rect.left, rect.bottom - rect.top])
}

fn dpi_at_point(point: [i32; 2]) -> u32 {
    let monitor = unsafe {
        MonitorFromPoint(
            POINT {
                x: point[0],
                y: point[1],
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    monitor_dpi(monitor)
}

fn monitor_dpi(monitor: HMONITOR) -> u32 {
    let (mut x, mut y) = (0u32, 0u32);
    if monitor.is_null()
        || unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } < 0
    {
        return BASE_DPI as u32;
    }
    x.max(1)
}

fn monitor_rect(monitor: HMONITOR) -> Option<RECT> {
    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    (unsafe { GetMonitorInfoW(monitor, &mut info) } != 0).then_some(info.rcMonitor)
}

/// Whether a screen rect intersects a connected monitor.
pub(super) fn rect_on_monitor(rect: [i32; 4]) -> bool {
    let rect = RECT {
        left: rect[0],
        top: rect[1],
        right: rect[2],
        bottom: rect[3],
    };
    !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null()
}

fn client_contains(hwnd: HWND, x: i32, y: i32) -> bool {
    let mut rect = empty_rect();
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return false;
    }
    (rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y)
}

fn apply_dark_title_bar(hwnd: HWND) {
    let enabled: i32 = 1;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &enabled as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// winit's `WinIcon::from_rgba`: a 32-bit BGRA icon with an inverted-alpha
/// AND mask, used for both the small and the big icon.
fn create_icon(icon: &egui::IconData) -> HICON {
    let mut bgra = icon.rgba.clone();
    let mut and_mask = Vec::with_capacity(bgra.len() / 4);
    for pixel in bgra.as_chunks_mut::<4>().0 {
        and_mask.push(pixel[3].wrapping_sub(u8::MAX));
        pixel.swap(0, 2);
    }
    unsafe {
        CreateIcon(
            std::ptr::null_mut(),
            icon.width as i32,
            icon.height as i32,
            1,
            32,
            and_mask.as_ptr(),
            bgra.as_ptr(),
        )
    }
}

fn set_ime_context(hwnd: HWND, allowed: bool) {
    if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
        return;
    }
    let flags = if allowed { IACE_DEFAULT } else { IACE_CHILDREN };
    unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), flags) };
}

fn force_window_active(hwnd: HWND) {
    let alt_scancode =
        unsafe { MapVirtualKeyExW(u32::from(VK_MENU), MAPVK_VK_TO_VSC, std::ptr::null_mut()) };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_LMENU,
                wScan: alt_scancode as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key(KEYEVENTF_EXTENDEDKEY),
        key(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        SetForegroundWindow(hwnd);
    }
}

struct ImeContext {
    hwnd: HWND,
    himc: windows_sys::Win32::UI::Input::Ime::HIMC,
}

impl ImeContext {
    fn current(hwnd: HWND) -> Self {
        Self {
            hwnd,
            himc: unsafe { ImmGetContext(hwnd) },
        }
    }

    fn data(&self, kind: u32) -> Option<Vec<u8>> {
        let size = unsafe { ImmGetCompositionStringW(self.himc, kind, std::ptr::null_mut(), 0) };
        if size < 0 {
            return None;
        }
        if size == 0 {
            return Some(Vec::new());
        }
        let mut buffer = vec![0u8; size as usize];
        let written = unsafe {
            ImmGetCompositionStringW(
                self.himc,
                kind,
                buffer.as_mut_ptr() as *mut c_void,
                size as u32,
            )
        };
        if written < 0 {
            return None;
        }
        buffer.truncate(written as usize);
        Some(buffer)
    }

    fn string(&self, kind: u32) -> Option<String> {
        let bytes = self.data(kind)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16(&units).ok()
    }

    fn caret(&self) -> Option<usize> {
        let caret =
            unsafe { ImmGetCompositionStringW(self.himc, GCS_CURSORPOS, std::ptr::null_mut(), 0) };
        usize::try_from(caret).ok()
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        unsafe { ImmReleaseContext(self.hwnd, self.himc) };
    }
}

fn key_is_down(vk: u16) -> bool {
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

fn held_modifiers() -> HeldModifiers {
    HeldModifiers {
        shift: key_is_down(VK_SHIFT),
        control: key_is_down(VK_CONTROL),
        alt: key_is_down(VK_MENU),
        right_alt: key_is_down(VK_RMENU),
    }
}

fn current_layout() -> HKL {
    unsafe { GetKeyboardLayout(0) }
}

/// The text a character key produces with the held modifiers minus Ctrl
/// (winit's logical key). Leaves the keyboard's dead-key state alone.
fn layout_text(vk: u16, scancode: u32, held: HeldModifiers, layout: HKL) -> Option<String> {
    let mut state = [0u8; 256];
    if unsafe { GetKeyboardState(state.as_mut_ptr()) } == 0 {
        return None;
    }
    if input::layout_state_drops_control(held) {
        for vk in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL] {
            state[usize::from(vk)] = 0;
        }
    }
    let text = to_unicode(vk, scancode, &state, layout);
    if text.is_none() && vk == VK_DIVIDE && !held.control && !held.alt {
        // winit: ToUnicodeEx fails for numpad divide.
        return Some("/".to_owned());
    }
    text
}

fn to_unicode(vk: u16, scancode: u32, state: &[u8; 256], layout: HKL) -> Option<String> {
    /// Windows 10 1607+: do not change the keyboard (dead-key) state.
    const NO_STATE_CHANGE: u32 = 0x4;
    let mut buffer = [0u16; 8];
    let len = unsafe {
        ToUnicodeEx(
            u32::from(vk),
            scancode & 0xFF,
            state.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as i32,
            NO_STATE_CHANGE,
            layout,
        )
    };
    if len <= 0 {
        return None;
    }
    String::from_utf16(&buffer[..len as usize]).ok()
}

thread_local! {
    static ALT_GRAPH_LAYOUTS: RefCell<Vec<(isize, bool)>> = const { RefCell::new(Vec::new()) };
}

/// winit's AltGr test: some key types a different character with Ctrl+Alt
/// than with no modifier. Cached per keyboard layout.
fn layout_has_alt_graph(layout: HKL) -> bool {
    let id = layout as isize;
    if let Some(known) = ALT_GRAPH_LAYOUTS.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(cached, _)| *cached == id)
            .map(|(_, has)| *has)
    }) {
        return known;
    }
    let plain = [0u8; 256];
    let mut ctrl_alt = [0u8; 256];
    for vk in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_LMENU] {
        ctrl_alt[usize::from(vk)] = 0x80;
    }
    let has = (0x30u16..=0x5A).chain(0xBA..=0xE2).any(|vk| {
        let scancode = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC, layout) };
        if scancode == 0 {
            return false;
        }
        match (
            to_unicode(vk, scancode, &plain, layout),
            to_unicode(vk, scancode, &ctrl_alt, layout),
        ) {
            (Some(plain), Some(alt)) => alt != plain && alt.chars().all(input::is_printable_char),
            (None, Some(alt)) => alt.chars().all(input::is_printable_char),
            _ => false,
        }
    });
    ALT_GRAPH_LAYOUTS.with(|cache| cache.borrow_mut().push((id, has)));
    has
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn zeroed_placement() -> WINDOWPLACEMENT {
    let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    wp
}

fn empty_rect() -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    }
}

fn loword(value: u32) -> u16 {
    (value & 0xFFFF) as u16
}

fn hiword(value: u32) -> u16 {
    ((value >> 16) & 0xFFFF) as u16
}

fn get_x_lparam(lparam: LPARAM) -> i32 {
    i32::from(loword(lparam as u32) as i16)
}

fn get_y_lparam(lparam: LPARAM) -> i32 {
    i32::from(hiword(lparam as u32) as i16)
}

#[cfg(test)]
mod tests;

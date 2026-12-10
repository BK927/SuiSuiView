//! Keyboard state and layout text for logical keys and modifiers, read
//! from Win32 the way winit's Windows backend reads them.

use super::super::input::{self, HeldModifiers};
use std::cell::RefCell;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, GetKeyboardState, MapVirtualKeyExW, ToUnicodeEx, HKL,
    MAPVK_VK_TO_VSC, VK_CONTROL, VK_DIVIDE, VK_LCONTROL, VK_LMENU, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_SHIFT,
};

fn key_is_down(vk: u16) -> bool {
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

pub(super) fn held_modifiers() -> HeldModifiers {
    HeldModifiers {
        shift: key_is_down(VK_SHIFT),
        control: key_is_down(VK_CONTROL),
        alt: key_is_down(VK_MENU),
        right_alt: key_is_down(VK_RMENU),
    }
}

pub(super) fn current_layout() -> HKL {
    unsafe { GetKeyboardLayout(0) }
}

/// The text a character key produces with the held modifiers minus Ctrl
/// (winit's logical key). Leaves the keyboard's dead-key state alone.
pub(super) fn layout_text(
    vk: u16,
    scancode: u32,
    held: HeldModifiers,
    layout: HKL,
) -> Option<String> {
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
pub(super) fn layout_has_alt_graph(layout: HKL) -> bool {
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

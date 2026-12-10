//! The window's input method context: whether the IME may compose here
//! and what it is composing (winit's `ImeContext`).

use std::ffi::c_void;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::Ime::{
    ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    GCS_CURSORPOS, HIMC, IACE_CHILDREN, IACE_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_IMMENABLED};

pub(super) fn set_ime_context(hwnd: HWND, allowed: bool) {
    if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
        return;
    }
    let flags = if allowed { IACE_DEFAULT } else { IACE_CHILDREN };
    unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), flags) };
}

pub(super) struct ImeContext {
    hwnd: HWND,
    pub(super) himc: HIMC,
}

impl ImeContext {
    pub(super) fn current(hwnd: HWND) -> Self {
        Self {
            hwnd,
            himc: unsafe { ImmGetContext(hwnd) },
        }
    }

    pub(super) fn data(&self, kind: u32) -> Option<Vec<u8>> {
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

    pub(super) fn string(&self, kind: u32) -> Option<String> {
        let bytes = self.data(kind)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16(&units).ok()
    }

    pub(super) fn caret(&self) -> Option<usize> {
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

//! The Windows print dialog and GDI output. Everything here blocks (the
//! dialog is modal to the main window, spooling waits on the driver), so it
//! runs on the print thread, never on the UI thread.

use windows_sys::Win32::Foundation::{GlobalFree, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteDC, GetDeviceCaps, SetBrushOrgEx, SetStretchBltMode, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY,
    SRCCOPY, VERTRES,
};
use windows_sys::Win32::Storage::Xps::{AbortDoc, EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    PrintDlgExW, PD_CURRENTPAGE, PD_NOCURRENTPAGE, PD_NOPAGENUMS, PD_NOSELECTION, PD_RESULT_PRINT,
    PD_RETURNDC, PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEXW, START_PAGE_GENERAL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
};

/// The main window: the largest visible, unowned top-level window of this
/// process (the windowing host may keep zero-size helper windows that also
/// count as visible). The print dialog needs it as its owner. Returned as an
/// integer so it can cross to the print thread.
pub(in crate::app) fn main_window_handle() -> Option<isize> {
    struct Search {
        pid: u32,
        best: HWND,
        area: i64,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: `lparam` is the `search` below, alive for the call.
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut pid = 0u32;
        let mut rect = RECT::default();
        // SAFETY: plain queries on a window handle the system passed us.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != search.pid
                || IsWindowVisible(hwnd) == 0
                || !GetWindow(hwnd, GW_OWNER).is_null()
                || GetWindowRect(hwnd, &mut rect) == 0
            {
                return 1;
            }
        }
        let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
        if area > search.area {
            search.best = hwnd;
            search.area = area;
        }
        1
    }
    let mut search = Search {
        pid: std::process::id(),
        best: std::ptr::null_mut(),
        area: 0,
    };
    // SAFETY: the callback only writes `search`, which outlives the call.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    (!search.best.is_null()).then_some(search.best as isize)
}

/// One page, ready for GDI: 32-bit BGRX rows, top to bottom.
pub(in crate::app) struct PrintImage {
    pub(in crate::app) width: u32,
    pub(in crate::app) height: u32,
    pub(in crate::app) bgrx: Vec<u8>,
}

/// A printer the user chose in the print dialog, with its device context.
pub(in crate::app) struct Printer {
    dc: HDC,
    dialog: PRINTDLGEXW,
    copies: u32,
    current_page_only: bool,
}

/// Where and how large the printable area is.
#[derive(Debug, Clone, Copy)]
pub(in crate::app) struct PrintableArea {
    pub(in crate::app) width: i32,
    pub(in crate::app) height: i32,
    pub(in crate::app) dpi_x: i32,
    pub(in crate::app) dpi_y: i32,
}

impl Printer {
    /// Shows the print dialog owned by `owner`. `Ok(None)` when the user
    /// cancels. With `offer_current_page` (a two-page spread on screen) the
    /// Current Page choice prints only the current page; All prints the
    /// spread. The page-number and selection choices are hidden.
    pub(in crate::app) fn choose(
        owner: isize,
        offer_current_page: bool,
    ) -> Result<Option<Self>, String> {
        let mut dialog = PRINTDLGEXW {
            lStructSize: std::mem::size_of::<PRINTDLGEXW>() as u32,
            hwndOwner: owner as HWND,
            Flags: PD_RETURNDC
                | PD_NOPAGENUMS
                | PD_NOSELECTION
                | PD_USEDEVMODECOPIESANDCOLLATE
                | if offer_current_page {
                    0
                } else {
                    PD_NOCURRENTPAGE
                },
            nCopies: 1,
            nStartPage: START_PAGE_GENERAL,
            ..Default::default()
        };
        // SAFETY: `dialog` is fully initialized; the call fills its outputs.
        let result = unsafe { PrintDlgExW(&mut dialog) };
        let printer = Self {
            dc: dialog.hDC,
            current_page_only: dialog.Flags & PD_CURRENTPAGE != 0,
            copies: dialog.nCopies.max(1),
            dialog,
        };
        if result < 0 {
            return Err(format!(
                "PrintDlgEx failed: HRESULT 0x{:08X}",
                result as u32
            ));
        }
        if printer.dialog.dwResultAction != PD_RESULT_PRINT {
            return Ok(None);
        }
        if printer.dc.is_null() {
            return Err("the printer returned no device context".to_owned());
        }
        Ok(Some(printer))
    }

    pub(in crate::app) fn current_page_only(&self) -> bool {
        self.current_page_only
    }

    pub(in crate::app) fn area(&self) -> PrintableArea {
        // SAFETY: `dc` is the valid printer DC the dialog returned.
        unsafe {
            PrintableArea {
                width: GetDeviceCaps(self.dc, HORZRES as i32),
                height: GetDeviceCaps(self.dc, VERTRES as i32),
                dpi_x: GetDeviceCaps(self.dc, LOGPIXELSX as i32),
                dpi_y: GetDeviceCaps(self.dc, LOGPIXELSY as i32),
            }
        }
    }

    /// Prints one sheet (as many copies as the driver does not make itself)
    /// with each image stretched into its rectangle.
    pub(in crate::app) fn print(
        &self,
        document_name: &str,
        sheet: &[(super::super::print::PrintRect, PrintImage)],
    ) -> Result<(), String> {
        let name: Vec<u16> = document_name.encode_utf16().chain(Some(0)).collect();
        let info = DOCINFOW {
            cbSize: std::mem::size_of::<DOCINFOW>() as i32,
            lpszDocName: name.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `dc` is valid and `info` outlives the call.
        if unsafe { StartDocW(self.dc, &info) } <= 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        for _ in 0..self.copies {
            if let Err(error) = self.print_sheet(sheet) {
                // SAFETY: a document was started on this DC above.
                unsafe { AbortDoc(self.dc) };
                return Err(error);
            }
        }
        // SAFETY: closes the document started above.
        if unsafe { EndDoc(self.dc) } <= 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    fn print_sheet(
        &self,
        sheet: &[(super::super::print::PrintRect, PrintImage)],
    ) -> Result<(), String> {
        // SAFETY: `dc` is valid and inside a started document.
        if unsafe { StartPage(self.dc) } <= 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        for (rect, image) in sheet {
            let header = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: image.width as i32,
                // Negative: rows run top to bottom.
                biHeight: -(image.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let info = BITMAPINFO {
                bmiHeader: header,
                ..Default::default()
            };
            // SAFETY: `bgrx` holds width * height 32-bit pixels as `info`
            // describes, and both outlive the call.
            let lines = unsafe {
                SetStretchBltMode(self.dc, HALFTONE);
                SetBrushOrgEx(self.dc, 0, 0, std::ptr::null_mut());
                StretchDIBits(
                    self.dc,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    0,
                    0,
                    image.width as i32,
                    image.height as i32,
                    image.bgrx.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                )
            };
            if lines == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        // SAFETY: ends the page started above.
        if unsafe { EndPage(self.dc) } <= 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        // SAFETY: the dialog allocated these for the caller to free.
        unsafe {
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.dialog.hDevMode.is_null() {
                GlobalFree(self.dialog.hDevMode);
            }
            if !self.dialog.hDevNames.is_null() {
                GlobalFree(self.dialog.hDevNames);
            }
        }
    }
}

/// COM for the print thread (the dialog needs an apartment), released when
/// dropped.
pub(in crate::app) struct ComApartment(bool);

impl ComApartment {
    pub(in crate::app) fn enter() -> Self {
        // SAFETY: initializes COM for the calling thread only.
        let result = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        Self(result >= 0)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}
